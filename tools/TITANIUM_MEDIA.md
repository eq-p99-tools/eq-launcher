# Titanium disc reader checks

Choose a new destination and clear **Include Project 1999 files** for a stock check.
**Internet Archive** retrieves a pinned ZIP over HTTPS. **Local ISOs** reads
all five matching images without mounting them. Select one ISO to find its
siblings or all five together if the set is ambiguous. **Physical CDs** reads one
mounted root at a time. The launcher never runs the vendor installer. The
pins identify a specific media set and do not establish publisher authenticity.

Check that one progress bar covers all five discs, advancing 20% per disc.
For a mounted-disc rehearsal, present disc 1 again when prompted for disc 2.
Expect a retry that preserves the completed first 20%, then supply discs 2–5
in order. The mount path can change.
Repeat with cancellation at the first swap and check the destination stays
absent. For a completed stock install compare every path, size and SHA-256
in `Titanium.inventory.json` against an independent reference. The game
group has 4,867 files totaling 3,777,223,461 bytes before optional updates.

## Internet Archive recovery

Retry with **Internet Archive** and the same parent folder. Review shows
the saved amount and an estimated remainder. To release the space instead,
choose **Discard the saved ZIP instead of installing** and confirm. The
launcher never removes a user-selected ZIP or disc image.

During transfer the launcher keeps `.eq-launcher-titanium-download` in
the selected parent. A cancellation or network error saves the downloaded
prefix. A forced exit can lose the last 8 MiB. Setup verifies that prefix
before a range request, checks any saved strong ETag or Last-Modified
validator, and starts over if the source changes or refuses ranges.
A complete transfer still has to match the built-in ZIP hash and all five
ISO hashes. The checkpoint cannot authorize media or change the source URL.
Setup moves the completed ZIP into private staging and removes it after
verifying the ISOs. If the checkpoint metadata itself is unreadable,
close setup and move the cache directory aside before retrying.

## Offline tests

`cargo test --locked --offline -p eq-install --lib titanium::fetch`
uses synthetic responses and private scratch folders. It covers retries,
cancellation, resume, invalid ranges, damaged prefixes and cleanup.

Run `cargo test --locked --offline -p eq-install --lib titanium::discs` after
fetching the locked dependencies. These tests generate small fixtures in
temporary directories. They require no disc images, game client, network,
mount tools or installer.

The [cross-disc tests](../crates/eq-install/src/titanium/discs/spanned.rs)
build two minimal ISO9660 images in memory. The first has an InstallShield
v7 header and the end of a cabinet volume. The second has its continuation.
A compressed record appears in descriptor slot 1 after a skipped slot.
The tests use the launcher's ISO staging function, the actual InstallShield
parser and decoder, and the launcher's streaming fingerprint function.

- Split the stream inside its two-byte MSZIP length or inside the compressed
  data. Require identical output and SHA-256 in both cases.
- Refuse a missing, truncated, misidentified or corrupted continuation.
  Failed extraction must leave no output file.
- Check the allowed cabinet names, uniqueness and lengths. Confirm the source
  images are unchanged and unlisted entries stay out of staging.
- Keep the production five-disc qualification checks in force. The miniature
  header must fail the production group-size check.

The [mounted-disc tests](../crates/eq-install/src/titanium/discs/physical/tests.rs)
cover swap retries, split records, linked entries and cancellation. This
reader verifies each required header or cabinet before use and rechecks
1 MiB blocks during extraction. It releases media handles between discs.

These tests cover reader behavior. A release review separately needs a
qualified media set, independent path and byte checks, and comparison with
a known clean installation. Record observed setup prompts and any patch
state separately. Presence of a license file in a cabinet cannot establish
which prompt appeared during setup.

## Dependency review

The locked ISO parser is `iso9660 0.1.1` (MIT OR Apache-2.0), the InstallShield
reader is `cabriolet 0.1.6` (MIT OR Apache-2.0), and ZIP handling uses
`zip 4.6.1` (MIT). The ISO adapter
requires complete 2,048-byte sectors. The cabinet reader locates sibling
volumes by filename, checks nonempty v7 records against embedded digests,
and buffers one decoded record at a time. The launcher checks input digests,
limits descriptor counts and sizes, and stages output in private temporary
files. Keep the locked dependency review and [release notices](../.github/RELEASE.md)
current when updating these readers.
