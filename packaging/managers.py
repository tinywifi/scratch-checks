"""Writes the version and the hashes of a finished release where the package
managers read them, and the update manifest.

usage: python3 packaging/managers.py VERSION FOLDER

FOLDER holds the files of the release with their SHA256SUMS. This changes the
manifests in packaging/winget, bucket and Casks, and writes hoardling-update.toml
into FOLDER. It commits and sends nothing. docs/releasing.md says when to run it.
"""

import datetime
import hashlib
import json
import re
import sys
from pathlib import Path

ROOT = Path(__file__).parent.parent
RELEASES = "https://github.com/tinywifi/hoardling/releases"


def checked(folder, name, sums):
    """The size and the hash of a file, which has to be the one in SHA256SUMS."""
    data = (folder / name).read_bytes()
    digest = hashlib.sha256(data).hexdigest()
    if f"{digest}  {name}" not in sums:
        sys.exit(f"{name} is not the file that SHA256SUMS names")
    return len(data), digest


def fill(path, **values):
    """Puts new values behind the keys, which all have to be there."""
    text = path.read_text("utf-8")
    for key, value in values.items():
        text, found = re.subn(rf"(?m)^( *{key}:? ).*$", lambda m: m[1] + value, text)
        if not found:
            sys.exit(f"{path} has no {key}")
    path.write_text(text, "utf-8", newline="\n")


def main(version, folder, root=ROOT):
    if not re.fullmatch(r"\d+\.\d+\.\d+", version):
        sys.exit(f"{version} is no version of a finished release, such as 1.2.0")
    folder = Path(folder)
    sums = (folder / "SHA256SUMS").read_text("utf-8").splitlines()
    today = datetime.date.today().isoformat()
    base = f"{RELEASES}/download/v{version}"
    names = {
        "setup": f"Hoardling-{version}-setup.exe",
        "64bit": f"Hoardling-{version}-x64-portable.zip",
        "arm64": f"Hoardling-{version}-arm64-portable.zip",
        "macos": f"Hoardling-{version}-macos.dmg",
    }
    sizes, hashes = {}, {}
    for key, name in names.items():
        sizes[key], hashes[key] = checked(folder, name, sums)

    winget = root / "packaging/winget"
    for path in winget.glob("*.yaml"):
        fill(path, PackageVersion=version)
    fill(
        winget / "tinywifi.Hoardling.installer.yaml",
        ReleaseDate=today,
        InstallerUrl=f"{base}/{names['setup']}",
        InstallerSha256=hashes["setup"].upper(),
    )
    fill(winget / "tinywifi.Hoardling.locale.en-US.yaml", ReleaseNotesUrl=f"{RELEASES}/tag/v{version}")

    path = root / "bucket/hoardling.json"
    scoop = json.loads(path.read_text("utf-8"))
    scoop["version"] = version
    for arch, entry in scoop["architecture"].items():
        entry.update(url=f"{base}/{names[arch]}", hash=hashes[arch])
    path.write_text(json.dumps(scoop, indent=4, ensure_ascii=False) + "\n", "utf-8", newline="\n")

    fill(root / "Casks/hoardling.rb", version=f'"{version}"', sha256=f'"{hashes["macos"]}"')

    update = f'version = "{version}"\ndate = {today}\n'
    for platform, key in ("windows-x86_64", "setup"), ("windows-aarch64", "setup"), ("macos", "macos"):
        update += (
            f'\n[{platform}]\nfile = "{names[key]}"\nsize = {sizes[key]}\n'
            f'sha256 = "{hashes[key]}"\nurl = "{base}/{names[key]}"\n'
        )
    (folder / "hoardling-update.toml").write_text(update, "utf-8", newline="\n")


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    main(*sys.argv[1:])
