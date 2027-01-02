# Signed launcher data

## One signed file list

The launcher accepts schema 2 in `stable/v2/` on signed channel `stable-v2`.
The index envelope keeps schema 1 and starts at version 10 or higher.
Only this channel's cache and history can prove an installed pack is unchanged.
An unsupported schema disables downloads. Within schema 2, unknown types,
program sources, conditions and required features disable only the affected
items or rows and their dependents. Keep independent downloads in separate
torrent layers. A layer containing an unavailable item or an unknown field
on the layer or a member is unavailable as a whole. The publisher rejects
these extensions. A missing or unreadable file owner or path invalidates
the list, even inside an unsupported component. Local play remains available.

The first profile supplies the base inventory. It cannot be replaced by
another profile. Publishing fails if a required component is paused, even
through a dependency.

List the proxy and NinjaLooter IDs in the desired order in one Tools section
with the actions choice. The section supplies the heading and each item its
label. Only built-in ID and source pairs can install or launch software.
Pausing a tool prevents installation and leaves installed copies available
from the launch menu. Initial downloads still require the signed resource list.

The publisher rejects unknown fields. A future publisher adding a restriction
must include its feature name in the item's or section's `needs` array.
Readers ignore descriptive metadata on the manifest, profiles, items and
sections. A top-level requirement applies to the whole list. An unsupported
server or executable affects only the related profiles. Unknown views use
standard controls. An unknown field on a file disables its component. Duplicate
keys, invalid paths or checksums for known files, malformed dependency graphs
and invalid P99 packages remain errors. Name the P99 layer `p99-v<version>`
to match installed receipts. Use `for` to link a graphics replacement to its
native pack, regardless of the replacement ID.

Use `data_release` to validate the manifest and catalog before signing. It
checks section membership, stock labels and Titanium pack controls. The catalog
lists each file's component, path, size and hash. The reader derives its kind
from the typed component. Existing torrent descriptors can stay byte-identical.

Coordinate the first approved publication with the new renewal workflow and
retire the previous directory at cutover. Older test builds require a manual
upgrade for downloads. Obtain separate approval before shipping the launcher.

## Pause and restore download options

To pause just the P99 ZIP download, set `package.enabled` to false on the
server layer. Pausing the layer itself also removes its individual files
and the Titanium + P99 profile.

The launcher checks three independent signed lists at startup. Opening
**Files & packs** also checks the signed stable index. An unchanged index
allows reuse of the verified manifest and catalog. This check leaves the
MA Client and utility lists alone. Scan and change previews still perform
their own checks before planning.

| Control | File in eq-launcher-data | Field to set to false |
| --- | --- | --- |
| MA Client and MA Client options | `ma-client/ma-client-index.json` | `enabled` |
| Optional MA Client pre-releases | `ma-client/ma-client-preview-index.json` | `enabled` |
| P99 Login Proxy | `resources/index.json` | `proxy.enabled` |
| Proxy for one system | `resources/index.json` | `proxy.windows.enabled`, `proxy.linux.enabled` or `proxy.macos.enabled` |
| NinjaLooter | `resources/index.json` | `ninjalooter.enabled` |
| NinjaLooter for one system | `resources/index.json` | `ninjalooter.windows.enabled` or `ninjalooter.linux.enabled` |
| Internet Archive | `resources/index.json` | `archive.enabled` |
| P99 Files for setup and updates | `stable/v2/manifest.json` | `server_layer.package.enabled` |

Each flag is an optional JSON boolean that defaults to true. Retain valid
fields and checksums when pausing an entry. To restore it, remove the flag
or set it to true. Omitting the entire `p99`, `archive`, `proxy`, `ninjalooter`
or platform entry also disables that option. For MA, omit the corresponding target from
`assets` or publish an empty list. Keep the MA release and index fields.
Turning off P99 ZIP delivery leaves the separate repair inventory intact.
For P99 Login Proxy and NinjaLooter these controls govern initial downloads.
Once verified in a game folder, both utilities manage their own updates.
Disabling a download does not revoke an existing installation or prevent
launching it. The index can stay at the initial installer version while the
utility updates itself.

For every change, including reactivation, advance that list's index version
and use the corresponding signing key. For P99 Files, regenerate the stable
index over the changed manifest before signing. Publish the changed data,
index and signature together. See [MA releases](MA_CLIENT_RELEASES.md) for
the separate client procedure. Deleting an index or its signature is not a
withdrawal. A network outage can leave an unexpired verified copy in use.

## NinjaLooter packages

The optional `ninjalooter` object in `resources/index.json` requires a
`version` such as `2.0.0-rc.10`. Use a 2.x release without a leading `v` or
build metadata. Each optional platform object includes `url`, `size` in
bytes, `sha256` for the download and `executable_sha256` for the installed
program. Write both digests as 64 lowercase hexadecimal characters. The
download limit is 128 MiB per package.

Use the release URL
`https://github.com/eq-p99-tools/ninjalooter/releases/download/v{version}/{filename}`.
Replace both placeholders with the exact version and asset name.

| Field | Asset name | Executable to hash |
| --- | --- | --- |
| `windows` | `ninjalooter-{version}.zip` | The single `ninjalooter-{version}.exe` in the ZIP |
| `linux` | `ninjalooter-{version}-x86_64.AppImage` | The AppImage itself, so both digests match |

Only x86-64 Windows and Linux can use these packages. Omit unavailable
platforms. Before publishing the signed feed, verify that the tagged assets
are publicly downloadable and match the reviewed release. GitHub draft
links change at publication. Keep the complete signed index within 4,096
bytes and check that the launcher version in use recognizes this field.

## Changing the tracker

Public repairs and seeding use each verified torrent's HTTPS `announce`
URL. Private sessions never announce. To change a tracker, [rebuild the
affected descriptors](REPAIR_TORRENTS.md) with the new address, update
their SHA-256 values in the catalog and sign a higher stable index.
Changing only `announce` preserves the infohash. Update external seeders
to use the new address as well. The game manifest needs no edits.

## Verify stable data

Run from the launcher checkout with a sibling `eq-launcher-data` checkout
and the locked Cargo dependencies already available. Compare the public key
and version floor to the reviewed launcher source before using these commands.

```sh
cargo run --locked --offline -p eq-install --example data_release -- verify ../eq-launcher-data/stable/v2 data-2026-12 5d75553e7a697dea26818eab8b9628f1ee9c153b705df662a0adc64ff55187f5 10
```

This verifies the signature, validity interval, manifest,
catalog and complete set of torrent descriptors. Its final argument is a
minimum. Check the reported version against the expected release and replace
`CATALOG_SHA256` below with the authenticated digest printed above.

```sh
cargo run --locked --offline -p eq-torrent --example check_catalog -- --public ../eq-launcher-data/stable/v2 CATALOG_SHA256
```

The second command checks public discovery settings, infohashes and file
membership. Neither command connects to a tracker or downloads files.
[Seed verification](REPAIR_TORRENTS.md) separately checks payloads.

## Prepare the next release

1. Start a fresh directory with only `manifest.json`, `catalog.json` and
   exactly the listed `<layer-id>.torrent` files. Leave the old index and
   signature behind. The optional `catalog.json.sha256` must match if present.
2. Edit the relevant component's `publisher` in `manifest.json` for a pack
   source, or edit the server layer's `package` for the server ZIP. See the
   [schema](../fixtures/README.md). Check URL, size, SHA-256 and extraction
   paths. Keep private keys, game content, fixtures and user data out.
3. When installed bytes or membership change, update the manifest entries and
   [rebuild affected layers](REPAIR_TORRENTS.md). Each catalog file must match
   its manifest component, path, kind, size and hash. A link-only change
   leaves the torrents alone.
4. Use a higher stable version for every change, renewal or rollback.
   Choose UTC Unix seconds with a lifetime of at most 31 days. Substitute the
   new directory, known key ID, version and times below.

```text
cargo run --locked --offline -p eq-install --example data_release -- prepare DIR KEY_ID VERSION ISSUED_AT EXPIRES_AT
cargo run --locked --offline -p eq-torrent --example check_catalog -- --public DIR CATALOG_SHA256
```

Use the digest printed by `prepare`. Have the authorized offline signer sign
the exact new `index.json`, including the final LF. Save the 64 raw Ed25519
bytes as `index.sig`. Any change invalidates the corresponding signature
or hash. Recheck the final tree with both verification commands, using the
new minimum, key and digest. After approval publish the verified `stable/v2/` directory in
one commit on the data repository's `main` branch. Preserve all bytes across
checkouts. Ordinary data updates require no launcher build.

## Generate the optional Project 1999 layer

Keep shared Titanium assets in the required components of the main profile.
Declare the versioned server component as optional there. The original-client
P99 graphics profile must still require the server component so replacements
take precedence over stock. Update the ZIP pin and component ID together.

```text
cargo run --locked --offline -p eq-install --example data_release -- p99-files DIR P99FilesVN.zip NEW_MANIFEST
```

Use an unused output filename outside the release directory. This checks the
ZIP against the size and SHA-256 in DIR/manifest.json and uses the installer’s
archive checks. It replaces the versioned component’s file list with every
eligible member, skipping mutable settings. It writes metadata only. Check the
result, replace the staging manifest, then prepare, sign and verify as above.
Archive membership alone never adds a file to a torrent. The launcher checks
each optional component against 90% of its own files, rounded up, independently
of dependencies. Keep the stock assets and the archive layer separate.

## Renewal and rotation

Read `expires_at` in the verified `stable/v2/index.json` as UTC Unix seconds.
Aim to publish a higher signed index a week before each expiry. Expired
caches and bundled snapshots cannot extend that deadline. Reusing an index
version requires byte-identical signed content.

To rotate keys, ship the replacement public key alongside the current one
before signing a higher version with it. Retire the old key in a subsequent
launcher build. For compromise, revoke it immediately in a trusted build
and raise the minimum above withdrawn releases. Renewal alone does not
require a key change.

## Optional offline startup

For a build with a reviewed first-use snapshot, verify the data checkout
first. Set the absolute input path for this build only.

```sh
EQ_LAUNCHER_DATA_DIR="$(cd ../eq-launcher-data/stable/v2 && pwd)" cargo build --locked --offline --release -p eq-launcher
```

The [build script](../crates/eq-install/build.rs) reads only `index.json`,
`index.sig`, `manifest.json` and `catalog.json`. Unset the variable to build
without a snapshot. Refresh tries HTTPS first. After failure it can use a
valid cache or, if the cache is absent, verify and cache the snapshot under
the same policy. Torrent descriptors still come from HTTPS.

Run the synthetic publisher tests with
`cargo test --locked --offline -p eq-install --example data_release`.
