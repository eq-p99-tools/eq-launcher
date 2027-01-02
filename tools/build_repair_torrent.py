"""Build and verify BitTorrent v1 repair layers offline (Python 3.10+).

See tools/REPAIR_TORRENTS.md for the layout and synthetic example. Use trusted,
quiescent local directories. This tool never announces, seeds or uploads.
"""
import argparse
import hashlib
import json
import os
import re
import stat
import tempfile
import shutil
import warnings
from contextlib import contextmanager
from pathlib import Path

NAME = b"eq-repair"
TORRENT = "eq-repair.torrent"
PIECE = 256 * 1024
LIMIT = 16 * 1024 * 1024
ASSETS = set("s3d eqg wld dat dds tga bmp png jpg wav mp3 xmi eff lit zon ter mod lay emt".split())
RESERVED = {"account", "accounts", "config", "credential", "credentials", "eqclient",
            "eqhost", "eqhosts", "eqlog", "password", "passwords", "setting", "settings"}
PRIVATE = re.compile(
    r"^(?:accounts?|backups?|cache|characters?|config|credentials?|eqclient|eqhost|"
    r"eqlog|launcher|logs?|passwords?|players?|private|profiles?|saved|screenshots?|"
    r"settings?|userdata|users?)(?:[._ -]|$)"
)
DEVICE = re.compile(r"con|prn|aux|nul|conin\$|conout\$|(?:com|lpt)[0-9]")


def require(condition, message):
    if not condition:
        raise ValueError(message)


def tracker_url(value):
    """Validate the literal URL without normalization, DNS or redirects."""
    require(isinstance(value, str) and value.isascii() and len(value) <= 2048
            and value.startswith("https://"), "Expected a canonical HTTPS tracker URL")
    host, _, path = value.removeprefix("https://").partition("/")
    labels = host.split(".")
    require(len(host) <= 253 and len(labels) >= 2 and re.fullmatch("[a-z]{2,63}", labels[-1])
            and all(re.fullmatch("[a-z0-9-]{1,63}", label)
                    and not label.startswith("-") and not label.endswith("-") for label in labels)
            and not ("." + host).endswith((".localhost", ".local", ".internal", ".home",
                                           ".lan", ".home.arpa", ".invalid")),
            "Expected a nonlocal DNS tracker host")
    require(all(re.fullmatch(r"[A-Za-z0-9._~-]+", part) and part not in (".", "..")
                for part in path.split("/")), "Invalid tracker path")
    return value


def embedded_tracker(data):
    # Only read the leading byte string. Full regeneration below checks the
    # entire canonical dictionary, including the absence of other trackers.
    prefix = re.match(rb"d8:announce([1-9][0-9]{0,3}):", data)
    require(prefix, "Missing or invalid tracker announce")
    start = prefix.end()
    end = start + int(prefix[1])
    require(end <= len(data) and data.startswith(b"4:info", end), "Invalid announce length")
    return tracker_url(data[start:end].decode("ascii"))


def local(path):
    path = Path(path)
    require(".." not in path.parts, "Parent references are not supported")
    if os.name == "nt":
        require(not path.drive.startswith("\\"), "Use a local drive")
        require(all(":" not in part for part in path.parts if part != path.anchor),
                "File streams are not supported")
    return path.absolute()


def directory(path):
    for part in (*reversed(path.parents), path):
        meta = part.lstat()
        require(stat.S_ISDIR(meta.st_mode) and not redirected(meta), "Unsafe directory")


def redirected(meta):
    return bool(getattr(meta, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT)


@contextmanager
def regular(path):
    directory(path.parent)
    meta = path.lstat()
    require(stat.S_ISREG(meta.st_mode) and not redirected(meta) and meta.st_nlink == 1,
            f"Expected an unlinked regular file: {path}")
    with path.open("rb") as stream:
        require(os.path.samestat(meta, os.fstat(stream.fileno())), "Input changed while opening")
        yield stream, meta
        after = path.lstat()
        require(os.path.samestat(meta, after) and meta.st_mtime_ns == after.st_mtime_ns
                and meta.st_size == after.st_size, "Input changed while reading")


def unique(pairs):
    result = dict(pairs)
    require(len(result) == len(pairs), "Duplicate JSON key")
    return result


def read_bytes(path):
    with regular(local(path)) as (stream, meta):
        require(meta.st_size <= LIMIT, "Input exceeds 16 MiB")
        data = stream.read(LIMIT + 1)
        require(len(data) == meta.st_size, "Input changed")
    return data


def read_json(path):
    return json.loads(read_bytes(path).decode("utf-8"), object_pairs_hook=unique)


def safe_path(path):
    require(isinstance(path, str) and path.isascii() and len(path) <= 4096
            and path.count("/") < 32, "Expected a short portable ASCII path")
    lower = path.lower()
    parts = lower.split("/")
    for part in parts:
        stem = part.partition(".")[0].rstrip(" ")
        require(0 < len(part) <= 255 and not part.startswith(".")
                and not part.endswith((" ", ".")) and not DEVICE.fullmatch(stem)
                and all(" " <= c <= "~" and c not in '<>:"\\|?*~' for c in part),
                f"Unsafe asset path: {path!r}")
        require(stem not in RESERVED
                and part not in {"logs", "screenshots", "userdata", "titanium.stock"},
                "Reserved path refused")
    require(lower != "login-servers.txt" and not (lower.startswith("eqlog_")
                                                 and lower.endswith(".txt")),
            "Reserved path refused")
    suffix = Path(lower).suffix[1:]
    if parts[0] == "maps":
        named = (len(parts) == 4 and parts[1] == "packs"
                 and re.fullmatch(r"[a-z0-9][a-z0-9_.-]*", parts[2]))
        require((len(parts) == 2 or named)
                and re.fullmatch(r"[a-z0-9][a-z0-9_]*\.txt", parts[-1]), "Invalid map asset")
        return "map"
    if parts[0] == "uifiles":
        require(len(parts) >= 3 and suffix in {"xml", "dds", "png", "bmp", "tga", "jpg"},
                "Invalid UI skin asset")
        return "skin"
    if parts[0] == "graphics":
        require(len(parts) >= 4 and parts[1] == "packs"
                and re.fullmatch(r"[a-z0-9][a-z0-9_.-]*", parts[2])
                and suffix in {"dds", "png", "bmp", "s3d"}, "Invalid graphics pack asset")
        return "skin"
    require(suffix in ASSETS or (suffix == "txt" and len(parts) == 1), f"Unsupported asset: {path}")
    return "required"


def select(doc, paths):
    require(isinstance(doc, dict) and type(doc.get("schema")) is int and doc["schema"] == 2
            and isinstance(doc.get("files"), list) and isinstance(doc.get("components"), list),
            "Expected a schema 2 manifest")
    owners = set()
    for component in doc["components"]:
        name = component.get("id") if isinstance(component, dict) else None
        require(isinstance(name, str) and re.fullmatch(r"[a-zA-Z0-9_.-]+", name)
                and name not in owners, "Invalid or duplicate component")
        owners.add(name)
    require(isinstance(paths, list) and paths, "Provide a nonempty array of exact paths")
    wanted = {}
    dirs = {}
    for path in paths:
        kind = safe_path(path)
        key = path.lower()
        # A name alone cannot distinguish player_window.tga from private data.
        # Flag possible mistakes for review before signing the exact inventory.
        if (any(PRIVATE.match(part) for part in key.split("/"))
                or (kind == "required" and key.endswith(".txt")
                    and not key.endswith(("_chr.txt", "_assets.txt", "_environmentemitters.txt")))):
            warnings.warn(f"Review this asset for private information before signing: {path}",
                          stacklevel=2)
        require(key not in wanted, "Duplicate or case-aliased path")
        wanted[key] = (path, kind)
        for i, char in enumerate(path):
            if char == "/":
                prefix = path[:i]
                require(dirs.setdefault(prefix.lower(), prefix) == prefix, "Directory case collision")
    require(not dirs.keys() & wanted.keys(), "Asset is also a directory")
    files = {}
    for entry in doc["files"]:
        require(isinstance(entry, dict) and set(entry) == {"path", "component", "size", "sha256"}
                and isinstance(entry["path"], str), "Invalid manifest file entry")
        path = entry["path"]
        if path.lower() not in wanted:
            continue
        require(wanted[path.lower()][0] == path and path not in files,
                f"Ambiguous asset or incorrect kind: {path}")
        require(isinstance(entry["component"], str) and entry["component"] in owners,
                f"Unknown asset owner: {path}")
        require(type(entry["size"]) is int and 0 <= entry["size"] < 2**64
                and isinstance(entry["sha256"], str) and re.fullmatch(r"[a-f0-9]{64}", entry["sha256"]),
                f"Invalid size or SHA-256: {path}")
        files[path] = entry
    require(len(files) == len(wanted), "Missing allowlisted path in manifest")
    return [files[path] for path in sorted(files)]


def encode(value):
    """Canonical bencoding for the small set of types used here."""
    if isinstance(value, bytes):
        return str(len(value)).encode() + b":" + value
    if type(value) is int:
        return b"i%d" % value + b"e"
    if isinstance(value, list):
        return b"l" + b"".join(map(encode, value)) + b"e"
    if isinstance(value, dict):
        return b"d" + b"".join(encode(k) + encode(value[k]) for k in sorted(value)) + b"e"
    raise TypeError("Unexpected metainfo type")


def pieces(root, files):
    # BitTorrent v1 hashes a single concatenated stream, including pieces
    # spanning several files. SHA-256 verifies each complete input separately.
    piece = hashlib.sha1(usedforsecurity=False)
    used = 0
    hashes = bytearray()
    for entry in files:
        path = root / entry["path"]
        if os.name == "nt":
            current = root
            for part in entry["path"].split("/"):
                current /= part
                meta = current.lstat()
                require(not redirected(meta) and not meta.st_file_attributes &
                        (stat.FILE_ATTRIBUTE_HIDDEN | stat.FILE_ATTRIBUTE_SYSTEM),
                        "Hidden, redirected or system asset refused")
        digest = hashlib.sha256()
        with regular(path) as (stream, meta):
            remaining = entry["size"]
            require(meta.st_size == remaining, f"Wrong size: {entry['path']}")
            while remaining:
                block = stream.read(min(PIECE - used, remaining))
                require(block, "Unexpected end of asset")
                digest.update(block)
                piece.update(block)
                remaining -= len(block)
                used += len(block)
                if used == PIECE:
                    hashes.extend(piece.digest())
                    piece = hashlib.sha1(usedforsecurity=False)
                    used = 0
            require(not stream.read(1) and digest.hexdigest() == entry["sha256"],
                    f"SHA-256 mismatch: {entry['path']}")
    if used:
        hashes.extend(piece.digest())
    return bytes(hashes)


def locations(source, output):
    root, destination = local(source), local(output)
    directory(root)
    directory(destination.parent)
    require(not destination.is_relative_to(root), "Keep release outputs outside the source")
    require(not os.path.lexists(destination), "Choose a new output directory")
    return root, destination


def metainfo(root, files, tracker=None, *, public=False):
    require(not public or tracker, "--public requires --tracker")
    total = sum(f["size"] for f in files)
    count = (total + PIECE - 1) // PIECE
    require(0 < count <= LIMIT // 20, "Empty or oversized torrent")
    info = {
        b"name": NAME,
        b"piece length": PIECE,
        b"files": [{b"length": f["size"], b"path": f["path"].encode("ascii").split(b"/")}
                   for f in files],
        b"pieces": b"",
    }
    if not public:
        info[b"private"] = 1
    metadata = {b"info": info}
    if tracker is not None:
        metadata[b"announce"] = tracker_url(tracker).encode("ascii")
    require(len(encode(metadata)) + count * 20 + len(str(count * 20)) - 1 <= LIMIT,
            "Metainfo exceeds 16 MiB")
    info[b"pieces"] = pieces(root, files)
    require(len(info[b"pieces"]) == count * 20, "Piece count mismatch")
    return encode(metadata), hashlib.sha1(encode(info), usedforsecurity=False).hexdigest()


def write_pinned(destination, name, data):
    pin = hashlib.sha256(data).hexdigest()
    with (destination / name).open("xb") as stream:
        stream.write(data)
    with (destination / (name + ".sha256")).open("xb") as stream:
        stream.write(f"{pin}  {name}\n".encode("ascii"))
    return pin


def build(manifest, source, allowlist, output):
    """Single-layer compatibility mode for an existing flat allowlist."""
    root, destination = locations(source, output)
    files = select(read_json(manifest), read_json(allowlist))
    data, _ = metainfo(root, files)
    destination.mkdir(mode=0o700)
    return write_pinned(destination, TORRENT, data)


def layers_from(doc, spec):
    require(isinstance(spec, dict) and set(spec) == {"schema", "layers"}
            and type(spec["schema"]) is int and spec["schema"] == 1
            and isinstance(spec["layers"], list) and 1 <= len(spec["layers"]) <= 256,
            "Expected a schema 1 layer list")
    layers = {}
    paths = []
    for layer in spec["layers"]:
        require(isinstance(layer, dict) and set(layer) == {"id", "version", "files"},
                "Invalid layer fields")
        name, version = layer["id"], layer["version"]
        require(isinstance(name, str) and re.fullmatch(r"[a-z0-9][a-z0-9_-]{0,63}", name)
                and not DEVICE.fullmatch(name) and name not in layers, "Invalid or duplicate layer ID")
        require(isinstance(version, str) and re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,63}", version),
                "Invalid layer version")
        require(isinstance(layer["files"], list) and layer["files"], "Empty layer")
        layers[name] = layer
        paths.extend(layer["files"])
    # One pass over the whole allowlist catches overlap and aliases across layers.
    index = {entry["path"]: entry for entry in select(doc, paths)}
    for name, layer in sorted(layers.items()):
        yield name, layer["version"], [index[path] for path in sorted(layer["files"])]


def layer_data(root, name, version, files, announce, public):
    # The endpoint is outside info. Only a change of privacy mode or content
    # changes the swarm identity.
    data, infohash = metainfo(root, files, announce, public=public)
    return data, {
        "id": name, "version": version, "torrent": name + ".torrent", "files": files,
        "sha256": hashlib.sha256(data).hexdigest(), "infohash": infohash,
    }


def generate(root, doc, spec, stage=None, *, tracker=None, public=False):
    catalog = {"schema": 2, "layers": []}
    for name, version, files in layers_from(doc, spec):
        data, layer = layer_data(root, name, version, files, tracker, public)
        catalog["layers"].append(layer)
        if stage is not None:
            with (stage / layer["torrent"]).open("xb") as stream:
                stream.write(data)
    return catalog


def build_layers(manifest, source, layers, output, *, tracker=None, public=False):
    root, destination = locations(source, output)
    # Bound memory to one layer at a time. Never publish a catalog for a
    # partial release. Exclusive creation prevents overwriting older outputs.
    with tempfile.TemporaryDirectory(dir=destination.parent) as tmp:
        stage = Path(tmp)
        catalog = generate(root, read_json(manifest), read_json(layers), stage,
                           tracker=tracker, public=public)
        encoded = (json.dumps(catalog, sort_keys=True, separators=(",", ":")) + "\n").encode()
        require(len(encoded) <= LIMIT, "Catalog exceeds 16 MiB")
        destination.mkdir(mode=0o700)
        for layer in catalog["layers"]:
            filename = layer["torrent"]
            with (stage / filename).open("rb") as src, (destination / filename).open("xb") as dst:
                shutil.copyfileobj(src, dst)
        return write_pinned(destination, "catalog.json", encoded)


def verify_release(source, release, pin, *, public=False):
    root, release = local(source), local(release)
    require(root.name == NAME.decode(), "Point --source to the seed directory named eq-repair")
    directory(root)
    directory(release)
    raw = read_bytes(release / "catalog.json")
    require(hashlib.sha256(raw).hexdigest() == pin, "Catalog SHA-256 mismatch")
    catalog = json.loads(raw.decode("utf-8"), object_pairs_hook=unique)
    require(isinstance(catalog, dict) and set(catalog) == {"schema", "layers"}
            and isinstance(catalog["layers"], list),
            "Invalid release catalog")
    # Reuse selection validation without depending on the author's manifest.
    require(catalog["schema"] == 2, "Expected a schema 2 catalog")
    spec = {"schema": 1, "layers": []}
    files = []
    for layer in catalog["layers"]:
        require(isinstance(layer, dict) and isinstance(layer.get("files"), list)
                and all(isinstance(f, dict) and isinstance(f.get("component"), str)
                        for f in layer["files"]), "Invalid release membership")
        files.extend(layer["files"])
        spec["layers"].append({"id": layer.get("id"), "version": layer.get("version"),
                               "files": [f.get("path") for f in layer["files"]]})
    doc = {"schema": 2, "files": files,
           "components": [{"id": owner} for owner in {f["component"] for f in files}]}
    for (name, version, entries), layer in zip(layers_from(doc, spec), catalog["layers"], strict=True):
        # Derive the filename from a validated layer ID, never an arbitrary catalog path.
        filename = name + ".torrent"
        data = read_bytes(release / filename)
        require(hashlib.sha256(data).hexdigest() == layer.get("sha256"),
                f"Torrent SHA-256 mismatch: {filename}")
        # Only a private descriptor can omit announce and begin directly with info.
        announce = None if not public and data.startswith(b"d4:info") else embedded_tracker(data)
        rebuilt, expected = layer_data(root, name, version, entries, announce, public)
        require(data == rebuilt and layer == expected, "Seed data, torrent and catalog disagree")
    return pin


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, required=True, help="Local donor or seed directory")
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--layers", type=Path, help="Schema 1 layer definitions")
    mode.add_argument("--verify", type=Path, help="Existing release directory to check offline")
    mode.add_argument("--allowlist", type=Path, help="Single flat list for compatibility")
    parser.add_argument("--manifest", type=Path, help="Schema 1 manifest for a build")
    parser.add_argument("--output", type=Path, help="New release directory for a build")
    parser.add_argument("--pin", help="Trusted SHA-256 of catalog.json for verification")
    parser.add_argument("--tracker", metavar="URL",
                        help="Embed this HTTPS announce URL when building layers")
    parser.add_argument("--public", action="store_true",
                        help="Build or verify public torrents with DHT and peer exchange")
    args = parser.parse_args()
    if args.tracker is not None and not args.layers:
        parser.error("--tracker requires --layers")
    if args.public and not args.verify and not args.tracker:
        parser.error("--public requires --tracker URL when building")
    try:
        if args.verify:
            if not args.pin or args.manifest or args.output:
                parser.error("--verify requires --pin and accepts no --manifest or --output")
            verify_release(args.source, args.verify, args.pin, public=args.public)
            print("Verified all listed seed files and torrents.")
        else:
            if not args.manifest or not args.output or args.pin:
                parser.error("A build requires --manifest and --output, and accepts no --pin")
            if args.layers:
                print(build_layers(args.manifest, args.source, args.layers, args.output,
                                   tracker=args.tracker, public=args.public))
            else:
                print(build(args.manifest, args.source, args.allowlist, args.output))
    except (OSError, ValueError, RecursionError) as exc:
        parser.error(str(exc))


if __name__ == "__main__":
    main()
