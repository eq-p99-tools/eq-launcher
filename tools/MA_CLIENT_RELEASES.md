# MA Client releases

The [signed MA Client index](https://github.com/eq-p99-tools/eq-launcher-data/tree/main/ma-client)
and [game data](DATA_RELEASES.md) use separate signing keys, version
counters and expiry times. Only the MA Client key can authorize a signed
client update. The [updater](../crates/eq-install/src/ma_update.rs) derives
the executable URL from the signed release and host target.

Stable is the default. With prereleases enabled, the launcher compares
the stable and preview releases by SemVer for the current target and
offers the newer one. The stable index must still enable MA Client and
offer that target. A preview cannot re-enable a disabled client or target.
Both channels use the MA Client key, with independent index counters.

## Desktop behavior

Select **MA Client** in Play and read the risk warning. **Accept and install**
starts the first download and verification. For an existing client, choose
**Accept and use** to switch. **Cancel** keeps your current selection.
The launcher stores the managed client in your user profile, separate from
the EQ folder.
Use a current MA Client build. Windows x64
requires the Visual C++ runtime. The signed index must offer the host target
to enable both **MA Client** and **More → MA Client options**. Local
executables selected there stay outside managed updates.

Test an installation that includes both [maps](../README.md#install-maps-for-ma-client)
and [graphics](../README.md#installing-maps-and-graphics). The launcher installs
each pack under `maps/packs/<id>/` or `graphics/packs/<id>/` and passes
no pack flags. MA Client 0.1.1 requires explicit `--map-pack` and
`--graphics-pack` arguments to test pack ordering outside the launcher.

Launch from the same EQ folder after a Titanium switch and after editing a
texture. Neither case should require a catalog refresh, graphics scan, saved
originals or extra launch arguments. Confirm the launcher refuses to switch
Titanium graphics while the game is running and allows it after exit.

Linux builds remain unsupported during development. The x86-64 AppImage
expects glibc 2.28 or newer, the GCC runtime, ALSA, working graphics drivers
and X11 or XWayland. On Linux the launcher sets
`APPIMAGE_EXTRACT_AND_RUN=1` for managed copies so FUSE is optional.

Once a managed copy is installed, the launcher checks for updates in the
background at startup and when you select **MA Client**. **Launch EQ**
skips the check if the launcher attempted one within the past 24 hours.
The launcher asks before installing a newer version. Review the release
notes and choose **Update** or **Keep installed version**. Neither option
starts the game.

If you already clicked **Launch EQ**, choose **Update and launch** or
**Launch installed version**. **Cancel** and Escape stop the launch.
If a release fails to start, open **More** → **MA Client options** and
choose **Roll back** to restore the previous verified release. The highest
accepted version still protects against downgrades.

New installations and upgrades require a current signed MA Client index.
An unavailable, invalid or expired index stops the check.
When downloads are paused, Launch EQ still verifies and starts the previously
selected MA Client. The launch menu also keeps a previously accepted MA
Client available when Titanium is selected. New selections, downloads and
updates stay disabled until a signed index restores availability.

## Verifying the release offline

The original Windows-only v0.1.0 has five files. Its exact build record
is pinned to [run 50594106727](https://github.com/eq-p99-tools/eq-client/actions/runs/50594106727).
For historical audits, use only the Windows target for that release.
The checker refuses to export its assets for the signed index.

For each newer stable release or prerelease, verify the tag, source commit, inherited
Cargo version, successful Windows signing and Linux smoke jobs, and the
GitHub attestations independently. Check the trusted build's target list
for both stable and preview releases. Expect seven files for Windows and
Linux, or eight with the universal Mac DMG. Whenever the build includes
macOS, verify Developer ID signing, notarization and both native installation
jobs. Take the matching Mac receipt SHA-256 from their trusted summaries.
Keep the complete asset set in its own directory. `SHA256SUMS` covers the
following files in order, with lowercase
hex, two spaces, the basename and an LF on each line.

1. `eq-client-vX.Y.Z-x86_64-pc-windows-msvc.exe`
2. `eq-client-vX.Y.Z-x86_64-unknown-linux-gnu.AppImage`
3. `eq-client-vX.Y.Z-universal-apple-darwin.dmg` (only when the build includes macOS)
4. `LICENSE`
5. `THIRD-PARTY-NOTICES.md`
6. `SOURCE_COMMIT`
7. `eq-client-release.json`

The client can also add the signed Mac image later, as
`eq-client-vX.Y.Z-universal-apple-darwin.dmg` and `SHA256SUMS-macos`. The
seven base files stay unchanged and never mention them. Leave
`INCLUDE_MACOS` unset for such a release. The checker accepts the pair in the
download directory, but not in the trusted build, and requires the checksum
file to match the image. It refuses either file alone. The build record and
the signed index don't cover the pair, so verify its
[attestations](https://github.com/eq-p99-tools/eq-client/blob/main/docs/releasing.md#verify-the-late-mac-files)
separately.

The [offline checker](check_release.py) reproduces the client collector's
exact JSON from the expected run identity and measured bytes. It binds the installed
universal app to the measured DMG through the native receipt. It never
mounts images or starts a downloaded executable.

Use the reviewed build's version, commit and run ID in these shell commands.
Run the first command only on the trusted build output. Preserve the exact
record outside the release and protect its SHA-256 independently. Supply
that digest as `RECORD_SHA256` for the downloaded draft or public release.
Set `INCLUDE_MACOS=true` only if the trusted workflow included a DMG.
For prereleases, set `CHANNEL=preview` and use the complete version
throughout, such as `0.1.2-rc.1` for tag `v0.1.2-rc.1`. The Windows and
macOS numeric version fields omit the RC suffix. Use the full version
from the reviewed source, tag, filenames and schema 1 metadata.
The checker requires `--ma-preview` on both passes for a prerelease
and rejects a stable version with that flag.

```sh
set -- --product eq-client --tag "v$VERSION" --version "$VERSION" \
  --commit "$COMMIT" --run-id "$RUN_ID" \
  --target x86_64-pc-windows-msvc --target x86_64-unknown-linux-gnu
if [ "${CHANNEL:-stable}" = preview ]; then
  set -- "$@" --ma-preview
fi
if [ "${INCLUDE_MACOS:-false}" = true ]; then
  set -- "$@" --target universal-apple-darwin --mac-record-sha256 "$MAC_RECORD_SHA256"
fi
python3 tools/check_release.py "$BUILD" "$@" --record > "$RECORD"
python3 tools/check_release.py "$DOWNLOAD" "$@" \
  --provenance "$RECORD" --provenance-sha256 "$RECORD_SHA256" --ma-index-assets
```

The second command prints the unsigned `release` and `assets` fields for
review. For prereleases it also emits `"channel": "preview"`. Only the
Windows and Linux executables are exported. The verified
disk image stays in the complete build record and out of the update index.

## Publishing an update

1. Review the client source commit, Cargo version, full tag `v$VERSION`, build
   provenance and exact executable bytes. Confirm compatibility with the
   interactive `--eq-dir` and P99 launch contract. Check both builds with
   no packs and with two installed packs in a known order. After approval, publish
   the verified [client release](https://github.com/eq-p99-tools/eq-client/releases)
   and confirm the public assets still match the pinned build record.

   The current schema recognizes raw macOS target names but has no DMG
   installer. P99 Login Proxy has its own signed resource list and DMG
   installer. Keep managed MA Client installs on macOS disabled until the
   signed update index and installer can use both package and executable
   records. A universal executable has one digest for the entire file.
   Never put a DMG hash in an executable field.

2. Prepare `ma-client/ma-client-index.json` for stable releases or
   `ma-client/ma-client-preview-index.json` for prereleases in the data repository.
   Leave the other channel unchanged. Use the
   [current JSON](https://github.com/eq-p99-tools/eq-launcher-data/blob/main/ma-client/ma-client-index.json)
   as a format example. The maximum size is 4,096 bytes.

| Field | Contract |
| --- | --- |
| `schema` | Integer 1 |
| `key_id` | Provisioned MA Client key, initially `ma-2026-12` |
| `channel` | `stable` or `preview`, matching the index path |
| `version` | Increasing positive integer for each change within this channel |
| `issued_at`, `expires_at` | UTC Unix seconds, lifetime at most 31 days |
| `release` | Stable X.Y.Z for stable, SemVer prerelease such as X.Y.Z-rc.1 for preview. Omit the leading v and build metadata. |
| `enabled` | Optional boolean, defaults to true. Set false to pause all MA targets while retaining the package records. |
| `notes` | Plain text, up to 2,048 bytes |
| `assets` | Use the verified targets above with unique `target` and `name`, integer byte `size` up to 512 MiB and lowercase `sha256`. Omit a target to disable it. An empty or omitted list disables all targets. |

3. Sign the exact JSON bytes offline with the dedicated MA Client key.
   Preserve any final newline. Place the 64 raw Ed25519 signature bytes
   in `ma-client/ma-client-index.sig` for stable or
   `ma-client/ma-client-preview-index.sig` for preview. Keep the private key outside Git.
   Verify the signature and executable hashes before committing both
   metadata files together on `main`.
4. On a supported platform with a published asset, run the stable metadata
   check from the launcher checkout. It contacts GitHub in an isolated
   profile and requires a valid signed result. It downloads no executable.
   For a preview, also confirm that a fresh profile shows only stable by
   default and offers the newer prerelease after opting in.

```sh
cargo test --locked -p eq-install --lib live_ma_client_index -- --ignored --nocapture
```

5. On Windows x64, exercise first installation from Play in a temporary
   profile. This separate test downloads the executable at up to 60 MB/s,
   checks the signed checkpoint and verified copy, and confirms that the
   next startup stays quiet and a recent check suppresses another launch
   check. It never starts the downloaded client.

```sh
cargo test --locked -p eq-launcher live_ma_client_switch_and_startup -- --ignored --nocapture
```

## Renewal and rotation

Renew each active index one week before its expiry. Increment
`version` for a renewal even when `release` stays the same. Keep the same
executable hash and length for an existing release. Publish changed bytes
under a newer release number. For key rotation, ship the new public key
alongside the old one before switching signers. Retire the old key in a
subsequent launcher build.
