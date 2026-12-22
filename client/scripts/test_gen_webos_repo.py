#!/usr/bin/env python3
"""Tests for gen_webos_repo.py (webOS Homebrew Channel repository generator)."""

from __future__ import annotations

import hashlib
import io
import json
import subprocess
import sys
import tarfile
import tempfile
import unittest
from pathlib import Path

SCRIPTS_DIR = Path(__file__).resolve().parent
CLIENT_DIR = SCRIPTS_DIR.parent
sys.path.insert(0, str(SCRIPTS_DIR))
import gen_webos_repo  # noqa: E402


class GenWebosRepoTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)

    def tearDown(self):
        self.tmp.cleanup()

    def build_sample_ipk(self, version: str = "7.2.0", binary: bytes = b"\x7fELFdummy-webos-binary") -> Path:
        dummy_bin = self.root / "nightjar"
        dummy_bin.write_bytes(binary)
        out_dir = self.root / "pkg"
        subprocess.run(
            [
                sys.executable,
                str(SCRIPTS_DIR / "package-webos.py"),
                "--binary",
                str(dummy_bin),
                "--package-dir",
                str(CLIENT_DIR / "protocol" / "webos" / "package"),
                "--version",
                version,
                "--out",
                str(out_dir),
            ],
            check=True,
            capture_output=True,
            text=True,
        )
        return out_dir / f"com.butterpollo.nightjar_{version}_arm.ipk"

    def test_package_has_reproducible_catalog_paths(self):
        ipk = self.build_sample_ipk().read_bytes()
        self.assertEqual(self.build_sample_ipk().read_bytes(), ipk)
        # Catalog readers look up these exact names without normalizing "./".
        app = "usr/palm/applications/com.butterpollo.nightjar"
        for member, path in (("control.tar.gz", "control"), ("data.tar.gz", f"{app}/appinfo.json")):
            archive = gen_webos_repo.extract_ar_member(ipk, member)
            with tarfile.open(fileobj=io.BytesIO(archive), mode="r:gz") as tar:
                self.assertTrue(tar.getmember(path).isfile())
                self.assertFalse(any(name == "." or name.startswith("./") for name in tar.getnames()))

    def test_generates_repo_manifest_and_icon_from_packaged_ipk(self):
        ipk = self.build_sample_ipk("7.2.0")
        expected_sha = hashlib.sha256(ipk.read_bytes()).hexdigest()
        out_dir = self.root / "pages-webos"
        ipk_url = "https://github.com/RamazanKara/nightjar/releases/download/v7.2.0/com.butterpollo.nightjar_7.2.0_arm.ipk"
        icon_url = "https://ramazankara.github.io/nightjar/webos/icon.png"
        manifest_url = "https://ramazankara.github.io/nightjar/webos/manifest.json"

        repo_file, manifest_file = gen_webos_repo.write_repo(
            ipk_path=ipk,
            ipk_url=ipk_url,
            icon_url=icon_url,
            manifest_url=manifest_url,
            out_dir=out_dir,
            expected_version="7.2.0",
        )

        repo = json.loads(repo_file.read_text(encoding="utf-8"))
        manifest = json.loads(manifest_file.read_text(encoding="utf-8"))
        self.assertEqual(repo["paging"], {"page": 1, "count": 1, "maxPage": 1, "itemsTotal": 1})
        self.assertEqual(len(repo["packages"]), 1)

        pkg = repo["packages"][0]
        self.assertEqual(pkg["id"], "com.butterpollo.nightjar")
        self.assertEqual(pkg["title"], "Nightjar")
        self.assertEqual(pkg["iconUri"], icon_url)
        self.assertEqual(pkg["manifestUrl"], manifest_url)
        self.assertEqual(pkg["manifest"], manifest)

        self.assertEqual(manifest["id"], "com.butterpollo.nightjar")
        self.assertEqual(manifest["version"], "7.2.0")
        self.assertEqual(manifest["type"], "native")
        self.assertEqual(manifest["title"], "Nightjar")
        self.assertEqual(manifest["iconUri"], icon_url)
        self.assertEqual(manifest["ipkUrl"], ipk_url)
        self.assertEqual(manifest["ipkHash"], {"sha256": expected_sha})
        self.assertFalse(manifest["rootRequired"])
        self.assertTrue((out_dir / "icon.png").is_file())
        self.assertEqual(
            (out_dir / "icon.png").read_bytes(),
            (CLIENT_DIR / "protocol" / "webos" / "package" / "icon_large.png").read_bytes(),
        )
        self.assertNotIn("\r", repo_file.read_text(encoding="utf-8"))

    def test_a_repository_for_older_tvs_says_so_and_refuses_a_newer_package(self):
        def repo(binary: bytes, **options):
            return gen_webos_repo.build_repo_payload(
                ipk_path=self.build_sample_ipk(binary=binary),
                ipk_url="https://example.com/app.ipk",
                icon_url="https://example.com/icon.png",
                manifest_url="https://example.com/manifest.json",
                **options,
            )

        old, new = b"\x7fELF\0GLIBC_2.4\0GLIBC_2.24\0", b"\x7fELF\0GLIBC_2.4\0GLIBC_2.28\0"
        catalog, manifest, _ = repo(old, max_glibc="2.24", title="Nightjar (webOS 4)", note="For webOS 4.")
        entry = catalog["packages"][0]
        self.assertEqual((entry["id"], entry["title"]), ("com.butterpollo.nightjar", "Nightjar (webOS 4)"))
        # Homebrew Channel shows shortDescription on the package's page.
        self.assertTrue(entry["shortDescription"].endswith("Moonlight hosts. For webOS 4."), entry["shortDescription"])
        self.assertEqual(entry["manifest"], manifest)
        self.assertEqual(manifest["title"], entry["title"])
        with self.assertRaisesRegex(ValueError, "needs glibc 2.28, above 2.24"):
            repo(new, max_glibc="2.24")
        repo(new, max_glibc="2.28")
        # 2.4 is older than 2.24, and a package that names none is not trusted.
        with self.assertRaisesRegex(ValueError, "above 2.4"):
            repo(old, max_glibc="2.4")
        with self.assertRaisesRegex(ValueError, "names no glibc version"):
            repo(b"\x7fELF", max_glibc="2.24")

    def test_rejects_version_mismatch_and_insecure_urls(self):
        ipk = self.build_sample_ipk("7.2.0")
        with self.assertRaisesRegex(ValueError, "does not match --version"):
            gen_webos_repo.build_repo_payload(
                ipk_path=ipk,
                ipk_url="https://example.com/app.ipk",
                icon_url="https://example.com/icon.png",
                manifest_url="https://example.com/manifest.json",
                expected_version="7.2.1",
            )
        with self.assertRaisesRegex(ValueError, "https://"):
            gen_webos_repo.build_repo_payload(
                ipk_path=ipk,
                ipk_url="http://example.com/app.ipk",
                icon_url="https://example.com/icon.png",
                manifest_url="https://example.com/manifest.json",
            )

    def test_rejects_non_ar_input(self):
        bad = self.root / "bad.ipk"
        bad.write_bytes(b"not-an-ar-archive")
        with self.assertRaisesRegex(ValueError, "not an ar archive"):
            gen_webos_repo.read_ipk_metadata(bad)


if __name__ == "__main__":
    unittest.main()
