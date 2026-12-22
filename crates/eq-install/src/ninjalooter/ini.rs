//! Seed the portable Rust utility's log location on install, preserving user settings.
use crate::{preferences, repair::Root};
use anyhow::{Result, ensure};
use std::{
    fs,
    io::{ErrorKind, Write},
};

pub(super) const MAX_BYTES: u64 = 1 << 20;
const LOGS: &str = "../Logs";

// Match NinjaLooter RC10's default section, separators and quoting. Keep
// original bytes around the edit, including BOM, comments and line endings.
fn with_logs(raw: &str) -> Option<String> {
    let body = raw.trim_start_matches('\u{feff}');
    if body.contains('\0') {
        return None;
    }
    let mut offset = raw.len() - body.len();
    let mut default = true;
    let mut header = None;
    let mut blank = None;
    for line in body.split_inclusive('\n') {
        let start = offset;
        offset += line.len();
        let text = line.trim();
        if text.starts_with([';', '#']) {
            continue;
        }
        if let Some(section) = text.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            default = section.trim().eq_ignore_ascii_case("default");
            if default {
                header = Some(offset);
            }
        } else if default
            && let Some((key, value)) = line.split_once(['=', ':'])
            && key.trim().eq_ignore_ascii_case("logdir")
        {
            let value = value.trim();
            let unquoted = value
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .or_else(|| value.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')));
            if blank.is_some() || !unquoted.unwrap_or(value).trim().is_empty() {
                return None;
            }
            let rhs = line[key.len() + 1..].trim_end_matches(['\r', '\n']);
            let pos = start + key.len() + 1 + rhs.len() - rhs.trim_start().len();
            let pos = pos + usize::from(unquoted.is_some());
            blank = Some(pos..pos + unquoted.unwrap_or(value).len());
        }
    }

    let mut out = raw.to_owned();
    if let Some(range) = blank {
        out.replace_range(range, LOGS);
    } else {
        let nl = if raw.contains("\r\n") { "\r\n" } else { "\n" };
        let line = format!("logdir = {LOGS}{nl}");
        if let Some(pos) = header {
            if raw[..pos].ends_with('\n') {
                out.insert_str(pos, &line);
            } else {
                out.push_str(nl);
                out.push_str(&line);
            }
        } else {
            out.insert_str(raw.len() - body.len(), &format!("[default]{nl}{line}"));
        }
    }
    Some(out)
}

pub(super) fn initialize_logs(folder: &Root) -> Result<()> {
    folder.check()?;
    let path = folder.path.join("ninjalooter.ini");
    let before = preferences::read_bytes(&path, MAX_BYTES)?;
    let raw = std::str::from_utf8(before.as_deref().unwrap_or_default())?;
    let Some(updated) = with_logs(raw) else {
        return Ok(());
    };
    let mut staged = tempfile::NamedTempFile::new_in(&folder.path)?;
    staged.write_all(updated.as_bytes())?;
    staged.as_file().sync_all()?;
    folder.check()?;
    if before.is_some() {
        ensure!(
            !fs::symlink_metadata(&path)?.permissions().readonly(),
            "Read-only settings"
        );
        ensure!(
            preferences::read_bytes(&path, MAX_BYTES)? == before,
            "Settings changed during installation"
        );
        staged.persist(path)?;
    } else if let Err(err) = staged.persist_noclobber(path)
        && err.error.kind() != ErrorKind::AlreadyExists
    {
        return Err(err.into());
    }
    folder.check()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_missing_or_empty_default_path_changes() {
        for (raw, expected) in [
            ("", "[default]\nlogdir = ../Logs\n"),
            (
                "\u{feff}[DEFAULT]\r\n; hi\r\nLoGDir : \"  \"\r\n[theme]\r\nfoo = bar\r\n",
                "\u{feff}[DEFAULT]\r\n; hi\r\nLoGDir : \"../Logs\"\r\n[theme]\r\nfoo = bar\r\n",
            ),
            ("logdir= \n# notes", "logdir= ../Logs\n# notes"),
            (
                "[default]\nname=a\n[other]\nlogdir=x",
                "[default]\nlogdir = ../Logs\nname=a\n[other]\nlogdir=x",
            ),
            ("[default]", "[default]\nlogdir = ../Logs\n"),
            (
                "# logdir = old\n[other]\nnumber = 4",
                "[default]\nlogdir = ../Logs\n# logdir = old\n[other]\nnumber = 4",
            ),
            ("logdir=\u{2003}''", "logdir=\u{2003}'../Logs'"),
        ] {
            assert_eq!(with_logs(raw).as_deref(), Some(expected));
            assert!(with_logs(expected).is_none());
        }
        for raw in [
            "LOGDIR: D:\\Other",
            "logdir = 'x y'",
            "logdir = a\nlogdir =",
            "logdir =\nlogdir = b",
            "logdir =\0",
        ] {
            assert!(with_logs(raw).is_none());
        }
    }

    #[test]
    fn never_edit_a_link_or_corrupt_ini() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let folder = Root::open(temp.path())?;
        let path = folder.path.join("ninjalooter.ini");
        fs::write(&path, [0xff])?;
        assert!(initialize_logs(&folder).is_err());
        assert_eq!(fs::read(&path)?, [0xff]);
        fs::write(&path, b"logdir =")?;
        fs::hard_link(&path, folder.path.join("copy"))?;
        assert!(initialize_logs(&folder).is_err());
        assert_eq!(fs::read(&path)?, b"logdir =");
        Ok(())
    }
}
