# Torrent repair and optional seeding

This Rust crate offers a public download path after explicit approval and
a separate private mode restricted to loopback. Tests use disposable directories and
a small independent TCP peer. They exercise selection across shared pieces,
an unsolicited piece request, a peer-exchange referral, cancellation, a live
one-connection cap, pause and resume, stalled peers, cancellation while
serving and invalid input. No game data or credentials are necessary.

The end-to-end test also invokes the offline release builder. Install Python
3 and set `PYTHON` to its executable if it is missing from PATH. From the
launcher checkout, after fetching the locked crates once

```powershell
$env:CARGO_TARGET_DIR = Join-Path (Get-Location) 'target/torrent-engine'
Set-Location experiments/eq-torrent
cargo test --locked --offline
cargo clippy --locked --offline --all-targets -- -D warnings
cargo fmt --check
```

## Launcher metadata

The launcher verifies the [stable data release](https://github.com/eq-p99-tools/eq-launcher-data/tree/main/stable/v1)
and uses its signed catalog pin. An optional build snapshot or a valid cache
can supply the file list offline. Public torrent metadata still comes from
the configured HTTPS directory. Repair fetches the selected layers after
approval. Separate opt-in sharing checks complete layers in catalog order.

## Check a candidate without networking

From this directory run
`cargo run --locked --offline --example check_catalog -- RELEASE_DIR EXPECTED_PIN`
using a local metadata directory and a separately trusted catalog SHA-256.
Use [data release verification](../../tools/DATA_RELEASES.md) to establish the
pin before running this check. The example checks the entire catalog and
the ordered file paths, lengths, SHA-256
metainfo pin, infohash and file count for every layer. Use the Python
publisher's separate seed check to hash the actual payload files.
The default accepts only private torrents (`private=1`) with an optional
HTTPS tracker. Private sessions ignore it. To verify a public release, choose

```
cargo run --locked --offline --example check_catalog -- --public RELEASE_DIR EXPECTED_PIN
```

Every public layer must omit the `private` key and specify one canonical
HTTPS `announce` URL. The checker rejects mixed visibility,
`private=0`, extra discovery fields, malformed URLs and
noncanonical bencoding. Changing visibility changes the infohash and requires
a newly trusted catalog pin. Neither verification mode contacts a tracker.

In Rust, use `Release::verify_public_files` for public catalogs and
`Release::verify_files` for private ones. Neither starts a download.

Downloads and seeding use the `announce` URL in each verified torrent.
The catalog authenticates the entire descriptor, including that URL.
See [tracker changes](../../tools/DATA_RELEASES.md#changing-the-tracker).

## Integration contract

Use `layers::Release::authenticate` with a trusted external SHA-256 pin for
the complete catalog, then pass `release.catalog().available()` to
`eq_install::repair::torrent::preview` for missing files. Use
`preview_with_replacements` only for separately reviewed repairs of damaged
files. After approval call a preparation
method on a synchronous worker with the plan, transfer settings, control
and a callback returning borrowed local metainfo and peers per layer.

- `release.prepare` requires private metadata and fixed IPv4 loopback peers.
- `release.prepare_public` requires public metadata and explicit approval
  for public discovery. Supply `Source { metainfo, peers: &[] }` for normal
  discovery or pass approved IPv4 seed addresses in addition. LAN seeds do
  not disable external discovery. The tracker and public peers can see the
  caller's IP and which layer is requested. Public protocol messages can
  include peer addresses and torrent metadata. No file pieces are uploaded.

The public worker makes one HTTPS announce per nonempty download, with an
eight-second timeout, no redirects and a 64 KiB response limit. It requests
compact IPv4 peers, announces the whole layer size and uses the engine's
fallback port 4240 without opening a peer listener. Compact tracker responses
cannot distinguish the caller from another peer on the same port. The worker
therefore ignores port 4240 in tracker replies only, even for real seeds.
Use a different seed port or supply a trusted peer explicitly. After lookup
the worker sends a best-effort stopped event with a one-second timeout.
An empty or unavailable tracker leaves the caller's optional
peers, memory-only DHT and peer exchange available. Public DHT uses UDP.

All sources must stay in memory until the call returns. The worker checks
every selected torrent before connecting, downloads layers serially, then
checks file hashes with the normal donor preview. Progress includes restored
bytes. Wait for success even after reaching 100%.

Both release APIs checkpoint interrupted downloads under
`.eq-launcher-resume-v1` in the private staging parent. To resume, review and
approve a fresh plan against the current release. Each requested file is
reused only if its size and full SHA-256 still match. An incomplete file or
changed pack file downloads again. A piece shared with a restored file may
still cross the network. A fully restored layer needs no peer connection.
The cache never grants approval to install or share data.

Budget for the full job on restart, even with cached files. The worker moves
completed downloads to a temporary donor on the same volume for final
verification. Interrupting that final handoff may require downloading those
files again. Unselected checkpoints can remain until their next use. With
all launchers closed, the private checkpoint directory may be discarded.

Recheck the approved signed release after transfer and before applying it.
Keep the returned `Verified` alive through `repair::apply(verified.plan(), ...)`.
The worker never applies on its own. Dropping the result discards the stage.
Get a new preview after failure or cancellation because the staging parent
may now exist. Keep the private tree free of concurrent modifications.

## Optional seeding

Call `Release::seed_public` on a separate worker only after confirming the
saved choice for this installation. The worker accepts public metadata with
one HTTPS tracker. It verifies complete layers against the catalog and
checks torrent pieces before serving. A read-only storage backend rechecks
16 KiB blocks against hashes from the initial SHA-256 scan. Changed data
causes an error and stops sharing. The worker never writes to the installation.
The connection limit is split across eligible layers in catalog order. Each
needs at least one connection slot. The listener uses an ephemeral TCP port,
public discovery and best-effort UPnP during approved public seeding.
The worker renews a 60-second TCP lease on compatible routers. Shutdown
stops renewals. Download-only and loopback sessions request no mapping.

## Private single-layer transport

- Call `download` on a synchronous worker, once per layer, with a new, empty,
  trusted, private staging folder on each call. Do not point it at a game
  directory. Keep the tree free from concurrent edits. Never publish partial
  output. Discard the staging tree on error or cancellation.
- First verify an independently trusted SHA-256 pin for the entire metainfo
  and check repair eligibility against the manifest. Pass exact relative
  paths with slash separators and sizes for the missing subset only. Validate
  all staged content against the manifest SHA-256 values before asking the
  normal no-clobber repair process to add files.
- Use private v1 multifile metadata named `eq-repair` with at most one
  HTTPS tracker. Exclude links, web seeds and padding.
  Limit metadata to 16 MiB, 100,000 entries, 32 path
  components, 4096 ASCII path bytes and power-of-two pieces from 16 KiB to
  4 MiB. The release tool produces 256 KiB pieces.
- Progress is in selected bytes. Disk usage is the selected files plus the
  ordinary allocation and directory overhead. Unselected bytes within a
  shared piece stay in memory. Scratch for these incomplete pieces is capped
  at 64 MiB and recycled after verification. This bound excludes engine and
  network buffers. Up to 16 active stage file handles are reused per torrent.
  Transfer size includes whole overlapping pieces and retries.
- Choose 1–1000 concurrent peers and 0–4294 decimal MB/s. Zero rate means
  unlimited. Larger values cannot fit librqbit's u32 and are rejected.
  An idle download with no verified progress times out after 45 seconds.
  Download and seed sessions take the same process-wide lock. Pending TCP
  handshakes can briefly occupy sockets before a peer slot is checked.
- [librqbit 9.1.0](https://docs.rs/crate/librqbit/9.1.0) is Apache-2.0.
  Keep its `disable-upload` feature and runtime flag enabled together for
  every download. Only the seeding session clears the runtime flag.
  Internal trackers and local discovery stay disabled. Download sessions
  disable the inbound peer listener. Opt-in seeding opens an IPv4 listener
  and announces separately over HTTPS. Private mode also disables DHT, peer exchange
  and metadata serving. BitTorrent handshake and control frames are still
  exchanged. The dependency binds an idle UDP tracker-response socket on an
  ephemeral port even when no trackers are configured.

## Engine decision and limits of the tests

| Candidate | Integration and license | Decision |
| --- | --- | --- |
| [librqbit](https://github.com/ikatson/rqbit) | Rust, Apache-2.0 | Use the pinned version. Its separate upload switch, custom storage and in-memory session API let us exercise the wire protocol in the same process as repair. |
| [libtorrent-rasterbar](https://www.libtorrent.org/) | C++, BSD family, callable through a Rust bridge or a separate process | Useful for an independent seed box. Shipping it in the launcher would add a native binding or IPC boundary. Its download-only behavior and storage isolation would need the same tests. |

The comparison covers integration design. Only librqbit runs in this test
suite. Review the actual dependency licenses and notices before distribution.

- The independent TCP peer fails a download test on HAVE, BITFIELD or PIECE
  frames. It requests already verified data during transfer and again after
  an in-memory pause and resume. A fresh test process after interruption
  starts with an empty stage. The peer reads through disconnect and checks for
  idle reconnects. The separate two-layer repair test interrupts a download,
  resumes without contacting the completed layer's peer, and checks that
  editing a checkpoint forces a new download.
- With sharing explicitly enabled, a loopback peer reads verified data.
  Changing a file after unchoke closes the session before any changed block
  can reach the requester. A second peer cannot obtain a slot at a limit
  of one. Cancellation closes
  the existing connection and listener. Shut down the seed worker and wait
  for completion when opting out. Already transmitted or buffered data
  cannot be recalled. Download limits do not cap uploads.
- librqbit's request bucket can burst and rounds the per-byte interval down
  to whole nanoseconds. At 60 MB/s, 16 ns per byte would permit 62.5 MB/s.
  Staging charges the shared process budget for every byte written, including
  discarded piece edges and rewrites. Its test interleaves these writes with
  a second budget user representing HTTP. This bounds application payload
  across participating providers. Allow 25 ms of idle credit plus transport
  buffers, control traffic, dropped packets and protocol overhead on the wire.
  Other processes have separate budgets.

The launcher and engine share the workspace lockfile.
Keep `librqbit-core` pinned with `librqbit` for the
storage callback. Review the larger dependency graph, including AWS-LC via
the engine's TLS and piece-hash features, before shipping.
