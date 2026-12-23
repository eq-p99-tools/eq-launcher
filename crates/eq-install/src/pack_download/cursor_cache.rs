//! Preview bytes are a private, content-addressed cache. They say nothing
//! about which cursor is installed or which skins the user wants to change.
use super::*;
use crate::{manifest, preferences::read_bytes, trust::sha256};
use std::{fs, path::PathBuf};

const LIMIT: u64 = 1 << 20;

fn path(config: &Path, entry: &Entry) -> Result<PathBuf> {
    ensure!(
        manifest::is_cursor(entry) && torrent::eligible(entry) && valid_pin(&entry.sha256),
        "Expected a pinned cursor"
    );
    ensure!(
        config.is_absolute()
            && !config
                .components()
                .any(|p| p == std::path::Component::ParentDir),
        "Invalid cursor cache directory"
    );
    Ok(config.join("cursor-cache").join(&entry.sha256))
}

fn verified(bytes: &[u8], entry: &Entry) -> bool {
    bytes.len() as u64 == entry.size && sha256(bytes) == entry.sha256
}

fn lookup(config: &Path, entry: &Entry) -> Result<Option<Vec<u8>>> {
    Ok(read_bytes(&path(config, entry)?, LIMIT)?.filter(|b| verified(b, entry)))
}

/// Verify the preview before counting it as local in a review. Reads only.
pub fn cursor_cached(entry: &Entry) -> bool {
    crate::config_dir()
        .and_then(|config| lookup(&config, entry))
        .is_ok_and(|bytes| bytes.is_some())
}

/// Fetch an authenticated cursor on a blocking worker. The caller must
/// supply the URL and entry together from the signed release.
pub fn cache_cursor(
    source: &str,
    entry: &Entry,
    settings: Settings,
    control: &Control<'_>,
) -> Result<Vec<u8>> {
    fetch(
        &crate::config_dir()?,
        source,
        entry,
        settings,
        control,
        || request(source, entry.size, settings, control),
    )
}

fn fetch<R: Read>(
    config: &Path,
    source: &str,
    entry: &Entry,
    settings: Settings,
    control: &Control<'_>,
    open: impl FnOnce() -> Result<R>,
) -> Result<Vec<u8>> {
    active(control)?;
    settings.validate()?;
    manifest::validate_publisher_url(source)?;
    let dest = path(config, entry)?;
    // Inspect ancestors before creating anything. Refuse links and oversized
    // files, but allow an interrupted or corrupted regular file to be healed.
    let previous = read_bytes(&dest, LIMIT)?;
    if let Some(bytes) = &previous
        && verified(bytes, entry)
    {
        active(control)?;
        return Ok(bytes.clone());
    }
    let directory = dest.parent().context("Missing cursor cache directory")?;
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.recursive(true).create(directory)?;
    space::existing_directory(directory)?;
    let root = Root::open(directory)?;
    let mut budget = space::Plan {
        zip: vec![Allocation {
            directory: root.path.clone(),
            bytes: entry.size,
            present: 0,
        }],
        ..Default::default()
    };
    space::check(&budget)?;
    let mut pace = Pace::new(settings.bytes_per_second())?;
    let total = usize::try_from(entry.size)?;
    let mut bytes = Vec::with_capacity(total);
    (control.progress)(0, total);
    active(control)?;
    copy_verified(
        open()?,
        &mut bytes,
        entry.size,
        &entry.sha256,
        control,
        Some((&mut pace, &mut budget)),
    )?;
    root.check()?;
    let mut temp = tempfile::NamedTempFile::new_in(&root.path)?;
    temp.write_all(&bytes)?;
    temp.as_file().sync_all()?;
    root.check()?;
    let current = read_bytes(&dest, LIMIT)?;
    active(control)?;
    if current.as_ref() != Some(&bytes) {
        ensure!(current == previous, "Cursor cache changed during download");
        ensure!(
            read_bytes(temp.path(), LIMIT)?.as_ref() == Some(&bytes),
            "Cursor preview changed before saving"
        );
        if previous.is_some() {
            temp.persist(&dest)?;
        } else {
            temp.persist_noclobber(&dest)?;
        }
    }
    (control.progress)(total, total);
    active(control)?;
    Ok(bytes)
}

pub(super) fn stage_if_cached(
    config: &Path,
    entry: &Entry,
    stage: &Path,
    control: &Control<'_>,
) -> Result<bool> {
    active(control)?;
    let Some(bytes) = lookup(config, entry)? else {
        return Ok(false);
    };
    // Local bytes must not consume the user's network rate budget.
    stage_raw_file(entry, stage, Settings::default(), control, || {
        Ok(bytes.as_slice())
    })?;
    Ok(true)
}

/// Offline only. A missing or changed preview requires a new review before
/// the launcher can spend any network bandwidth on this file.
pub fn stage_cached_cursor(entry: &Entry, stage: &Path, control: &Control<'_>) -> Result<()> {
    ensure!(
        stage_if_cached(&crate::config_dir()?, entry, stage, control)?,
        "Cached cursor missing or changed. Review changes again."
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: &str = "https://downloads.example.org/arrow.cur";
    const DATA: &[u8] = b"synthetic cursor";

    fn arrow() -> Entry {
        Entry {
            component: "classic".into(),
            path: "cursors/classic/arrow.cur".into(),
            size: DATA.len() as u64,
            sha256: sha256(DATA),
            kind: crate::Kind::Skin,
        }
    }

    fn control() -> Control<'static> {
        static CANCEL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        Control {
            cancel: &CANCEL,
            progress: &|_, _| {},
        }
    }

    fn never() -> Result<std::io::Empty> {
        panic!("unexpected publisher request")
    }

    #[test]
    fn preview_hit_and_staging_recheck_the_digest_without_downloading() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().canonicalize()?;
        let config = root.join("config");
        let stage = root.join("stage");
        fs::create_dir(&stage)?;
        let entry = arrow();
        let dest = path(&config, &entry)?;
        let settings = Settings::default();
        assert!(!stage_if_cached(&config, &entry, &stage, &control())?);
        assert!(!config.exists());
        let download = || fetch(&config, SOURCE, &entry, settings, &control(), || Ok(DATA));
        assert_eq!(download()?, DATA);
        let alias = Entry {
            component: "other".into(),
            path: "cursors/other/pointer.cur".into(),
            ..arrow()
        };
        assert_eq!(path(&config, &alias)?, dest);
        assert_eq!(
            fetch(&config, SOURCE, &alias, settings, &control(), never)?,
            DATA
        );
        fs::write(&dest, [0; DATA.len()])?;
        assert!(!stage_if_cached(&config, &entry, &stage, &control())?);
        assert!(!stage.join(&entry.path).exists());
        assert_eq!(download()?, DATA);
        assert!(stage_if_cached(&config, &entry, &stage, &control())?);
        assert_eq!(fs::read(stage.join(&entry.path))?, DATA);
        assert!(stage_if_cached(&config, &entry, &stage, &control()).is_err());
        fs::remove_file(&dest)?;
        assert!(!stage_if_cached(&config, &alias, &stage, &control())?);
        Ok(())
    }

    #[test]
    fn preview_rejects_unsafe_inputs_and_never_publishes_bad_bytes() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let config = dir.path().canonicalize()?;
        let settings = Settings::default();
        let check = |source, entry: &Entry, control: &Control<'_>| {
            assert!(fetch(&config, source, entry, settings, control, never).is_err());
        };
        check("http://example.org/arrow.cur", &arrow(), &control());
        check(
            SOURCE,
            &arrow(),
            &Control {
                cancel: &true.into(),
                ..control()
            },
        );
        for entry in [
            Entry {
                path: "graphics/packs/classic/zone.s3d".into(),
                ..arrow()
            },
            Entry {
                size: LIMIT + 1,
                ..arrow()
            },
            Entry {
                sha256: "../bad".into(),
                ..arrow()
            },
        ] {
            check(SOURCE, &entry, &control());
        }
        assert_eq!(config.read_dir()?.count(), 0);
        let entry = arrow();
        for data in [&DATA[..3], &[0; DATA.len()][..], &[0; DATA.len() + 1][..]] {
            assert!(fetch(&config, SOURCE, &entry, settings, &control(), || Ok(data)).is_err());
            assert!(!path(&config, &entry)?.exists());
        }
        let original = config.join("original");
        fs::write(&original, DATA)?;
        fs::hard_link(&original, path(&config, &entry)?)?;
        assert!(lookup(&config, &entry).is_err());
        check(SOURCE, &entry, &control());
        assert_eq!(fs::read(original)?, DATA);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn linked_cache_directory_is_never_used() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let config = dir.path().canonicalize()?;
        let target = config.join("other");
        fs::create_dir(&target)?;
        std::os::unix::fs::symlink(&target, config.join("cursor-cache"))?;
        assert!(
            fetch(
                &config,
                SOURCE,
                &arrow(),
                Settings::default(),
                &control(),
                never
            )
            .is_err()
        );
        assert_eq!(target.read_dir()?.count(), 0);
        Ok(())
    }
}
