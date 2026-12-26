"""usage: python3 packaging/test_managers.py"""

import hashlib
import json
import shutil
import sys
import tempfile
import tomllib
from pathlib import Path

sys.dont_write_bytecode = True
import managers

FILES = "setup.exe", "x64-portable.zip", "arm64-portable.zip", "macos.dmg"

with tempfile.TemporaryDirectory() as temp:
    root, release = Path(temp, "root"), Path(temp, "release")
    release.mkdir()
    for name in "packaging/winget", "bucket", "Casks":
        shutil.copytree(managers.ROOT / name, root / name)
    digest = {}
    for name in FILES:
        path = release / f"Hoardling-7.8.9-{name}"
        path.write_text(name)
        digest[name] = hashlib.sha256(path.read_bytes()).hexdigest()
    (release / "SHA256SUMS").write_text("".join(f"{digest[n]}  Hoardling-7.8.9-{n}\n" for n in FILES))
    managers.main("7.8.9", release, root)

    texts = {p.name: p.read_text("utf-8") for p in root.rglob("*") if p.is_file()}
    old = json.loads((managers.ROOT / "bucket/hoardling.json").read_text("utf-8"))["version"]
    for name, text in texts.items():
        assert "7.8.9" in text and old not in text, f"{name} still has the old version"
    installer = texts["tinywifi.Hoardling.installer.yaml"]
    assert installer.count(f"InstallerSha256: {digest['setup.exe'].upper()}\n") == 2
    assert installer.count("/v7.8.9/Hoardling-7.8.9-setup.exe\n") == 2
    scoop = json.loads(texts["hoardling.json"])["architecture"]
    for arch, name in ("64bit", "x64-portable.zip"), ("arm64", "arm64-portable.zip"):
        assert scoop[arch]["hash"] == digest[name] and scoop[arch]["url"].endswith(f"7.8.9-{name}")
    assert f'sha256 "{digest["macos.dmg"]}"\n' in texts["hoardling.rb"]
    update = tomllib.loads((release / "hoardling-update.toml").read_text())
    assert update["macos"]["sha256"] == digest["macos.dmg"] and update["macos"]["size"] == 9

    (release / "Hoardling-7.8.9-macos.dmg").write_text("changed")
    for version in "7.8.9", "7.8.9-rc.1":
        try:
            managers.main(version, release, root)
        except SystemExit:
            continue
        raise AssertionError(f"{version} was taken")
print("ok")
