//! An explicit upgrade is separate from setup, which never replaces a file.
use super::*;

/// Apply the exact version pair approved after a scan. Never start or stop
/// a proxy. A stale review, unknown installation or downgrade fails closed.
pub fn update(
    destination: &Path,
    installed: &str,
    offered: &str,
    max_download_mb_per_sec: u32,
    control: &Control<'_>,
) -> Result<()> {
    require_supported()?;
    let review = Review {
        installed,
        offered,
        rate: download_rate(max_download_mb_per_sec)?,
    };
    review.apply(
        destination,
        &crate::config_dir()?,
        control,
        || latest(control),
        download,
        crate::sso::detected,
    )
}

pub(super) struct Review<'a> {
    pub(super) installed: &'a str,
    pub(super) offered: &'a str,
    pub(super) rate: Option<u64>,
}

impl Review<'_> {
    pub(super) fn apply<R: Read>(
        self,
        destination: &Path,
        config: &Path,
        control: &Control<'_>,
        lookup: impl FnOnce() -> Result<Package>,
        fetch: impl FnOnce(&Package, Option<u64>) -> Result<(u64, R)>,
        detected: impl Fn() -> Result<bool>,
    ) -> Result<()> {
        let closed = || -> Result<()> {
            ensure!(
                !detected()?,
                "Quit P99 Login Proxy from its tray menu before updating."
            );
            Ok(())
        };
        let dest = Destination::open(destination, control)?;
        let before = dest.previous.as_ref().context("Missing P99 Login Proxy")?;
        ensure!(
            verified_receipt(config, before)?.version == self.installed,
            "The installed proxy changed. Verify files again."
        );
        #[cfg(target_os = "macos")]
        crate::proxy_install::mac::verify(destination, &before.sha256, control)?;
        crate::trust::validate_release(self.offered, "preview")?;
        ensure!(
            Version::parse(self.offered)? > Version::parse(self.installed)?,
            "Choose a newer proxy release."
        );
        closed()?;
        let _update = crate::ma_store::lock(&config.join("verified-proxies"))?;
        let package = lookup()?;
        ensure!(
            package.version == self.offered && package.inner != before.sha256,
            "The proxy offer changed. Verify files again."
        );

        // Stage as a fresh install on the same volume. This verifies both
        // digests and saves the hash-keyed receipt before touching the old
        // executable. A receipt identifies verified bytes, not a live path.
        active(control)?;
        let mut builder = tempfile::Builder::new();
        builder.prefix(".eq-launcher-proxy-update-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        let work = builder.tempdir_in(destination)?;
        let staging_path = work.path().to_owned();
        let stage = Destination::open(&staging_path, control)?;
        ensure!(stage.previous.is_none(), "Unexpected staged proxy");
        // The Mac installer deliberately keeps its mount directory if
        // detach fails. Never recursively clean up that mounted image.
        #[cfg(target_os = "macos")]
        let mut work = work;
        #[cfg(target_os = "macos")]
        work.disable_cleanup(true);
        let result = qualify_package(&stage, config, &package, self.rate, control, || {
            fetch(&package, self.rate)
        });
        #[cfg(target_os = "macos")]
        if result.is_ok() || work.path().read_dir()?.next().is_none() {
            work.disable_cleanup(false);
        }
        result?;
        ensure!(
            observed(work.path(), control)?.sha256 == package.inner,
            "The staged proxy changed."
        );

        // Serialize with this launcher's proxy starts only during commit.
        // External launches are checked separately just before replacement.
        let _start = crate::sso::START
            .lock()
            .map_err(|_| anyhow::anyhow!("Cannot confirm the proxy is closed."))?;
        ensure!(
            observed(destination, control)? == *before
                && verified_receipt(config, before)?.version == self.installed,
            "The installed proxy changed. Verify files again."
        );
        #[cfg(target_os = "macos")]
        {
            crate::proxy_install::mac::verify(destination, &before.sha256, control)?;
            crate::proxy_install::mac::verify(work.path(), &package.inner, control)?;
        }
        closed()?;
        for dir in [&dest, &stage] {
            ensure!(
                Handle::from_path(space::existing_directory(dir.folder)?)? == dir.identity,
                "Proxy update directory changed"
            );
        }
        active(control)?;
        // No fallible operations after publication. Never remove the old
        // program first or move anything else from the game directory.
        #[cfg(not(target_os = "macos"))]
        fs::rename(executable(work.path()), executable(destination))
            .context("Could not replace P99 Login Proxy. Check that it is closed.")?;
        #[cfg(target_os = "macos")]
        {
            use crate::proxy_install::mac::APP;
            rustix::fs::renameat_with(
                rustix::fs::CWD,
                work.path().join(APP),
                rustix::fs::CWD,
                destination.join(APP),
                rustix::fs::RenameFlags::EXCHANGE,
            )
            .context("Could not swap the P99 Login Proxy apps.")?;
        }
        Ok(())
    }
}
