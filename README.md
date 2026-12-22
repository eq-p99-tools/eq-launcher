# EQ Launcher

EQ Launcher is a standalone EverQuest installation manager in development.
This preview installs the five-disc Titanium game files in a new directory,
checks installations against an inventory, installs optional Project 1999
files and P99 Login Proxy, and starts an existing game client. No game data
or account information is included.

Release candidates are previews. Compatibility guarantees begin with the
first published non-RC release. Keep backups of your game and settings.

## Try it

Use current stable Rust on Windows, Linux or macOS. The desktop app uses egui and
eframe with a native folder picker. The same installation library powers the
command line, which can run without the GUI dependencies.

```console
cargo run --locked --release -p eq-launcher
```

### Desktop packages

| Feature | Windows x64 | Linux x64 | macOS Intel and Apple silicon |
| --- | --- | --- | --- |
| Launcher | Extract ZIP | Make AppImage executable | Copy the app from the DMG |
| Install, verify, packs and torrent repair | Native | Native | Native |
| Titanium Client | Native | Requires Wine | Requires compatible Wine |
| MA Client | Requires a listed Windows build | Requires a listed Linux build | Unavailable until DMG support is ready |
| P99 Login Proxy | Portable EXE | AppImage | Universal app from signed DMG |

The launcher does not include Wine or either game client. The Linux
package targets Ubuntu 22.04 or compatible newer systems. It needs a
graphical session and OpenGL. If FUSE is unavailable, try the launcher's
`--appimage-extract-and-run` option. The separate proxy AppImage still
needs its own runtime support. On macOS the launcher searches Wine Stable
under Applications and the usual Homebrew locations. Gaming through Wine,
physical optical drives and public login require separate acceptance tests.
Check the release notes for Mac signing status. Ad hoc previews lack
Apple notarization and may be blocked by Gatekeeper.

The Windows ZIP contains only `eq-launcher.exe`. The compass icon and
license notices are embedded in the executable. Choose **More → Save licenses**
on Play to export the text, or redirect `eq-launcher.exe --licenses` to a file.

See [release verification](.github/RELEASE.md) and the [MIT license](LICENSE).

### Updating the launcher

Packaged builds check for a newer signed stable launcher at startup. A missing
feed or offline connection leaves the launcher usable. Choose **Later** to
keep playing or **Update and restart** to download the reviewed version.
The launcher needs a writable folder. On Windows use a drive that supports
hard links. On Linux keep the original AppImage filename. On macOS copy the
app out of the disk image before starting it.

The update leaves a backup in a hidden `.eq-launcher-update-*` folder next
to the launcher. If the new version fails to start, the helper tries to
restore the prior version. For manual recovery, close the launcher and
move the failed copy aside. Restore `previous.exe` under the original name
on Windows or move the old AppImage or app from `prepared` back into place.
Confirm the version before removing any backup. This process leaves game
files, the MA Client and the login proxy alone.

## Install Titanium from scratch

1. Select **New install** under **Install Titanium**. Choose **Internet Archive** for the
   [five-disc Titanium download](https://archive.org/details/EverQuestTitanium)
   or **Local ISOs** to select any one of the five matching images. Setup
   looks for a unique set beside it. If the set is ambiguous, select
   all five matching images together in one folder.
   If you already have the ZIP, extract the ISOs first.
   For **Physical CDs**, insert disc 1 and select the root of the drive.
   Dismiss any AutoPlay prompts. Swap discs only when prompted and update
   the drive selection if its mount point changes. Only use media you are authorized to
   install. The checksums identify one specific Archive copy. They do not
   establish publisher authenticity.
2. Choose an existing parent folder and a new folder name. Even an empty
   existing destination is refused. Use a trusted, private local volume.
3. **Include P99 Files** starts checked when the signed list includes a
   release. Clear the box for stock Titanium.
4. Select **Review installation** to see what will be installed, the
   destination, download size and disk space. Review downloads no game
   or server files. Cancel to change the selection.
   Approve **Download and install** or **Install from media** to continue.
5. Follow each step on its own progress card. Setup checks any selected
   P99 package, then verifies and stages the game, including the original
   executable, then checks every file before moving the folder into place.
   No images are mounted and no programs from the media are executed.
   Choose **Continue to Play & SSO** or **Verify installed files**. For later
   checks select **Verify files** on Play. The launcher uses the local
   `Titanium.inventory.json` from the installation. It records
   the installed bytes locally and is unsigned. Protect it from changes.

The Archive download is 3,632,472,747 bytes. Allow around 10.32 GiB free
on a typical 4 KiB allocation volume. The 3.38 GiB temporary ZIP coexists
with all five images until they pass verification, then setup removes it
before staging the installer cabinets. Local source files are preserved.
Physical CDs use a different path. Setup checks the cabinet hashes and reads
each disc directly without copying images or cabinets to disk. It rechecks
space after each swap. You can retry the current disc without starting over.
This path has been tested with individually mounted images on Windows.
Testing with an optical drive is still pending.
All temporary data is on the installation volume. The check runs again
before each major stage. A normal cancellation cleans up the staging tree.
If cleanup fails or a process is killed, a private `.eq-launcher-install-*`
folder may remain. To resume an interrupted Internet Archive download,
select the same parent folder and review the installation again. Setup
verifies the saved bytes before resuming and can restart the download if
the copy changed or the server declines to resume. If disk space blocks
review, choose **Review saved ZIP**, check the cache location, then choose
**Discard saved ZIP** to remove only the partial download and its checkpoint.

### Transfer limits

Use **Transfer limits** in **Files & packs**, in **More** on Play, or
directly in **New Titanium installation**. Enter a speed in decimal
megabytes per second or zero for unlimited,
the default. The launcher saves completed edits for this user on this computer.
The limit paces the application’s data reads. Short
bursts, protocol overhead and traffic from other apps can still affect
the speed measured at your router. Local media extraction is unaffected.

The torrent connection setting defaults to 50 simultaneous peers. If you
change the limits, preview pending downloads again. The torrent
engine supports up to 4,294 MB/s and caps larger saved HTTP limits at that
value. Saving transfer limits never enables uploads.

### Help other players

With a verified catalog, choosing an EQ folder or completing
a new install opens **Help other players**. **Allow seeding while the
launcher is open** starts checked. Choose **Save choice** to confirm or
clear the checkbox first to decline. **Not now**, Escape and closing the
window leave sharing off. Existing installations without a decision stay
off. Change the choice for the current installation under **More → Seeding**.

Seeding uses upload bandwidth and exposes your IP address and the torrent
identifiers to the public swarm. Only complete, verified layers from the
current folder qualify. The launcher checks them in the background, skips
incomplete or modified layers and rechecks each block it reads for upload.
It does not change router settings or install a service. Closing the launcher
stops its seeding session. These settings are independent of any external
torrent client. The download speed setting does not limit upload speed.

Setup leaves prerequisites, registry configuration, login and game launch
to separate steps. Server acceptance and compatibility with every client
build are untested. Partial media installs are unsupported.

### Project 1999 server files

Setup and Play use the same P99 release entry in the trusted resource
manifest. It supplies the version, download URL, file size and SHA-256.
The [current release entry](https://github.com/eq-p99-tools/eq-launcher-data/blob/main/stable/manifest.json)
is the top-level `p99` object. A matching filename in the working directory
takes precedence over downloading the selected version.
Both sources must match the manifest before the launcher inspects the ZIP.
New installations fetch the package only after you approve setup. The
download size includes the patch unless a matching local ZIP is present.
An invalid local copy stops setup. A changed release requires a new review.

The package includes a DLL that the game can load. The launcher never runs
the supplied batch file. Setup keeps the displaced stock files and five
conflicting files from the [P99 setup guide](https://www.project1999.com/forums/showthread.php?nojs=1&p=2905654)
in `Titanium.stock` inside the new installation.

For managed P99 installations, Play offers an update only when the manifest
lists a newer version. Fetch it for review and approve it to let the launcher
back up and replace changed files. Close the game and proxy first. Updates
preserve `eqhost.txt` and stop if other managed files have been edited or
the package layout has changed. An interrupted update may require manual
recovery from `.eq-launcher-p99-v*-backup-*`. Do not delete backups.

## Returning to an installation

After choosing a game folder or completing setup, the launcher opens
directly to **Play EverQuest** on subsequent starts. **Verify files**
starts a read-only checksum scan using the installed inventory and selected options.
The launcher finds the inventory automatically. An unmanaged installation
can still launch. Verification requires a matching inventory.
**More** lets you open **Files & packs**, change the game folder
or select **Install another copy**. Cancelling setup
keeps the previous selection.

The launcher saves just the local game folder in `installation.json`
under the per-user configuration directory. If the drive is unavailable,
the setup screen returns and the saved path is preserved. Restarting
loads the local inventory if present and refreshes the signed file list.
Opening the launcher does not start a game scan, the proxy or the game.

### When an option is greyed out

The launcher checks signed download lists at startup. Choose **More →
Refresh downloads** on Play to check again. MA Client, P99 Login Proxy,
Internet Archive and P99 Files need an enabled entry for your system.
Local ISOs, physical CDs and Titanium Client remain available independently.

If a saved client or proxy becomes unavailable, the launcher keeps your
files and waits for you to choose another client or turn off the proxy.
You can refresh again when the download returns. The standalone proxy
manages its own updates after it starts.

## Play and optional SSO

Under **Play EverQuest**, use **Choose folder** to open an installation.
If a folder is already selected, Play opens directly. **Titanium Client**
starts with `eqgame.exe patchme`. Linux and macOS require Wine.
Selecting **MA Client** asks you to accept the third-party client risk
before switching. You could lose access to your characters or accounts.
Cancel keeps your current selection. On Windows x64 the launcher downloads
the client if needed, verifies its size and SHA-256 and keeps it in the
per-user launcher directory when you switch back to Titanium. The client
requires the Windows x64 Visual C++ runtime. **More → MA Client options**
provides local executable selection and recovery.

The launcher checks the [signed release channel](tools/MA_CLIENT_RELEASES.md)
when you select MA Client and at startup for an installed managed client.
**Launch EQ** checks again if the last check was at least 24 hours ago.
Updates require approval. You can keep the installed version.
Project 1999 opens the interactive login screen by default. Choose
**Offline viewer** to start offline. The launcher never supplies credentials.

### Install maps for MA Client

Install Brewall’s or Good’s maps under **Zones & packs**. Each pack goes
in its own `maps/packs/<id>/` folder. MA Client 0.1.1 requires command-line
selection. When running the client directly, use `--map-pack brewalls` or
`--map-pack goods`. Repeat the option in drawing order to use both.
Verification and repair leave your own labels in `maps/player/` alone.

### P99 Login Proxy

**Use P99 Login Proxy** installs the version selected by the
[signed resource list](https://github.com/eq-p99-tools/eq-launcher-data/tree/main/resources)
if absent. Look beside `eqgame.exe` for `P99LoginProxy.exe` on Windows,
`P99LoginProxy.AppImage` on Linux or `P99 Login Proxy.app` on macOS.
On macOS the proxy uses shared preferences and may ask for the game folder. The launcher checks free space,
respects transfer limits and verifies downloads. It preserves existing
files and verifies a changed proxy against the published release before
starting it. A running proxy is reused. The proxy manages its own setup,
login routing and updates. The launcher requests tray startup even on the
first run. No saved proxy configuration is required.

Uncheck **Use P99 Login Proxy** to ask a compatible proxy started by this
launcher session to quit through its normal tray cleanup. A standalone
proxy or a proxy started by an earlier launcher session stays running.
Use **Exit** from the tray for those copies and for older versions.

**Launch EQ** starts the selected client and restarts the proxy if
selected and no longer running. MA Client uses the loopback address from
`eqhost.txt` for proxy login. If the proxy is configured to start EQ
itself, let it do so. Closing the launcher leaves both programs running.
Keep the game folder trusted and close the game before modifying files.

## Check or repair an existing installation

1. Open **Manage files** or **More → Files & packs** and choose one
   installation folder. **Files & packs** follows the client selected on
   Play. For a full scan of a launcher-managed installation, use **Verify files**
   on Play.
   The first pack scan checks for existing content in that folder. It selects
   packs when at least 90% of their own files match by path, size and checksum.
   The shared Titanium files are always checked. They do not count toward any
   pack's score. Project 1999 uses the same rule, based on the files in its
   ZIP except personal settings. A dash means a detected pack is included.
   Click once to turn it off and again to select it with a checkmark.
   Your choices take priority. If two Titanium
   packs in a category match, choose one yourself.
   Detection never downloads or switches packs. For maps and graphics copied
   directly into a Titanium folder, the scan checks the installed files in
   place. To reinstall a loose pack, choose it again and review the changes.
2. **Verify files** opens **Scan results**. Select **Back to Files & packs**
   to edit your selection. Only the file list scrolls on the results screen.
   Application versions appear separately. Use **Update** to install a newer
   verified P99 Login Proxy or launcher-managed MA Client. Close the program
   first. Local MA Client executables are updated manually. An unknown version
   or unavailable update check never authorizes a replacement.
   **Preview repair** deals with game files only. Kunark and Velious are
   selected by default. Add Luclin if needed. Both clients can install
   multiple UI skins. Choose the active skin in the game.
3. Choose packs and select **Review changes** for a Titanium switch or
   **Install packs**. Review download sizes and free space. Expand **Files
   to install** to inspect paths. Choose **Download and install** to approve.
   The launcher uses HTTPS for approved ZIPs and individual graphics files.
   It verifies archives and selected files and preserves existing files.
4. Use **Preview repair** for torrent repairs. Inspect additions, peak
   space and unresolved issues. Repair fills missing files and offers updates
   for selected pack files that match a previously verified version. Local
   edits to maps and UI skins are preserved.
   **Include modified files** also previews replacements for eligible game
   data and signed graphics pack files with a different size or SHA-256.
   This can include intentional edits. Review the list before approving. Ignored changes are skipped.
   Setup backs up originals before replacing them.
5. Expand **Files to install** to inspect paths and replacements.
   **Cancel** or Escape closes the preview without writing.
   Choose **Download and repair** to proceed. The app
   checks each staged file and scans the destination again. Repeat the preview
   after interruption. Files already added remain in place. Completed files
   cached from an interrupted torrent transfer are checked against the
   newly approved list. Incomplete or outdated files download again.

**Verify files** in **Files & packs** checks the selected zones and packs.
A pack selection cannot install the game engine.
The launcher checks the signed file list before previewing staging space. After confirmation,
the tracker, DHT and peers can see your IP and requested torrent identifiers.
The repair downloader exchanges metadata and peer addresses. File uploads
run only in the separately authorized seeding session.
Both use the [tracker in each verified torrent](tools/DATA_RELEASES.md#changing-the-tracker).
The launcher verifies the approved files before copying any into the installation.
Cancelling during the copy keeps files already added.

### GitHub file lists

For a managed Project 1999 installation, the server files take priority
over stock and graphics packs at the same path. A pack may keep its own
copy in its separate folder. Scans expect the server version, and ordinary
repair and graphics restoration leave that version in place. If a server
file is missing or damaged, a conflicting stock copy cannot repair it.

The launcher fetches the [stable index and signature](https://github.com/eq-p99-tools/eq-launcher-data/tree/main/stable)
on startup and before planning pack scans, downloads and torrent repairs.
It verifies the signed version, expiry and SHA-256 digests. An unchanged
index and signature reuse the verified manifest and catalog. A failed
refresh can use an unexpired verified cache. On first use, builds with
an embedded signed snapshot can use it if GitHub is unreachable.

A separate signed resource list supplies the Internet Archive ZIP,
the platform-specific proxy packages and the managed P99 scan rules.
A matching Titanium inventory with P99 files uses a reduced stock list
derived from EQLite. All P99 files and explicitly selected packs remain
in scope. Skipped stock files and backups stay on disk. Without verified
rules for that inventory, the launcher checks the full inventory.

A changed file list requires a new review. Previewing a repair never
joins a swarm. Only approved repairs or enabled seeding retrieve torrent
descriptors. A scan can compare individual files without downloading
a ZIP or starting BitTorrent. See [data releases](tools/DATA_RELEASES.md)
for signing, updating and building with an offline snapshot.

For an authorized live check, run
`cargo test --locked --release -p eq-launcher live_github_metadata -- --ignored --nocapture`.
This verifies every descriptor without joining any swarm. The ignored
`live_https_packs` test downloads and installs HTTPS packs into a temporary
folder. The ignored `live_bundle` test contacts public peers and downloads
files. Set `EQ_TEST_SAMPLE=1` to limit that test to one file per layer.
Only private test builds should set `EQ_REPAIR_LAN_PEER` to a private IPv4
seed address and port at compile time. Leave it unset for distribution.

The launcher uses torrents for repairs.
Existing maps, skins and settings are preserved. Close the game before
making changes. Use stable, trusted directories without links or concurrent
writers. Space checks cannot reserve a drive against other programs. A crash can leave a temporary
`.eq-launcher-*.part` file in the installation.

## Installing maps and graphics

Brewall's and Good's maps, DuxaUI, Rustle and Rustle 4K have HTTPS
archives in the current catalog. Each UI skin has a separate folder.
Installing one leaves the active interface unchanged. The signed list
provides the EQ Classic HD ZIP and individual Highres 4X HD assets from
Google Drive. Only the listed graphics files are installed.

### MA Client

In **Files & packs**, select any combination of named maps and graphics.
The launcher installs them in `maps/packs/<id>/` and `graphics/packs/<id>/`.
This leaves the main game files alone. MA Client handles pack loading.
Version 0.1.1 uses command-line options to activate these packs when
started separately. The launcher passes no pack arguments.

### Titanium Client

1. Choose one map set and one graphics set in **Files & packs**. Select
   **Stock maps** or **Original graphics** to restore saved files.
2. Choose **Review changes**. If a download is needed, approve it first.
   The launcher checks the installed graphics against the stock and P99
   inventories automatically. It preserves server-specific replacements.
3. Close the game. Expand the map or graphics list to check the files,
   then choose **Apply changes**. The launcher saves originals before
   copying verified files into the locations Titanium reads.

Keep the downloaded packs and the `.eq-launcher-maps` and
`.eq-launcher-graphics` backup directories to switch back offline.
If a switch is interrupted, select the pack again and review the remaining
changes. Save any personal edits separately before recovering files.

### Sharing one installation

MA Client uses the graphics in your EQ folder, including any Titanium
pack or personal edits. Switch back to originals in Titanium first if you want a stock base.
Keep `.eq-launcher-graphics/original/` if you want to restore the original
Titanium files later.

**Launch EQ** does not check texture hashes. To review changes, use
**Verify files** for the installation or select the packs in **Files & packs**.
You can keep your edits, ignore specific changes or review a repair.

## Reviewing local overrides

Open **Differences** to see missing, unreadable and modified files. Hover
over a file name to compare sizes and SHA-256 checksums. Select your edits
and choose **Ignore selected**, or use **Ignore all modified** to keep all
the edits in this scan. To undo that choice, open **Ignored changes**,
select files and choose **Stop ignoring**. Missing and unreadable files
remain visible.

Ignoring an edit affects the desktop scan and repair preview for this
installation. Your files, the inventory, the raw CLI report and source checks
stay unchanged. If the installed or expected file changes, the launcher
flags the difference again.
Settings are stored under `%LOCALAPPDATA%\eq-launcher` on Windows,
`$XDG_CONFIG_HOME/eq-launcher` (normally `~/.config/eq-launcher`) on Linux
and `~/Library/Application Support/eq-launcher` on macOS.

## Diagnostic CLI

Preview the exact new directory, then repeat with explicit approval.
To stay offline, supply `--zip PATH` or five `--iso PATH` arguments in
both commands. Ctrl+C requests cancellation.
Archive downloads use the desktop's saved speed limit unless overridden
for this run with `--max-download-mb-per-sec N`. This option does not
modify the saved preferences.

```console
eq-install-cli install-titanium --target "path/to/new EQ folder"
eq-install-cli install-titanium --target "path/to/new EQ folder" --confirm
eq-install-cli scan --manifest "path/to/new EQ folder/Titanium.inventory.json" --profile titanium --target "path/to/new EQ folder"
```

```console
cargo run --locked -p eq-install-cli -- scan --manifest fixtures/demo.json --profile classic --extra luclin --target "path/to/demo" --json
```

Repeat `--extra` to combine optional components. Omit `--json` for a text
report. Exit code 0 means all selected files verified or were recognized as
customized. Code 1 indicates files needing attention, and 2 indicates an input
or scan error. Unlisted files are counted without exposing their names.

## Space checks

The desktop preview disables installation if it cannot confirm enough free
space. It checks again before applying a repair and before staging each file.
The estimate includes allocation rounding and 64 MiB of headroom per volume.

The Titanium installer uses the same planner for download and extraction.
Use `eq-install-cli space --help` to model a proposed set
of allocations without writing files. Count each file separately. Use an
existing folder on each relevant volume. A ZIP and all extracted images must
fit at the same time. Only model ZIP removal when the launcher owns the ZIP
and will remove it after verifying the images, before staging cabinets.
Recheck current free space and remaining work after cleanup, on resume and
before each new stage. Include backups and temporary copies that coexist
with installed files. Never treat an unknown size as zero.

## Development

Keep private inventories, media, secrets and captures outside the repository.
The standard tests use synthetic media and do not download the game.
For the optional desktop integration test set `EQ_TITANIUM_ISOS` to all five
ISO paths using the platform PATH separator and run
`cargo test --locked --release -p eq-launcher offline_media_through_the_desktop_worker -- --ignored`.
It creates a disposable install in the system temporary directory.
See the [manifest schema](fixtures/README.md)
for file ownership, allowed identifiers and profile compatibility.

```console
cargo fmt --all --check
cargo clippy --workspace --locked --all-targets -- -D warnings
cargo test --workspace --locked
cargo build --workspace --locked
```

Work in isolated checkouts with one Cargo target directory per checkout.
Set `CARGO_TARGET_DIR` to the checkout's own `target` if a parent Cargo
configuration would otherwise share build artifacts. CI and tagged releases
cover Windows and Linux. Set the repository variable `ENABLE_MACOS` to `true`
to include macOS checks and a signed universal DMG in [release drafts](.github/RELEASE.md).
