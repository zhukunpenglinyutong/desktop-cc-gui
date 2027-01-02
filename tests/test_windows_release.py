"""Run from the repo root with python3 -B -m unittest discover -s tests -p test_windows_release.py."""

import base64
import subprocess
import tempfile
import unittest
from pathlib import Path

from scripts.windows_release import windows_platforms


class WindowsReleaseTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        self.artifacts = root / "artifacts"
        self.secret = root / "test.key"
        public = root / "test.pub"
        subprocess.run(
            ["minisign", "-G", "-W", "-p", public, "-s", self.secret],
            check=True, stdout=subprocess.DEVNULL,
        )
        self.pubkey = base64.b64encode(public.read_bytes()).decode()
        self.exes = {}
        for arch in ("arm64", "x64"):
            exe = self.artifacts / arch / f"CC GUI_1.2.3_{arch}-setup.exe"
            exe.parent.mkdir(parents=True)
            exe.write_bytes(arch.encode())
            self.sign(exe)
            self.exes[arch] = exe

    def sign(self, exe, version="1.2.3"):
        sig = exe.with_suffix(".exe.sig")
        comment = f"timestamp:123\tfile:{exe.name}\tversion:{version}"
        subprocess.run(
            ["minisign", "-S", "-s", self.secret, "-m", exe, "-x", sig, "-t", comment],
            check=True,
        )
        sig.write_bytes(base64.b64encode(sig.read_bytes()) + b"\n")

    def collect(self):
        return windows_platforms(self.artifacts, "CC GUI", "1.2.3", self.pubkey, "https://example.org/v1.2.3")

    def test_reversed_order_and_recovery_after_missing_build(self):
        for arch, exe in self.exes.items():
            missing = exe.parent.rename(self.artifacts.parent / arch)
            with self.assertRaises(ValueError):
                self.collect()
            missing.rename(exe.parent)
        entries = self.collect()
        self.assertEqual(set(entries), {"windows-x86_64", "windows-aarch64"})
        for arch, key in (("arm64", "windows-aarch64"), ("x64", "windows-x86_64")):
            self.assertEqual(entries[key], {
                "url": f"https://example.org/v1.2.3/CC.GUI_1.2.3_{arch}-setup.exe",
                "signature": self.exes[arch].with_suffix(".exe.sig").read_text().strip(),
            })

    def test_missing_empty_or_corrupt_files(self):
        for exe in self.exes.values():
            for path in (exe, exe.with_suffix(".exe.sig")):
                original = path.read_bytes()
                for content in (None, b"", b" \n", b"corrupt"):
                    with self.subTest(path=path.name, content=content), self.assertRaises(ValueError):
                        if content is None:
                            path.unlink()
                        else:
                            path.write_bytes(content)
                        self.collect()
                    path.write_bytes(original)

    def test_extra_unknown_duplicate_and_stale_installers(self):
        folder = self.exes["x64"].parent
        for filename in ("CC GUI_1.2.3_x86-setup.exe", "other_x64-setup.exe", "CC GUI_1.2.2_x64-setup.exe"):
            extra = folder / filename
            extra.write_bytes(b"unexpected")
            with self.subTest(filename=filename), self.assertRaises(ValueError):
                self.collect()
            extra.unlink()

    def test_mismatched_signature_and_renamed_pair(self):
        x64, arm = self.exes["x64"], self.exes["arm64"]
        x64.with_suffix(".exe.sig").write_bytes(arm.with_suffix(".exe.sig").read_bytes())
        with self.assertRaisesRegex(ValueError, "signature"):
            self.collect()
        x64.write_bytes(arm.read_bytes())
        with self.assertRaisesRegex(ValueError, "metadata"):
            self.collect()

    def test_signed_for_another_version(self):
        self.sign(self.exes["arm64"], version="1.2.2")
        with self.assertRaisesRegex(ValueError, "metadata"):
            self.collect()
