//! Shared transfer limits for the launcher and CLI. Use a private per-user
//! config directory. Reads never create files and invalid data is preserved.

use crate::preferences;
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    num::NonZeroU32,
    path::Path,
    sync::Mutex,
    time::{Duration, Instant},
};

/// One timeline for all limited payloads in this process. At the same rate
/// two jobs share one quota. A job with a different frozen rate buys time
/// at its own rate, without resetting another provider's reservations.
static NEXT: Mutex<Option<Instant>> = Mutex::new(None);
const QUANTUM: Duration = Duration::from_millis(25);

pub struct DownloadBudget {
    rate: Option<u64>,
    start: Instant,
}

impl DownloadBudget {
    pub fn new(rate: Option<u64>) -> Result<Self> {
        ensure!(rate != Some(0), "Download rate must be positive");
        Ok(Self {
            rate,
            start: Instant::now(),
        })
    }

    /// Charge actual bytes (including retries), never holding the shared
    /// lock over a sleep or network call. Limit idle credit to one quantum.
    pub fn charge(&self, bytes: usize, cancelled: impl Fn() -> bool) -> Result<()> {
        let Some(rate) = self.rate else { return Ok(()) };
        if bytes == 0 {
            return Ok(());
        }
        ensure!(!cancelled(), "cancelled");
        let ns = (bytes as u128 * 1_000_000_000).div_ceil(u128::from(rate));
        let duration = Duration::from_nanos(u64::try_from(ns)?);
        let deadline = {
            let mut next = NEXT
                .lock()
                .map_err(|_| anyhow::anyhow!("Download budget unavailable"))?;
            let now = Instant::now();
            let floor = now.checked_sub(QUANTUM).unwrap_or(now).max(self.start);
            let finish = next
                .unwrap_or(floor)
                .max(floor)
                .checked_add(duration)
                .ok_or_else(|| anyhow::anyhow!("Download duration overflow"))?;
            *next = Some(finish);
            finish
        };
        loop {
            ensure!(!cancelled(), "cancelled");
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(());
            }
            std::thread::sleep(left.min(QUANTUM));
        }
    }
}

/// Allow time for a whole download at the configured cap, plus connection
/// and transfer overhead. Unlimited downloads have no guaranteed throughput.
pub(crate) fn timeout(size: u64, rate: Option<u64>) -> Duration {
    let bytes_per_second = rate.unwrap_or(256 * 1024).max(1);
    Duration::from_secs(120_u64.saturating_add(size.div_ceil(bytes_per_second)))
}

pub const MAX_MB_PER_SEC: u32 = 10_000;
// The torrent limiter's one-second budget must fit a full 16 KiB request.
pub const MIN_UPLOAD_KB_PER_SEC: u32 = 17;
pub const MAX_UPLOAD_KB_PER_SEC: u32 = 100_000;
const fn default_upload_kb_per_sec() -> u32 {
    500
}
pub const MAX_CONNECTIONS: u16 = 1_000;
const MAX_JSON_BYTES: u64 = 4096;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    /// Decimal megabytes per second. Zero means unlimited.
    pub max_download_mb_per_sec: u32,
    /// Decimal kilobytes per second across all seeded layers. Zero means unlimited.
    #[serde(default = "default_upload_kb_per_sec")]
    pub max_upload_kb_per_sec: u32,
    /// Maximum simultaneous torrent peer connections.
    pub max_torrent_connections: u16,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            max_download_mb_per_sec: 0,
            max_upload_kb_per_sec: default_upload_kb_per_sec(),
            max_torrent_connections: 50,
        }
    }
}

impl Settings {
    /// Returns None for an unlimited download.
    pub fn bytes_per_second(&self) -> Option<u64> {
        (self.max_download_mb_per_sec != 0)
            .then(|| u64::from(self.max_download_mb_per_sec) * 1_000_000)
    }

    pub fn upload_bytes_per_second(&self) -> Result<Option<NonZeroU32>> {
        let rate = self.max_upload_kb_per_sec;
        ensure!(
            rate == 0 || (MIN_UPLOAD_KB_PER_SEC..=MAX_UPLOAD_KB_PER_SEC).contains(&rate),
            "Upload limit must be 0 or between {MIN_UPLOAD_KB_PER_SEC} and {MAX_UPLOAD_KB_PER_SEC} kB/s"
        );
        Ok(NonZeroU32::new(rate * 1_000))
    }

    pub fn validate(&self) -> Result<()> {
        self.upload_bytes_per_second()?;
        ensure!(
            self.max_download_mb_per_sec <= MAX_MB_PER_SEC,
            "Download limit must be between 0 and {MAX_MB_PER_SEC} MB/s"
        );
        ensure!(
            (1..=MAX_CONNECTIONS).contains(&self.max_torrent_connections),
            "Torrent connections must be between 1 and {MAX_CONNECTIONS}"
        );
        Ok(())
    }
}

impl preferences::Preference for Settings {
    const MAX_BYTES: u64 = MAX_JSON_BYTES;
    fn validate(&self) -> Result<()> {
        Settings::validate(self)
    }
}

/// Return defaults only when no settings file exists.
pub fn load(path: &Path) -> Result<Settings> {
    Ok(preferences::load(path)?.unwrap_or_default())
}

/// Atomically publish validated settings through a sibling temporary file.
pub fn save(path: &Path, settings: Settings) -> Result<()> {
    preferences::save(path, &settings)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn timeout_includes_the_paced_transfer_and_overhead() {
        let bytes = 133_097_736;
        assert_eq!(timeout(bytes, Some(1_000_000)).as_secs(), 254);
        assert_eq!(timeout(bytes, Some(60_000_000)).as_secs(), 123);
        assert_eq!(timeout(bytes, None).as_secs(), 628);
    }

    #[test]
    fn decimal_rates_and_connection_bounds() {
        let mut settings = Settings::default();
        assert_eq!(settings.bytes_per_second(), None);
        assert_eq!(settings.max_torrent_connections, 50);
        settings.max_download_mb_per_sec = 1;
        settings.max_torrent_connections = 1;
        settings.validate().unwrap();
        assert_eq!(settings.bytes_per_second(), Some(1_000_000));
        settings.max_download_mb_per_sec = MAX_MB_PER_SEC;
        settings.max_torrent_connections = MAX_CONNECTIONS;
        settings.validate().unwrap();
        assert_eq!(settings.bytes_per_second(), Some(10_000_000_000));
        settings.max_download_mb_per_sec += 1;
        assert!(settings.validate().is_err());
        settings.max_download_mb_per_sec = 0;
        for connections in [0, MAX_CONNECTIONS + 1] {
            settings.max_torrent_connections = connections;
            assert!(settings.validate().is_err());
        }
    }

    #[test]
    fn seeding_budget_is_independent_of_download_speed() -> Result<()> {
        let mut settings = Settings::default();
        assert_eq!(
            settings.upload_bytes_per_second()?,
            NonZeroU32::new(500_000)
        );
        for rate in [0, MIN_UPLOAD_KB_PER_SEC, MAX_UPLOAD_KB_PER_SEC] {
            settings.max_upload_kb_per_sec = rate;
            assert_eq!(
                settings.upload_bytes_per_second()?,
                NonZeroU32::new(rate * 1_000)
            );
            assert_eq!(settings.bytes_per_second(), None);
            settings.validate()?;
        }
        for rate in [
            1,
            MIN_UPLOAD_KB_PER_SEC - 1,
            MAX_UPLOAD_KB_PER_SEC + 1,
            u32::MAX,
        ] {
            settings.max_upload_kb_per_sec = rate;
            assert!(settings.upload_bytes_per_second().is_err());
            assert!(settings.validate().is_err());
        }
        Ok(())
    }

    #[test]
    fn existing_transfer_preferences_get_a_capped_upload_until_changed() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("transfers.json");
        let original = r#"{"max_download_mb_per_sec":60,"max_torrent_connections":35}"#;
        fs::write(&path, original)?;
        let mut settings = load(&path)?;
        assert_eq!(settings.max_download_mb_per_sec, 60);
        assert_eq!(settings.max_torrent_connections, 35);
        assert_eq!(settings.max_upload_kb_per_sec, 500);
        assert_eq!(fs::read_to_string(&path)?, original);
        for rate in [0, 250] {
            settings.max_upload_kb_per_sec = rate;
            save(&path, settings)?;
            assert_eq!(load(&path)?, settings);
        }
        Ok(())
    }

    #[test]
    fn missing_is_read_only_and_saves_round_trip() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("prefs/transfers.json");
        let mut settings = Settings::default();
        assert_eq!(load(&path)?, settings);
        assert!(!path.parent().unwrap().exists());
        save(&path, settings)?;
        settings.max_download_mb_per_sec = 123;
        settings.max_torrent_connections = 900;
        save(&path, settings)?;
        assert_eq!(load(&path)?, settings);
        assert!(
            save(
                &path,
                Settings {
                    max_torrent_connections: 0,
                    ..settings
                }
            )
            .is_err()
        );
        assert_eq!(load(&path)?, settings);
        assert_eq!(fs::read_dir(path.parent().unwrap())?.count(), 1);
        Ok(())
    }

    #[test]
    fn corrupt_or_unsupported_preferences_are_preserved() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("transfers.json");
        let oversized = format!(
            "{}{}",
            serde_json::to_string(&Settings::default())?,
            " ".repeat(MAX_JSON_BYTES as usize)
        );
        for data in [
            "",
            "{",
            "{}",
            &oversized,
            r#"{"max_download_mb_per_sec":1,"max_torrent_connections":0}"#,
            r#"{"max_download_mb_per_sec":1,"max_upload_kb_per_sec":16,"max_torrent_connections":50}"#,
            r#"{"max_download_mb_per_sec":10001,"max_torrent_connections":1}"#,
            r#"{"max_download_mb_per_sec":1,"max_torrent_connections":50,"other":1}"#,
        ] {
            fs::write(&path, data)?;
            assert!(load(&path).is_err());
            assert!(save(&path, Settings::default()).is_err());
            assert_eq!(fs::read_to_string(&path)?, data);
        }
        Ok(())
    }

    #[test]
    fn refuse_hard_links_and_non_files() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("source.json");
        let link = dir.path().join("alias.json");
        save(&file, Settings::default())?;
        fs::hard_link(&file, &link)?;
        for path in [
            link.as_path(),
            dir.path(),
            &dir.path().join("nested/../other.json"),
        ] {
            assert!(load(path).is_err());
            assert!(save(path, Settings::default()).is_err());
        }
        assert!(same_file::is_same_file(file, link)?);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn refuse_linked_parents_and_dangling_links() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let link = dir.path().join("linked");
        let dangling = dir.path().join("dangling");
        std::os::unix::fs::symlink(dir.path(), &link)?;
        std::os::unix::fs::symlink(dir.path().join("absent"), &dangling)?;
        for path in [link.join("transfers.json"), dangling] {
            assert!(load(&path).is_err());
            assert!(save(&path, Settings::default()).is_err());
        }
        Ok(())
    }
}
