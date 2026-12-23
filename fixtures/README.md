# Installation manifests

These fixtures are synthetic. Keep game content, ISO images, private
inventories and settings outside this repository. Live metadata belongs in
the separate [stable manifest](https://github.com/eq-p99-tools/eq-launcher-data/blob/main/stable/v1/manifest.json).
See [data releases](../tools/DATA_RELEASES.md) for signing, verification
and the optional offline snapshot. Local inventories cannot authorize
publisher downloads, server ZIPs or public sharing.

## Expansion display and defaults

An optional expansion component may specify `order` (an unsigned 32-bit
integer) and `default` (a boolean). Lower numbers appear first. Ties retain
profile order, followed by unranked choices. Omitted defaults are false.
These settings affect the starting checklist only. They do not set layer
priority or approve a change to the installation.

## Try a local scan

From the repository root, run this PowerShell example to create a fresh donor
and an incomplete target in a unique temporary directory.

```powershell
$demo = Get-Content -LiteralPath fixtures/demo.json -Raw | ConvertFrom-Json
$root = Join-Path ([IO.Path]::GetTempPath()) ([guid]::NewGuid().ToString())
$donor = Join-Path $root donor
$target = Join-Path $root target
foreach ($file in $demo.files) {
    # Original-client variants reuse the corresponding native pack bytes.
    # Leave the donor's root demo.dds at stock.
    if ($file.component.StartsWith('legacy-')) { continue }
    $path = Join-Path $donor $file.path
    [void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($path))
    [IO.File]::WriteAllText($path, $file.path, [Text.Encoding]::ASCII)
}
[void][IO.Directory]::CreateDirectory((Join-Path $target maps))
Copy-Item -LiteralPath (Join-Path $donor core.dat) -Destination $target
Copy-Item -LiteralPath (Join-Path $donor classic.dat) -Destination $target
Copy-Item -LiteralPath (Join-Path $donor demo.dds) -Destination $target
[IO.File]::WriteAllText((Join-Path $target maps/demo.txt), "custom")
$donor
$target
cargo run --locked --offline -p eq-install-cli -- scan --manifest fixtures/demo.json --profile classic --extra maps-labels --extra skin-rustle-4k --target $target --json
```

Use the demo profile `classic` for the MA Client. The target has
both required Classic files. The `classic-original` profile for `eqgame.exe`
also requires the stock `demo.dds` texture. Both profiles in revision `demo-4`
offer these optional components.

| Choice | Component ID | Additional paths |
| --- | --- | --- |
| Luclin | `luclin` | `shared.dat`, `luclin.dat` |
| Brewall's (demo) | `maps` | `maps/demo.txt` |
| Good's (demo) | `maps-labels` | `maps/demo_1.txt` |
| DuxaUI (demo) | `skin-duxaui` | `uifiles/demo-duxaui/demo.xml` |
| Rustle (demo) | `skin-rustle` | `uifiles/demo-rustle/demo.xml` |
| Rustle 4K (demo) | `skin-rustle-4k` | `uifiles/demo-rustle-4k/demo.xml` |
| EQ Classic HD (demo) | `eq-classic-hd` | `graphics/packs/eq-classic-hd/demo.dds` |
| Highres 4X HD (demo) | `highres-4x-hd` | `graphics/packs/highres-4x-hd/demo.dds` |

Each UI skin uses a separate `uifiles/` directory. Select Rustle and
Rustle 4K together to install both without changing the active interface.
DuxaUI can also be installed alongside them. Graphics packs are separate
texture replacements.

Try selecting Good's (demo) and Rustle 4K (demo). Only those two additional
files should be missing. Add Brewall's (demo) to see the customized map, then
check that repair preserves it. Selecting all eight options in `classic`
includes eleven files. The example uses synthetic data only. Each donor file
contains the ASCII spelling of its source path with forward slashes and no
final newline. The labels identify examples and no third-party packs are
bundled.

## Map inventory

Offer one **Stock maps** choice by putting the component with Classic maps
first among the optional map packs. Have it require the expansion map
components, keeping those off the optional list. For example, a component
with `"id":"kunark-maps","map_for":"kunark"` contributes maps only when
both the stock pack and Kunark content are selected. This also works for
zones included by a profile or dependency. Only map-only components without
dependencies can use `map_for`. The target must contain required content
and cannot be a graphics pack. Leave independent third-party packs separate.

Use `kind` of `map` for zone files. Keep conventional maps directly under
`maps/`. To distribute overlapping packs for a compatible native client,
give each pack a stable subdirectory and keep the normal zone filenames.

```text
maps/demo.txt
maps/demo_4.txt
maps/packs/brewall/demo.txt
maps/packs/brewall/demo_4.txt
maps/packs/brewall/demo_10.txt
maps/packs/good/demo.txt
maps/packs/good/demo_4.txt
```

The pack ID is the directory name immediately under `maps/packs/`. Start with
an ASCII letter or digit and use only ASCII letters, digits, periods, hyphens
and underscores. Portable path restrictions below also apply. Use one spelling
per ID. A component's display label can change without renaming the pack.
The checked-in demo uses conventional paths and supplies no named pack IDs.

`eq_install::packs::inventory(&selection)` indexes selected entries without
accessing the filesystem. `pack_ids()` gives unique named pack IDs in stable
lexical order. `layers("demo")` matches the exact zone, ignoring ASCII case,
and retains the path and pack ID of each file. The unnumbered file comes
first in each directory, followed by positive decimal suffixes in numeric
order. A pack can supply only numbered layers. Gaps are allowed. Within a
single directory, `demo_04.txt` and `demo_4.txt` are ambiguous and rejected.

The launcher installs named map packs under `maps/packs/<id>/`. MA Client
controls which packs to load and their order.

## Graphics packs

Mark a component with `"graphics": true` to display it under **Graphics
packs**. The MA Client allows multiple packs. The Titanium Client allows
one pack or none. Clear the selected checkbox to choose stock textures.
The examples are synthetic byte strings for verification only.

For the MA Client, use kind `skin` and put each BMP, DDS, PNG or S3D under
`graphics/packs/<component-id>/`. Preserve the original relative path,
including the archive name when addressing a texture inside an archive.
For example, `graphics/packs/bright/forest.s3d/tree.bmp` refers to a texture
in one particular archive. MA Client controls pack selection. UI skins
remain separate under `uifiles/`.

For whole S3D archives, declare the `legacy-<id>` component and its stock
dependencies and overrides in the original-client profile. List each
pack file just once in the named folder. The launcher derives a Titanium
replacement when a declared stock component owns the same root path.
Project 1999 takes precedence over those replacements when selected.

For the synthetic loose texture examples, use kind `required` at the existing asset path
and explicitly require and override its base component. In `classic-original`,
`legacy-eq-classic-hd` and `legacy-highres-4x-hd` each override
`stock-texture` at `demo.dds`. The selected pack determines the expected
bytes at that path. Its cached variant lives at `graphics/packs/<id>/<rel>`,
where `<id>` omits the `legacy-` prefix and `<rel>` is the original asset
path. The stock backup belongs at `.eq-launcher-graphics/original/<rel>`.
For example, the Highres variant uses `graphics/packs/highres-4x-hd/demo.dds`
and the stock backup uses `.eq-launcher-graphics/original/demo.dds`.
Keep these files separate. Allowing a difference never approves an overwrite.

Open `graphics-demo.json` for a smaller test with the same graphics labels.
Its `native` profile keeps the short IDs `bright` and `dark`, and `legacy`
uses `legacy-bright` and `legacy-dark` at `example.dds`. To create its donor,
run the first example with `fixtures/graphics-demo.json` and stop after the
`foreach` loop. Create an empty target folder and copy only `example.dds`
from the donor to start at stock.

## Schema 1

Each document covers one installation generation. The revision is an inventory
identifier. Profile IDs, component IDs and revision use ASCII letters, digits,
hyphens, underscores and periods. IDs are case sensitive. Unknown fields or
schema versions fail validation.

- `generation` identifies the file family. Schema 1 recognizes `titanium`
  with `p99` or `eqemu`, `takp` with `quarm` or `takp`, and `rof2` with
  `eqemu`. These labels indicate asset compatibility for selection.
  Actual client and server support must be checked separately.
- Each profile has an `id`, `server`, `executable` (`native` or `original`),
  required `components` and an optional list named `optional` of user-selectable
  component IDs. Dependencies may also select components indirectly. A profile
  cannot supply an arbitrary executable path.
- Each component has an `id`, an optional display `label` and optional
  `requires` and `overrides` arrays. Give each selectable map pack or skin
  its own component and use the ID in CLI arguments and dependencies.
  Dependencies must form an acyclic graph. Put shared assets in a dependency
  and list each file once. An overriding component must directly require the
  owner it overrides. For example,
  `{"id":"new-maps","requires":["maps"],"overrides":["maps"]}` can replace
  default map entries at the same paths. If two explicitly selected map
  packs or skins request different bytes at one destination, selection
  fails and identifies both choices. Identical shared files are listed once.
  Separate pack directories can contain the same zone filename. Only use
  such a layout with a client that understands those directories.
- Each file specifies `path`, byte `size`, lowercase hexadecimal `sha256`,
  owning `component` and `kind` (`required`, `map` or `skin`). Overrides
  must preserve the original path spelling and kind. Paths use printable
  ASCII, forward slashes, and portable file names without short-name aliases,
  devices, traversal, trailing spaces or trailing periods. The reserved
  `.eq-launcher-` prefix protects staging. Reject case collisions even in
  directory names. Filesystem operations must additionally check links.
- Resolution returns a sorted list of selected files and a sorted list of
  paths excluded by the selection. Excluding a file never authorizes deletion.

## Desktop compatibility

| Files | Server or mode | Launcher support |
| --- | --- | --- |
| Stock Titanium | Local installation | Original eqgame.exe on Windows or Linux with Wine. MA Client offline viewer on x64 Windows and Linux. |
| Titanium with reviewed P99 files | Project 1999 | Original client or MA Client on the platforms above. Proxy routing requires P99 files on managed installs. |
| TAKP | Quarm or TAKP | No verified media or overlay provider. No launcher preset. |
| RoF2 | EQEmu | Separate generation with no verified media or launch contract. No launcher preset. |

The wizard accepts Internet Archive, five local ISOs or five mounted CDs.
For stock Titanium, clear **Include P99 Files**. For a managed P99 install, the
server package must supply nonempty `dsetup.dll` and `spells_us.txt`.
Managed profiles require the Titanium copy of `eqgame.exe`. Play checks
these dependencies by ownership and size for P99. Use Verify files for a
checksum scan. Existing folders without an inventory remain user-selected
local installations. A partial zones and packs list cannot prove readiness.

Schema validation permits compatible inventories for inspection. It cannot
establish server acceptance. See [MA Client releases](../tools/MA_CLIENT_RELEASES.md)
for the current platform and download options.

## P99 package in schema 1

Edit the top-level `p99` object in the signed release manifest. Supply a
numeric `version` of at least 62, `size` in bytes from 1 through 64 MiB,
lowercase hexadecimal `sha256` and the exact `url`. Supported forms are
`https://www.project1999.com/files/P99FilesV{version}.zip` or
`https://drive.usercontent.google.com/download?id=FILE_ID&export=download&confirm=t`.
Without this object the signed file list offers no P99 package.

Include a `disable` array in the object. Use an empty array when every
change is an overlay. List only root-level stock zone files ending in
`.eqg` or `_EnvironmentEmitters.txt` that conflict with this release
and have no ZIP replacement. Setup moves them into `Titanium.stock/`.
The inventory records the backups so scans leave those files disabled.
Changing that set on an existing managed installation requires fresh setup.

## Publisher references in schema 1

Edit a component's optional `publisher` directly in `manifest.json`. Set
`page` to the landing page. Omit both `archives` and `files` for browser-only
sources. An optional profile `label` supplies a short name for the chooser.
This example uses a synthetic ZIP name and digest.

~~~json
{
  "id": "example-skin",
  "publisher": {
    "page": "https://www.eqinterface.com/downloads/fileinfo.php?id=1234",
    "archives": [{
      "url": "https://www.eqinterface.com/example.zip",
      "size": 123,
      "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
      "strip_prefix": "Example Skin",
      "destination": "uifiles/example"
    }]
  }
}
~~~

The signed data release covers these fields through its manifest digest.
The launcher uses approved archives to install missing optional pack files
over HTTPS. The torrent builder ignores these references, so existing repair
layers retain their metadata.

* Use canonical HTTPS URLs without credentials, fragments, explicit ports
  or percent encoding. The only landing page query forms are numeric EQInterface
  /downloads/fileinfo.php?id=N and Project 1999 /forums/showthread.php?t=N.
  Built-in page domains include the EQ Maps, EQInterface, RedGuides and
  Project 1999 www hosts, wiki.project1999.com, github.com and drive.google.com.
  A reviewed top-level *publisher_domains* array may add up to 64 exact
  lowercase public DNS names for landing pages only. Wildcards, IP
  addresses and local hostnames are invalid.
* Each component allows up to 16 distinct archive URLs. The signed manifest
  may point to a direct .zip URL without a query on any public HTTPS host.
  GitHub archives can also use
  https://codeload.github.com/OWNER/REPO/zip/FULL_COMMIT with 40 lowercase
  hex digits. Google Drive ZIPs use the exact download form
  `https://drive.usercontent.google.com/download?id=FILE_ID&export=download&confirm=t`.
  Use a 33-character Drive file ID. For public shares that require a
  resource key, append `&resourcekey=0-KEY` with a 22-character URL-safe
  key. This form also accepts older 28-character IDs. Require a byte size
  from 1 through 8 GiB and a lowercase
  SHA-256 digest for each complete ZIP. Redirects and authentication
  parameters are rejected.
* A graphics publisher can use `files` instead of `archives`. This object
  maps each full `graphics/packs/ID/NAME.s3d` path to a distinct direct
  Drive URL in the same form. Include exactly the pack's signed entries,
  up to 2,048 files of at most 512 MiB each. The signed file inventory
  supplies the expected size and SHA-256 for each download.
* Strip the exact *strip_prefix* folder, using an empty string for the ZIP
  root. Use relative paths with forward slashes and no trailing slash.
  Each *destination* must be an owned `maps/packs/ID`, `graphics/packs/ID`
  or `uifiles/FOLDER` directory. HTTPS repair skips files with more than
  one matching archive. Only files listed for that component qualify. Stock
  UI replacements, executables and settings are excluded.
* Pack downloads reject local and private addresses and redirects. The launcher
  verifies the archive before extraction and checks selected files against
  their manifest sizes and SHA-256 values before installation.
  URL syntax checks alone cannot establish the identity of a publisher.
