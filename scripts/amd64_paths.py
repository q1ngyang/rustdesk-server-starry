#!/usr/bin/env python3
"""Check Cargo's offline resolution and produce encoded rustc arguments."""
import json
from pathlib import Path
import sys


def compiler_flags(packages, vendor, replay, target, sysroot):
    roots = (vendor, replay, target, sysroot)
    if len(set(roots)) != len(roots) or any(
        not root.is_absolute() or any(c in str(root) for c in "\x1f=\r\n") for root in roots
    ):
        raise ValueError("expected four distinct absolute build paths")
    external = False
    for package in packages:
        local = package["source"] is None
        manifest = Path(package["manifest_path"]).resolve(strict=True)
        if not (manifest.is_relative_to(replay) if local else manifest.parent.parent == vendor):
            raise ValueError("Cargo resolved a package outside the selected source tree")
        external |= not local
    if not external:
        raise ValueError("no vendored packages resolved")
    labels = ("vendor", "src", "target", "sysroot")
    # rustc applies the last matching prefix first, including nested targets.
    pairs = sorted(zip(roots, labels), key=lambda pair: len(pair[0].parts))
    return "\x1f".join(f"--remap-path-prefix={root}=/cargo/{label}" for root, label in pairs)


if __name__ == "__main__":
    try:
        print(compiler_flags(json.load(sys.stdin)["packages"], *map(Path, sys.argv[1:])))
    except (KeyError, ValueError, OSError) as exc:
        sys.exit(str(exc))
