use super::*;
use crate::proxy_install::latest::update::Review;

const OLD: &str = "2.0.1";
const NEW: &str = "2.0.2";

fn review() -> Review<'static> {
    Review {
        installed: OLD,
        offered: NEW,
        rate: Some(60_000_000),
    }
}

struct Fixture {
    temp: tempfile::TempDir,
    game: PathBuf,
    config: PathBuf,
}

impl Fixture {
    fn new() -> Result<Self> {
        let temp = tempfile::tempdir()?;
        let game = temp.path().join("game");
        let config = temp.path().join("profile");
        fs::create_dir(&game)?;
        fs::write(executable(&game), b"original")?;
        fs::write(game.join("proxyconfig.ini"), b"unchanged")?;
        let prior = observed(&game, &control())?;
        preferences::save(
            &receipt_path(&config, &prior),
            &Receipt {
                version: OLD.into(),
                executable: prior,
            },
        )?;
        Ok(Self { temp, game, config })
    }

    fn release(&self) -> Result<(Package, Vec<u8>)> {
        package(self.temp.path(), "P99LoginProxy-2.0.2.exe")
    }

    fn assert_installed(&self, bytes: &[u8], version: &str) -> Result<()> {
        assert_eq!(fs::read(executable(&self.game))?, bytes);
        assert_eq!(fs::read(self.game.join("proxyconfig.ini"))?, b"unchanged");
        assert_eq!(self.game.read_dir()?.count(), 2);
        let local = observed(&self.game, &control())?;
        assert_eq!(verified_receipt(&self.config, &local)?.version, version);
        Ok(())
    }
}

#[test]
fn explicit_update_replaces_only_verified_proxy_and_records_new_version() -> Result<()> {
    let f = Fixture::new()?;
    let (release, body) = f.release()?;
    review().apply(
        &f.game,
        &f.config,
        &control(),
        || Ok(release),
        |package, rate| {
            assert_eq!(rate, Some(60_000_000));
            Ok((package.size, body.as_slice()))
        },
        || Ok(false),
    )?;
    f.assert_installed(b"synthetic", NEW)
}

#[cfg(windows)]
#[test]
fn locked_target_keeps_the_previous_executable_and_settings() -> Result<()> {
    use std::os::windows::fs::OpenOptionsExt;

    let f = Fixture::new()?;
    let (pkg, body) = f.release()?;
    let _reader = File::options()
        .read(true)
        .share_mode(1)
        .open(executable(&f.game))?;
    let error = review()
        .apply(
            &f.game,
            &f.config,
            &control(),
            || Ok(pkg),
            |p, _| Ok((p.size, body.as_slice())),
            || Ok(false),
        )
        .unwrap_err();
    assert!(error.to_string().contains("Could not replace"), "{error:#}");
    f.assert_installed(b"original", OLD)
}

#[test]
fn stale_reviews_downgrades_running_or_unknown_proxies_fail_before_download() -> Result<()> {
    let f = Fixture::new()?;
    let reject = |review: Review<'_>, running| {
        let result = review.apply(
            &f.game,
            &f.config,
            &control(),
            || f.release().map(|(pkg, _)| pkg),
            |_, _| -> Result<(u64, std::io::Empty)> { panic!("unexpected download") },
            || Ok(running),
        );
        assert!(result.is_err());
    };
    reject(review(), true);
    for (installed, offered) in [(OLD, OLD), (OLD, "2.0.0"), ("2.0.0", NEW), (OLD, "2.0.3")] {
        reject(
            Review {
                installed,
                offered,
                ..review()
            },
            false,
        );
    }
    let lock = crate::ma_store::lock(&f.config.join("verified-proxies"))?;
    reject(review(), false);
    drop(lock);
    f.assert_installed(b"original", OLD)?;
    fs::write(executable(&f.game), b"unknown")?;
    reject(review(), false);
    assert_eq!(fs::read(executable(&f.game))?, b"unknown");
    fs::remove_file(executable(&f.game))?;
    reject(review(), false);
    assert!(!executable(&f.game).exists());
    Ok(())
}

#[test]
fn failed_download_or_last_minute_change_never_replaces_proxy() -> Result<()> {
    enum Failure {
        StartedDuringDownload,
        Truncated,
        WrongDigest,
        Cancelled,
        ExternalUpdate,
    }

    // Each attempt must reach its own rejection point. Do not share the
    // nonblocking update lock or receipts left by a previous attempt.
    for (failure, expected) in [
        (Failure::StartedDuringDownload, "Quit P99 Login Proxy"),
        (Failure::Truncated, "Truncated package"),
        (Failure::WrongDigest, "Proxy executable does not match"),
        (Failure::Cancelled, "Installation cancelled"),
        (Failure::ExternalUpdate, "The installed proxy changed"),
    ] {
        let f = Fixture::new()?;
        let (mut pkg, mut body) = f.release()?;
        match failure {
            Failure::Truncated => body.truncate(5),
            Failure::WrongDigest => pkg.inner = "0".repeat(64),
            _ => {}
        }
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let ctl = Control {
            cancel: &cancel,
            progress: &|_, _| {
                if matches!(failure, Failure::Cancelled) {
                    cancel.store(true, Ordering::Relaxed);
                }
            },
        };
        let checked = std::cell::Cell::new(false);
        let error = review()
            .apply(
                &f.game,
                &f.config,
                &ctl,
                || Ok(pkg),
                |p, _| {
                    if matches!(failure, Failure::ExternalUpdate) {
                        fs::write(executable(&f.game), b"external update")?;
                    }
                    Ok((p.size, body.as_slice()))
                },
                || Ok(checked.replace(true) && matches!(failure, Failure::StartedDuringDownload)),
            )
            .unwrap_err();
        assert!(
            error.to_string().contains(expected),
            "Expected {expected}, got {error:#}"
        );
        if matches!(failure, Failure::Cancelled) {
            assert!(cancel.load(Ordering::Relaxed));
        }
        if matches!(failure, Failure::ExternalUpdate) {
            assert_eq!(fs::read(executable(&f.game))?, b"external update");
            assert_eq!(fs::read(f.game.join("proxyconfig.ini"))?, b"unchanged");
            assert_eq!(f.game.read_dir()?.count(), 2);
        } else {
            f.assert_installed(b"original", OLD)?;
        }
    }
    Ok(())
}
