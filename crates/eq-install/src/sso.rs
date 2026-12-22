//! Coordinate an existing, user-trusted portable P99 Login Proxy.
//!
//! Never infer readiness from process status, elapsed time or an occupied port.
//! Only the player can confirm an existing proxy is ready for this installation.
//! This module never starts a game, edits a setting or retries a failed spawn.
//! As with local repairs, use trusted directories without concurrent writers.
//! The proxy reopens its own configuration after the final launcher check.

use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, Metadata},
    io::{BufRead, BufReader, Read},
    net::{Ipv4Addr, SocketAddrV4},
    path::{Component, Path, PathBuf},
    process::{Child, Command},
};

mod instance;
mod managed;
#[cfg(test)]
mod tests;
pub use instance::{Instance, detected, running};
pub use managed::start_managed;

pub(crate) static START: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// A fingerprint for detecting changes after approval. Neither a filename nor
/// a local digest authenticates the publisher or proves release compatibility.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Executable {
    path: PathBuf,
    digest: [u8; 32],
}

impl Executable {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Read-only launch advice. No account data, tokens, or INI text retained.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub matches_target: bool,
    pub proxy_enabled: bool,
    pub proxy_only: bool,
    pub launch_startup: bool,
    pub launch_admin: bool,
    route: Option<SocketAddrV4>,
    exe: Executable,
    target: PathBuf,
    identity: std::sync::Arc<same_file::Handle>,
}

impl Settings {
    pub fn local_endpoint(&self) -> Result<SocketAddrV4> {
        self.check_sso()?;
        self.route
            .context("A local proxy address is required for P99 SSO.")
    }
    /// Configuration eligibility only. This cannot determine runtime readiness.
    pub fn check_sso(&self) -> Result<()> {
        ensure!(
            self.matches_target,
            "Set the primary EQ directory in P99 Login Proxy to the selected installation."
        );
        ensure!(
            self.proxy_enabled,
            "Enable P99 Login Proxy in its settings."
        );
        ensure!(!self.proxy_only, "Turn off proxy-only mode to use SSO.");
        Ok(())
    }
}

fn linked(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    meta.is_symlink()
}

fn local_path(path: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::path::Prefix;
        if !matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
        {
            return false;
        }
    }
    path.is_absolute() && !path.components().any(|c| c == Component::ParentDir)
}

fn regular_file(path: &Path) -> Result<Metadata> {
    ensure!(local_path(path), "Choose an absolute local path.");
    for dir in path
        .ancestors()
        .skip(1)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
    {
        let meta = fs::symlink_metadata(dir)?;
        ensure!(
            meta.is_dir() && !linked(&meta),
            "Choose a directory without links or reparse points."
        );
    }
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        meta.is_file() && !linked(&meta),
        "Choose a regular file without links or reparse points."
    );
    Ok(meta)
}

#[cfg(any(target_os = "macos", test))]
const MAC_EXE: &str = "P99 Login Proxy.app/Contents/MacOS/P99LoginProxy";

#[cfg(any(target_os = "macos", test))]
fn mac_directory(exe: &Path) -> Result<&Path> {
    ensure!(
        exe.ends_with(MAC_EXE),
        "Choose the installed P99 Login Proxy.app."
    );
    exe.ancestors().nth(4).context("Missing proxy directory.")
}

fn directory(exe: &Path) -> Result<&Path> {
    #[cfg(target_os = "macos")]
    {
        mac_directory(exe)
    }
    #[cfg(not(target_os = "macos"))]
    {
        exe.parent().context("Missing proxy directory.")
    }
}

#[cfg(any(target_os = "macos", test))]
fn mac_config(home: &Path) -> PathBuf {
    home.join("Library/Application Support/P99LoginProxy/proxyconfig.ini")
}

// The macOS proxy normalizes its own cwd to Application Support before
// discovery. Never create settings or put them inside the signed bundle.
fn config_path(exe: &Path) -> Result<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        mac_directory(exe)?;
        Ok(mac_config(
            &std::env::home_dir().context("Missing macOS home directory.")?,
        ))
    }
    #[cfg(not(target_os = "macos"))]
    {
        Ok(directory(exe)?.join("proxyconfig.ini"))
    }
}

#[cfg(not(target_os = "macos"))]
fn portable_name(exe: &Path) -> Result<()> {
    let stem = exe
        .file_stem()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let extension = if cfg!(windows) { "exe" } else { "AppImage" };
    ensure!(
        (stem == "p99loginproxy"
            || stem.starts_with("p99loginproxy-")
            || stem.starts_with("p99loginproxy_"))
            && stem
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-+".contains(&b))
            && exe
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case(extension)),
        "Choose the installed P99LoginProxy executable for this platform."
    );
    Ok(())
}

// Format sanity check only. Managed launches also check local enrollment.
#[cfg(any(target_os = "macos", test))]
fn mac_header(header: [u8; 4]) -> bool {
    matches!(
        u32::from_be_bytes(header),
        0xcafe_babe | 0xcafe_babf | 0xbeba_feca | 0xbfba_feca | 0xcffa_edfe | 0xfeed_facf
    )
}

const MAX_PROXY_SIZE: u64 = 512 * 1024 * 1024;

fn executable_header(exe: &Path) -> Result<(std::io::Take<File>, [u8; 4], u64)> {
    #[cfg(target_os = "macos")]
    mac_directory(exe)?;
    #[cfg(not(target_os = "macos"))]
    portable_name(exe)?;
    let meta =
        regular_file(exe).context("Cannot access the selected P99 Login Proxy executable.")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            meta.permissions().mode() & 0o111 != 0,
            "The proxy needs execute permission."
        );
    }
    ensure!(
        meta.len() <= MAX_PROXY_SIZE,
        "Unexpectedly large P99 Login Proxy executable."
    );
    let mut input = File::open(exe)?.take(MAX_PROXY_SIZE + 1);
    let mut header = [0; 4];
    input
        .read_exact(&mut header)
        .context("Incomplete P99 Login Proxy executable.")?;
    #[cfg(windows)]
    let valid = header.starts_with(b"MZ");
    #[cfg(target_os = "macos")]
    let valid = mac_header(header);
    #[cfg(not(any(windows, target_os = "macos")))]
    let valid = header == *b"\x7fELF";
    ensure!(valid, "Unexpected P99 Login Proxy executable format.");
    Ok((input, header, meta.len()))
}

/// Validate the user-selected program without launching it or requiring a
/// configuration file. First-time setup must work without an existing INI.
pub fn validate(exe: &Path) -> Result<Executable> {
    let (mut input, header, size) = executable_header(exe)?;
    let mut hash = Sha256::new();
    hash.update(header);
    let mut buffer = vec![0; 128 * 1024];
    loop {
        let n = input.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    ensure!(
        MAX_PROXY_SIZE + 1 - input.limit() == size,
        "Proxy executable changed during inspection."
    );
    Ok(Executable {
        path: exe.to_owned(),
        digest: hash.finalize().into(),
    })
}

#[derive(Default)]
struct Options {
    directory: Option<PathBuf>,
    enabled: Option<bool>,
    proxy_only: Option<bool>,
    startup: Option<bool>,
    admin: Option<bool>,
    host: Option<String>,
    port: Option<u16>,
    allow_non_loopback: Option<bool>,
}

const INVALID: &str = "Ambiguous proxyconfig.ini. Review and save the settings in P99 Login Proxy.";

fn flag(dest: &mut Option<bool>, raw: &str) -> Result<()> {
    ensure!(dest.is_none(), INVALID);
    *dest = Some(match raw.to_ascii_lowercase().as_str() {
        "true" | "yes" | "1" | "on" => true,
        "false" | "no" | "0" | "off" => false,
        _ => anyhow::bail!(INVALID),
    });
    Ok(())
}

// Match v2.0.1 proxy-core/src/proxyconfig_ini.rs for the portable writer's
// DEFAULT section and implicit defaults, preserving literal Windows paths.
// Reject ambiguous forms rather than guessing how two INI readers differ.
// Never include raw input in diagnostics, even when parsing fails.
fn read_options(path: &Path) -> Result<Options> {
    const MAX_SIZE: u64 = 1024 * 1024;
    ensure!(
        regular_file(path)?.len() <= MAX_SIZE,
        "Proxy configuration exceeds 1 MiB."
    );
    let mut input = BufReader::new(File::open(path)?.take(MAX_SIZE + 1));
    let mut options = Options::default();
    let mut in_default = true;
    let mut explicit = false;
    let mut implicit = false;
    let mut buffer = String::new();
    loop {
        buffer.clear();
        if input.read_line(&mut buffer)? == 0 {
            break;
        }
        let line = buffer.trim();
        ensure!(!line.contains(['\0', '\r']), INVALID);
        if line.is_empty() || line.starts_with([';', '#']) {
            continue;
        }
        if line.starts_with('[') {
            ensure!(line.ends_with(']'), INVALID);
            let section = &line[1..line.len() - 1];
            ensure!(
                !section.trim().is_empty() && !section.contains(['[', ']']),
                INVALID
            );
            in_default = section.trim().eq_ignore_ascii_case("DEFAULT");
            if in_default {
                ensure!(section == "DEFAULT" && !explicit && !implicit, INVALID);
                explicit = true;
            }
            continue;
        }
        if !in_default {
            continue;
        }
        let (key, value) = line.split_once('=').context(INVALID)?;
        let key = key.trim();
        let value = value.trim();
        // A multiline quoted value could make later sections look like
        // assignments to only one reader. The portable writer uses plain text.
        ensure!(
            !key.contains(':') && !value.starts_with(['"', '\'']),
            INVALID
        );
        match key {
            "proxy_enabled" => flag(&mut options.enabled, value)?,
            "proxy_only" => flag(&mut options.proxy_only, value)?,
            "launch_startup" => flag(&mut options.startup, value)?,
            "launch_admin" => flag(&mut options.admin, value)?,
            "allow_non_loopback" => flag(&mut options.allow_non_loopback, value)?,
            "listen_host" => {
                ensure!(options.host.is_none(), INVALID);
                options.host = Some(value.to_owned());
            }
            "listen_port" => {
                ensure!(options.port.is_none(), INVALID);
                let port = value.parse::<u16>().context(INVALID)?;
                ensure!(port != 0, INVALID);
                options.port = Some(port);
            }
            "eq_directory" => {
                ensure!(options.directory.is_none(), INVALID);
                options.directory = Some(PathBuf::from(value));
            }
            _ => {
                ensure!(
                    ![
                        "proxy_enabled",
                        "proxy_only",
                        "launch_startup",
                        "launch_admin",
                        "eq_directory",
                        "listen_host",
                        "listen_port",
                        "allow_non_loopback"
                    ]
                    .iter()
                    .any(|field| key.eq_ignore_ascii_case(field)),
                    INVALID
                );
                continue;
            }
        }
        implicit = !explicit;
    }
    ensure!(
        input.get_ref().limit() != 0,
        "Proxy configuration exceeds 1 MiB."
    );
    Ok(options)
}

impl Options {
    fn matches(&self, target: &Path) -> bool {
        self.directory.as_deref().is_some_and(|dir| {
            local_path(dir) && same_file::is_same_file(dir, target).unwrap_or(false)
        })
    }

    fn route(&self) -> Option<SocketAddrV4> {
        // The v2.0.1 reader falls back to loopback unless externally bound
        // addresses were explicitly enabled. A wildcard bind still advertises
        // loopback to EQ. Never resolve a configured name over the network.
        let host = match self.host.as_deref().unwrap_or("") {
            "" | "localhost" | "0.0.0.0" => Ipv4Addr::LOCALHOST,
            raw => match raw.parse::<Ipv4Addr>() {
                Ok(ip) if ip.is_loopback() => ip,
                _ if self.allow_non_loopback != Some(true) => Ipv4Addr::LOCALHOST,
                _ => return None,
            },
        };
        Some(SocketAddrV4::new(host, self.port.unwrap_or(6998)))
    }
}

const BAD_ROUTE: &str = "The active login address in eqhost.txt must point only to the selected local proxy. Check routing in P99 Login Proxy.";

/// Check the original client's current, unambiguous local login destination
/// in addition to inspect() and the player's readiness confirmation. Call at
/// review and again before launching EQ, never before the proxy sets up EQ.
pub fn check_route(exe: &Path, target: &Path) -> Result<()> {
    check_route_at(exe, target, &config_path(exe)?)
}

fn check_route_at(exe: &Path, target: &Path, config: &Path) -> Result<()> {
    regular_file(exe)?;
    let options = read_options(config)?;
    ensure!(
        local_path(target)
            && options.matches(target)
            && options.enabled != Some(false)
            && options.proxy_only != Some(true),
        "Check the proxy installation and SSO settings."
    );
    let expected = options
        .route()
        .context("Use the proxy directly for non-loopback login routing.")?;
    ensure!(game_endpoint(target)? == expected, BAD_ROUTE);
    Ok(())
}

/// Read the game's local login endpoint for the native client. No proxy
/// settings are needed. Never resolve hostnames or accept external routes.
pub fn game_endpoint(target: &Path) -> Result<SocketAddrV4> {
    let path = target.join("eqhost.txt");
    const MAX_SIZE: u64 = 64 * 1024;
    ensure!(
        regular_file(&path).context(BAD_ROUTE)?.len() <= MAX_SIZE,
        BAD_ROUTE
    );
    let mut text = String::new();
    File::open(path)?
        .take(MAX_SIZE + 1)
        .read_to_string(&mut text)
        .context(BAD_ROUTE)?;
    ensure!(text.len() as u64 <= MAX_SIZE, BAD_ROUTE);
    ensure!(
        !text.lines().any(|line| line.contains(['\r', '\0'])),
        BAD_ROUTE
    );
    let mut lines = text
        .trim_start_matches('\u{feff}')
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with(['#', ';']));
    ensure!(
        lines
            .next()
            .is_some_and(|line| line.eq_ignore_ascii_case("[LoginServer]")),
        BAD_ROUTE
    );
    let line = lines.next().context(BAD_ROUTE)?;
    ensure!(lines.next().is_none(), BAD_ROUTE);
    let (key, value) = line.split_once('=').context(BAD_ROUTE)?;
    ensure!(key.eq_ignore_ascii_case("Host"), BAD_ROUTE);
    let (host, port) = value.split_once(':').context(BAD_ROUTE)?;
    let ip = if host.eq_ignore_ascii_case("localhost") {
        Ipv4Addr::LOCALHOST
    } else {
        host.parse::<Ipv4Addr>().context(BAD_ROUTE)?
    };
    let number = port.parse::<u16>().context(BAD_ROUTE)?;
    ensure!(
        ip.is_loopback() && number != 0 && port == number.to_string(),
        BAD_ROUTE
    );
    Ok(SocketAddrV4::new(ip, number))
}

/// Inspect only the primary installation and launch-related options. The
/// secondary directory cannot substitute for the active proxy installation.
pub fn inspect(exe: &Path, target: &Path) -> Result<Settings> {
    inspect_at(exe, target, &config_path(exe)?)
}

fn inspect_at(exe: &Path, target: &Path, config: &Path) -> Result<Settings> {
    let exe = validate(exe)?;
    let options = read_options(config)
        .context("Cannot verify proxyconfig.ini. Open P99 Login Proxy and save its settings.")?;
    ensure!(
        local_path(target) && target.is_dir(),
        "Choose an existing local EQ installation."
    );
    Ok(Settings {
        matches_target: options.matches(target),
        route: options.route(),
        proxy_enabled: options.enabled.unwrap_or(true),
        proxy_only: options.proxy_only.unwrap_or(false),
        launch_startup: options.startup.unwrap_or(false),
        launch_admin: options.admin.unwrap_or(true),
        exe,
        target: target.canonicalize()?,
        identity: std::sync::Arc::new(same_file::Handle::from_path(target)?),
    })
}

fn command(exe: &Executable) -> Result<Command> {
    let mut cmd = crate::independent_command(exe.path());
    cmd.current_dir(directory(exe.path())?);
    Ok(cmd)
}

fn foreground_command(approved: &Executable) -> Result<Command> {
    ensure!(
        &validate(approved.path())? == approved,
        "P99 Login Proxy has changed. Review it again."
    );
    command(approved)
}

/// Explicit manual handoff only. Warn before approval that the proxy can
/// launch its configured EQ game, even when this is intended only for setup.
pub fn open_settings(approved: &Executable) -> Result<Child> {
    crate::proxy_install::require_supported()?;
    foreground_command(approved)?
        .spawn()
        .context("Cannot open P99 Login Proxy.")
}

fn background_command(
    exe: &Path,
    target: &Path,
    expected: &Settings,
    config: &Path,
) -> Result<Command> {
    let current = inspect_at(exe, target, config)?;
    ensure!(
        &current == expected,
        "Proxy program, installation or settings changed. Review them again."
    );
    current.check_sso()?;
    if current.launch_startup {
        regular_file(&target.join("eqgame.exe"))
            .context("The proxy requires the original eqgame.exe in this installation.")?;
    }
    let mut cmd = command(&current.exe)?;
    cmd.arg("--background");
    Ok(cmd)
}

/// Call only after explicit approval for a stopped proxy. If launch_startup
/// is set, require the original client and hand off the entire Play request
/// to the proxy, even on error. Otherwise wait for user-confirmed readiness.
/// An existing instance can show its window and exit the second process.
pub fn start_background(exe: &Path, target: &Path, expected: &Settings) -> Result<Child> {
    crate::proxy_install::require_supported()?;
    let _guard = START
        .lock()
        .map_err(|_| anyhow::anyhow!("Check the existing proxy window."))?;
    let mut cmd = background_command(exe, target, expected, &config_path(exe)?)?;
    expected.check_stopped()?;
    cmd.spawn().context("Cannot start P99 Login Proxy.")
}
