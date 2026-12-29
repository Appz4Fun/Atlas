"""Build candidate MKV maps from one private, single-provider XOVER capture."""

import argparse
import hashlib
import os
import re
from email.utils import parsedate_to_datetime
from pathlib import Path

SUBJECT = re.compile(rb'([^"]*)"([ -!#-~]{1,196}\.mkv)" yEnc \(([0-9]{1,6})/([0-9]{1,6})\)', re.IGNORECASE)
ID = re.compile(rb"<([!-;=?-~]+@[!-;=?-~]+)>")
MAX_ROWS = 300_000
MAX_BYTES = 128 << 20


def recover(overview, schema, output):
    """Reject mixed or incomplete postings. Atlas applies its tier rules at ingestion."""
    group = overview.parent.name
    if not re.fullmatch(r"alt\.binaries\.[a-zA-Z0-9._-]{1,180}", group):
        raise ValueError("invalid group")
    if not re.fullmatch(r"[a-zA-Z_][a-zA-Z_0-9]*", schema):
        raise ValueError("invalid schema")
    files = {}
    rejected = set()
    seen = set()
    articles = set()
    size = 0
    with overview.open("rb") as stream:
        for index in range(MAX_ROWS + 1):
            line = stream.readline(16385)
            if not line:
                break
            size += len(line)
            if index >= MAX_ROWS or size > MAX_BYTES or len(line) > 16384:
                raise ValueError("split the evidence window")
            fields = line.rstrip(b"\r\n").split(b"\t")
            if len(fields) < 8:
                raise ValueError("invalid overview row")
            article, subject, author, date, mid, _, length = fields[:7]
            match = SUBJECT.fullmatch(subject)
            if not match:
                continue
            prefix, name, part, total = match.groups()
            if (
                not re.search(rb"(?:^|[^a-z0-9])(?:bd)?remux(?:$|[^a-z0-9])", name, re.IGNORECASE)
                or b"/" in name
                or b"\\" in name
            ):
                continue
            identity = (author, prefix, total)
            key = name.lower()
            original, posting, parts = files.setdefault(key, (name, identity, {}))
            number, count = int(part), int(total)
            token = ID.fullmatch(mid)
            if (
                posting != identity
                or original != name
                or not author.strip()
                or not 1 <= number <= count <= 150000
                or number in parts
                or not token
                or mid.count(b"@") != 1
                or len(mid) > 258
                or not re.fullmatch(rb"[0-9]{1,8}", length)
                or not 1 <= int(length) <= 16777216
            ):
                rejected.add(key)
                continue
            if not re.fullmatch(rb"[1-9][0-9]{0,19}", article) or article in articles or mid in seen:
                raise ValueError("ambiguous overview identity")
            articles.add(article)
            seen.add(mid)
            try:
                posted = parsedate_to_datetime(date.decode("ascii"))
                if posted.utcoffset() is None:
                    raise ValueError("missing date offset")
                timestamp = int(posted.timestamp())
            except (ValueError, OverflowError, OSError):
                rejected.add(key)
                continue
            parts[number] = (timestamp, int(length), token[1].decode("ascii"))

    emitted = 0
    for key, (name, (_, _, total), parts) in files.items():
        if key in rejected or len(parts) != int(total):
            continue
        times = [row[0] for row in parts.values()]
        if max(times) - min(times) > 3 * 3600:
            continue
        body = f"{schema}\t{name.decode('ascii')}\t{group}\t{parts[1][0]}\t{len(parts)}\txover-v1\n"
        body += "".join(f"{i}\t{parts[i][1]}\t{parts[i][2]}\n" for i in range(1, len(parts) + 1))
        if len(body) > (16 << 20) - 65:
            continue
        digest = hashlib.sha256(body.encode()).hexdigest()
        with (output / digest).open("xb") as dest:
            dest.write((digest + "\n" + body).encode())
        emitted += 1
    return emitted


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("overview", type=Path)
    parser.add_argument("schema")
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    os.umask(0o077)
    print(recover(args.overview, args.schema, args.output))
