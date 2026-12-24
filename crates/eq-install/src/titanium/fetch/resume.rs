//! A checkpoint authorizes reuse of a prefix, never extraction. The caller
//! verifies the complete ZIP against the built-in pin in private staging.
use super::*;
use crate::{
    preferences::{self, Preference},
    repair::Root,
    trust::hex,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{Seek, SeekFrom, Write},
    path::Path,
};

const DIR: &str = ".eq-launcher-titanium-download";
const RECEIPT: &str = "resume.json";
const PART: &str = "media.part";
const INTERVAL: u64 = 8 * 1024 * 1024;

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::titanium) struct Record {
    archive: String,
    pub(in crate::titanium) bytes: u64,
    prefix: [u8; 32],
    validator: Option<String>,
}

impl Record {
    fn empty() -> Self {
        Self {
            archive: super::super::ZIP_HASH.into(),
            bytes: 0,
            prefix: Sha256::digest([]).into(),
            validator: None,
        }
    }
}

impl Preference for Record {
    const MAX_BYTES: u64 = 4096;
    fn validate(&self) -> Result<()> {
        ensure!(
            self.archive == super::super::ZIP_HASH
                && self.bytes <= ZIP_SIZE
                && self.validator.as_deref().is_none_or(valid_validator),
            "Unrecognized Titanium download checkpoint"
        );
        Ok(())
    }
}

// Only an ordinary, single-link file in this private directory is writable.
fn regular(path: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(meta.is_file(), "Invalid partial download file");
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        ensure!(
            meta.file_attributes() & 0x400 == 0,
            "Linked partial download"
        );
        ensure!(
            winapi_util::file::information(&File::open(path)?)?.number_of_links() == 1,
            "Hard-linked partial download"
        );
    }
    #[cfg(unix)]
    ensure!(
        std::os::unix::fs::MetadataExt::nlink(&meta) == 1,
        "Hard-linked partial download"
    );
    ensure!(meta.len() <= ZIP_SIZE, "Oversized partial download");
    Ok(())
}

fn directory(parent: &Path) -> Result<Root> {
    let parent = Root::open(parent)?;
    crate::repair::check_mounts(
        &parent,
        &crate::Entry {
            component: String::new(),
            path: format!("{DIR}/{PART}"),
            size: ZIP_SIZE,
            sha256: super::super::ZIP_HASH.into(),
            kind: crate::Kind::Required,
        },
    )?;
    Root::open(&parent.path.join(DIR))
}

pub(in crate::titanium) fn review(parent: &Path) -> Result<Option<Record>> {
    match fs::symlink_metadata(parent.join(DIR)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        result => {
            result?;
        }
    }
    let inspect = || -> Result<Record> {
        let root = directory(parent)?;
        let record = preferences::load(&root.path.join(RECEIPT))?
            .context("Missing Titanium download checkpoint")?;
        regular(&root.path.join(PART))?;
        Ok(record)
    };
    inspect().map(Some).with_context(|| {
        format!(
            "Cannot safely reuse the saved download. Move {} aside and retry.",
            parent.join(DIR).display()
        )
    })
}

// Keep identity handles only while the separate discard dialog is open.
// Normal transfers need to be free to replace their own checkpoint.
#[derive(Debug)]
pub(in crate::titanium) struct Discard {
    root: Root,
    part: same_file::Handle,
    marker: same_file::Handle,
    record: Record,
    modified: std::time::SystemTime,
    pub(in crate::titanium) bytes: u64,
}

impl Discard {
    pub(in crate::titanium) fn review(parent: &Path) -> Result<Self> {
        let record = review(parent)?.context("No saved Titanium download in this folder")?;
        let root = directory(parent)?;
        let part = root.path.join(PART);
        let meta = fs::symlink_metadata(&part)?;
        let snapshot = Self {
            part: same_file::Handle::from_path(part)?,
            marker: same_file::Handle::from_path(root.path.join(RECEIPT))?,
            root,
            record,
            modified: meta.modified()?,
            bytes: meta.len(),
        };
        snapshot.check()?;
        Ok(snapshot)
    }

    pub(in crate::titanium) fn path(&self) -> &Path {
        &self.root.path
    }

    fn check(&self) -> Result<()> {
        self.root.check()?;
        let part = self.root.path.join(PART);
        let marker = self.root.path.join(RECEIPT);
        regular(&part)?;
        let meta = fs::symlink_metadata(&part)?;
        ensure!(
            self.part == same_file::Handle::from_path(&part)?
                && self.marker == same_file::Handle::from_path(&marker)?
                && meta.len() == self.bytes
                && meta.modified()? == self.modified
                && preferences::load::<Record>(&marker)?.as_ref() == Some(&self.record),
            "Saved download changed. Review it again."
        );
        Ok(())
    }

    pub(in crate::titanium) fn discard(self, parent: &Path) -> Result<()> {
        // Check once more under the transfer lock. Never create a new cache.
        let cache = Cache::open(parent, Some(&self.record))?;
        self.check()?;
        drop(self);
        cache.finish(None)
    }
}

struct Cache {
    root: Root,
    file: File,
    state: Record,
    hash: Sha256,
    saved: u64,
}

impl Cache {
    fn open(parent: &Path, reviewed: Option<&Record>) -> Result<Self> {
        if reviewed.is_none() {
            // Publish the marker and data file together, never claiming a preexisting folder.
            let mut builder = tempfile::Builder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                builder.permissions(fs::Permissions::from_mode(0o700));
            }
            let tmp = builder
                .prefix(".eq-launcher-download-")
                .tempdir_in(parent)?;
            preferences::save(&tmp.path().join(RECEIPT), &Record::empty())?;
            File::create_new(tmp.path().join(PART))?;
            super::super::publish_new(tmp.path(), &parent.join(DIR))
                .context("Download folder changed. Review installation again.")?;
        }
        let root = directory(parent)?;
        let path = root.path.join(PART);
        regular(&path)?;
        let file = File::options().read(true).write(true).open(&path)?;
        file.try_lock()
            .context("Another Titanium download is using this folder")?;
        let state = reviewed.cloned().unwrap_or_else(Record::empty);
        let out = Self {
            root,
            file,
            saved: state.bytes,
            state,
            hash: Sha256::new(),
        };
        out.check()?;
        ensure!(
            preferences::load::<Record>(&out.root.path.join(RECEIPT))?.as_ref() == Some(&out.state),
            "Saved download changed. Review installation again."
        );
        Ok(out)
    }

    fn check(&self) -> Result<()> {
        self.root.check()?;
        let path = self.root.path.join(PART);
        regular(&path)?;
        ensure!(
            same_file::Handle::from_file(self.file.try_clone()?)?
                == same_file::Handle::from_path(path)?,
            "Partial download file changed"
        );
        Ok(())
    }

    fn save(&mut self) -> Result<()> {
        self.check()?;
        self.file.sync_all()?;
        self.state.prefix = self.hash.clone().finalize().into();
        preferences::save(&self.root.path.join(RECEIPT), &self.state)?;
        self.saved = self.state.bytes;
        Ok(())
    }

    fn reset(&mut self) -> Result<()> {
        self.check()?;
        self.file.set_len(0)?;
        self.file.rewind()?;
        self.state = Record::empty();
        self.hash = Sha256::new();
        self.save()
    }

    fn recover(&mut self, control: &Control<'_>) -> Result<bool> {
        let mut remaining = self.state.bytes;
        let mut buffer = vec![0; 128 * 1024];
        while remaining > 0 {
            super::super::active(control)?;
            let n = self
                .file
                .read(&mut buffer[..remaining.min(128 * 1024) as usize])?;
            if n == 0 {
                return Ok(false);
            }
            self.hash.update(&buffer[..n]);
            remaining -= n as u64;
            (control.progress)(
                (self.state.bytes - remaining) as usize,
                self.state.bytes as usize,
            );
        }
        super::super::active(control)?;
        if self.hash.clone().finalize().as_slice() != self.state.prefix {
            return Ok(false);
        }
        // A process killed during a write can leave an uncommitted tail.
        self.check()?;
        self.file.set_len(self.state.bytes)?;
        self.file.seek(SeekFrom::Start(self.state.bytes))?;
        Ok(true)
    }

    fn append(&mut self, bytes: &[u8]) -> Result<()> {
        self.file.write_all(bytes)?;
        self.hash.update(bytes);
        self.state.bytes += bytes.len() as u64;
        if self.state.bytes - self.saved >= INTERVAL {
            self.save()?;
        }
        Ok(())
    }

    fn finish(self, dest: Option<&Path>) -> Result<()> {
        self.check()?;
        let marker = self.root.path.join(RECEIPT);
        ensure!(
            preferences::load::<Record>(&marker)?.as_ref() == Some(&self.state),
            "Download checkpoint changed"
        );
        let path = self.root.path.join(PART);
        if let Some(dest) = dest {
            let mut temp = tempfile::TempPath::try_from_path(path)?;
            temp.disable_cleanup(true);
            temp.persist_noclobber(dest)?;
        } else {
            fs::remove_file(path)?;
        }
        fs::remove_file(&marker)?;
        drop(self.file);
        drop(self.root);
        // Never delete unexpected siblings, even inside the private cache.
        let _ = fs::remove_dir(marker.parent().unwrap());
        Ok(())
    }
}

pub(in crate::titanium) fn discard(parent: &Path, record: &Record) -> Result<()> {
    Cache::open(parent, Some(record))?.finish(None)
}

pub(super) struct Job<'a> {
    pub parent: &'a Path,
    pub reviewed: Option<&'a Record>,
    pub dest: &'a Path,
    pub control: &'a Control<'a>,
    pub stage: &'a dyn Fn(&'static str),
    pub size: u64,
    pub expected: &'a str,
}

impl Job<'_> {
    pub(super) fn run<R: Read>(
        &self,
        mut pace: Pace,
        mut open: impl FnMut(u64, Option<&str>) -> Result<Reply<R>>,
    ) -> Result<()> {
        pace.check(self.control)?;
        let mut cache = Cache::open(self.parent, self.reviewed)?;
        let size = usize::try_from(self.size)?;
        if self.reviewed.is_some() {
            (self.stage)("Checking saved Titanium download");
            if cache.state.bytes > self.size || !cache.recover(self.control)? {
                cache.reset()?;
                (self.stage)("Saved download is damaged. Starting over");
            }
        }
        let mut restarted = false;
        loop {
            let resumed = cache.state.bytes > 0;
            if cache.state.bytes < self.size {
                (self.stage)(if resumed {
                    "Resuming Titanium from Internet Archive"
                } else {
                    "Downloading Titanium from Internet Archive"
                });
            }
            let mut restart = false;
            for _ in 0..3 {
                pace.check(self.control)?;
                let start = cache.state.bytes;
                if start == self.size {
                    break;
                }
                let response = open(start, cache.state.validator.as_deref())
                    .context("Could not fetch the Titanium ZIP")?;
                pace.check(self.control)?;
                let Reply::Body(body, validator) = response else {
                    restart = true;
                    break;
                };
                cache.state.validator = validator;
                let result = pump(
                    body,
                    |data| cache.append(data),
                    self.control,
                    size,
                    start as usize,
                    &mut pace,
                );
                if cache.state.bytes != cache.saved {
                    cache.save()?;
                }
                if result? {
                    break;
                }
            }
            pace.check(self.control)?;
            if !restart {
                ensure!(
                    cache.state.bytes == self.size,
                    "Archive download interrupted. Retry with the same parent folder to resume."
                );
                if hex(&cache.hash.clone().finalize()) == self.expected {
                    return cache.finish(Some(self.dest));
                }
            }
            // Never keep a failed full ZIP or repeatedly fetch a changed item.
            cache.reset()?;
            ensure!(
                !restarted && (resumed || restart),
                "Titanium download did not match the expected archive. Check the source before retrying."
            );
            (self.stage)("Archive changed. Restarting Titanium download");
            restarted = true;
        }
    }
}

#[cfg(test)]
mod tests;
