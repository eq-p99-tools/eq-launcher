//! Remember only a client choice. Never store launch arguments, account data,
//! proxy details or the offline switch. A restored choice still requires
//! ordinary preview, managed-release validation and explicit launch.
use super::{FileSnapshot, check_path};
use crate::preferences::{self, Preference, client_identity, read_settings};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Choice {
    Original,
    /// Resolve the current verified release when selected, never an old path.
    Managed,
    Manual(PathBuf),
}

#[derive(Serialize, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
struct Saved {
    location: String,
    directory: String,
    choice: Choice,
    // Keep the last accepted MA choice (including a manual executable's pin)
    // when switching back to Titanium. Never infer consent from files on disk.
    #[serde(default)]
    titanium_default: bool,
    sha256: Option<String>,
    // Accept these two RC fields on read only. The client manages its own packs.
    #[serde(default, skip_serializing)]
    map_packs: Vec<String>,
    #[serde(default, skip_serializing)]
    graphics_packs: Vec<String>,
}

#[derive(Serialize, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
struct Settings {
    version: u32,
    choices: Vec<Saved>,
}

fn hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

pub(super) fn client_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let stem = lower
        .strip_suffix(".exe")
        .or_else(|| lower.strip_suffix(".appimage"))
        .unwrap_or(&lower);
    if matches!(stem, "eq-client" | "ma-client") {
        return true;
    }
    let Some(version) = stem
        .strip_prefix("ma-client-")
        .or_else(|| stem.strip_prefix("eq-client-"))
    else {
        return false;
    };
    let version = version.strip_prefix('v').unwrap_or(version);
    let version = version
        .strip_suffix("-x86_64-pc-windows-msvc")
        .or_else(|| version.strip_suffix("-x86_64-unknown-linux-gnu"))
        .or_else(|| version.strip_suffix("-aarch64-apple-darwin"))
        .or_else(|| version.strip_suffix("-x86_64-apple-darwin"))
        .unwrap_or(version);
    semver::Version::parse(version).is_ok()
}

fn manual(path: &Path) -> Result<()> {
    check_path(path)?;
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        ensure!(
            matches!(path.components().next(),Some(Component::Prefix(p)) if matches!(p.kind(),Prefix::Disk(_)|Prefix::VerbatimDisk(_))),
            "Select a local MA Client"
        );
    }
    ensure!(
        path.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(client_name),
        "Only recognized eq-client and ma-client executable names can be remembered"
    );
    Ok(())
}

impl Preference for Settings {
    const MAX_BYTES: u64 = 256 * 1024;
    fn validate(&self) -> Result<()> {
        ensure!(self.version == 1, "Unsupported client preferences version");
        let mut seen = HashSet::new();
        for entry in &self.choices {
            ensure!(
                hash(&entry.location) && hash(&entry.directory) && seen.insert(&entry.location),
                "Invalid or duplicate installation"
            );
            match (&entry.choice, &entry.sha256) {
                (Choice::Manual(path), Some(digest)) if hash(digest) => manual(path)?,
                (Choice::Original | Choice::Managed, None) => {}
                _ => anyhow::bail!("Invalid client preference"),
            }
        }
        Ok(())
    }
}

pub fn load(settings_path: &Path, root: &Path) -> Result<Option<Choice>> {
    read_choice(settings_path, root, false)
}

/// A one-time MA launch is only available after acceptance for this installation.
pub fn alternate(settings_path: &Path, root: &Path) -> Result<Option<Choice>> {
    read_choice(settings_path, root, true)
}

fn read_choice(settings_path: &Path, root: &Path, alternate: bool) -> Result<Option<Choice>> {
    let (folder, location, directory) = client_identity(root)?;
    let entry = read_settings::<Settings>(settings_path, &folder)?.and_then(|settings| {
        settings
            .choices
            .into_iter()
            .find(|s| s.location == location && s.directory == directory)
    });
    let Some(entry) = entry else { return Ok(None) };
    if alternate != entry.titanium_default {
        return Ok((!alternate).then_some(Choice::Original));
    }
    if let Choice::Manual(path) = &entry.choice {
        let selected = FileSnapshot::read(path, true, None)?;
        ensure!(
            Some(selected.digest) == entry.sha256,
            "The manual MA Client changed. Select it again."
        );
    }
    folder.check()?;
    Ok(Some(entry.choice))
}

pub fn save(settings_path: &Path, root: &Path, choice: &Choice) -> Result<()> {
    let (folder, location, directory) = client_identity(root)?;
    let mut settings = read_settings::<Settings>(settings_path, &folder)?.unwrap_or(Settings {
        version: 1,
        choices: vec![],
    });
    let mut entry = Saved {
        map_packs: Vec::new(),
        graphics_packs: Vec::new(),
        location,
        directory,
        choice: choice.clone(),
        titanium_default: false,
        sha256: None,
    };
    if let Choice::Manual(path) = choice {
        manual(path)?;
        let selected = FileSnapshot::read(path, true, None)?;
        let canonical = path.canonicalize()?;
        ensure!(
            *selected.handle == same_file::Handle::from_path(&canonical)?,
            "Client path changed"
        );
        entry.choice = Choice::Manual(canonical);
        entry.sha256 = Some(selected.digest);
    }
    if *choice == Choice::Original
        && let Some(previous) = settings.choices.iter().find(|s| {
            s.location == entry.location
                && s.directory == entry.directory
                && s.choice != Choice::Original
        })
    {
        entry.titanium_default = true;
        entry.choice = previous.choice.clone();
        entry.sha256 = previous.sha256.clone();
    }
    settings.choices.retain(|s| s.location != entry.location);
    settings.choices.push(entry);
    folder.check()?;
    preferences::save(settings_path, &settings)?;
    folder.check()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn alternate_requires_prior_acceptance_for_the_same_installation() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let prefs = tmp.path().join("settings/clients.json");
        let root = tmp.path().join("EQ");
        fs::create_dir(&root)?;
        save(&prefs, &root, &Choice::Original)?;
        assert_eq!(alternate(&prefs, &root)?, None);
        save(&prefs, &root, &Choice::Managed)?;
        assert_eq!(alternate(&prefs, &root)?, None);
        save(&prefs, &root, &Choice::Original)?;
        assert_eq!(load(&prefs, &root)?, Some(Choice::Original));
        assert_eq!(alternate(&prefs, &root)?, Some(Choice::Managed));
        fs::rename(&root, tmp.path().join("old"))?;
        fs::create_dir(&root)?;
        save(&prefs, &root, &Choice::Original)?;
        assert_eq!(alternate(&prefs, &root)?, None);
        Ok(())
    }

    #[test]
    fn markers_belong_to_one_installation_only() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let prefs = temp.path().join("settings/clients.json");
        let a = temp.path().join("Installed 日本語");
        let b = temp.path().join("Other");
        fs::create_dir(&a)?;
        fs::create_dir(&b)?;
        assert_eq!(load(&prefs, &a)?, None);
        assert!(!prefs.exists());
        save(&prefs, &a, &Choice::Managed)?;
        assert_eq!(load(&prefs, &b)?, None);
        save(&prefs, &b, &Choice::Original)?;
        assert_eq!(load(&prefs, &a)?, Some(Choice::Managed));
        assert_eq!(load(&prefs, &b)?, Some(Choice::Original));
        fs::rename(&a, temp.path().join("old"))?;
        fs::create_dir(&a)?;
        assert_eq!(load(&prefs, &a)?, None);
        assert!(save(&a.join("clients.json"), &a, &Choice::Original).is_err());
        fs::write(&prefs, r#"{"version":1,"choices":[],"args":["--online"]}"#)?;
        assert!(load(&prefs, &a).is_err());
        assert!(save(&prefs, &b, &Choice::Managed).is_err());
        Ok(())
    }

    #[test]
    fn old_pack_fields_are_discarded_and_unknown_fields_still_fail() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let prefs = temp.path().join("choices.json");
        let game = temp.path().join("game");
        fs::create_dir(&game)?;
        save(&prefs, &game, &Choice::Managed)?;
        let mut old: serde_json::Value = serde_json::from_slice(&fs::read(&prefs)?)?;
        old["choices"][0]["map_packs"] = serde_json::json!(["maps"]);
        old["choices"][0]["graphics_packs"] = serde_json::json!(["classic"]);
        fs::write(&prefs, serde_json::to_vec(&old)?)?;
        assert_eq!(load(&prefs, &game)?, Some(Choice::Managed));
        save(&prefs, &game, &Choice::Original)?;
        let current: serde_json::Value = serde_json::from_slice(&fs::read(&prefs)?)?;
        assert!(current["choices"][0].get("map_packs").is_none());
        assert!(current["choices"][0].get("graphics_packs").is_none());
        old["choices"][0]["args"] = serde_json::json!(["--online"]);
        fs::write(&prefs, serde_json::to_vec(&old)?)?;
        assert!(load(&prefs, &game).is_err());
        assert!(save(&prefs, &game, &Choice::Managed).is_err());
        Ok(())
    }

    #[test]
    fn manual_is_a_pinned_selection_not_a_command() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let prefs = temp.path().join("choices.json");
        let game = temp.path().join("game");
        fs::create_dir(&game)?;
        let exe = temp
            .path()
            .join(format!("eq-client{}", std::env::consts::EXE_SUFFIX));
        fs::write(&exe, b"synthetic")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&exe, fs::Permissions::from_mode(0o700))?;
        }
        let other = exe.with_file_name("other.exe");
        fs::copy(&exe, &other)?;
        for path in [
            other,
            PathBuf::from("eq-client.exe"),
            exe.with_file_name("eq-client.exe --online"),
        ] {
            assert!(save(&prefs, &game, &Choice::Manual(path)).is_err());
        }
        save(&prefs, &game, &Choice::Manual(exe.clone()))?;
        assert_eq!(
            load(&prefs, &game)?,
            Some(Choice::Manual(exe.canonicalize()?))
        );
        fs::write(&exe, b"substitute")?;
        assert!(load(&prefs, &game).is_err());
        fs::remove_file(exe)?;
        assert!(load(&prefs, &game).is_err());
        save(&prefs, &game, &Choice::Original)?;
        assert_eq!(load(&prefs, &game)?, Some(Choice::Original));
        Ok(())
    }
}
