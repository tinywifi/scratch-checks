"""Writes the licences of everything linked into Hoardling to one text file.

usage: python3 packaging/notices.py OUTPUT

Stops if a dependency has no licence we accept, so nothing under the GPL ships.
"""

import json
import os
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).parent.parent
TARGETS = [
    "x86_64-pc-windows-msvc",
    "aarch64-pc-windows-msvc",
    "x86_64-apple-darwin",
    "aarch64-apple-darwin",
]
ACCEPTED = {
    "0BSD",
    "Apache-2.0",
    "Apache-2.0 WITH LLVM-exception",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "BSL-1.0",
    "CC0-1.0",
    "ISC",
    "LicenseRef-Slint-Royalty-free-2.0",
    "MIT",
    "Unicode-3.0",
    "Unlicense",
    "Zlib",
}
# Accepted for one package and no other. Its licence asks that people are told
# where to get the source, which the notices do.
EXCEPTIONS = {"smartstring": "MPL-2.0+"}
LICENCE_FILE = re.compile(r"((un)?licen[sc]e|copying|copyright|notice)[^.]*(\.0)?(\.(md|txt|mit|apache))?$", re.I)


def accepted(expression, package=None):
    allowed = ACCEPTED | {EXCEPTIONS.get(package)}
    # What is left after the substitution is only True, False, and, or, brackets.
    words = {"AND": "and", "OR": "or"}
    logic = re.sub(
        r"[^\s()]+( WITH [^\s()]+)?",
        lambda m: words.get(m[0]) or str(m[0] in allowed),
        expression.replace("/", " OR "),
    )
    return eval(logic)


def linked_packages(target):
    command = [os.environ.get("CARGO", "cargo"), "metadata", "--format-version=1", "--locked"]
    done = subprocess.run(
        [*command, "--filter-platform", target], cwd=ROOT, stdout=subprocess.PIPE, check=True
    )
    data = json.loads(done.stdout)
    packages = {p["id"]: p for p in data["packages"]}
    nodes = {n["id"]: n for n in data["resolve"]["nodes"]}
    waiting = [p["id"] for p in data["packages"] if p["name"] == "hoardling" and not p["source"]]
    found = {}
    while waiting:
        this = waiting.pop()
        if this in found:
            continue
        found[this] = packages[this]
        for dep in nodes[this]["deps"]:
            if any(kind["kind"] is None for kind in dep["dep_kinds"]):
                waiting.append(dep["pkg"])
    return {key: p for key, p in found.items() if p["source"]}


def shipped_texts(package):
    folder = Path(package["manifest_path"]).parent
    for path in sorted(folder.rglob("*")):
        named = path.parent.name == "LICENSES" or LICENCE_FILE.match(path.name)
        if not named or not path.is_file():
            continue
        # A package offered under several licences ships the ones we don't use too.
        if path.stem.startswith("LicenseRef-") and path.stem not in ACCEPTED:
            continue
        text = path.read_text("utf-8", errors="replace").replace("\r\n", "\n").strip()
        if text and "GNU GENERAL PUBLIC LICENSE" not in text[:400]:
            yield text


def standard_text(package):
    for name in ("MIT", "Apache-2.0", "BSL-1.0"):
        if re.search(rf"(^|[\s(/]){re.escape(name)}($|[\s)/])", package["license"]):
            who = ", ".join(re.sub(r"\s*<.*?>", "", a) for a in package["authors"])
            text = (ROOT / f"packaging/licences/{name}.txt").read_text("utf-8").strip()
            return f"Copyright (c) {who or 'the ' + package['name'] + ' authors'}\n\n{text}"
    sys.exit(f"{package['name']} ships no licence file: add the {package['license']} text")


def main(output):
    assert LICENCE_FILE.match("license-apache-2.0") and not LICENCE_FILE.match("license.rs")
    assert accepted("(MIT/Apache-2.0) AND Unicode-3.0") and not accepted("MIT AND GPL-3.0-only")
    assert accepted("MPL-2.0+", "smartstring") and not accepted("MPL-2.0+", "other")
    packages = {}
    for target in TARGETS:
        packages.update(linked_packages(target))
    # cargo does not list the standard library, which is in every program, and lists the C
    # source of SQLCipher as a build tool.
    std = (ROOT / "packaging/licences/rust-std.txt").read_text("utf-8").strip()
    sqlcipher = (ROOT / "packaging/licences/SQLCipher.txt").read_text("utf-8").strip()
    users = {
        std: ["Rust standard library (MIT OR Apache-2.0) https://github.com/rust-lang/rust"],
        sqlcipher: ["SQLCipher (BSD-3-Clause) https://github.com/sqlcipher/sqlcipher"],
    }
    for package in sorted(packages.values(), key=lambda p: (p["name"], p["version"])):
        if not accepted(package["license"] or "none", package["name"]):
            sys.exit(f"{package['name']}: licence {package['license']} is not on the list")
        line = f"{package['name']} {package['version']} ({package['license']}) {package['repository'] or ''}"
        if package["name"] in EXCEPTIONS:
            line = f"{line.rstrip()}\nSource code of this version: https://crates.io/api/v1/crates/{package['name']}/{package['version']}/download"
        for text in list(shipped_texts(package)) or [standard_text(package)]:
            users.setdefault(text, []).append(line.rstrip())
    parts = [
        "Hoardling is built with the software below. Where a package offers a choice of\n"
        "licences, Hoardling uses it under the ones printed here."
    ]
    for text, lines in users.items():
        parts.append("-" * 72 + "\n" + "\n".join(dict.fromkeys(lines)) + "\n\n" + text)
    Path(output).write_text("\n\n".join(parts) + "\n", "utf-8", newline="\n")
    print(f"{output}: {len(packages)} packages, {len(users)} licence texts")


main(sys.argv[1])
