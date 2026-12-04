"""Create the FrameCore Windows updater manifest for an already assembled ZIP."""

import argparse
import hashlib
import json
from pathlib import Path
import re
from zipfile import ZipFile


VERSION = r"(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)"


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path)
    archive = parser.parse_args().archive
    match = re.fullmatch(rf"FrameCore-({VERSION})-win-x64\.zip", archive.name)
    if not match:
        parser.error("Expected FrameCore-<version>-win-x64.zip")

    prefix = f"{archive.stem}/"
    with ZipFile(archive) as package:
        names = package.namelist()
        presentmon = [
            name.removeprefix(prefix)
            for name in names
            if re.fullmatch(rf"{re.escape(prefix)}PresentMon-{VERSION}-x64\.exe", name)
        ]
        if names.count(f"{prefix}FrameCore.exe") != 1 or len(presentmon) != 1:
            parser.error("Expected exactly one packaged FrameCore and PresentMon")
        if package.testzip() is not None:
            parser.error("The package failed its ZIP integrity check")

    sha256 = hashlib.sha256()
    git_blob = hashlib.sha1(f"blob {archive.stat().st_size}\0".encode(), usedforsecurity=False)
    with archive.open("rb") as package:
        for chunk in iter(lambda: package.read(1 << 20), b""):
            sha256.update(chunk)
            git_blob.update(chunk)
    manifest = {
        "version": match[1],
        "sha256": sha256.hexdigest(),
        "git_blob": git_blob.hexdigest(),
        "presentmon": presentmon[0],
    }
    path = archive.with_name("update-win-x64.json")
    path.write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    print(path)


if __name__ == "__main__":
    main()
