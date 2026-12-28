"""Offline XOVER/BODY recovery. Inputs and generated maps are private."""

import argparse
import collections
import hashlib
import os
import re
import struct
import zlib
from email.utils import parsedate_to_datetime
from pathlib import Path

MAGIC = b"PAR2\0PKT"
MAX = 4 << 20
TABLE = bytes((n - 42) % 256 for n in range(256))


def md5(data):
    return hashlib.md5(data, usedforsecurity=False).digest()


def decode(body):
    """One dot-unstuffed NNTP body, including yEnc controls."""
    if body.count(b"\n") > 65536:
        return
    lines = body.strip(b"\r\n").split(b"\r\n")
    if len(lines) < 3:
        return
    head = re.fullmatch(
        rb"=ybegin (?:part=(\d{1,8}) (?:total=(\d{1,8}) )?)?line=\d+ size=(\d{1,16}) name=.+", lines[0]
    )
    if not head:
        return
    size = int(head[3])
    part = int(head[1] or 1)
    total = int(head[2]) if head[2] else (None if head[1] else 1)
    if not 1 <= part <= (150000 if total is None else total) <= 150000:
        return
    start, end = 1, size
    if head[1]:
        pos = re.fullmatch(rb"=ypart begin=(\d{1,16}) end=(\d{1,16})(?: size=(\d{1,16}))?", lines[1])
        if not pos:
            return
        start, end = int(pos[1]), int(pos[2])
        if pos[3] and int(pos[3]) != end - start + 1:
            return
    tail = re.fullmatch(
        rb"=yend size=(\d{1,9})(?: part=(\d{1,8}))?(?: pcrc32=([\da-fA-F]{1,8}))?(?: crc32=([\da-fA-F]{1,8}))?",
        lines[-1],
    )
    if not tail or int(tail[2] or part) != part:
        return
    crc = tail[3] if head[1] else tail[4]
    if not crc or not 1 <= start <= end <= size:
        return
    wire = b"".join(lines[2 if head[1] else 1 : -1])
    data = re.sub(rb"=(.)", lambda m: bytes([(m[1][0] - 64) % 256]), wire, flags=re.DOTALL).translate(TABLE)
    if len(data) == int(tail[1]) == end - start + 1 and zlib.crc32(data) == int(crc, 16):
        return size, part, total, start - 1, data


def packets(data):
    offset = 0
    while True:
        offset = data.find(MAGIC, offset)
        if offset < 0 or offset + 64 > len(data):
            return
        length = int.from_bytes(data[offset + 8 : offset + 16], "little")
        if length < 64 or length % 4 or offset + length > len(data):
            offset += 1
            continue
        packet = data[offset : offset + length]
        offset += length
        if md5(packet[32:]) == packet[16:32] and packet[48:56] == b"PAR 2.0\0":
            yield packet[32:48], packet[56:64].rstrip(b"\0"), packet[64:]


def split_starts(data):
    """Possible packet starts whose bytes continue into another article."""
    pos = data.find(MAGIC)
    while pos >= 0:
        available = len(data) - pos
        if available < 16 or int.from_bytes(data[pos + 8 : pos + 16], "little") > available:
            yield pos
        pos = data.find(MAGIC, pos + 1)
    for n in range(1, min(len(data) + 1, len(MAGIC))):
        if data.endswith(MAGIC[:n]):
            yield len(data) - n


def split_packets(rows, starts):
    """Explore contiguous yEnc ranges. Only a complete packet digest establishes a match."""
    budget = 8 << 30
    for size, seeds in starts.items():
        following = collections.defaultdict(list)
        for offset, number, count, path in rows[size]:
            following[offset, number].append((count, path))
        for offset, number, count, prefix in seeds:
            pending = [(offset, number, count, prefix)]
            reads = 512
            remaining = 256 << 20
            while pending:
                pos, part, total, data = pending.pop()
                if data[:8] != MAGIC[: len(data)]:
                    continue
                length = MAX
                if len(data) >= 16:
                    length = int.from_bytes(data[8:16], "little")
                    if not 64 <= length <= MAX or length % 4:
                        continue
                    if len(data) >= length:
                        yield from packets(data[:length])
                        continue
                if total is not None and part >= total:
                    continue
                for declared, path in following.get((pos, part + 1), ()):
                    if total and declared and total != declared:
                        continue
                    reads -= 1
                    if reads < 0:
                        raise ValueError("split the evidence window")
                    body = read(path)
                    budget -= len(body) + len(data)
                    if budget < 0:
                        raise ValueError("split the evidence window")
                    decoded = decode(body)
                    if not decoded or decoded[:4] != (size, part + 1, declared, pos):
                        continue
                    chunk = decoded[-1]
                    remaining -= len(data) + len(chunk)
                    if remaining < 0:
                        raise ValueError("split the evidence window")
                    pending.append(
                        (pos + len(chunk), part + 1, total or declared, data + chunk[: length - len(data)])
                    )


def descriptors(records):
    main, desc, checks = {}, {}, {}

    def put(table, key, value):
        if table.setdefault(key, value) != value:
            table[key] = None

    for sid, kind, body in records:
        key = sid, body[:16]
        if kind == b"Main" and len(body) >= 28 and md5(body) == sid:
            block, count = struct.unpack_from("<QI", body)
            if (
                (len(body) - 12) % 16 == 0
                and 0 < block <= 64 << 20
                and not block % 4
                and 0 < count <= 4096
                and len(body) >= 12 + 16 * count
            ):
                for i in range(count):
                    if len(main) >= 150000:
                        raise ValueError("split the evidence window")
                    put(main, (sid, body[12 + i * 16 : 28 + i * 16]), block)
        elif kind == b"FileDesc" and 56 < len(body) <= 256:
            raw = body[56:].rstrip(b"\0")
            if (
                len(body) - 56 - len(raw) <= 3
                and md5(body[32:56] + raw) == body[:16]
                and re.fullmatch(rb"[ -~]+\.mkv", raw, re.IGNORECASE)
                and not any(c in raw for c in b'/"\\')
            ):
                put(
                    desc, key, (raw.decode(), int.from_bytes(body[48:56], "little"), body[16:32], body[32:48])
                )
        elif kind == b"IFSC" and len(body) >= 36:
            put(checks, key, body[16:])
    for key, item in desc.items():
        block = main.get(key)
        slices = checks.get(key)
        if item and block and slices and len(slices) == 20 * ((item[1] + block - 1) // block):
            yield (*item, block, slices)


def verify(desc, rows):
    """Select unique slice matches, carrying the last article across slices."""
    _name, size, whole, prefix, block, checks = desc
    by_offset = collections.defaultdict(list)
    seen = {}
    for row in rows:
        identity = row[:3], row[5]
        if row[4] in seen:
            if seen[row[4]] != identity:
                return
            continue
        seen[row[4]] = identity
        by_offset[row[0]].append(row)
    chosen = []
    pending = b""
    digest = hashlib.md5(usedforsecurity=False)
    first = bytearray()
    for i, start in enumerate(range(0, size, block)):
        needed = min(size - start, block)
        work = [(pending, [])]
        match = None
        budget = 512
        remaining = 256 << 20
        while work:
            data, selected = work.pop()
            if len(data) < needed:
                options = by_offset.get(start + len(data), ())
                budget -= len(options)
                if budget < 0:
                    return
                for row in options:
                    offset, number, count, path, *_ = row
                    if number != len(chosen) + len(selected) + 1:
                        continue
                    decoded = decode(read(path))
                    if decoded and decoded[:4] == (size, number, count, offset):
                        remaining -= len(decoded[-1]) + (len(data) if len(options) > 1 else 0)
                        if remaining < 0:
                            return
                        if len(options) == 1:
                            if not isinstance(data, bytearray):
                                data = bytearray(data)
                            data.extend(decoded[-1])
                            work.append((data, selected + [row]))
                        else:
                            work.append((data + decoded[-1], selected + [row]))
                continue
            chunk = data[:needed]
            padded = chunk.ljust(block, b"\0")
            if md5(padded) + struct.pack("<I", zlib.crc32(padded)) != checks[i * 20 : i * 20 + 20]:
                continue
            if match is not None:
                return
            match = chunk, data[needed:], selected
        if not match:
            return
        chunk, pending, selected = match
        digest.update(chunk)
        first.extend(chunk[: 16384 - len(first)])
        chosen.extend(selected)
    if (
        chosen
        and not pending
        and digest.digest() == whole
        and md5(first) == prefix
        and all(r[2] is None or r[2] == len(chosen) for r in chosen)
        and len({r[4] for r in chosen}) == len(chosen)
    ):
        return chosen


def read(path):
    with path.open("rb") as f:
        data = f.read(MAX + 1)
    return data if len(data) <= MAX else b""


def recover(root, schema, output):
    rows = collections.defaultdict(list)
    records = set()
    record_bytes = 0
    stats = collections.Counter()
    fragments = collections.defaultdict(list)
    starts = collections.defaultdict(list)
    saved = 0

    def collect(items):
        nonlocal record_bytes
        for packet in items:
            if packet[1] in (b"Main", b"FileDesc", b"IFSC") and packet not in records:
                record_bytes += len(packet[2])
                if record_bytes > 128 << 20 or len(records) >= 65536:
                    raise ValueError("split the evidence window")
                records.add(packet)

    for overview in sorted(root.glob("*/overview")):
        group = overview.parent.name
        if not re.fullmatch(r"alt\.binaries\.[a-zA-Z0-9._-]{1,180}", group):
            continue
        with overview.open("rb") as f:
            for line in f:
                fields = line.split(b"\t")
                if len(fields) < 7 or not re.fullmatch(rb"\d{1,20}", fields[0]):
                    continue
                mid = re.fullmatch(rb"<([!-;=?A-~]+@[!-;=?A-~]+)>", fields[4])
                if (
                    not mid
                    or len(fields[4]) > 258
                    or not re.fullmatch(rb"\d{1,8}", fields[6])
                    or not 1 <= int(fields[6]) <= 16777216
                ):
                    continue
                path = overview.parent / fields[0].decode()
                if not path.is_file():
                    continue
                stats["bodies"] += 1
                if stats["bodies"] > 300000:
                    raise ValueError("split the evidence window")
                decoded = decode(read(path))
                if not decoded:
                    continue
                stats["decoded"] += 1
                size, number, count, offset, data = decoded
                collect(packets(data))
                fragments[size].append((offset, number, count, path))
                if offset + len(data) < size:
                    for start in split_starts(data):
                        saved += len(data) - start + 128
                        if saved > 128 << 20:
                            raise ValueError("split the evidence window")
                        starts[size].append((offset + len(data), number, count, data[start:]))
                try:
                    date = parsedate_to_datetime(fields[3].decode("ascii"))
                    if date.utcoffset() is None:
                        continue
                    posted = int(date.timestamp())
                except (ValueError, OverflowError, OSError):
                    continue
                rows[size].append(
                    (offset, number, count, path, mid[1].decode(), int(fields[6]), group, posted)
                )
    collect(split_packets(fragments, starts))
    stats["packets"] = len(records)
    candidates = set(descriptors(records))
    labels = collections.defaultdict(set)
    for desc in candidates:
        labels[desc[1:4]].add(desc[0])
    emitted = set()
    for desc in candidates:
        stats["descriptors"] += 1
        if len(labels[desc[1:4]]) != 1:
            continue
        selected = verify(desc, rows[desc[1]])
        if not selected:
            continue
        group, posted = selected[0][-2:]
        body = f"{schema}\t{desc[0]}\t{group}\t{posted}\t{len(selected)}\tpar2-v1\n"
        body += "".join(f"{r[1]}\t{r[5]}\t{r[4]}\n" for r in selected)
        if len(body) > (16 << 20) - 65:
            continue
        digest = hashlib.sha256(body.encode()).hexdigest()
        if digest in emitted:
            continue
        emitted.add(digest)
        with (output / digest).open("xb") as f:
            f.write((digest + "\n" + body).encode())
        stats["verified"] += 1
    return stats


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument("schema")
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    if not re.fullmatch(r"[a-zA-Z_][a-zA-Z_0-9]*", args.schema):
        parser.error("invalid schema")
    os.umask(0o077)
    print(dict(recover(args.root, args.schema, args.output)))
