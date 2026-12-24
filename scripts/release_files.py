#!/usr/bin/env python3
"""The parts of a release that NoteDeck's update check reads. Used by .github/workflows/build.yml.

    release_files.py check v1.2.3            # before the build: is everything there for this release?
    release_files.py notes v1.2.3            # what CHANGELOG.md says about it
    release_files.py manifest v1.2.3 DIR     # DIR/latest.json, from the installers and .sig files in DIR
"""
import json
import re
import sys
from datetime import datetime, timezone
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DOWNLOADS = "https://github.com/snehangshu2002/notedeck/releases/download"
# Only what NoteDeck installs itself. The .deb and .msi read the version and the notes of the entry
# for their system, and never install the file in it.
PACKAGES = {"linux-x86_64": "*.AppImage", "windows-x86_64": "*-setup.exe"}


def notes(version):
    text = (ROOT / "CHANGELOG.md").read_text(encoding="utf-8")
    found = re.search(rf"^## {re.escape(version)}(?: [^\n]*)?\n(.*?)(?=^## |\Z)", text, re.M | re.S)
    if not found or not found[1].strip():
        sys.exit(f"CHANGELOG.md has no '## {version} (date)' section: rename 'Unreleased' and commit that first")
    return found[1].strip()


def check(version):
    conf = json.loads((ROOT / "src-tauri/tauri.conf.json").read_text(encoding="utf-8"))
    if conf["version"] != version:
        sys.exit(f"The tag is {version}, but tauri.conf.json has {conf['version']}")
    if not conf["plugins"]["updater"]["pubkey"]:
        sys.exit("There is no update key in tauri.conf.json: run scripts/setup-update-key.sh")
    # The APT repository, `apt upgrade` and the update check all look for the package `notedeck`.
    linux = json.loads((ROOT / "src-tauri/tauri.linux.conf.json").read_text(encoding="utf-8"))
    if linux.get("productName") != "notedeck":
        sys.exit("productName in tauri.linux.conf.json has to be notedeck: it names the .deb package")
    notes(version)


def manifest(tag, version, folder):
    platforms = {}
    for platform, pattern in PACKAGES.items():
        files = list(folder.rglob(pattern))
        if len(files) != 1:
            sys.exit(f"expected one {pattern} in {folder}, found {len(files)}")
        signature = files[0].with_name(files[0].name + ".sig")
        if not signature.exists():
            sys.exit(f"{files[0].name} is not signed")
        platforms[platform] = {"signature": signature.read_text(encoding="utf-8").strip(), "url": f"{DOWNLOADS}/{tag}/{files[0].name}"}
    now = datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    out = {"version": version, "notes": notes(version), "pub_date": now, "platforms": platforms}
    (folder / "latest.json").write_text(json.dumps(out, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")


def main():
    if len(sys.argv) < 3 or sys.argv[1] not in ("check", "notes", "manifest") or (sys.argv[1] == "manifest") != (len(sys.argv) == 4):
        sys.exit(__doc__)
    what, tag = sys.argv[1:3]
    version = tag.removeprefix("v")
    if what == "check":
        check(version)
    elif what == "notes":
        print(notes(version))
    else:
        manifest(tag, version, Path(sys.argv[3]))


if __name__ == "__main__":
    main()
