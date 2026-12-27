"""Synthetic offline tests. No production builds, secrets or network required."""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

SCRIPT = Path(__file__).with_name("check_release.py")
WINDOWS = "x86_64-pc-windows-msvc"
LINUX = "x86_64-unknown-linux-gnu"
MAC = "universal-apple-darwin"


def sha(data):
    return hashlib.sha256(data).hexdigest()


def executable(target):
    # Small header samples only. These bytes are never executed.
    if target == WINDOWS:
        return b"MZ".ljust(60, b"\0") + b"\x40\0\0\0" + (
            b"PE\0\0\x64\x86".ljust(22, b"\0") + b"\x02\0\x0b\x02"
        )
    return b"\x7fELF\x02\x01\x01".ljust(16, b"\0") + b"\x03\0\x3e\0".ljust(48, b"\0")


class CheckRelease(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.assets = self.root / "draft"
        self.assets.mkdir()
        self.record = self.root / "trusted.json"
        self.sums = self.assets / "SHA256SUMS"
        self.commit = "abcde" * 8
        self.args = ["--tag", "v0.1.0", "--version", "0.1.0", "--run-id", "123",
                     "--commit", self.commit, "--target", WINDOWS]
        self.win = self.assets / f"eq-launcher-v0.1.0-{WINDOWS}.exe"
        self.win.write_bytes(executable(WINDOWS))
        (self.assets / "LICENSE").write_bytes(b"license\n")
        (self.assets / "THIRD-PARTY-NOTICES.md").write_bytes(b"notices\n")
        (self.assets / "SOURCE_COMMIT").write_bytes((self.commit + "\n").encode())
        self.checksums(self.win)

    def checksums(self, *files):
        self.sums.write_bytes(b"".join(
            f"{sha(p.read_bytes())}  {p.name}\n".encode() for p in files))

    def call(self, *flags, valid=False, reason=b"Release check failed"):
        p = subprocess.run([sys.executable, "-I", "-B", str(SCRIPT), str(self.assets),
                            *self.args, *flags], capture_output=True)
        self.assertEqual(p.returncode, 0 if valid else 1, p.stderr)
        if not valid:
            self.assertIn(reason, p.stderr)
        return p.stdout

    def pinned(self, *flags):
        raw = self.call("--record", *flags, valid=True)
        self.record.write_bytes(raw)
        return ["--provenance", str(self.record), "--provenance-sha256", sha(raw)]

    def test_both_platforms(self):
        linux = self.assets / f"eq-launcher-v0.1.0-{LINUX}"
        linux.write_bytes(executable(LINUX))
        self.args += ["--target", LINUX]
        self.checksums(self.win, linux, self.assets / "SOURCE_COMMIT", self.assets / "LICENSE")
        flags = self.pinned()
        self.call(*flags, valid=True)
        data = json.loads(self.record.read_bytes())
        self.assertEqual(data["repository"], "eq-p99-tools/eq-launcher")
        self.assertEqual(data["run_id"], "123")
        self.assertEqual(len(data["files"]), 4)
        self.assertEqual(data["assets"][0], {
            "name": self.win.name, "target": WINDOWS, "size": self.win.stat().st_size,
            "sha256": sha(self.win.read_bytes())})
        self.args = self.args[:-2]
        self.call(*flags)

    def test_ma_bootstrap_refuses_substitute_even_with_complete_sums(self):
        self.args += ["--product", "eq-client"]
        self.call("--record")
        win = self.win.rename(self.assets / f"eq-client-v0.1.0-{WINDOWS}.exe")
        self.checksums(win, self.assets / "LICENSE", self.assets / "THIRD-PARTY-NOTICES.md",
                       self.assets / "SOURCE_COMMIT")
        self.call("--record")
        self.call("--record", "--target", LINUX)

    def test_ma_bootstrap_is_audit_only(self):
        flags = self.pinned()
        self.args += ["--product", "eq-client"]
        self.call(*flags, "--ma-index-assets", reason=b"historical verification only")

    def ma_release(self, version="0.1.1"):
        self.args[1], self.args[3] = f"v{version}", version
        self.args += ["--product", "eq-client", "--target", LINUX]
        prefix = f"eq-client-v{version}-"
        self.win = self.win.rename(self.assets / f"{prefix}{WINDOWS}.exe")
        self.app = self.assets / f"{prefix}{LINUX}.AppImage"
        app = bytearray(executable(LINUX))
        app[8:11] = b"AI\x02"
        self.app.write_bytes(app)
        self.meta = self.assets / "eq-client-release.json"
        self.ordered = [self.win, self.app, self.assets / "LICENSE",
                        self.assets / "THIRD-PARTY-NOTICES.md", self.assets / "SOURCE_COMMIT",
                        self.meta]
        self.write_metadata()

    def write_metadata(self):
        packages = []
        for path, target, kind in [(self.win, WINDOWS, "exe"), (self.app, LINUX, "appimage")]:
            size, digest = path.stat().st_size, sha(path.read_bytes())
            packages.append({
                "target": target, "triples": [target], "format": kind,
                "name": path.name, "size": size, "sha256": digest,
                "executable": {"path": path.name, "size": size, "sha256": digest},
            })
        raw = json.dumps({
            "schema": 1, "product": "eq-client", "version": self.args[3], "tag": self.args[1],
            "commit": self.commit, "run_id": "123", "assets": packages,
        }, indent=2)
        self.meta.write_bytes((raw + "\n").encode())
        self.checksums(*self.ordered)

    def universal_release(self, version="0.1.2"):
        self.ma_release(version)
        self.dmg = self.assets / f"eq-client-v{version}-{MAC}.dmg"
        self.dmg.write_bytes(b"sample" + b"koly".ljust(512, b"\0"))
        self.ordered.insert(2, self.dmg)
        self.args += ["--target", MAC]
        self.mac_receipt()

    def mac_receipt(self):
        doc = json.loads(self.meta.read_bytes())
        package = {
            "target": MAC, "triples": ["aarch64-apple-darwin", "x86_64-apple-darwin"],
            "format": "dmg", "name": self.dmg.name, "size": self.dmg.stat().st_size,
            "sha256": sha(self.dmg.read_bytes()),
        }
        exe = {"path": "Marginal Advantage.app/Contents/MacOS/eq-client",
               "size": 13, "sha256": sha(b"installed app")}
        receipt = {"commit": self.commit, "package": package, "executable": exe}
        self.pin = ["--mac-record-sha256", sha((json.dumps(receipt, indent=2) + "\n").encode())]
        doc["assets"][2:] = [{**package, "executable": exe}]
        self.meta.write_bytes((json.dumps(doc, indent=2) + "\n").encode())
        self.checksums(*self.ordered)

    def test_universal_release_verifies_all_packages_and_exports_only_direct_downloads(self):
        self.universal_release()
        self.call("--record", reason=b"receipt")
        self.args += self.pin
        flags = self.pinned()
        rows = json.loads(self.record.read_bytes())["assets"]
        self.assertEqual([r["target"] for r in rows], [WINDOWS, LINUX, MAC])
        self.assertEqual(rows[2]["sha256"], sha(self.dmg.read_bytes()))
        index = json.loads(self.call(*flags, "--ma-index-assets", valid=True))
        self.assertEqual(index, {"release": "0.1.2", "assets": rows[:2]})

    def test_mac_receipt_rejects_substituted_executable_or_dmg_despite_rewritten_sums(self):
        self.universal_release()
        self.args += self.pin
        self.meta.write_bytes(self.meta.read_bytes().replace(
            sha(b"installed app").encode(), sha(b"other app").encode()))
        self.checksums(*self.ordered)
        self.call("--record", reason=b"receipt")
        self.dmg.write_bytes(b"new" + self.dmg.read_bytes())
        self.mac_receipt()
        self.call("--record", reason=b"receipt")
        self.dmg.write_bytes(b"wrong".ljust(512, b"\0"))
        self.mac_receipt()
        self.args[-1] = self.pin[-1]
        self.call("--record", reason=b"UDIF")

    def test_ma_stable_without_mac_matches_the_declared_build(self):
        self.ma_release("0.1.2")
        flags = self.pinned()
        fields = json.loads(self.call(*flags, "--ma-index-assets", valid=True))
        self.assertEqual(fields["release"], "0.1.2")
        self.assertEqual([a["name"] for a in fields["assets"]], [self.win.name, self.app.name])
        self.call("--record", "--target", MAC, reason=b"missing draft assets")
        self.call("--record", "--mac-record-sha256", "0" * 64, reason=b"unexpected Mac receipt")
        self.call(*flags, "--ma-preview", reason=b"prerelease version")

    def test_ma_cannot_omit_a_verified_mac_package_by_changing_targets(self):
        self.universal_release()
        flags = self.pinned(*self.pin)
        self.args = self.args[:-2]  # Drop the declared Mac target.
        self.call("--record", reason=b"unexpected or missing draft assets")
        self.dmg.unlink()
        self.ordered.remove(self.dmg)
        self.write_metadata()
        self.call(*flags, reason=b"trusted build")

    def late_mac(self, version="0.1.2"):
        self.dmg = self.assets / f"eq-client-v{version}-{MAC}.dmg"
        self.dmg.write_bytes(b"sample" + b"koly".ljust(512, b"\0"))
        self.late = self.assets / "SHA256SUMS-macos"
        self.late.write_bytes(f"{sha(self.dmg.read_bytes())}  {self.dmg.name}\n".encode())

    def test_late_mac_files_leave_the_base_record_and_index_unchanged(self):
        for version, *preview in (("0.1.2",), ("0.1.3-rc.1", "--ma-preview")):
            with self.subTest(version):
                self.setUp()
                self.ma_release(version)
                flags = [*preview, *self.pinned(*preview), "--ma-index-assets"]
                index = self.call(*flags, valid=True)
                self.late_mac(version)
                self.assertEqual(self.call(*flags, valid=True), index)
                self.call("--record", *preview, reason=b"unexpected or missing draft assets")
                self.win.write_bytes(self.win.read_bytes() + b"changed")
                self.write_metadata()
                self.call(*flags, reason=b"trusted build")

    def test_late_mac_files_must_be_a_matching_pair(self):
        self.ma_release("0.1.2")
        flags = self.pinned()
        self.late_mac()
        dmg, sums = self.dmg.read_bytes(), self.late.read_bytes()
        for path in (self.dmg, self.late):
            data = path.read_bytes()
            path.unlink()
            self.call(*flags, reason=b"unexpected or missing draft assets")
            path.write_bytes(data)
        extra = self.assets / "extra"
        extra.write_bytes(b"extra")
        self.call(*flags, reason=b"unexpected or missing draft assets")
        extra.unlink()
        for invalid in (sums[:-1], sums + sums, sums.replace(b"  ", b" "),
                        sums.replace(b"\n", b"\r\n"), sums.replace(b"0.1.2", b"0.1.3"), b"0" * 64 + sums[64:]):
            self.late.write_bytes(invalid)
            self.call(*flags, reason=b"SHA256SUMS-macos differs")
        self.late.write_bytes(sums)
        self.dmg.write_bytes(b"new" + dmg)
        self.call(*flags, reason=b"SHA256SUMS-macos differs")
        self.dmg.write_bytes(b"wrong".ljust(512, b"\0"))
        self.call(*flags, reason=b"UDIF")

    def test_late_mac_files_are_refused_beside_a_declared_mac_build(self):
        self.universal_release()
        self.args += self.pin
        flags = self.pinned()
        self.late_mac()
        self.call(*flags, reason=b"unexpected or missing draft assets")

    def test_historical_release_refuses_late_mac_files(self):
        self.ma_release("0.1.1")
        flags = self.pinned()
        self.late_mac("0.1.1")
        self.call(*flags, reason=b"unexpected or missing draft assets")

    def test_ma_historical_release_cannot_add_mac(self):
        self.ma_release("0.1.1")
        self.call("--record", "--target", MAC, reason=b"target set")

    def test_ma_index_requires_external_provenance(self):
        self.call(*self.pinned(), "--ma-index-assets")
        self.ma_release()
        flags = self.pinned()
        self.call(*flags, valid=True)
        self.call("--record", "--ma-index-assets")
        self.call(*flags[:-1], "0" * 64, "--ma-index-assets")
        flags.append("--ma-index-assets")
        bare = json.loads(self.call(*flags, valid=True))
        record = json.loads(self.record.read_bytes())
        self.assertEqual(bare, {"release": "0.1.1", "assets": record["assets"]})
        self.assertEqual([a["target"] for a in bare["assets"]], [WINDOWS, LINUX])
        self.assertEqual(len(record["files"]), 5)
        for a in bare["assets"]:
            self.assertEqual(set(a), {"name", "target", "size", "sha256"})

    def test_ma_inventory_and_target_set(self):
        self.ma_release()
        self.call("--record", "--target", LINUX)
        self.args = self.args[:-2]
        self.call("--record")
        self.args += ["--target", LINUX]
        extra = self.assets / "extra"
        extra.write_bytes(b"extra")
        self.call("--record")
        extra.unlink()
        for path in self.ordered:
            data = path.read_bytes()
            path.unlink()
            self.call("--record")
            path.write_bytes(data)
        self.app.rename(self.app.with_suffix(""))
        self.call("--record")

    def test_ma_exact_checksum_list(self):
        self.ma_release()
        checks = self.sums.read_bytes()
        for other in [self.ordered[:-1], self.ordered[::-1], self.ordered + [self.meta]]:
            self.checksums(*other)
            self.call("--record")
        for other in [checks[:-1], checks.replace(b"\n", b"\r\n"), checks.upper()]:
            self.sums.write_bytes(other)
            self.call("--record")

    def test_ma_stale_or_ambiguous_metadata(self):
        self.ma_release()
        raw = self.meta.read_bytes()
        for old, new in [(b'"run_id": "123"', b'"run_id": "124"'),
                         (b'"schema": 1', b'"schema": 1, "schema": 1'),
                         (b'"schema": 1', b'"schema": true'),
                         (b'"path": "', b'"path": "../'),
                         (b'"appimage"', b'"elf"'), (self.commit.encode(), b"0" * 40),
                         (b'"version": "0.1.1"', b'"version": "0.1.0"'),
                         (b'"format": "exe"', b'"map_packs": true, "format": "exe"')]:
            changed = raw.replace(old, new, 1)
            self.assertNotEqual(changed, raw)
            self.meta.write_bytes(changed)
            self.checksums(*self.ordered)
            self.call("--record")

    def test_ma_package_replacement(self):
        self.ma_release()
        flags = self.pinned()
        for path in (self.win, self.app):
            path.write_bytes(path.read_bytes() + b"new")
            self.checksums(*self.ordered)
            self.call("--record")
            self.write_metadata()
            self.call(*flags, "--ma-index-assets")
        self.app.write_bytes(executable(LINUX))
        self.write_metadata()
        self.call("--record")

    def test_ma_stable_only(self):
        self.ma_release("0.1.1-rc.1")
        self.call("--record")

    def test_ma_preview_requires_opt_in_on_both_passes_and_external_provenance(self):
        self.ma_release("0.1.2-rc.10")
        self.call("--record", reason=b"stable version")
        self.args.append("--ma-preview")
        flags = self.pinned()
        self.call("--record", "--ma-index-assets", reason=b"provenance")
        self.call(*flags[:-1], "0" * 64, "--ma-index-assets", reason=b"pin")
        fields = json.loads(self.call(*flags, "--ma-index-assets", valid=True))
        self.assertEqual(fields, {"channel": "preview", "release": "0.1.2-rc.10",
                                  "assets": json.loads(self.record.read_bytes())["assets"]})
        self.args.pop()
        self.call(*flags, "--ma-index-assets", reason=b"stable version")
        self.win.write_bytes(self.win.read_bytes() + b"changed")
        self.write_metadata()
        self.call(*flags, "--ma-preview", "--ma-index-assets", reason=b"trusted build")

    def test_ma_preview_still_requires_mac_receipt_for_a_dmg(self):
        self.universal_release("0.1.2-beta.001a")
        self.args.append("--ma-preview")
        self.call("--record", reason=b"receipt")
        self.args.extend(self.pin)
        fields = json.loads(self.call(*self.pinned(), "--ma-index-assets", valid=True))
        self.assertEqual(fields["release"], "0.1.2-beta.001a")
        self.assertEqual([a["target"] for a in fields["assets"]], [WINDOWS, LINUX])

    def test_ma_rc_requires_full_version_in_metadata_even_with_matching_checksums(self):
        self.universal_release("0.1.2-rc.1")
        self.args.extend(["--ma-preview", *self.pin])
        fields = json.loads(self.call(*self.pinned(), "--ma-index-assets", valid=True))
        self.assertEqual(fields["release"], "0.1.2-rc.1")
        self.assertEqual(json.loads(self.record.read_bytes())["tag"], "v0.1.2-rc.1")
        self.assertEqual([a["name"] for a in fields["assets"]], [self.win.name, self.app.name])
        doc = json.loads(self.meta.read_bytes())
        doc["version"] = "0.1.2"
        self.meta.write_bytes((json.dumps(doc, indent=2) + "\n").encode())
        self.checksums(*self.ordered)
        self.call("--record", reason=b"MA Client metadata differs")

    def test_ma_preview_only_accepts_bare_semver_prereleases_for_ma(self):
        self.call("--record", "--ma-preview", reason=b"--product eq-client")
        self.ma_release("0.1.2-rc.1")
        self.args.append("--ma-preview")
        self.args[1] = "v0.1.2-rc.2"
        self.call("--record", reason=b"mismatched tag")
        for version in ("0.1.2", "0.1.2-", "0.1.2-rc.01", "00.1.2-rc.1", "0.1.2-a..b",
                        "0.1.2-a_b", "0.1.2-rc.1+build", "0.1.2-" + "a" * 59):
            with self.subTest(version=version):
                self.args[1], self.args[3] = "v" + version, version
                self.call("--record", reason=b"prerelease version")
        for version in ("0.1.0-beta.1", f"{2**64}.1.2-rc.1"):
            self.args[1], self.args[3] = "v" + version, version
            self.call("--record", reason=b"unsupported MA Client version")

    def test_coordinated_replacement(self):
        flags = self.pinned()
        original = self.win.read_bytes()
        for substitute in (original[:5] + b"X" + original[6:], original + b"extra"):
            self.win.write_bytes(substitute)
            self.checksums(self.win)
            self.call(*flags)
        self.win.write_bytes(original)
        self.checksums(self.win)
        (self.assets / "LICENSE").write_bytes(b"different\n")
        self.call(*flags)

    def test_wrong_identity_or_pin(self):
        flags = self.pinned()
        self.call(*flags[:-2])
        self.call(*flags[:-1], "0" * 64)
        self.call(*flags, "--target", WINDOWS)
        for index, value in [(1, "v0.1.1"), (3, "0.1.0/other"), (5, "124"), (7, "d" * 40)]:
            original = self.args[index]
            self.args[index] = value
            self.call(*flags)
            self.args[index] = original
        self.record.write_bytes(self.record.read_bytes().replace(b'"123"', b'"124"'))
        self.call(*flags)
        self.call(*flags[:-1], sha(self.record.read_bytes()))

    def test_bad_layout_and_headers(self):
        extra = self.assets / ".extra"
        extra.write_bytes(b"x")
        self.call("--record")
        extra.unlink()
        notice = self.assets / "THIRD-PARTY-NOTICES.md"
        notice.unlink()
        self.call("--record")
        notice.mkdir()
        self.call("--record")
        notice.rmdir()
        notice.write_bytes(b"x")
        for invalid in (b"", executable(LINUX), b"MZonly", executable(WINDOWS)[:-2]):
            self.win.write_bytes(invalid)
            self.checksums(self.win)
            self.call("--record")

    def test_metadata_syntax(self):
        raw = self.sums.read_bytes()
        for invalid in (raw + raw, raw[:-1], raw[:-1] + b"\r\n", raw.replace(b"  ", b" "),
                        raw.upper(), raw.replace(b"eq-", b"../eq-"), b"0" * 64 + raw[64:]):
            self.sums.write_bytes(invalid)
            self.call("--record")
        self.checksums(self.assets / "LICENSE")
        self.call("--record")
        self.checksums(self.win)
        (self.assets / "SOURCE_COMMIT").write_bytes(self.commit.encode())
        self.call("--record")

    def test_hard_link(self):
        os.link(self.win, self.root / "duplicate")
        self.call("--record")

    def test_symbolic_link(self):
        original = self.win.rename(self.root / "binary")
        try:
            self.win.symlink_to(original)
        except OSError as error:
            self.skipTest(f"symlinks unavailable: {error}")
        self.call("--record")


if __name__ == "__main__":
    unittest.main()
