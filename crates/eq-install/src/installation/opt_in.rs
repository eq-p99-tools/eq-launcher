//! Per-installation opt-ins, stored in separate files for each feature.
//! Only `Ok(Some(true))` enables a feature. Verify the files separately.
use crate::preferences::{self, Preference, identity, read_settings};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, path::Path};

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Choice {
    location: String,
    directory: String,
    enabled: bool,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Settings {
    version: u32,
    choices: Vec<Choice>,
}

impl Preference for Settings {
    const MAX_BYTES: u64 = 128 * 1024;

    fn validate(&self) -> Result<()> {
        ensure!(self.version == 1, "Unsupported preference version");
        let mut seen = HashSet::new();
        for choice in &self.choices {
            for key in [&choice.location, &choice.directory] {
                ensure!(
                    key.len() == 64
                        && key
                            .bytes()
                            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
                    "Invalid installation identity"
                );
            }
            ensure!(
                seen.insert(&choice.location),
                "Duplicate installation choice"
            );
        }
        Ok(())
    }
}

/// `None` means no choice for this exact installation. A decline is `Some(false)`.
pub fn load(settings_path: &Path, root: &Path) -> Result<Option<bool>> {
    let (folder, location, directory) = identity(root)?;
    let settings = read_settings::<Settings>(settings_path, &folder)?;
    Ok(settings.and_then(|s| {
        s.choices
            .into_iter()
            .find(|choice| choice.location == location && choice.directory == directory)
            .map(|choice| choice.enabled)
    }))
}

/// Save an explicit choice in the trusted per-user settings directory.
/// Retain other installations and replace any stale choice at this location.
pub fn save(settings_path: &Path, root: &Path, enabled: bool) -> Result<()> {
    let (folder, location, directory) = identity(root)?;
    let mut settings = read_settings::<Settings>(settings_path, &folder)?.unwrap_or(Settings {
        version: 1,
        choices: Vec::new(),
    });
    settings
        .choices
        .retain(|choice| choice.location != location);
    settings.choices.push(Choice {
        location,
        directory,
        enabled,
    });
    folder.check()?;
    preferences::save(settings_path, &settings)?;
    folder.check()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn choices_stay_separate_and_survive_file_changes() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("preferences/seeding.json");
        let first = temp.path().join("installation-a");
        let second = temp.path().join("installation-b");
        fs::create_dir(&first)?;
        fs::create_dir(&second)?;
        assert_eq!(load(&path, &first)?, None);
        assert!(!path.parent().unwrap().exists());
        save(&path, &first, true)?;
        assert_eq!(load(&path, &second)?, None);
        save(&path, &second, false)?;
        fs::write(first.join("demo.dat"), b"demo")?;
        assert_eq!(load(&path, &first.canonicalize()?)?, Some(true));
        assert_eq!(load(&path, &second)?, Some(false));
        save(&path, &second, true)?;
        save(&path, &first, false)?;
        assert_eq!(load(&path, &first)?, Some(false));
        assert_eq!(load(&path, &second)?, Some(true));
        assert!(!fs::read_to_string(path)?.contains("installation-"));
        Ok(())
    }

    #[test]
    fn neither_moved_nor_replaced_directories_inherit_consent() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("seeding.json");
        let root = temp.path().join("install");
        let moved = temp.path().join("moved");
        fs::create_dir(&root)?;
        save(&path, &root, true)?;
        fs::rename(&root, &moved)?;
        assert!(load(&path, &root).is_err());
        assert_eq!(load(&path, &moved)?, None);
        fs::create_dir(&root)?;
        assert_eq!(load(&path, &root)?, None);
        save(&path, &root, false)?;
        assert_eq!(load(&path, &root)?, Some(false));
        assert_eq!(
            preferences::load::<Settings>(&path)?.unwrap().choices.len(),
            1
        );
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_folder_without_a_birth_time_keeps_its_choice() -> Result<()> {
        // Like the drives that ntfs-3g mounts, /proc has none.
        let root = Path::new("/proc");
        assert!(root.metadata()?.created().is_err());
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("seeding.json");
        save(&path, root, true)?;
        assert_eq!(load(&path, root)?, Some(true));
        Ok(())
    }

    #[test]
    fn invalid_storage_never_grants_consent_or_replaces_data() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("seeding.json");
        let root = temp.path().join("install");
        fs::create_dir(&root)?;
        assert!(save(&root.join("prefs/seeding.json"), &root, true).is_err());
        assert!(!root.join("prefs").exists());
        assert!(save(&path, Path::new("relative"), true).is_err());
        save(&path, &root, true)?;
        let original = fs::read(&path)?;
        let mut duplicate: serde_json::Value = serde_json::from_slice(&original)?;
        let first = duplicate["choices"][0].clone();
        duplicate["choices"].as_array_mut().unwrap().push(first);
        for invalid in [
            "{".to_owned(),
            r#"{"enabled":true}"#.to_owned(),
            r#"{"version":2,"choices":[]}"#.to_owned(),
            duplicate.to_string(),
            "x".repeat(Settings::MAX_BYTES as usize + 1),
        ] {
            fs::write(&path, &invalid)?;
            assert!(load(&path, &root).is_err());
            assert!(save(&path, &root, false).is_err());
            assert_eq!(fs::read_to_string(&path)?, invalid);
        }
        fs::write(&path, original)?;
        fs::hard_link(&path, temp.path().join("alias.json"))?;
        assert!(load(&path, &root).is_err());
        assert!(save(&path, &root, true).is_err());
        Ok(())
    }

    #[test]
    fn rejects_linked_installations() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("install");
        let alias = temp.path().join("linked");
        let path = temp.path().join("seeding.json");
        fs::create_dir(&root)?;
        save(&path, &root, true)?;
        #[cfg(unix)]
        std::os::unix::fs::symlink(&root, &alias)?;
        #[cfg(windows)]
        if std::os::windows::fs::symlink_dir(&root, &alias).is_err() {
            return Ok(());
        }
        assert!(load(&path, &alias).is_err());
        assert!(save(&path, &alias, true).is_err());
        Ok(())
    }
}
