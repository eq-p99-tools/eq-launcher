#!/usr/bin/env python3
"""Offline consistency check for an isolated, quiescent release directory.

Run --record only on the trusted, tested build. Retain stdout as exact UTF-8/LF
JSON outside the draft and independently protect its SHA-256. At draft or public
download verification, repeat the expected identity arguments and supply
--provenance FILE --provenance-sha256 PIN. Never derive the expected identity
or pin from the download. This does not authenticate Git history, a runner,
signatures, or attestations. No executable is launched.
"""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import sys

WINDOWS = "x86_64-pc-windows-msvc"
LINUX = "x86_64-unknown-linux-gnu"
MAC = "universal-apple-darwin"
COMPANIONS = ("LICENSE", "SHA256SUMS", "SOURCE_COMMIT", "THIRD-PARTY-NOTICES.md")
NUMBER = r"(?:0|[1-9][0-9]*)"
STABLE = rf"{NUMBER}\.{NUMBER}\.{NUMBER}"
VERSION = rf"{STABLE}(?:-rc\.{NUMBER})?"
# SemVer permits leading zeroes in a prerelease identifier only when it
# contains a non-digit. The signed MA index forbids build metadata.
PRE_ID = rf"(?:{NUMBER}|[0-9]*[A-Za-z-][0-9A-Za-z-]*)"
MA_PREVIEW = rf"{STABLE}-{PRE_ID}(?:\.{PRE_ID})*"
MA_METADATA = "eq-client-release.json"
MA_LATE_SUMS = "SHA256SUMS-macos"
# Canonical --record from eq-client run 50594106727. Pins the complete five-file
# Windows release including its original commit, workflow, size and checksums.
MA_BOOTSTRAP_PIN = "83f944e6534a53e9467e8a8d3a7cdfa8975e9923886c9989d6697d19f35290af"


def require(ok, reason):
    if not ok:
        raise ValueError(reason)


def check_path(path, *, directory=False):
    for part in (*reversed(path.parents), path):
        meta = part.lstat()
        require(not stat.S_ISLNK(meta.st_mode) and
                not getattr(meta, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT,
                f"linked path: {part}")
        if part != path or directory:
            require(stat.S_ISDIR(meta.st_mode), f"expected a directory: {part}")
        else:
            require(stat.S_ISREG(meta.st_mode) and meta.st_nlink == 1 and meta.st_size > 0,
                    f"expected nonempty regular file without hard links: {part}")
    return meta


def check_header(stream, target):
    # Catch a packaging mix-up even during --record. Never execute these files.
    head = stream.read(64)
    if target == WINDOWS:
        offset = int.from_bytes(head[60:64], "little")
        require(head[:2] == b"MZ" and offset >= 64, "invalid DOS header")
        stream.seek(offset)
        pe = stream.read(26)
        flags = int.from_bytes(pe[22:24], "little")
        require(pe[:6] == b"PE\0\0\x64\x86" and pe[24:] == b"\x0b\x02"
                and flags & 2 and not flags & 0x2000, "expected x64 PE32+ executable")
    elif target == MAC:
        require(stream.seek(0, os.SEEK_END) >= 512, "short UDIF disk image")
        stream.seek(-512, os.SEEK_END)
        require(stream.read(4) == b"koly", "expected UDIF disk image")
    else:
        require(len(head) == 64 and head[:7] == b"\x7fELF\x02\x01\x01"
                and head[16:18] in (b"\x02\0", b"\x03\0") and head[18:20] == b"\x3e\0",
                "expected x86-64 ELF executable or PIE")
        if stream.name.endswith(".AppImage"):
            require(head[8:11] == b"AI\x02", "expected a type 2 AppImage")
    stream.seek(0)


def inspect(path, target=None, *, capture=False):
    meta = check_path(path)
    digest = hashlib.sha256()
    data = bytearray()
    with path.open("rb") as stream:
        require(os.path.samestat(meta, os.fstat(stream.fileno())), "file replaced before read")
        if target:
            check_header(stream, target)
        if capture:
            data = stream.read(16385)
            require(len(data) <= 16384, f"oversized metadata: {path.name}")
            digest.update(data)
        else:
            while block := stream.read(1024 * 1024):
                digest.update(block)
        after = check_path(path)
        require(os.path.samestat(meta, after) and meta.st_size == stream.tell() == after.st_size
                and meta.st_mtime_ns == after.st_mtime_ns, f"changed file: {path.name}")
    row = {"name": path.name, "size": meta.st_size, "sha256": digest.hexdigest()}
    if target:
        row["target"] = target
    return row, data


def check_sums(raw, assets, files):
    expected = {r["name"]: r["sha256"] for r in assets + files if r["name"] != "SHA256SUMS"}
    entries = raw.decode("ascii").split("\n")
    require(entries.pop() == "", "SHA256SUMS must end in LF")
    for line in entries:
        digest, _, name = line.partition("  ")
        require(expected.pop(name, None) == digest, f"bad or duplicate checksum: {name!r}")
    require(not any(row["name"] in expected for row in assets), "missing executable checksum")


def ma_layout(args):
    pattern = MA_PREVIEW if args.ma_preview else STABLE
    require(len(args.version) <= 64 and re.fullmatch(pattern, args.version),
            "MA preview requires a prerelease version" if args.ma_preview else
            "MA Client requires a stable version")
    version = tuple(map(int, args.version.partition("-")[0].split(".")))
    require((version > (0, 1, 0) or args.version == "0.1.0") and max(version) < 2**64,
            "unsupported MA Client version")
    prefix = f"eq-client-{args.tag}-"
    binaries = {prefix + WINDOWS + ".exe": WINDOWS}
    companions = ("LICENSE", "THIRD-PARTY-NOTICES.md", "SOURCE_COMMIT")
    if args.version != "0.1.0":
        binaries[prefix + LINUX + ".AppImage"] = LINUX
        companions += (MA_METADATA,)
    # The trusted build declares its targets independently of the channel.
    # Preserve the fixed inventories of the first two stable releases.
    if MAC in args.target and args.version not in ("0.1.0", "0.1.1"):
        binaries[prefix + MAC + ".dmg"] = MAC
    require(set(args.target) == set(binaries.values()), "wrong MA Client target set")
    return binaries, companions + ("SHA256SUMS",)


def mac_package(args, raw, row):
    package = {
        "target": MAC, "triples": ["aarch64-apple-darwin", "x86_64-apple-darwin"],
        "format": "dmg", "name": row["name"], "size": row["size"], "sha256": row["sha256"],
    }
    try:
        exe = json.loads(raw)["assets"][2]["executable"]
        size, digest = exe["size"], exe["sha256"]
    except (KeyError, IndexError, TypeError, ValueError, RecursionError) as exc:
        raise ValueError("invalid Mac executable metadata") from exc
    require(type(size) is int and size > 0 and isinstance(digest, str)
            and re.fullmatch("[0-9a-f]{64}", digest), "invalid Mac executable")
    executable = {"path": "Marginal Advantage.app/Contents/MacOS/eq-client",
                  "size": size, "sha256": digest}
    receipt = {"commit": args.commit, "package": package, "executable": executable}
    expected = (json.dumps(receipt, indent=2) + "\n").encode()
    require(hashlib.sha256(expected).hexdigest() == args.mac_record_sha256,
            "missing or incorrect native Mac receipt digest")
    return {**package, "executable": executable}


def check_ma_metadata(args, raw, assets):
    # Recreate contrib/release_metadata.py's canonical output from measured
    # packages. Unknown fields, duplicate keys and substituted paths all fail.
    packages = []
    for row in assets:
        target, name = row["target"], row["name"]
        if target == MAC:
            packages.append(mac_package(args, raw, row))
            continue
        measured = {"size": row["size"], "sha256": row["sha256"]}
        packages.append({
            "target": target, "triples": [target],
            "format": "exe" if target == WINDOWS else "appimage",
            "name": name, **measured,
            "executable": {"path": name, **measured},
        })
    expected = {
        "schema": 1, "product": "eq-client", "version": args.version, "tag": args.tag,
        "commit": args.commit, "run_id": args.run_id, "assets": packages,
    }
    require(raw == (json.dumps(expected, indent=2) + "\n").encode(),
            "MA Client metadata differs from expected release or measured executables")


def check_late_mac(args, root):
    # The client's late Mac job adds these two after the seven base files, which
    # never mention them. This only shows that the pair belongs together.
    dmg = f"eq-client-{args.tag}-{MAC}.dmg"
    _, sums = inspect(root / MA_LATE_SUMS, capture=True)
    row, _ = inspect(root / dmg, MAC)
    require(row["size"] <= 512 * 1024 * 1024, "oversized MA Client")
    require(sums == f"{row['sha256']}  {dmg}\n".encode(),
            f"{MA_LATE_SUMS} differs from the Mac image")


def snapshot(args):
    require(args.tag == "v" + args.version, "mismatched tag")
    require(re.fullmatch("[0-9a-f]{40}", args.commit), "expected full lowercase commit")
    require(re.fullmatch("[1-9][0-9]*", args.run_id), "invalid run ID")
    require(len(set(args.target)) == len(args.target), "duplicate target")
    if args.product == "eq-client":
        binaries, companions = ma_layout(args)
    else:
        require(not args.ma_preview, "--ma-preview requires --product eq-client")
        require(re.fullmatch(VERSION, args.version), "invalid version")
        require(MAC not in args.target, "unexpected MA disk image target")
        binaries = {f"{args.product}-{args.tag}-{target}" + (".exe" if target == WINDOWS else ""):
                    target for target in sorted(args.target)}
        companions = COMPANIONS
    if MAC not in args.target:
        require(not getattr(args, "mac_record_sha256", None), "unexpected Mac receipt")
    root = args.directory.absolute()
    check_path(root, directory=True)
    names = set(binaries).union(companions)
    present = {p.name for p in root.iterdir()}
    # A trusted build never holds the late Mac pair, so --record refuses it.
    late = (args.product == "eq-client" and MAC not in args.target and not args.record
            and args.version not in ("0.1.0", "0.1.1") and MA_LATE_SUMS in present)
    if late:
        names |= {MA_LATE_SUMS, f"eq-client-{args.tag}-{MAC}.dmg"}
    require(present == names, "unexpected or missing draft assets")
    if late:
        check_late_mac(args, root)
        print("Late Mac files match each other but are not in the build record. "
              "Verify their attestations separately.", file=sys.stderr)

    files = []
    for name in companions:
        row, data = inspect(root / name, capture=name in ("SOURCE_COMMIT", "SHA256SUMS", MA_METADATA))
        files.append(row)
        if name == "SOURCE_COMMIT":
            require(data == (args.commit + "\n").encode(), "SOURCE_COMMIT mismatch")
        if name == "SHA256SUMS":
            sums = data
        if name == MA_METADATA:
            metadata = data
    assets = [inspect(root / name, target)[0] for name, target in binaries.items()]
    if args.product == "eq-client":
        require(all(a["size"] <= 512 * 1024 * 1024 for a in assets), "oversized MA Client")
        expected = "".join(f"{a['sha256']}  {a['name']}\n" for a in assets + files[:-1])
        require(sums == expected.encode(), "MA Client checksums differ from ordered inventory")
        if MA_METADATA in companions:
            check_ma_metadata(args, metadata, assets)
        else:
            # Preserve the byte order of the original --record.
            files.sort(key=lambda row: row["name"])
    else:
        check_sums(sums, assets, files)
    record = {
        "schema": 1, "repository": f"eq-p99-tools/{args.product}",
        "workflow": ".github/workflows/release.yml",
        "tag": args.tag, "version": args.version, "commit": args.commit,
        "run_id": args.run_id, "assets": assets, "files": files,
    }
    raw = (json.dumps(record, sort_keys=True, separators=(",", ":")) + "\n").encode()
    if args.product == "eq-client" and args.version == "0.1.0":
        require(hashlib.sha256(raw).hexdigest() == MA_BOOTSTRAP_PIN,
                "MA Client v0.1.0 differs from the pinned bootstrap")
    return raw


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("directory", type=Path)
    parser.add_argument("--product", choices=("eq-launcher", "eq-client"), default="eq-launcher")
    for option in ("--tag", "--version", "--commit", "--run-id"):
        parser.add_argument(option, required=True)
    parser.add_argument("--target", choices=(WINDOWS, LINUX, MAC), action="append", required=True)
    parser.add_argument("--mac-record-sha256", help="verified native MA installation receipt digest")
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--record", action="store_true", help="emit trusted build record to stdout")
    mode.add_argument("--provenance", type=Path, help="external canonical JSON from --record")
    parser.add_argument("--provenance-sha256")
    parser.add_argument("--ma-index-assets", action="store_true",
                        help="emit unsigned release and assets fields after MA provenance verification")
    parser.add_argument("--ma-preview", action="store_true",
                        help="verify MA prereleases only, for the separate preview index")
    args = parser.parse_args()
    try:
        if args.ma_index_assets:
            require(args.product == "eq-client" and args.provenance is not None,
                    "MA index output requires MA provenance verification")
            require(args.version != "0.1.0", "MA Client v0.1.0 is for historical verification only")
        if args.record:
            require(args.provenance_sha256 is None, "unexpected provenance pin while recording")
            sys.stdout.buffer.write(snapshot(args))
            return
        path = args.provenance.absolute()
        require(not path.is_relative_to(args.directory.absolute()), "provenance must be external")
        row, trusted = inspect(path, capture=True)
        require(row["sha256"] == args.provenance_sha256, "missing or incorrect provenance pin")
        # Exact comparison also rejects duplicates, ambiguous JSON and extra fields.
        require(trusted == snapshot(args), "assets or release identity differ from trusted build")
        if args.ma_index_assets:
            # The current update index installs direct executables only.
            assets = [row for row in json.loads(trusted)["assets"] if row["target"] != MAC]
            fields = {"release": args.version, "assets": assets}
            if args.ma_preview:
                fields["channel"] = "preview"
            print(json.dumps(fields, indent=2))
            return
        print("Draft matches the pinned build record.")
    except (ValueError, OSError) as exc:
        parser.exit(1, f"Release check failed: {exc}\n")


if __name__ == "__main__":
    main()
