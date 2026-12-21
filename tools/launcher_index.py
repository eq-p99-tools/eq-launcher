#!/usr/bin/env python3
"""Create an unsigned launcher index for offline review and signing.

First verify the GitHub attestations against the expected source commit, tag
and release workflow. Supply the verified universal eq-launcher executable
from that same DMG, or pass --no-macos for a Windows and Linux release.
Keep all inputs quiescent. This tool neither authenticates
the release nor mounts, executes, signs or publishes anything.
"""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import struct
import sys
import time
import zipfile
import zlib

LIMIT = 512 * 1024 * 1024
U64 = (1 << 64) - 1
SUFFIXES = ("windows-x64.zip", "linux-x64.AppImage", "macos-universal.dmg")
EXE = "eq-launcher.exe"


def require(condition, message):
    if not condition:
        raise ValueError(message)


def validate_identity(args):
    require(re.fullmatch("[0-9a-f]{40}", args.commit), "expected full lowercase commit")
    require(re.fullmatch("[1-9][0-9]{0,19}", args.version) and int(args.version) <= U64,
            "expected a positive u64 index version")
    core, sep, pre = args.release.partition("-")
    parts = core.split(".")
    require(len(args.release) <= 64 and len(parts) == 3 and all(
        re.fullmatch("0|[1-9][0-9]*", p) and int(p) <= U64 for p in parts),
        "expected bare SemVer without build metadata")
    if sep:
        require(args.channel == "preview" and all(
            re.fullmatch("[a-zA-Z0-9-]+", p) and not (p.isdigit() and len(p) > 1 and p[0] == "0")
            for p in pre.split(".")), "invalid prerelease or channel")


def check_file(path, limit=LIMIT):
    meta = path.lstat()
    require(stat.S_ISREG(meta.st_mode) and meta.st_nlink == 1
            and not getattr(meta, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT
            and 0 < meta.st_size <= limit, f"invalid file or size: {path.name}")
    return meta


def digest(stream):
    stream.seek(0)
    hashed = hashlib.sha256()
    for block in iter(lambda: stream.read(1024 * 1024), b""):
        hashed.update(block)
    return hashed.hexdigest()


def windows_digest(stream):
    # Match the updater's single-volume, single-entry ZIP32 policy.
    stream.seek(-22, os.SEEK_END)
    tail = stream.read(22)
    require(tail[:12] == b"PK\x05\x06\0\0\0\0\x01\0\x01\0" and tail[20:] == b"\0\0",
            "unexpected ZIP layout")
    with zipfile.ZipFile(stream) as archive:
        require(archive.namelist() == [EXE], "unexpected ZIP contents")
        member = archive.getinfo(EXE)
        require(member.orig_filename == EXE and member.header_offset == 0
                and 0 < member.file_size <= LIMIT
                and member.compress_type in (zipfile.ZIP_STORED, zipfile.ZIP_DEFLATED)
                and not member.flag_bits & 1
                and stat.S_IFMT(member.external_attr >> 16) in (0, stat.S_IFREG),
                "invalid ZIP member")
        with archive.open(EXE) as exe:
            dos = exe.read(64)
            offset = int.from_bytes(dos[60:64], "little")
            require(dos.startswith(b"MZ") and 64 <= offset <= 1024 * 1024, "invalid DOS header")
            exe.seek(offset)
            pe = exe.read(26)
            flags = int.from_bytes(pe[22:24], "little")
            require(pe[:6] == b"PE\0\0\x64\x86" and pe[24:] == b"\x0b\x02"
                    and flags & 2 and not flags & 0x2000, "expected Windows x64 executable")
            return digest(exe)


def mac_digest(path):
    meta = check_file(path)
    with path.open("rb") as binary:
        require(os.path.samestat(meta, os.fstat(binary.fileno())), "Mac executable changed")
        magic, count = struct.unpack(">II", binary.read(8))
        require(magic in (0xCAFEBABE, 0xCAFEBABF) and count == 2, "expected universal Mac executable")
        fmt = ">IIIII" if magic == 0xCAFEBABE else ">IIQQII"
        slices = [struct.unpack(fmt, binary.read(struct.calcsize(fmt))) for _ in range(count)]
        require({row[0] for row in slices} == {0x01000007, 0x0100000C}, "wrong Mac architectures")
        for cpu, _, offset, size, *_ in slices:
            require(size >= 32 and offset + size <= meta.st_size, "invalid Mach-O slice")
            binary.seek(offset)
            header = struct.unpack("<IIII", binary.read(16))
            require(header[:2] == (0xFEEDFACF, cpu) and header[3] == 2, "invalid Mach-O executable")
        return digest(binary)


def build(args):
    validate_identity(args)
    suffixes = SUFFIXES[:2] if args.no_macos else SUFFIXES
    names = [f"eq-launcher-v{args.release}-{suffix}" for suffix in suffixes]
    root = args.directory
    require({p.name for p in root.iterdir()} == {*names, "SHA256SUMS", "SOURCE_COMMIT"},
            "unexpected or missing assets")
    commit = (args.commit + "\n").encode("ascii")
    check_file(root / "SOURCE_COMMIT", 41)
    require((root / "SOURCE_COMMIT").read_bytes() == commit, "wrong SOURCE_COMMIT")
    check_file(root / "SHA256SUMS", 2048)
    sums = (root / "SHA256SUMS").read_bytes()
    assets = []
    for name in names:
        path = root / name
        meta = check_file(path)
        with path.open("rb") as stream:
            require(os.path.samestat(meta, os.fstat(stream.fileno())), "asset changed")
            outer = digest(stream)
            stream.seek(0)
            if name.endswith(".zip"):
                inner = windows_digest(stream)
            elif name.endswith(".AppImage"):
                head = stream.read(64)
                require(head[:7] == b"\x7fELF\x02\x01\x01" and head[8:11] == b"AI\x02"
                        and head[16:18] in (b"\x02\0", b"\x03\0") and head[18:20] == b"\x3e\0",
                        "expected Linux x64 type 2 AppImage")
                inner = outer
            else:
                stream.seek(-512, os.SEEK_END)
                require(stream.read(4) == b"koly", "expected UDIF disk image")
                inner = mac_digest(args.mac_executable)
        assets.append(dict(name=name, size=meta.st_size, sha256=outer, executable_sha256=inner))

    # Match release-workflows/release.py byte for byte, including order and LF.
    expected = "".join(f"{a['sha256']}  {a['name']}\n" for a in assets).encode("ascii")
    require(sums == expected, "wrong SHA256SUMS")
    issued = int(time.time()) - 300
    return dict(schema=1, version=int(args.version), key_id="launcher-2026-12", channel=args.channel,
                issued_at=issued, expires_at=issued + 30 * 86400, release=args.release,
                commit=args.commit, assets=assets)


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("directory", type=Path)
    parser.add_argument("--channel", required=True, choices=("stable", "preview"))
    for name in ("--release", "--version", "--commit"):
        parser.add_argument(name, required=True)
    mac = parser.add_mutually_exclusive_group(required=True)
    mac.add_argument("--mac-executable", type=Path)
    mac.add_argument("--no-macos", action="store_true",
                     help="require exactly the Windows and Linux packages")
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    try:
        raw = (json.dumps(build(args), separators=(",", ":")) + "\n").encode("ascii")
        with args.output.open("xb") as out:
            out.write(raw)
    except (ValueError, OSError, EOFError, RuntimeError, struct.error, zipfile.BadZipFile,
            zlib.error) as error:
        sys.exit(f"Launcher index failed: {error}")


if __name__ == "__main__":
    main()
