"""Offline synthetic checks. Run python -B -m unittest discover -s tools -p test_p99_scope.py"""
import hashlib
import io
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch
import zipfile

import p99_scope as scope


def archive(text, name="EQLite.bat", extra=False):
    data = io.BytesIO()
    with zipfile.ZipFile(data, "w", zipfile.ZIP_DEFLATED) as out:
        out.writestr(name, text)
        if extra:
            out.writestr("extra", "unexpected")
    return data.getvalue()


def script():
    lines = [f'copy Asset{i}.dat "%eqlite_dir%"' for i in range(1242)]
    lines += [f'xcopy /e Dir{i} "%eqlite_dir%"\\Dir{i}\\' for i in range(8)]
    return "\r\n".join(lines)


def inventory():
    def entry(path, component="titanium"):
        return dict(path=path, component=component, size=1, sha256="a" * 64)

    files = [entry(f"asset{i}.dat") for i in range(4516)]
    files += [entry("GatesEquip.s3d"), entry("Dir4/sub/test.dat")]
    files += [entry(f"Titanium.stock/p{i}.dat.original") for i in range(349)]
    files += [entry(f"P{i}.dat", "p99-v62") for i in range(5, 1249)]
    return dict(schema=2, revision="titanium-p99-v62", generation="titanium",
                profiles=[dict(id="titanium", server="p99", executable="original",
                               components=["titanium", "p99-v62"])],
                components=[dict(id="titanium",type="content"), dict(id="p99-v62",type="server_layer",server="p99",version=62,ui_files=[])], files=files)


class ScopeTests(unittest.TestCase):
    def test_only_pinned_bounded_text(self):
        raw = archive(script())
        with self.assertRaisesRegex(ValueError, "SHA-256"):
            scope.rules(raw)
        for raw in [archive(script(), "../EQLite.bat"), archive(script(), extra=True),
                    archive("x" * (scope.TEXT_LIMIT + 1)), archive(script() + "\ncopy ../x y"),
                    archive(script().replace("Asset0.dat", "Asset1.dat"))]:
            with patch.object(scope, "ZIP_SHA256", hashlib.sha256(raw).hexdigest()):
                with self.assertRaises(ValueError):
                    scope.rules(raw)

    def test_full_generation_is_independent_of_inventory_order(self):
        raw = archive(script())
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            source, manifest = root / "input.zip", root / "inventory.json"
            source.write_bytes(raw)
            doc = inventory()
            with patch.object(scope, "ZIP_SHA256", hashlib.sha256(raw).hexdigest()):
                manifest.write_text(json.dumps(doc), encoding="utf-8")
                result = scope.generate(source, manifest)
                doc["files"].reverse()
                manifest.write_text(json.dumps(doc), encoding="utf-8")
                self.assertEqual(scope.generate(source, manifest), result)
            self.assertEqual(set(result), {"p99_lite"})
            lite = result["p99_lite"]
            self.assertEqual(set(lite), {"omit", "stock_paths_sha256"})
            paths = scope.stock_paths(doc)
            self.assertEqual(len(paths), 4518)
            self.assertFalse(any(p.startswith(("p", "titanium.stock/")) for p in paths))
            omitted = {paths[i] for lo, hi in lite["omit"] for i in range(lo, hi)}
            self.assertEqual(omitted, {f"asset{i}.dat" for i in range(1242, 4516)})
            self.assertEqual(sorted(p.name for p in root.iterdir()), ["input.zip", "inventory.json"])

    def test_exact_half_open_ranges_and_digest(self):
        result = scope.fragment(["a", "b", "c", "d", "e"], {"c"}, set())
        self.assertEqual(result, {"p99_lite": {
            "omit": [[0, 2], [3, 5]],
            "stock_paths_sha256": hashlib.sha256(b"a\nb\nc\nd\ne\n").hexdigest(),
        }})

    def test_incomplete_unpatched_or_ambiguous_inventory_rejected(self):
        doc = inventory()
        for value in ["ASSET1.dat", "../file", "a//b", "C:/root", "Titanium.stock/a"]:
            doc["files"][0]["path"] = value
            with self.assertRaises(ValueError):
                scope.stock_paths(doc)
        for value in ["titanium-cds-1", "titanium-p99-v63"]:
            with self.assertRaises(ValueError):
                scope.stock_paths(dict(inventory(), revision=value))
        doc = inventory()
        doc["files"].pop()
        with self.assertRaises(ValueError):
            scope.stock_paths(doc)


if __name__ == "__main__":
    unittest.main()
