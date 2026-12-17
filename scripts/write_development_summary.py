#!/usr/bin/env python3
"""Inspect a local development image. Never produce a release lock."""

import argparse
import json
import subprocess
from pathlib import Path

from write_release_summary import DIGEST, HEX_40, ROOT, contract_summary


def read(*args):
    return subprocess.check_output(args, cwd=ROOT, text=True).strip()


def inspect(reference):
    image, = json.loads(read("docker", "image", "inspect", reference))
    labels = image["Config"]["Labels"]
    source = labels["org.opencontainers.image.revision"]
    version = labels["org.opencontainers.image.version"]
    if not HEX_40.fullmatch(source) or not DIGEST.fullmatch(image["Id"]):
        raise ValueError("invalid source revision or image ID")
    if (image["Os"], image["Architecture"]) != ("linux", "amd64"):
        raise ValueError("expected linux/amd64")
    patch = read("git", "show", source + ":PATCH_VERSION")
    if version != "1.1.16-patch-v" + patch:
        raise ValueError("image version disagrees with PATCH_VERSION")
    contracts = contract_summary()
    for spec in contracts.values():
        path = spec["path"]
        if (ROOT / path).read_bytes() != subprocess.check_output(
            ["git", "show", source + ":" + path], cwd=ROOT
        ):
            raise ValueError("contract differs from image revision: " + path)
    return {
        "kind": "starry-development",
        "version": version,
        "source_commit": source,
        "platform": "linux/amd64",
        "local_reference": reference,
        "local_image_id": image["Id"],
        "index_digest": None,
        "platform_digest": None,
        "reason": "Unpublished local image",
        "contracts": contracts,
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("reference")
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    summary = inspect(args.reference)
    with args.output.open("x", encoding="utf-8") as stream:
        json.dump(summary, stream, indent=2, sort_keys=True)
        stream.write("\n")
