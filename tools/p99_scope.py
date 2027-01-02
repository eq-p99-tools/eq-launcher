#!/usr/bin/env python3
"""Generate the unsigned p99_lite fragment for the signed resource index.

Run offline with Python 3.10+ and trusted, quiescent local inputs:
    python -B tools/p99_scope.py --zip EQLite.zip --inventory Titanium.inventory.json

Use the full P99 installation inventory, before any lite filtering. Review the
compact JSON on stdout before merging into resources/index.json. No signing,
game files, archive extraction, command execution or installation changes.
"""
import argparse
import hashlib
import io
import json
import re
import stat
import sys
import zipfile

from build_repair_torrent import DEVICE, local, regular, require, unique

ZIP_SHA256 = "af01da56e718dc85a056f3c8f41a84a470b2a6ef5e114daf92c1f301f840062c"
ZIP_LIMIT = 64 * 1024
TEXT_LIMIT = 128 * 1024
INVENTORY_LIMIT = 8 * 1024 * 1024
COPY = re.compile(r'copy ([A-Za-z0-9_][A-Za-z0-9_.]*) "%eqlite_dir%"')
XCOPY = re.compile(r'xcopy /e ([A-Za-z0-9_]+) "%eqlite_dir%"\\\1\\')


def bounded(path, limit):
    with regular(local(path)) as (stream, meta):
        require(0 < meta.st_size <= limit, "Unexpected input size")
        data = stream.read(limit + 1)
        require(len(data) == meta.st_size, "Input changed during read")
    return data


def rules(raw):
    require(len(raw) <= ZIP_LIMIT and hashlib.sha256(raw).hexdigest() == ZIP_SHA256,
            "Expected the reviewed EQLite ZIP (SHA-256 mismatch)")
    with zipfile.ZipFile(io.BytesIO(raw)) as archive:
        entries = archive.infolist()
        require(len(entries) == 1, "Expected one EQLite script")
        entry = entries[0]
        require(entry.orig_filename == "EQLite.bat" and not entry.flag_bits & 1
                and stat.S_IFMT(entry.external_attr >> 16) in (0, stat.S_IFREG)
                and entry.compress_type in (zipfile.ZIP_STORED, zipfile.ZIP_DEFLATED)
                and 0 < entry.file_size <= TEXT_LIMIT, "Unexpected EQLite member")
        with archive.open(entry) as stream:
            data = stream.read(TEXT_LIMIT + 1)
        require(len(data) == entry.file_size, "Incomplete EQLite text")
    # Only literal file and top-level directory operands from the pinned
    # text participate. Never expand variables, evaluate or shell out.
    files, dirs = set(), set()
    for line in data.decode("ascii").splitlines():
        if match := COPY.fullmatch(line):
            files.add(match[1].lower())
        elif match := XCOPY.fullmatch(line):
            dirs.add(match[1].lower())
        else:
            require(not line.lower().lstrip().startswith(("copy", "xcopy")),
                    "Unexpected EQLite copy rule")
    require(len(files) == 1242 and len(dirs) == 8, "Unexpected EQLite coverage")
    # P99 forum thread 7186, page 15 documents this missing equipment archive.
    files.add("gatesequip.s3d")
    return files, dirs


def stock_paths(doc):
    """Return active stock names only. Patch entries and backups never get indices."""
    require(isinstance(doc, dict) and type(doc.get("schema")) is int and doc["schema"] == 2
            and doc.get("generation") == "titanium" and isinstance(doc.get("files"), list),
            "Expected a full Titanium inventory")
    match = re.fullmatch(r"titanium-(p99-v[1-9][0-9]*)", str(doc.get("revision")))
    require(match, "Expected a patched P99 revision")
    patch = match[1]
    require(doc.get("profiles") == [dict(id="titanium", server="p99", executable="original",
                                         components=["titanium", patch])]
            and doc.get("components") == [{"id": "titanium", "type": "content"},
                                               {"id": patch, "type": "server_layer", "server": "p99",
                                                "version": int(patch[5:]), "ui_files": [f["path"] for f in doc["files"]
                                                if f["component"] == patch and f["path"].lower().startswith("uifiles/")]}],
            "Unexpected P99 profile or components")
    stock, backups, patched, seen = set(), set(), set(), set()
    for f in doc["files"]:
        require(isinstance(f, dict) and set(f) == {"path", "component", "size", "sha256"}
                and f["component"] in ("titanium", patch)
                and type(f["size"]) is int and 0 <= f["size"] < 2**64
                and isinstance(f["sha256"], str) and re.fullmatch("[a-f0-9]{64}", f["sha256"]),
                "Invalid file entry")
        path = f["path"]
        require(isinstance(path, str) and 0 < len(path) <= 4096
                and re.fullmatch(r"[a-zA-Z0-9._ /-]+", path), "Invalid inventory path")
        key = path.lower()
        for part in key.split("/"):
            require(0 < len(part) <= 255 and not part.startswith(".")
                    and not part.endswith((" ", "."))
                    and not DEVICE.fullmatch(part.partition(".")[0].rstrip()),
                    "Invalid inventory component")
        require(key not in seen, "Duplicate inventory path")
        seen.add(key)
        if key.startswith("titanium.stock/"):
            original = key.removeprefix("titanium.stock/").removesuffix(".original")
            require(f["component"] == "titanium" and key.endswith(".original") and original,
                    "Invalid stock backup")
            backups.add(original)
        elif f["component"] == patch:
            patched.add(key)
        else:
            stock.add(key)
    require(len(stock) + len(backups) == 4867 and patched and not stock & backups
            and len(backups - patched) == 5, "Incomplete stock or P99 overlay")
    if patch == "p99-v62":
        require(len(patched) == 1244 and len(stock) == 4518, "Incomplete v62 inventory")
    return sorted(stock)


def fragment(stock, files, dirs):
    # Indices are zero-based and upper bounds exclusive, in lowercase ASCII order.
    intervals = []
    for i, path in enumerate(stock):
        if path in files or path.partition("/")[0] in dirs:
            continue
        if intervals and intervals[-1][1] == i:
            intervals[-1][1] += 1
        else:
            intervals.append([i, i + 1])
    digest = hashlib.sha256(("\n".join(stock) + "\n").encode("ascii")).hexdigest()
    return {"p99_lite": {"stock_paths_sha256": digest, "omit": intervals}}


def generate(archive, inventory):
    files, dirs = rules(bounded(archive, ZIP_LIMIT))
    doc = json.loads(bounded(inventory, INVENTORY_LIMIT).decode("utf-8"), object_pairs_hook=unique)
    return fragment(stock_paths(doc), files, dirs)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--zip", required=True)
    parser.add_argument("--inventory", required=True)
    args = parser.parse_args()
    try:
        result = generate(args.zip, args.inventory)
    except (OSError, ValueError, RecursionError, zipfile.BadZipFile) as error:
        parser.error(str(error))
    sys.stdout.buffer.write((json.dumps(result, separators=(",", ":")) + "\n").encode("ascii"))


if __name__ == "__main__":
    main()
