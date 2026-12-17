"""A deterministic country MMDB containing only six RFC 5737 lab IPs."""
import ipaddress
import sys
from pathlib import Path


def encode(value):
    """Subset of MaxMind DB types used in this fixture. No data pointers."""
    if isinstance(value, bytes):
        return value
    if isinstance(value, str):
        raw = value.encode("utf-8")
        if len(raw) >= 29:
            raise ValueError("fixture strings must be short")
        return bytes([0x40 + len(raw)]) + raw
    if isinstance(value, dict):
        return bytes([0xE0 + len(value)]) + b"".join(
            encode(k) + encode(v) for k, v in value.items()
        )
    if isinstance(value, list):
        return bytes([len(value), 11 - 7]) + b"".join(encode(v) for v in value)
    raise ValueError(value)


def number(kind, value):
    raw = value.to_bytes((value.bit_length() + 7) // 8, "big")
    if kind < 8:
        return bytes([(kind << 5) + len(raw)]) + raw
    return bytes([len(raw), kind - 7]) + raw


def database():
    nodes = [[None, None]]
    countries = {"JP": "192.0.2", "SG": "198.51.100"}
    for iso, prefix in countries.items():
        for end in range(10, 13):
            address = int(ipaddress.IPv4Address(f"{prefix}.{end}"))
            current = 0
            for pos in range(31, 0, -1):
                bit = (address >> pos) & 1
                if nodes[current][bit] is None:
                    nodes[current][bit] = len(nodes)
                    nodes.append([None, None])
                current = nodes[current][bit]
            nodes[current][address & 1] = iso

    offsets = {None: len(nodes)}
    data = b""
    for iso in countries:
        offsets[iso] = len(nodes) + 16 + len(data)
        data += encode({"country": {"iso_code": iso}, "continent": {"code": "AS"}})
    tree = b"".join(
        offsets.get(value, value).to_bytes(3, "big")
        for pair in nodes
        for value in pair
    )
    metadata = encode({
        "binary_format_major_version": number(5, 2),
        "binary_format_minor_version": number(5, 0),
        "build_epoch": number(9, 1767225600),
        "database_type": "Starry-Lab-Country",
        "description": {"en": "Synthetic country test only"},
        "ip_version": number(5, 4),
        "languages": ["en"],
        "node_count": number(6, len(nodes)),
        "record_size": number(5, 24),
    })
    return tree + b"\0" * 16 + data + b"\xab\xcd\xefMaxMind.com" + metadata


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit("usage: country_fixture.py NEW_LAB_FILE.mmdb")
    with Path(sys.argv[1]).open("xb") as stream:
        stream.write(database())
