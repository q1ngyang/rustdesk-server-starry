#!/usr/bin/env python3
"""Cross-check the archived Linux 1.4.1 lab group without contacting any service."""
from collections import Counter
from datetime import datetime
import hashlib
import json
from pathlib import Path
import re
import sys


def read(path):
    return json.loads(path.read_bytes())


def digest(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def verify(root):
    repo = Path(__file__).resolve().parents[1]
    contract = repo / "contracts/patch/v1"
    matrix = read(contract / "compatibility.json")
    summary = read(repo / "docs/releases/patch-v1.4.1-linux-amd64.json")
    assert matrix["candidate"] == summary["version"]
    assert summary["release"] == "BLOCKED"
    ev = root / "evidence"
    for group, files in summary["sha256"].items():
        for name, sha in files.items():
            assert digest(root / group / name) == sha, name
    for group, manifest in (("baseline", "base.sha"), ("candidate", "tree.sha")):
        files = {line[66:]: line[:64] for line in (ev / manifest).read_text().splitlines()}
        for name, sha in summary["generated"][group].items():
            assert files["./" + name] == sha
    assert summary["official_client"]["manifest_sha256"] == digest(ev / "official-client.sha256")
    assert summary["kessoku"]["asset_list_sha256"] == digest(ev / "kessoku-legacy.txt")
    assert "UDP 21116 FAIL" in (ev / "red.log").read_text()
    assert (ev / "final-nat.log").read_text().count("PASS") == 2
    assert set((ev / "wire.log").read_text().splitlines()) == {"PASS normal", "PASS disabled", "PASS forced"}
    results = (ev / "rust.txt").read_text()
    passed = [int(s) for s in re.findall(r"ok\. (\d+) passed", results)]
    assert sum(passed[:-1]) == summary["tests"]["rust_default"] and passed[-1] == 2
    assert "PASS static process counters" in (ev / "static.txt").read_text()
    assert (ev / "static.txt").read_text().count("PASS legacy") == 2
    paths = [line.split()[:3] for line in (ev / "paths").read_text().splitlines()]
    assert {p.stem[5:] for p in ev.glob("s141-*.json")} == summary["paths"].keys()
    for key, case in summary["paths"].items():
        sample = read(ev / f"s141-{key}.json")
        controller = sample["direction"][0]
        start, end = [datetime.fromisoformat(sample[k]) for k in ("dial", "end")]
        selected = [path for name, t, path in paths if name == controller
                    and start <= datetime.fromisoformat(t) <= end]
        assert selected == ([case["selected"]] if case["selected"] else []), key
        assert case["frame"] == bool(sample["log"]["frame"] and sample.get("visible_red"))
        assert case["keyboard"] == bool(sample.get("remote_matched") and sample.get("visible_green"))
        assert case["paired"] == sample["paired"]
        assert sample["success"] == (case["frame"] and case["keyboard"]) == (key != "late-ba")
        if "socket_samples" in case:
            pairs = read(ev / ("ports-" + sample["direction"] + ".json"))
            assert case["selected"] == "UDP" and len(pairs) == case["socket_samples"] >= 2
            assert all(r["a"][0] == r["b"][0][::-1] for r in pairs)
        if case["selected"] == "UDP":
            assert sum(v["peerudp"] for v in sample["peer_bytes"].values()) == case["peer_udp_bytes"] > 10000
        if case["selected"] in ("WebSocket", "Relay"):
            assert case["paired"] and sum(sample["hbbr_network_bytes"].values()) > 10000
    for suffix in ("expected", "guest", "controller"):
        hashes = [s.split()[0] for s in (ev / ("candidate." + suffix)).read_text().splitlines()]
        assert summary["file"]["sha256"] == hashes
    for name, state in summary["readiness"].items():
        assert read(ev / ("ready-" + name + ".json"))["ready"] == state
    assert summary["readiness"]["down"]["reason"] == "PATH_FAILED"
    assert summary["static"] == read(ev / "relays-current.json")
    for legacy in ["hbbs", "hbbr"]:
        items = read(ev / f"relays-old-{legacy}.json")
        assert all(row["rx"] is None and row["tx"] is None for rows in items.values() for row in rows)
    reports = (ev / "fleet.txt").read_text()
    for case in summary["fleet"]["variants"]:
        assert f"fleet-{case}.log" in reports
    assert "signed attempts 3 credited 1" in reports
    assert "PASS exact final bytes for both actual workers 4098" in reports
    assert "PASS blocked outbox refused stop" in reports
    print("Verified local evidence, including retained failure", Counter(c["selected"] for c in summary["paths"].values()))


if __name__ == "__main__":
    if len(sys.argv) != 2 or not __debug__:
        sys.exit("Usage: check_patch_evidence.py UNPACKED_LINUX_141_GROUP")
    verify(Path(sys.argv[1]))
