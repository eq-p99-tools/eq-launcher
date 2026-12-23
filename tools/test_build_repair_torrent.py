"""Run offline with python -B -m unittest discover -s tools."""
import hashlib
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

import build_repair_torrent as release

TRACKER = "https://tracker.example.org/announce"


class ReleaseTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.base = Path(temp.name).resolve()
        self.source = self.base / "source"
        self.source.mkdir()
        self.manifest = self.base / "manifest.json"
        self.allow = self.base / "allow.json"
        self.out = self.base / "release"
        self.doc = {
            "schema": 1, "generation": "titanium", "revision": "synthetic-1",
            "profiles": [{"id": "classic", "executable": "native", "server": "eqemu",
                          "components": ["classic"]}],
            "components": [{"id": "classic"}], "files": [],
        }

    def asset(self, name, data):
        path = self.source / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
        self.doc["files"].append({
            "path": name, "size": len(data), "sha256": hashlib.sha256(data).hexdigest(),
            "kind": "required", "component": "classic",
        })
        return path

    def build(self, names, out=None):
        self.manifest.write_text(json.dumps(self.doc), encoding="utf-8")
        self.allow.write_text(json.dumps(names), encoding="utf-8")
        return release.build(self.manifest, self.source, self.allow, out or self.out)

    def test_exact_metainfo_spans_files_and_is_reproducible(self):
        self.asset("b/file.dat", b"bc")
        self.asset("a.dat", b"a" * 262143)
        self.asset("zero.dat", b"")
        self.asset("eqhost.txt", b"omit").unlink()  # never opened
        names = ["zero.dat", "b/file.dat", "a.dat"]
        pin = self.build(names)
        hashes = (hashlib.sha1(b"a" * 262143 + b"b", usedforsecurity=False).digest()
                  + hashlib.sha1(b"c", usedforsecurity=False).digest())
        expected = (b"d4:infod5:filesld6:lengthi262143e4:pathl5:a.datee"
                    b"d6:lengthi2e4:pathl1:b8:file.datee"
                    b"d6:lengthi0e4:pathl8:zero.dateee"
                    b"4:name9:eq-repair12:piece lengthi262144e6:pieces40:"
                    + hashes + b"7:privatei1eee")
        self.assertEqual((self.out / "eq-repair.torrent").read_bytes(), expected)
        self.assertEqual(pin, hashlib.sha256(expected).hexdigest())
        self.assertEqual((self.out / "eq-repair.torrent.sha256").read_bytes(),
                         (pin + "  eq-repair.torrent\n").encode())
        self.doc["files"].reverse()
        self.assertEqual(pin, self.build(names[::-1], self.base / "again"))
        with self.assertRaises(ValueError):
            self.build(names)
        self.assertEqual((self.out / "eq-repair.torrent").read_bytes(), expected)

    def test_demo_manifest_and_explicit_selection(self):
        self.doc = json.loads((Path(__file__).resolve().parents[1] / "fixtures" / "demo.json")
                              .read_text(encoding="utf-8"))
        names = ["classic.dat", "core.dat", "shared.dat", "luclin.dat"]
        for name in names:
            (self.source / name).write_bytes(name.encode())
        self.build(names)
        data = (self.out / "eq-repair.torrent").read_bytes()
        self.assertIn(b"8:core.dat", data)
        self.assertNotIn(b"demo.dds", data)
        self.assertNotIn(b"maps/", data)

    def test_no_extra_hash_for_exact_piece(self):
        data = b"x" * 262144
        self.asset("a.dat", data)
        self.build(["a.dat"])
        self.assertIn(b"6:pieces20:" + hashlib.sha1(data, usedforsecurity=False).digest(),
                      (self.out / "eq-repair.torrent").read_bytes())

    def test_invalid_selection_or_corruption_creates_no_output(self):
        path = self.asset("a.dat", b"abc")
        for names in ([], ["missing.dat"], ["a.dat", "a.dat"], ["A.dat"], ["a.dat", "A.dat"],
                      ["a.dat", "a.dat/sub.dat"], ["dir/a.dat", "DIR/b.dat"]):
            with self.subTest(names=names), self.assertRaises(ValueError):
                self.build(names)
        for bad in (b"xyz", b"extra", b""):
            path.write_bytes(bad)
            with self.assertRaises(ValueError):
                self.build(["a.dat"])
        path.write_bytes(b"abc")
        file = self.doc["files"][0]
        for change in ({"kind": "skin"}, {"kind": "map"}, {"size": True}, {"size": -1},
                       {"component": "unknown"}, {"sha256": "F" * 64}, {"extra": "1"}):
            self.doc["files"] = [dict(file, **change)]
            with self.subTest(change=change), self.assertRaises(ValueError):
                self.build(["a.dat"])
        self.doc["files"] = [file, file]
        with self.assertRaises(ValueError):
            self.build(["a.dat"])
        self.assertFalse(self.out.exists())

    def test_private_paths_and_nonportable_names_are_ineligible(self):
        for path in ("eqgame.exe", "dsetup.dll", "eqclient.ini", "EqHost.txt", "settings.xml",
                     "eqhosts.txt", "login-servers.txt", "eqlog_example_blue.txt", "settings.txt",
                     "uifiles/skin/credentials.xml", "uifiles/skin/settings.xml",
                     "Logs/test.dat", "USERDATA/data.dat", "screenshots/pic.png",
                     "folder/credentials.dat", "Titanium.stock/zone.eqg", ".hidden/a.dat",
                     "x/.test.dat", ".eq-launcher-graphics/a.dds", "a/../b.dat",
                     "AUX.dat", "COM1.dat", "c:/a.dat", "/a.dat", r"x\a.dat", "a//b.dat",
                     "a.dat:stream.dat", "LONGNA~1.dat", "x./a.dat", "é.dat", "K.dat",
                     "x/" * 32 + "a.dat", "dat"):
            with self.subTest(path=path), self.assertRaises(ValueError):
                release.safe_path(path)

    def test_never_writes_to_source_or_follows_linked_assets(self):
        path = self.asset("a.dat", b"abc")
        with self.assertRaises(ValueError):
            self.build(["a.dat"], self.source / "release")
        self.assertFalse((self.source / "release").exists())
        os.link(path, self.base / "other.dat")
        with self.assertRaises(ValueError):
            self.build(["a.dat"])
        self.assertFalse(self.out.exists())

    def test_directory_symlink_is_rejected(self):
        path = self.asset("sub/a.dat", b"abc")
        hidden = self.base / "outside"
        path.parent.rename(hidden)
        try:
            path.parent.symlink_to(hidden, target_is_directory=True)
        except OSError as exc:
            self.skipTest(f"Cannot create a symlink on this system: {exc}")
        with self.assertRaises(ValueError):
            self.build(["sub/a.dat"])
        self.assertFalse(self.out.exists())

    def test_bad_inputs_and_zero_total(self):
        self.asset("a.dat", b"")
        with self.assertRaises(ValueError):
            self.build(["a.dat"])
        self.doc["files"][0]["size"] = 2**63
        with self.assertRaisesRegex(ValueError, "oversized"):
            self.build(["a.dat"])
        self.manifest.write_text('{"schema":1,"schema":2}', encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "Duplicate"):
            release.read_json(self.manifest)
        self.assertFalse(self.out.exists())

    def demo(self):
        here = Path(__file__).resolve().parent
        self.doc = json.loads((here.parent / "fixtures" / "demo.json").read_bytes())
        self.spec = json.loads((here / "demo-repair-layers.json").read_bytes())
        self.source = self.source / "eq-repair"
        for layer in self.spec["layers"]:
            for path in layer["files"]:
                target = self.source / path
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_bytes(path.encode("ascii"))

    def layers(self, output=None):
        self.manifest.write_text(json.dumps(self.doc), encoding="utf-8")
        self.allow.write_text(json.dumps(self.spec), encoding="utf-8")
        return release.build_layers(self.manifest, self.source, self.allow, output or self.out)

    def test_publisher_metadata_does_not_change_repair_layers(self):
        self.demo()
        first = self.layers()
        original = next(c for c in self.doc["components"] if c["id"] == "skin-rustle")
        original["publisher"] = {
            "page": "https://www.eqinterface.com/downloads/fileinfo.php?id=1234",
            "archives": [{"url": "https://www.eqinterface.com/example.zip",
                          "size": 123, "sha256": "a" * 64,
                          "strip_prefix": "Demo", "destination": "uifiles/demo-rustle"}],
        }
        original["publisher"]["page"] = "https://publisher.example.org/about?pack=1234"
        original["publisher"]["archives"][0]["url"] = "https://mirror.example.org/download?id=1234"
        self.assertEqual(self.layers(self.base / "with-sources"), first)

    def test_independent_layers_exact_catalog_and_infohash(self):
        self.demo()
        pin = self.layers()
        raw = (self.out / "catalog.json").read_bytes()
        self.assertEqual(pin, hashlib.sha256(raw).hexdigest())
        catalog = json.loads(raw)
        first = {layer["id"]: layer for layer in catalog["layers"]}
        self.assertEqual(list(first), ["base", "brewalls", "duxaui", "eq-classic-hd",
                                       "goods", "highres-4x-hd", "luclin", "rustle", "rustle4k"])
        for layer, folder in (("rustle", "demo-rustle"), ("rustle4k", "demo-rustle-4k")):
            self.assertEqual([f["path"] for f in first[layer]["files"]],
                             [f"uifiles/{folder}/demo.xml"])
        self.assertEqual([f["path"] for f in first["base"]["files"]], ["classic.dat", "core.dat"])
        for name, layer in first.items():
            self.assertEqual(layer["torrent"], name + ".torrent")
            torrent = (self.out / layer["torrent"]).read_bytes()
            self.assertEqual(hashlib.sha256(torrent).hexdigest(), layer["sha256"])
            self.assertTrue(torrent.startswith(b"d4:infod") and torrent.endswith(b"ee"))
            infohash = hashlib.sha1(torrent[len(b"d4:info"):-1], usedforsecurity=False)
            self.assertEqual(infohash.hexdigest(), layer["infohash"])

        self.doc["revision"] = "next-release"
        self.doc["files"].reverse()
        self.spec["layers"].reverse()
        for layer in self.spec["layers"]:
            layer["files"].reverse()
            if layer["id"] == "rustle4k":
                layer["version"] = "2"
                path = layer["files"][0]
        changed = b"updated synthetic skin"
        (self.source / path).write_bytes(changed)
        entry = next(e for e in self.doc["files"] if e["path"] == path)
        entry.update(size=len(changed), sha256=hashlib.sha256(changed).hexdigest())
        next_dir = self.base / "next"
        self.assertNotEqual(self.layers(next_dir), pin)
        second = json.loads((next_dir / "catalog.json").read_bytes())
        for layer in second["layers"]:
            old = first[layer["id"]]
            equal = layer["id"] != "rustle4k"
            self.assertEqual(layer == old, equal)
            self.assertEqual((next_dir / layer["torrent"]).read_bytes()
                             == (self.out / old["torrent"]).read_bytes(), equal)
            self.assertEqual(layer["infohash"] == old["infohash"], equal)

    def test_reject_layer_overlap_aliases_and_invalid_names(self):
        self.demo()
        layers = self.spec["layers"]
        for change in ({"id": "base"}, {"id": "con"}, {"id": "../other"}, {"id": "A"},
                       {"id": "new.torrent"}, {"id": "a" * 65}, {"version": 1}, {"version": ""},
                       {"files": []}, {"files": ["core.dat"]}, {"files": ["CORE.dat"]}):
            with self.subTest(change=change):
                self.spec["layers"] = layers[:-1] + [dict(layers[-1], **change)]
                with self.assertRaises(ValueError):
                    self.layers()
                self.assertFalse(self.out.exists())
        self.spec["layers"] = layers
        (self.source / "maps/demo.txt").write_bytes(b"wrong")
        with self.assertRaisesRegex(ValueError, "Wrong size"):
            self.layers()
        self.assertFalse(self.out.exists())

    def test_seed_check_is_read_only_and_needs_trusted_pin(self):
        self.demo()
        pin = self.layers()
        snapshot = {p.name: p.read_bytes() for p in self.out.iterdir()}
        self.assertEqual(release.verify_release(self.source, self.out, pin), pin)
        self.assertEqual(snapshot, {p.name: p.read_bytes() for p in self.out.iterdir()})
        with self.assertRaisesRegex(ValueError, "Catalog SHA-256"):
            release.verify_release(self.source, self.out, "a" * 64)
        torrent = self.out / "luclin.torrent"
        torrent.write_bytes(b"tampered")
        with self.assertRaisesRegex(ValueError, "Torrent SHA-256"):
            release.verify_release(self.source, self.out, pin)
        torrent.write_bytes(snapshot[torrent.name])
        (self.source / "core.dat").write_bytes(b"bad data")
        with self.assertRaisesRegex(ValueError, "SHA-256 mismatch"):
            release.verify_release(self.source, self.out, pin)
        with self.assertRaises(ValueError):
            self.layers()
        self.assertEqual(snapshot, {p.name: p.read_bytes() for p in self.out.iterdir()})

    def test_tracker_requires_canonical_url(self):
        self.demo()
        self.layers()
        output = self.base / "tracked"
        invalid = [True, 123, False, [], {}, "", "http://example.org/a",
                   "HTTPS://example.org/a", " https://example.org/a", TRACKER + "\n",
                   "https://example.org", "https://example.org/", TRACKER + "/",
                   TRACKER + "#", TRACKER + "?", TRACKER + "?x=y", TRACKER + "#test",
                   TRACKER + "//a", TRACKER + "/.", TRACKER + "/../a", TRACKER + "/%2e",
                   TRACKER + "/a b", TRACKER + r"\path", TRACKER + "/é",
                   TRACKER.ljust(2049, "a")]
        hosts = ["localhost", "tracker", "tracker.localhost", "router.local", "peer.internal",
                 "peer.home", "peer.lan", "home.arpa", "peer.home.arpa", "peer.invalid",
                 "127.0.0.1", "[::1]", "10.0.1", "server.1a", "server.x", "X.example.org",
                 "a..org", "_host.org", "-bad.org", "bad-.org", "é.org", "example.org.",
                 "user:pass@example.org", "user@example.org", "example.org:443", "example.org:9",
                 "a" * 64 + ".org", ("a" * 63 + ".") * 4 + "org"]
        invalid.extend("https://" + host + "/a" for host in hosts)
        for value in invalid:
            with self.subTest(value=value), self.assertRaises(ValueError):
                release.build_layers(self.manifest, self.source, self.allow, output, tracker=value)
        self.assertFalse(output.exists())
        longest = TRACKER.ljust(2048, "a")
        self.assertEqual(release.tracker_url(longest), longest)

    def test_tracker_is_optional_and_preserves_swarm_identity(self):
        self.demo()
        pin = self.layers()
        tracked = self.base / "tracked"
        second = release.build_layers(self.manifest, self.source, self.allow, tracked, tracker=TRACKER)
        self.assertNotEqual(pin, second)
        self.assertEqual(release.verify_release(self.source, tracked, second), second)
        def catalog(folder):
            return json.loads((folder / "catalog.json").read_bytes())["layers"]
        for a, b in zip(catalog(self.out), catalog(tracked), strict=True):
            self.assertEqual(a["infohash"], b["infohash"])
            self.assertNotEqual(a["sha256"], b["sha256"])
            data = (tracked / b["torrent"]).read_bytes()
            self.assertIn(TRACKER.encode(), data)
            self.assertTrue(data.endswith((self.out / a["torrent"]).read_bytes()[1:]))

    def test_public_tracker_replacement_preserves_info_and_verifies_without_manifest(self):
        self.demo()
        def build(url, destination):
            self.manifest.write_text(json.dumps(self.doc), encoding="utf-8")
            self.allow.write_text(json.dumps(self.spec), encoding="utf-8")
            return release.build_layers(self.manifest, self.source, self.allow, destination,
                                        tracker=url, public=True)
        alternate = self.base / "alternate"
        other = "https://new-peer.example.org/v2/grp_A~1.2/announce"
        first = build(TRACKER, self.out)
        second = build(other, alternate)
        self.assertNotEqual(first, second)
        self.manifest.unlink()
        self.allow.unlink()
        for folder, pin in [(self.out, first), (alternate, second)]:
            self.assertEqual(release.verify_release(self.source, folder, pin, public=True), pin)
        catalog = json.loads((self.out / "catalog.json").read_bytes())
        updated = json.loads((alternate / "catalog.json").read_bytes())
        for a, b in zip(catalog["layers"], updated["layers"], strict=True):
            self.assertEqual(a["infohash"], b["infohash"])
            self.assertNotEqual(a["sha256"], b["sha256"])
            old = (self.out / a["torrent"]).read_bytes()
            new = (alternate / b["torrent"]).read_bytes()
            self.assertEqual(old.replace(release.encode(TRACKER.encode()),
                                         release.encode(other.encode())), new)

        layer = catalog["layers"][-1]
        path = self.out / layer["torrent"]
        original = path.read_bytes()
        # Change one layer only. The old digest rejects the change, and a
        # new pin authenticates each layer's own endpoint independently.
        path.write_bytes((alternate / layer["torrent"]).read_bytes())
        with self.assertRaisesRegex(ValueError, "Torrent SHA-256"):
            release.verify_release(self.source, self.out, first, public=True)
        layer["sha256"] = hashlib.sha256(path.read_bytes()).hexdigest()
        raw = json.dumps(catalog).encode()
        (self.out / "catalog.json").write_bytes(raw)
        mixed = hashlib.sha256(raw).hexdigest()
        self.assertEqual(release.verify_release(self.source, self.out, mixed, public=True), mixed)
        for corrupt in [original.replace(b"example.org", b"example.lan"),
                        b"d4:info" + original.split(b"4:info", 1)[1],
                        original.replace(b"d8:announce", b"d8:announce0", 1),
                        original.replace(b"4:info", b"4:infod", 1),
                        original + b"e"]:
            with self.subTest(data=corrupt):
                path.write_bytes(corrupt)
                layer["sha256"] = hashlib.sha256(corrupt).hexdigest()
                raw = json.dumps(catalog).encode()
                (self.out / "catalog.json").write_bytes(raw)
                with self.assertRaises(ValueError):
                    release.verify_release(self.source, self.out, hashlib.sha256(raw).hexdigest(),
                                           public=True)

    def test_public_demo_layers_have_stable_distinct_swarms(self):
        self.demo()
        self.layers()
        tracked, public, again = (self.base / n for n in ("tracked", "public", "again"))
        inputs = (self.manifest, self.source, self.allow)
        private_pin = release.build_layers(*inputs, tracked, tracker=TRACKER)
        with self.assertRaisesRegex(ValueError, "--public requires --tracker"):
            release.build_layers(*inputs, public, public=True)
        self.assertFalse(public.exists())

        pin = release.build_layers(*inputs, public, tracker=TRACKER, public=True)
        self.assertEqual(pin, release.build_layers(*inputs, again, tracker=TRACKER, public=True))
        self.assertNotEqual(pin, private_pin)
        self.assertEqual(release.verify_release(self.source, public, pin, public=True), pin)
        with self.assertRaises(ValueError):
            release.verify_release(self.source, public, pin)
        with self.assertRaises(ValueError):
            release.verify_release(self.source, tracked, private_pin, public=True)

        prefix = b"d8:announce" + release.encode(TRACKER.encode()) + b"4:info"
        private_layers = json.loads((tracked / "catalog.json").read_bytes())["layers"]
        public_layers = json.loads((public / "catalog.json").read_bytes())["layers"]
        for old, new in zip(private_layers, public_layers, strict=True):
            self.assertEqual(old["files"], new["files"])
            name = new["torrent"]
            private_data = (tracked / name).read_bytes()
            self.assertTrue(private_data.endswith(b"7:privatei1eee"))
            data = (public / name).read_bytes()
            self.assertEqual(data, private_data.removesuffix(b"7:privatei1eee") + b"ee")
            self.assertTrue(data.startswith(prefix))
            self.assertNotIn(b"7:private", data)
            self.assertNotIn(b"13:announce-list", data)
            self.assertEqual(data, (again / name).read_bytes())
            self.assertEqual(hashlib.sha256(data).hexdigest(), new["sha256"])
            info = data[len(prefix):-1]
            self.assertEqual(hashlib.sha1(info, usedforsecurity=False).hexdigest(), new["infohash"])
            self.assertNotEqual(new["infohash"], old["infohash"])

    def test_public_cli_requires_tracker_only_for_build(self):
        self.demo()
        self.layers()
        public = self.base / "public"
        command = [sys.executable, "-I", "-B", release.__file__, "--public", "--source", self.source]
        build = ["--manifest", self.manifest, "--layers", self.allow, "--output", public]
        pin = subprocess.check_output(command + build + ["--tracker", TRACKER], text=True).strip()
        verify = ["--verify", public, "--pin", pin]
        subprocess.run(command + verify, check=True, capture_output=True)
        result = subprocess.run(command + build, capture_output=True)
        self.assertEqual(result.returncode, 2)
        self.assertIn(b"--public requires --tracker", result.stderr)
        result = subprocess.run(command + verify + ["--tracker", TRACKER], capture_output=True)
        self.assertEqual(result.returncode, 2)
        self.assertIn(b"--tracker requires --layers", result.stderr)

    def test_required_text_assets_stay_root_only(self):
        for path in ("bazaar_EnvironmentEmitters.txt", "acrylia_chr.txt", "bazaar_assets.txt",
                     "new_game_data.txt", "user_assets.txt"):
            self.assertEqual(release.safe_path(path), "required")
        for path in ("logs/test_chr.txt", "abc/zone_chr.txt"):
            with self.assertRaises(ValueError):
                release.safe_path(path)

    def test_privacy_advice_never_replaces_inventory_checks(self):
        for name, kind in (("new_game_data.txt", "required"), ("user_assets.txt", "required"),
                           ("uifiles/new/player_window.tga", "skin")):
            self.asset(name, b"abc")
            self.doc["files"][-1]["kind"] = kind
            with self.assertWarnsRegex(UserWarning, "before signing: " + name):
                self.assertEqual(release.select(self.doc, [name]), [self.doc["files"][-1]])
        with self.assertWarns(UserWarning), self.assertRaisesRegex(ValueError, "Missing allowlisted"):
            release.select(self.doc, ["uifiles/unlisted/player_window.tga"])

    def test_optional_assets_require_their_specific_namespaces(self):
        for path in ("maps/zone.txt", "maps/packs/pack-1/zone_10.txt"):
            self.assertEqual(release.safe_path(path), "map")
        for path in ("uifiles/rustle2/player_window.tga", "uifiles/rustle2.4k/player_window.tga",
                     "uifiles/other/player_window.tga", "uifiles/other/player_window.xml",
                     "uifiles/skin/test.xml", "graphics/packs/hd/zone.s3d/test.dds",
                     "graphics/packs/hd/zone.s3d"):
            self.assertEqual(release.safe_path(path), "skin")
        for path in ("maps/user/config.txt", "uifiles/settings.xml", "uifiles/skin/eqhost.txt",
                     "maps/packs/../zone.txt", "graphics/packs/hd/a.xml", "graphics/packs/a.dds"):
            with self.subTest(path=path), self.assertRaises(ValueError):
                release.safe_path(path)


if __name__ == "__main__":
    unittest.main()
