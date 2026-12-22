//! Remember only the last installation path. The UI decides what to do if
//! that directory has moved or a drive is no longer available.
use crate::preferences::{self, Preference};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::path::{Component, Path, PathBuf};

pub mod opt_in;

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Settings {
    root: PathBuf,
}

impl Preference for Settings {
    // Allow long Windows paths, including JSON escaping.
    const MAX_BYTES: u64 = 128 * 1024;

    fn validate(&self) -> Result<()> {
        ensure!(
            self.root.is_absolute()
                && self.root.to_str().is_some_and(|s| !s.contains('\0'))
                && !self.root.components().any(|c| c == Component::ParentDir),
            "Choose an absolute installation path without '..'"
        );
        #[cfg(windows)]
        {
            use std::path::Prefix;
            for component in self.root.components() {
                match component {
                    Component::Prefix(p) => ensure!(
                        matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)),
                        "Unsupported installation path"
                    ),
                    Component::Normal(n) => ensure!(
                        !n.to_string_lossy().contains(':'),
                        "Unsupported installation path"
                    ),
                    _ => {}
                }
            }
        }
        Ok(())
    }
}

pub fn settings_path() -> Result<PathBuf> {
    Ok(crate::config_dir()?.join("installation.json"))
}

/// Return None for missing preferences. Never probe or create the game folder.
pub fn load(path: &Path) -> Result<Option<PathBuf>> {
    Ok(preferences::load::<Settings>(path)?.map(|s| s.root))
}

/// Save the selected absolute path as given, without resolving it on disk.
pub fn save(path: &Path, root: &Path) -> Result<()> {
    preferences::save(
        path,
        &Settings {
            root: root.to_owned(),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn missing_is_read_only_and_replacement_preserves_other_preferences() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let parent = temp.path().join("prefs");
        let path = parent.join("installation.json");
        assert_eq!(load(&path)?, None);
        assert!(!parent.exists());
        let game = temp.path().join("EverQuest 日本語");
        fs::create_dir(&game)?;
        save(&path, &game)?;
        fs::rename(&game, temp.path().join("moved"))?;
        assert_eq!(load(&path)?.as_deref(), Some(game.as_path()));
        assert!(!game.exists());

        let transfer = parent.join("transfers.json");
        crate::transfers::save(&transfer, crate::transfers::Settings::default())?;
        let before = fs::read(&transfer)?;
        let other = temp.path().join("another installation");
        save(&path, &other)?;
        assert_eq!(load(&path)?.as_deref(), Some(other.as_path()));
        assert_eq!(fs::read(transfer)?, before);
        assert_eq!(fs::read_dir(&parent)?.count(), 2);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&fs::read(&path)?)?,
            serde_json::json!({"root":other})
        );
        Ok(())
    }

    #[test]
    fn invalid_roots_cannot_replace_a_saved_choice() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("installation.json");
        save(&path, temp.path())?;
        for root in [
            PathBuf::new(),
            PathBuf::from("relative"),
            temp.path().join("bad\0name"),
            temp.path().join("a/../game"),
            temp.path().join("x".repeat(Settings::MAX_BYTES as usize)),
        ] {
            assert!(save(&path, &root).is_err());
            assert_eq!(load(&path)?.as_deref(), Some(temp.path()));
        }
        Ok(())
    }

    #[test]
    fn malformed_or_aliased_settings_are_never_replaced() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("installation.json");
        let extra = serde_json::json!({"root":temp.path(),"other":true}).to_string();
        let oversized = "x".repeat(Settings::MAX_BYTES as usize + 1);
        for text in [
            "",
            "{",
            "{}",
            "null",
            r#"{"root":"relative"}"#,
            r#"{"root":42}"#,
            &extra,
            &oversized,
        ] {
            fs::write(&path, text)?;
            assert!(load(&path).is_err());
            assert!(save(&path, temp.path()).is_err());
            assert_eq!(fs::read_to_string(&path)?, text);
        }
        fs::write(
            &path,
            serde_json::to_vec(&serde_json::json!({"root":temp.path()}))?,
        )?;
        let alias = temp.path().join("alias.json");
        fs::hard_link(&path, &alias)?;
        assert!(load(&alias).is_err());
        assert!(save(&alias, temp.path()).is_err());
        assert!(same_file::is_same_file(path, alias)?);
        Ok(())
    }
}
