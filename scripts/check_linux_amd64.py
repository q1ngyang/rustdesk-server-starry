#!/usr/bin/env python3
"""Check the four native Linux amd64 files before handoff or image assembly."""
import hashlib
import os
from pathlib import Path
import re
import subprocess
import sys


BINARIES = ("hbbs", "hbbr", "starry-control-agent", "rustdesk-utils")


def inspect(path):
    if path.is_symlink() or not path.is_file() or not os.access(path, os.X_OK):
        raise ValueError(f"missing regular executable: {path.name}")
    with path.open("rb") as f:
        hdr = f.read(20)
        if (hdr[:7] != b"\x7fELF\x02\x01\x01" or hdr[16:18] not in (b"\x02\x00", b"\x03\x00")
                or hdr[18:20] != b"\x3e\x00"):
            raise ValueError(f"expected amd64 executable: {path.name}")
        f.seek(0)
        sha = hashlib.file_digest(f, "sha256").hexdigest()
    info = subprocess.check_output(
        ["readelf", "-W", "-l", "-d", "-V", str(path.resolve())],
        text=True, env=dict(os.environ, LC_ALL="C"),
    )
    if not re.search(r"^\s*LOAD\s+", info, re.M) or re.search(
        r"^\s*INTERP\s+|\(NEEDED\)|\bGLIBC_", info, re.M
    ):
        raise ValueError(f"expected a static Linux executable: {path.name}")
    return sha


def main(folder):
    lines = [f"{inspect(folder / name)}  {name}" for name in BINARIES]
    print("\n".join(lines))


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit("usage: check_linux_amd64.py BINARY_DIRECTORY")
    try:
        main(Path(sys.argv[1]))
    except (ValueError, OSError, subprocess.CalledProcessError) as err:
        sys.exit(str(err))
