//! File operations stay under the reviewed root, on the same mount.
use super::*;
use crate::{fingerprint, manifest::validate_path, trust::valid_pin};
use std::{
    fs::{self, File},
    io::{Read, Write},
};
use tempfile::NamedTempFile;

const STATE: &str = ".eq-launcher-maps/state.json";
const MAX_STATE: u64 = 16 << 20;

// Root::size checks every component for links and reparse points, even when
// the final file is absent. Internal paths here are constants or digest keys.
fn inspect(root: &Root, path: &str, create: bool) -> Result<Option<u64>> {
    let entry = Entry {
        path: path.into(),
        kind: Kind::Map,
        component: String::new(),
        size: 0,
        sha256: String::new(),
    };
    super::super::check_mounts(root, &entry)?;
    let size = root.size(&entry, create)?;
    if create {
        super::super::check_mounts(root, &entry)?;
    }
    if size.is_some() {
        let file = root.path.join(path);
        #[cfg(windows)]
        let links = winapi_util::file::information(&File::open(file)?)?.number_of_links();
        #[cfg(unix)]
        let links = std::os::unix::fs::MetadataExt::nlink(&fs::symlink_metadata(file)?);
        ensure!(links == 1, "Hard-linked map file refused: {path}");
    }
    Ok(size)
}

pub(super) fn read_state(root: &Root) -> Result<Option<State>> {
    root.check()?;
    let Some(len) = inspect(root, STATE, false)? else {
        return Ok(None);
    };
    ensure!(len <= MAX_STATE, "Map switch record too large");
    let mut bytes = Vec::new();
    File::open(root.path.join(STATE))?
        .take(len + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 == len, "Map switch record changed");
    let state: State = serde_json::from_slice(&bytes).context("Invalid map switch record")?;
    state.validate()?;
    Ok(Some(state))
}

pub(super) fn encode(state: &State) -> Result<Vec<u8>> {
    let bytes = serde_json::to_vec(state)?;
    ensure!(
        bytes.len() as u64 <= MAX_STATE,
        "Map switch record too large"
    );
    Ok(bytes)
}

pub(super) fn write_state(root: &Root, before: Option<&State>, state: &State) -> Result<()> {
    inspect(root, STATE, true)?;
    let path = root.path.join(STATE);
    let parent = path.parent().context("Missing map state folder")?;
    let mut tmp = NamedTempFile::new_in(parent)?;
    tmp.write_all(&encode(state)?)?;
    tmp.as_file().sync_all()?;
    check_state(root, before)?;
    if before.is_none() {
        tmp.persist_noclobber(path.as_path())?;
    } else {
        tmp.persist(path.as_path())?;
    }
    sync_dir(parent)?;
    sync_dir(&root.path)
}

pub(super) fn check_state(root: &Root, expected: Option<&State>) -> Result<()> {
    ensure!(
        read_state(root)?.as_ref() == expected,
        "Map selection changed. Preview again."
    );
    Ok(())
}

pub(super) fn names(root: &Root) -> Result<BTreeMap<String, String>> {
    root.check()?;
    let maps = root.path.join("maps");
    if let Err(e) = fs::symlink_metadata(&maps) {
        if e.kind() == std::io::ErrorKind::NotFound {
            return Ok(BTreeMap::new());
        }
        return Err(e.into());
    }
    super::super::check_dir(&maps)?;
    let mut names = BTreeMap::new();
    for item in fs::read_dir(maps)? {
        let Ok(name) = item?.file_name().into_string() else {
            continue;
        };
        if packs::parse_filename(&name).is_ok() {
            ensure!(
                names
                    .insert(name.to_ascii_lowercase(), name.clone())
                    .is_none(),
                "Conflicting map filenames for {name}. Keep only one spelling."
            );
        }
    }
    Ok(names)
}

pub(super) fn current(
    root: &Root,
    path: &str,
    control: &Control<'_>,
) -> Result<Option<Fingerprint>> {
    check_cancel(control)?;
    let Some(size) =
        inspect(root, path, false).with_context(|| format!("Unsafe map path {path}"))?
    else {
        return Ok(None);
    };
    let actual = fingerprint(&root.path.join(path), control)?;
    ensure!(actual.size == size, "Map file changed: {path}");
    Ok(Some(actual))
}

pub(super) fn verify(
    root: &Root,
    path: &str,
    expected: Option<&Fingerprint>,
    control: &Control<'_>,
) -> Result<()> {
    ensure!(
        current(root, path, control)?.as_ref() == expected,
        "Missing or changed map file {path}. Check the file and preview again."
    );
    Ok(())
}

pub(super) fn backup(file: &Fingerprint) -> Result<String> {
    ensure!(valid_pin(&file.sha256), "Invalid map backup digest");
    Ok(format!(".eq-launcher-maps/original/{}.bak", file.sha256))
}

pub(super) fn filename(name: &str) -> Result<()> {
    validate_path(name)?;
    packs::parse_filename(name)?;
    Ok(())
}

pub(super) fn publish(
    root: &Root,
    dest: &str,
    before: Option<&Fingerprint>,
    source: &str,
    expected: &Fingerprint,
    control: &Control<'_>,
) -> Result<()> {
    check_cancel(control)?;
    root.check()?;
    inspect(root, dest, true)?;
    ensure!(
        inspect(root, source, false)? == Some(expected.size),
        "Missing or changed map source {source}"
    );
    let path = root.path.join(dest);
    let parent = path.parent().context("Missing map folder")?;
    let mut tmp = NamedTempFile::new_in(parent)?;
    super::super::copy_exact(
        File::open(root.path.join(source))?,
        &mut tmp,
        expected.size,
        control,
    )?;
    tmp.as_file().sync_all()?;
    ensure!(
        &fingerprint(tmp.path(), control)? == expected,
        "Map source changed: {source}"
    );
    root.check()?;
    verify(root, dest, before, control)?;
    check_cancel(control)?;
    if before.is_some() {
        tmp.persist(path.as_path())?;
    } else {
        tmp.persist_noclobber(path.as_path())?;
    }
    sync_dir(parent)
}

pub(super) fn remove(
    root: &Root,
    path: &str,
    expected: &Fingerprint,
    control: &Control<'_>,
) -> Result<()> {
    root.check()?;
    verify(root, path, Some(expected), control)?;
    check_cancel(control)?;
    fs::remove_file(root.path.join(path))?;
    sync_dir(&root.path.join("maps"))
}
