"""Validate the two NSIS artifacts before publishing a shared Tauri update manifest."""

import base64
import subprocess
import tempfile
from pathlib import Path


def verify_update(exe: Path, version: str, pubkey: str) -> str:
    # Tauri base64-wraps both Minisign files. Use the app's public key and
    # Minisign's verified trusted comment to catch renamed or stale pairs.
    signature = exe.with_suffix(".exe.sig").read_text(encoding="ascii").strip()
    if not signature or not exe.stat().st_size:
        raise ValueError(f"Empty installer or signature for {exe.name}")
    with tempfile.TemporaryDirectory() as tmp:
        public = Path(tmp, "updater.pub")
        signed = Path(tmp, "installer.minisig")
        try:
            public.write_bytes(base64.b64decode(pubkey, validate=True))
            signed.write_bytes(base64.b64decode(signature, validate=True))
            result = subprocess.run(
                ["minisign", "-V", "-Q", "-p", public, "-x", signed, "-m", exe],
                check=True, stdout=subprocess.PIPE, text=True,
            )
        except (ValueError, subprocess.CalledProcessError) as exc:
            raise ValueError(f"Invalid updater signature for {exe.name}") from exc
    fields = result.stdout.strip().split("\t")
    if f"file:{exe.name}" not in fields or f"version:{version}" not in fields:
        raise ValueError(f"Signed metadata does not match {exe.name}")
    return signature


def windows_platforms(root: Path, product: str, version: str, pubkey: str, download_url: str) -> dict:
    platforms = {}
    for arch, target in (("x64", "windows-x86_64"), ("arm64", "windows-aarch64")):
        folder = root / arch
        exe = folder / f"{product}_{version}_{arch}-setup.exe"
        expected = {exe, exe.with_suffix(".exe.sig")}
        # These directories are also the complete Windows attachment list.
        if not folder.is_dir() or set(folder.iterdir()) != expected:
            raise ValueError(f"Expected only {exe.name} and its .sig in {folder}")
        if any(path.is_symlink() or not path.is_file() for path in expected):
            raise ValueError(f"Expected regular installer and signature files in {folder}")
        platforms[target] = {
            "url": f"{download_url}/{exe.name.replace(' ', '.')}",
            "signature": verify_update(exe, version, pubkey),
        }
    return platforms
