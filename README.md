# EQ Launcher

EQ Launcher is a standalone EverQuest installation manager in development.
This preview installs the five-disc Titanium game files in a new directory,
checks installations against an inventory, installs optional Project 1999
files, P99 Login Proxy and NinjaLooter, and starts an existing game client. No game data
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
| NinjaLooter | Portable EXE | AppImage | Unavailable |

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

### Background downloads

At startup the launcher checks the signed pack, utility and MA Client lists
in parallel. You can open your game folder and use Play while they load.
Each list enables its own options as soon as verification finishes.
The launcher also caches small cursor previews and torrent descriptors
over HTTPS. It checks their hashes again before reuse. Loading these files
doesn't join a torrent, download the packs or change your installation.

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

Open **Setup requirements** at the top right of the setup page for help
choosing media and server files.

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
3. **Include Project 1999 files** starts checked when the signed list includes a
   release. Clear the box for stock Titanium.
4. Select **Review installation** to check the destination, disk space and
   what setup will install. **Download** shows what still needs to come
   from the internet. Even with local discs, you may need the Project 1999
   files. Choose **Cancel** to make changes. Setup waits for you to choose
   **Download and install** or **Install from media** before it starts.
5. Follow the progress cards. The five discs share one bar, with 20% for
   each disc. Setup checks the selected server files and the game files,
   including the original executable, before moving the folder into place.
   No images are mounted and no programs from the media are executed.
6. Choose **Continue to Play** to select your client and sign-in options.
   **Verify again (optional)** repeats the file check. For later checks
   open **Files & packs** on Play and select **Verify full install**.
   This checks the local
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

Open **More → Transfer limits** on Play or **Transfer limits** in
**Files & packs**. Press Enter or finish dragging to save. Enter 0 in
either speed field for unlimited speed.

| Setting | Default | Applies to |
| --- | --- | --- |
| Download | Unlimited | New downloads, including Titanium setup, in MB/s |
| Upload | 500 kB/s (4 Mbps) | All packs sharing one seeding budget, including active uploads |
| Max torrent connections | 50 | New torrent repair and seeding sessions |

**Upload** shows **Min** at 17 kB/s and rounds smaller positive entries
up to that speed. The highest setting is 100,000 kB/s. Changes take
effect within a few seconds while seeding. Saving a limit never enables
seeding. **New Titanium installation** shows only the download control.

Speeds use decimal units. Short bursts, protocol overhead and traffic from
other apps can affect the speed measured at your router. Local media
extraction is unaffected. Review pending downloads again after changing
limits. Torrent downloads use at most 4,294 MB/s when a larger HTTP limit
is set.

### Help other players

With a verified catalog, choosing an EQ folder or completing
a new install opens **Help other players**. **Share files while the
launcher is open** starts checked. Choose **Enable sharing** to confirm or
clear the checkbox and choose **Keep sharing off**. **Not now**, Escape and closing the
window leave sharing off. Existing installations without a decision stay
off. Change the choice for the current installation under **More → Seeding**.

Seeding uses upload bandwidth and exposes your IP address and the torrent
identifiers to the public swarm. Only complete, verified layers from the
current folder qualify. The launcher checks them in the background, skips
incomplete or modified layers and rechecks each block it reads for upload.
While sharing, the launcher requests a temporary port mapping on routers
that support UPnP. Closing the launcher stops seeding and lets the mapping
expire. These settings are independent of any external
torrent client. Use **Upload** in **Transfer limits** to adjust sharing speed.

Setup leaves prerequisites, registry configuration, login and game launch
to separate steps. Server acceptance and compatibility with every client
build are untested. Partial media installs are unsupported.

### Project 1999 server files

Setup and Play use the same P99 release entry in the trusted resource
manifest. It supplies the version, download URL, file size and SHA-256.
The [current release entry](https://github.com/eq-p99-tools/eq-launcher-data/blob/main/stable/v2/manifest.json)
uses the `server_layer` component for `p99` and its `package` object. A matching filename in the working directory
takes precedence over downloading the selected version.
Both sources must match the manifest before the launcher inspects the ZIP.
New installations fetch the package only after you approve setup. The
download size includes the patch unless a matching local ZIP is present.
An invalid local copy stops setup. A changed release requires a new review.

The package includes a DLL that the game can load. The launcher never runs
the supplied batch file. Setup backs up replaced files and the stock
zone files listed in the manifest under `p99.disable`. For v62 this includes
the five conflicts in the [P99 setup guide](https://www.project1999.com/forums/showthread.php?nojs=1&p=2905654).
You can find the originals in `Titanium.stock` inside the new installation.

For managed P99 installations, Play offers an update only when the manifest
lists a newer version. Fetch it for review and approve it to let the launcher
back up and replace changed files. Close the game and proxy first. Updates
preserve login and UI settings. New patch files are added without overwriting
unrelated files. If the new ZIP drops a file, the launcher stops tracking it
and leaves it on disk. Conflicting edits stop the update for review.
A different set of disabled zones requires
fresh setup. An interrupted update may require manual
recovery from `.eq-launcher-p99-v*-backup-*`. Do not delete backups.

## Returning to an installation

On the home screen, choose **Use existing folder → Choose folder** and
select your EverQuest directory. After choosing a folder or completing setup,
the launcher opens **Play EverQuest** directly on subsequent starts.
**Installation health** shows the last scan in this session. Choose
**Files & packs** to review detected packs and select what to verify.
From there, **View last scan** reopens the previous results without reading
the files again. If you changed files outside the launcher, choose **Scan again**.
You can still launch
an existing installation without a launcher inventory.

Under **More**, use **Switch game folder** for another existing installation
or **Install another copy** for a new one. Cancelling setup keeps the
previous selection.

Press **Escape** to dismiss an open menu or dialog first. Otherwise it follows
the enabled **Back** link one screen at a time. On the home and Play screens
it leaves the launcher open. Use **Cancel** to stop an installation or repair.

The launcher saves just the local game folder in `installation.json`
under the per-user configuration directory. If the drive is unavailable,
the setup screen returns and the saved path is preserved. Restarting
loads the local inventory if present and refreshes the signed file list.
Opening the launcher does not start a game scan, the proxy or the game.

### When an option is greyed out

The launcher checks signed download lists at startup. Opening **Files & packs**
automatically checks for new zones and packs. If the list cannot be verified,
choose **Retry file list** after your connection is restored. Downloads of MA Client,
P99 Login Proxy, NinjaLooter, Internet Archive media and Project 1999 files
need an enabled entry for your system. Local ISOs, physical CDs and Titanium
Client remain available independently.

If MA Client downloads are paused, **Launch EQ** can still start your
installed MA Client. If you switched back to Titanium, use the arrow beside
**Launch EQ** to launch a previously accepted MA Client for this session.
New installations and updates wait until downloads resume. Utilities already
verified in this game folder remain available even if their downloads disappear.

## Play and optional SSO

On **Play EverQuest**, choose your game client. **Titanium Client**
starts with `eqgame.exe patchme`. Linux and macOS require Wine.
Selecting **MA Client** asks you to accept the third-party client risk
before switching. You could lose access to your characters or accounts.
**Accept and install** downloads the client if needed. **Accept and use**
switches to an existing copy. **Cancel** keeps your current selection.
The launcher verifies a managed download's size and SHA-256 and keeps it in the
per-user launcher directory when you switch back to Titanium. On Windows
the client requires the x64 Visual C++ runtime. **More → MA Client options**
lets you opt into pre-releases, choose a local executable or restore a
previous version. **Include pre-releases** is off by default. When enabled,
the launcher offers a newer signed preview if one is available for your
system. Turning it off keeps your installed version until a newer stable
release is available. Local executables stay outside managed updates.

The launcher checks the [signed release channel](tools/MA_CLIENT_RELEASES.md)
when you select MA Client and at startup for an installed managed client.
**Launch EQ** checks again if the last check was at least 24 hours ago.
Updates require approval. You can keep the installed version.
Project 1999 opens the interactive login screen by default. Choose
**Offline viewer** to start offline. The launcher never supplies credentials.

**Launch EQ** stays at the bottom of Play, Files & packs and scan results.
You can launch during a scan. Finish repairs, installations and updates
before launching. Use the arrow beside **Launch EQ** to start the other
client once without changing your selection on Play. **Launch MA Client**
appears only after you have accepted the warning for an installed client
in this game folder. It opens the interactive login screen. For offline
viewing, select MA Client and **Offline viewer** on Play.

### Install maps for MA Client

Install Brewall’s or Good’s maps under **Files & packs** on Play. Each pack goes
in its own `maps/packs/<id>/` folder. MA Client 0.1.1 requires command-line
selection. When running the client directly, use `--map-pack brewalls` or
`--map-pack goods`. Repeat the option in drawing order to use both.
Verification and repair leave your own labels in `maps/player/` alone.

### Tools on Play

![Tools on Windows with the proxy installed and NinjaLooter ready to install](docs/tools-windows.png)

Choose **Install** beside a utility under **Play → Tools**. Once installed,
use the teal **Launch** button in its row or the arrow beside **Launch EQ**.
Installing a utility does not start it. Neither utility is required to
play, and **Launch EQ** always starts your selected game client normally.

- **Launch Proxy** starts P99 Login Proxy in the tray. Use its tray menu
  to manage login, settings and updates, or to exit. The launcher does
  not change your login settings or start or stop the proxy with EQ.
- **Launch NinjaLooter** opens NinjaLooter separately, even during play.
  If it is already running, **Launch** brings its window to the front.
  On a fresh install, the launcher sets only `logdir = ../Logs` in the
  `[default]` section of `NinjaLooter/ninjalooter.ini`. It fills in a missing
  or blank log path and preserves any configured path, all other settings
  and custom `NINJALOOTER_HOME` locations.

The **Running** status tracks processes started by this launcher. **Update
available** appears when the installed version can be verified and the signed
list offers a newer version. Launch the tool to manage its own updates.
Closing the launcher leaves both utilities running.

The launcher checks space, respects transfer limits and verifies initial
downloads against the [signed resource list](https://github.com/eq-p99-tools/eq-launcher-data/tree/main/resources).
Both utilities manage their own settings and updates. The launcher trusts
subsequent updates in the same verified location, even before a new version
appears in the list. Keep the game folder private to trusted users. A program
replaced locally at the same path can look like a self-update.

The proxy lives beside `eqgame.exe` as `P99LoginProxy.exe` on Windows,
`P99LoginProxy.AppImage` on Linux or `P99 Login Proxy.app` on macOS.
The Mac proxy uses shared preferences and may ask for the game folder.
NinjaLooter lives in `NinjaLooter/NinjaLooter.exe` on Windows or
`NinjaLooter/NinjaLooter.AppImage` on Linux.

## Check or repair an existing installation

1. Open **Files & packs** on Play or **Manage files** on the home screen.
   Check the folder and review the detected packs. Classic is
   always included. Kunark and Velious start checked. Add Luclin if needed.
   Clearing a box leaves installed files in place.
2. Both a dash and a checkmark mean a pack is included.
   Click a dashed box once to turn it off and again to select it explicitly.
   Choose **Verify files** to scan your selection. For launcher-managed
   installations, **Verify full install** checks the installation record
   instead. Scanning never downloads or switches packs.
3. In **Scan results**, review **Differences**. You can
   [keep intentional edits](#reviewing-local-overrides)
   or leave them for later. **Back to Files & packs** or Escape returns to
   your selection. Choose **View last scan** to reopen the results or
   **Scan again** for a fresh check. After changing your selection, choose
   **Verify files** to check the new selection.
4. Choose **Review changes** from the results.
   Your selection covers new packs, missing game
   files and updates to previously verified packs. To replace edited game
   data or graphics pack files, check **Include modified files** first.
   Repair preserves ignored changes and personal edits to maps and UI skins.
5. Compare **Needed** and **Available** for each drive. Expand **Files to install** to
   see exactly what will change. **Replace** marks files that will be backed
   up and replaced. **Modified files kept** lists local edits left alone.
   **Unavailable files** explains why some repairs cannot be made.
   Each download shows its source. New packs use HTTPS
   when available. If the review lists a BitTorrent fallback and the
   publisher is unavailable, the launcher gets the remaining files from
   verified torrents. Downloads already verified during this install are
   kept. Cancellation or a checksum failure stops the installation.
   Repairs use BitTorrent when available.
   The preview count on Scan results is an estimate.
   **Back to scan results** or Escape returns to the scan without writing.
6. Close the game and choose **Apply changes** once. The launcher downloads
   and verifies the entire list before installing the files and scanning again.
   Review any remaining differences. After an interruption, **Try again**
   checks for remaining changes. Files already added stay in place. The launcher
   checks cached files against the newly approved list and downloads
   incomplete or outdated files again.

Available MA Client updates appear at the top of **Differences**. For a
launcher-managed copy, choose **Update** to update it alone, or use **Review
changes** to include it with file repairs. Clear **Update MA Client** to skip
it this time. Close MA Client before updating. File repairs run first. A
failed or canceled repair skips the update. Update local copies manually.
If the version check fails, choose **Check again**.

**Pack detection** includes a pack when at least 90% of its own files match
by path, size and checksum. Shared Titanium files are checked separately.
For Project 1999 the launcher checks the ZIP contents except personal
settings. If two Titanium packs in a category match, choose one yourself.
Both clients check imported graphics in the game folder. On Titanium,
this also applies to maps. To reinstall a pack on Titanium, select it
again in **Files & packs** and review the changes. On MA Client, uncheck
and recheck an imported graphics pack to install a separate copy under
`graphics/packs`. This leaves your imported files alone.

The launcher checks the signed file list before previewing staging space. After confirmation,
the tracker, DHT and peers can see your IP and requested torrent identifiers.
The repair downloader exchanges metadata and peer addresses. File uploads
run only in the separately authorized seeding session.
Both use the [tracker in each verified torrent](tools/DATA_RELEASES.md#changing-the-tracker).
The launcher verifies the approved files before copying any into the installation.
Cancelling during the copy keeps files already added.

### GitHub file lists

When two layers supply the same file, the selected Project 1999 version
wins, followed by the selected pack, then stock Titanium. Detection checks
only the files still visible in a pack after applying the server layer.
MA's separate pack folders retain their full contents. Switching or restoring
Titanium graphics leaves server files alone. A missing or modified server
file can only be repaired with the server version after review.

**Texture add-ons** can be selected alongside a graphics pack. For Titanium,
review the changes to apply or remove the selected add-ons. The launcher
rebuilds affected archives from verified originals or the selected pack
and checks the result before replacing any active file. MA Client reads
the separate folders and controls which add-ons to enable. Missing files
and approved repairs for HTTPS-only add-ons use the signed publisher ZIP.
See [Texture add-ons](tools/TEXTURE_OVERLAYS.md) for catalog preparation.

The launcher fetches the [stable index and signature](https://github.com/eq-p99-tools/eq-launcher-data/tree/main/stable/v2)
on startup and before planning pack scans, downloads and torrent repairs.
It verifies the signed version, expiry and SHA-256 digests. An unchanged
index and signature reuse the verified manifest and catalog. A network failure can use an unexpired verified cache.
An unknown format disables downloads and leaves local play available. On first use, builds with
an embedded signed snapshot can use it if GitHub is unreachable. Builds using
`stable/v2/` require signed data version 10 or higher and keep their own
cache. The first scan after upgrading needs a fresh download or a compatible
snapshot.

A separate signed resource list supplies the Internet Archive ZIP,
the platform-specific proxy packages and the managed P99 scan rules.
A matching Titanium inventory with P99 files uses a reduced stock list
derived from EQLite. All P99 files and explicitly selected packs remain
in scope. Skipped stock files and backups stay on disk. Without verified
rules for that inventory, the launcher checks the full inventory.

A changed file list requires a new review. Previewing a repair never
joins a swarm. Only approved downloads, repairs or enabled seeding retrieve
torrent descriptors. A scan can compare individual files without downloading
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

The launcher uses torrents for repairs and as a backup for eligible packs.
Existing maps, skins and settings are preserved. Close the game before
making changes. Use stable, trusted directories without links or concurrent
writers. Space checks cannot reserve a drive against other programs. A crash can leave a temporary
`.eq-launcher-*.part` file in the installation.
Downloads that a crash leaves in the launcher's settings folder are deleted
at the next **Review changes**.

## Installing maps and graphics

Open **Files & packs** on Play. The choices follow your selected
game client. Select your expansions, maps, UI skins and graphics together.
Choose **Verify files**, then **Review changes** to see the downloads, any repairs and changes to
Titanium files. Review free space and expand **Files to install** to see
the paths. Close the game and choose **Apply changes** once to approve
the whole plan. If installation stops after files
have changed, choose **Verify files** before reviewing the remaining changes.
Packs include add-ons only. You still need the game to play.

Brewall's and Good's maps, DuxaUI, Rustle and Rustle 4K have HTTPS
archives in the current catalog. Each UI skin has a separate folder.
Both clients can have multiple UI skins installed. Choose the active skin
in the game. The signed list provides the EQ Classic HD ZIP and individual
Highres 4X HD assets from Google Drive. Only the listed graphics files are
installed.

### Custom cursors

The launcher fetches cursor previews in the background after loading the
signed catalog. Hover over a preview for its name. If the image is unavailable,
the name appears in its place. Installation reuses the verified cached file.

In **Files & packs**, choose a cursor to apply it once to every installed
UI skin. This includes the default skin, manually installed skins and any
skins being installed at the same time. Review the destinations and backup
count before applying. Choosing an arrow changes only `arrow.cur`.
Identical files stay in place. The launcher saves a different original in
`.eq-launcher-cursors/original/uifiles/<skin>/<checksum>/` before replacing it.
Choose the cursor again to include skins added later.

### Settings and verification

* The launcher leaves `eqclient.ini`, `eqlsClient.ini`, `LoginSettings.ini`,
  `eqhost.txt` and character and UI settings alone during verification.
  A fresh P99 installation includes its login address even without the proxy.
* P99 updates supply missing login and UI defaults and preserve existing
  copies. Custom cursors, `defaults.ini`, `TargetIndicator.ini` and `desktop.ini`
  directly in a skin folder can differ without counting as damaged.
* Other INIs, such as weather and water data, are still checked when
  included in the selected inventory.

### MA Client

In **Files & packs**, select any combination of named maps and graphics.
The launcher installs them in `maps/packs/<id>/` and `graphics/packs/<id>/`.
This leaves the main game files alone. MA Client handles pack loading.
Version 0.1.1 uses command-line options to activate these packs when
started separately. The launcher passes no pack arguments.

### Titanium Client

Choose one map set and one graphics set in **Files & packs**. On the
preview, expand the lists under **Titanium files** to see what will be
copied into your game folder. **Apply changes** covers both the downloads and
the switch. The launcher checks the stock and P99 inventories, preserves
server-specific replacements and saves the originals first.

To switch back, select **Stock maps** or **Original graphics**. Choose
**Verify files**, **Review changes**, then **Apply changes**. The launcher uses your
saved originals even if you also select a new pack.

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
**Files & packs** on Play and select **Verify files**.
You can keep your edits, ignore specific changes or review a repair.

## Reviewing local overrides

Open **Differences** to see missing, unreadable and modified files. Hover
over a file name to compare sizes and SHA-256 checksums. Select your edits
and choose **Ignore selected**, or use **Ignore all** to keep all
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
