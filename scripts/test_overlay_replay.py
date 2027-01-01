#!/usr/bin/env python3
"""Replay clean pins twice, comparing the actual generated wire definitions to 1.5.5."""
import hashlib
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile


SERVER = "73523b31cfd25d77dee862e6fc9f5e1fb5e485ef"
COMMON = "4b066b1fbaa8d5d6f9b53cb1e5b25e484f229da1"
CLIENT = "f5fac24cd1167dc6018729672aace5ac7d2311b8a13555062cbaf161010a5448"
FIELDS = {
    "PunchHoleRequest": ("int32 udp_port", 7),
    "PunchHole": ("int32 udp_port", 4),
    "PunchHoleResponse": ("bool is_udp", 9),
    "TestNatResponse": ("int32 port", 1),
}


def digest(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def snapshot(root):
    return {str(p.relative_to(root)): digest(p) for p in root.rglob("*") if p.is_file()}


def verify(proto):
    for message, (field, tag) in FIELDS.items():
        body = re.search(r"message\s+" + message + r"\s*\{(.*?)\n\}", proto, re.S)[1]
        assert re.findall(r"\b(\w+\s+\w+)\s*=\s*" + str(tag) + r"\s*;", body) == [field]
    for field, tag in [("punch_hole_request", 8), ("punch_hole", 9), ("punch_hole_sent", 10),
                       ("punch_hole_response", 11), ("test_nat_request", 20), ("test_nat_response", 21)]:
        assert re.search(r"\b" + field + r"\s*=\s*" + str(tag) + r"\s*;", proto)


def replay(source, client, workspace, root):
    assert digest(client) == CLIENT, "use rendezvous.proto from hbb_common 4aa4ed26519b15ede45ca3fa5b955c687b4cd3ae"
    verify(client.read_text())
    for sub, repo, commit in (("", source, SERVER), ("libs/hbb_common", workspace, COMMON + ":libs/hbb_common")):
        dest = root / sub
        dest.mkdir(parents=True, exist_ok=True)
        data = subprocess.check_output(["git", "-C", repo, "archive", commit])
        subprocess.run(["tar", "xf", "-", "-C", dest], check=True, input=data)
    library = root / "libs/hbb_common"
    license_text = subprocess.check_output(["git", "-C", workspace, "show", COMMON + ":LICENCE"])
    assert license_text == Path(__file__).resolve().parents[1].joinpath("LICENSE").read_bytes()
    (library / "LICENCE").write_bytes(license_text)
    apply = [sys.executable, Path(__file__).with_name("apply_overlay.py").resolve(), root]
    subprocess.run(apply, check=True)
    first = snapshot(root)
    subprocess.run(apply, check=True)
    assert first == snapshot(root)
    proto = root / "libs/hbb_common/protos/rendezvous.proto"
    verify(proto.read_text())
    # Match the entire previous server wire schema, including connection type 4.
    assert digest(proto) == "575c975ced23cc679595329a2e701152918ec22d84cd35c176257eabca68ff1a"
    assert "VIEW_CAMERA = 4;" in client.read_text()
    assert "default_net" not in (root / "Cargo.lock").read_text()
    assert not (library / "src/fingerprint.rs").exists()
    assert "check_software_update" not in (root / "src/main.rs").read_text()
    assert "--software-url" in (root / "src/main.rs").read_text()
    # A stale file from the submodule must fail before changing the tree.
    (library / "src/fingerprint.rs").touch()
    rejected = subprocess.run(apply, capture_output=True)
    assert rejected.returncode != 0 and b"expected pinned RustDesk workspace" in rejected.stderr
    (library / "src/fingerprint.rs").unlink()
    assert snapshot(root) == first
    server = root / "src/rendezvous_server.rs"
    body = server.read_text()
    assert "self.udp_answer(phs, addr).await" in body
    assert "self.offer_udp(" in body and "self.handle_hole_sent(phs, addr, Some(socket))" not in body
    assert "native_punch::allow(addr, true)" in body
    print("PASS same files twice", len(first), "server", digest(server), "proto", digest(proto))


if __name__ == "__main__":
    if not __debug__ or len(sys.argv) != 4:
        sys.exit("Usage: test_overlay_replay.py SERVER_CHECKOUT OFFICIAL_155_PROTO RUSTDESK_CHECKOUT")
    work = Path(os.environ["DEV_TEMP_BASE"]).resolve()
    temp = Path(os.environ["TMPDIR"]).resolve()
    if not temp.is_dir() or not temp.is_relative_to(work):
        sys.exit("Use TMPDIR on the development volume")
    with tempfile.TemporaryDirectory(dir=temp) as scratch:
        replay(Path(sys.argv[1]), Path(sys.argv[2]), Path(sys.argv[3]), Path(scratch))
