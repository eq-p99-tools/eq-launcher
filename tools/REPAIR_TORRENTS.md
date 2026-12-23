# Repair torrent layers

Build and check offline with Python 3.10 or newer. Use a trusted, idle local
tree containing only approved assets you have permission to distribute.
Keep seed data and signing keys private. The separate
[stable data repository](https://github.com/eq-p99-tools/eq-launcher-data/tree/main/stable/v1)
holds the signed index, manifest, catalog and individual torrent files.
Follow [data release checks](DATA_RELEASES.md) before publishing metadata.
The tools below run locally and publish nothing.

## Build an immutable release

Start with the [synthetic donor](../fixtures/README.md). For this example,
place the donor files under `/seed/eq-repair/`. Each demo file contains
its own relative ASCII path with forward slashes and no newline.

```sh
python -B tools/build_repair_torrent.py --manifest fixtures/demo.json \
  --source /seed/eq-repair --layers tools/demo-repair-layers.json \
  --output /private/release-1
```

Each layer has a stable lowercase ID, an independent version string and an
explicit list of exact manifest paths. IDs may contain digits, hyphens and
underscores and must start with a letter or digit. A path belongs to one
layer. Resolve conflicting owners in the release manifest first. The builder
checks each selected file's size and SHA-256. Omit personal files and settings.
The builder warns about names that might contain private data, including
unfamiliar root text files. Review those files before signing. A legitimate
skin may include `player_window.tga` under any pack name. Reserved settings,
credentials, logs, executables and unsafe paths are still rejected. Only
data files matching the authenticated catalog path, size and SHA-256 are
eligible for seeding.

Use a fresh output directory each time. Bump only changed layer versions.
Each `<id>.torrent` contains only that layer's files. The name inside each
torrent stays `eq-repair`. Independent layers retain identical torrent bytes
and infohashes across global revision changes with the same discovery mode
and tracker URL.
The v1 torrents have 256 KiB pieces and no web seeds. By default they are
private and trackerless.

The synthetic example covers base, Luclin, Brewall's, Good's, DuxaUI,
Rustle, Rustle 4K, EQ Classic HD and Highres 4X HD. The `rustle` and
`rustle4k` layers have separate UI folders and can be installed together
or updated independently. Only the alternate graphics tree goes into each
graphics pack. Keep stock originals and backups separate.

### Configure the tracker

When building layers, pass `--tracker URL` to embed a direct HTTPS announce
address in each torrent. The launcher reads the address from the verified
descriptor for that layer. Do not put the address in the manifest.

Use a lowercase DNS host with at least two labels and a nonempty path.
The URL can contain up to 2,048 ASCII characters. Each path segment may
contain letters, digits, periods, underscores, hyphens and tildes. Avoid
empty segments, `.`, `..`, trailing slashes and percent escapes. Credentials,
ports, queries, fragments, IP literals and local hostnames are rejected.
The endpoint must work without redirects. Neither tool makes a network call.

Omitting `--tracker` produces trackerless private torrents. The announce URL sits
outside the info dictionary. Changing it preserves swarm infohashes but
changes torrent hashes and the catalog pin. Rebuild the descriptors and
catalog together, then sign the updated metadata before publishing.

### Public peer discovery

For approved public distribution, use `--public` for both commands and
provide the tracker URL only to the builder. Replace the example address.

```sh
python -B tools/build_repair_torrent.py --manifest fixtures/demo.json \
  --source /seed/eq-repair --layers tools/demo-repair-layers.json \
  --output /private/release-public --public --tracker https://tracker.example.org/announce
python -B tools/build_repair_torrent.py --source /seed/eq-repair \
  --verify /private/release-public --pin "$TRUSTED_PUBLIC_CATALOG_SHA256" \
  --public
```

Each public torrent has one HTTPS announce URL, has no
`announce-list` and omits `info.private` entirely. Compatible clients can
use DHT and peer exchange when enabled. These peers can find one another
without consulting the tracker, so its allowlist cannot restrict discovery.
Switching from private to public changes every affected infohash, torrent
SHA-256 and the catalog pin. Keep the previous release separate. Update the
tracker allowlist and trusted pin for the new release before rollout.

`catalog.json` records each version, filename, SHA-256, v1 infohash and full
manifest entries. For stable releases use the catalog pin from the verified
signed index. The adjacent checksum file is only a local convenience.
The legacy `--allowlist` option builds one flat torrent without a catalog.

## Check a seed box

The example shows a subset of the seed tree. Keep metadata outside it.

```text
/seed/eq-repair/core.dat
/seed/eq-repair/maps/demo.txt
/seed/eq-repair/uifiles/demo-rustle/demo.xml
/seed/eq-repair/uifiles/demo-rustle-4k/demo.xml
/private/release-1/catalog.json
/private/release-1/base.torrent
/private/release-1/brewalls.torrent
/private/release-1/rustle.torrent
/private/release-1/rustle4k.torrent
```

With the client stopped, run the following using the independently trusted
catalog pin. Supply the full 64 hex characters.

```sh
python -B tools/build_repair_torrent.py --verify /private/release-1 \
  --pin "$TRUSTED_CATALOG_SHA256" --source /seed/eq-repair
```

For a public release add `--public`.
The read-only verifier checks the catalog pin and each descriptor's SHA-256
before reading its embedded announce URL. Different layers may have different
valid tracker URLs. Verification needs no manifest or external tracker setting.
It recomputes the listed file hashes and pieces, regenerates every torrent
byte for byte and checks the catalog. It ignores unlisted files. Stop if any
check fails. A successful check starts no client and publishes nothing.

For a manual client check, load the verified torrents paused. Use the same
save directory `/seed` for all and preserve the torrent's `eq-repair` root.
Confirm the resulting paths match the files above and force a local recheck.
Each layer must reach 100% before enabling any seeding. Peer provisioning and
the decision to start uploads remain separate manual steps. When replacing
private torrents, stop the old client jobs first and keep the seed files.
Load the new public torrents paused, check DHT and peer exchange settings,
then recheck as above before starting the new jobs.
