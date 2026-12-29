"""Private disposable staging. One transaction per synchronized provider slice."""

import hashlib
import re
import sqlite3
import sys
import time
from email.utils import parsedate_to_datetime
from pathlib import Path

from overview_recover import ID, SUBJECT


def ordered_rows(db, rows, end=0):
    """Stage a single slice on disk, then stream it in posting-time order."""
    db.execute("CREATE TEMP TABLE incoming(stamp INTEGER, mid BLOB, line BLOB)")
    for line in rows:
        fields = line.rstrip(b"\r\n").split(b"\t")
        if len(fields) != 9:
            continue
        try:
            dt = parsedate_to_datetime(fields[4].decode("ascii"))
            stamp = int(dt.timestamp()) if dt.utcoffset() is not None else None
        except (TypeError, ValueError, OverflowError, OSError):
            stamp = None
        token = ID.fullmatch(fields[5])
        mid = token[1] if token and fields[5].count(b"@") == 1 and len(fields[5]) <= 258 else None
        db.execute("INSERT INTO incoming VALUES(?,?,?)", (stamp, mid, line))
    db.execute("CREATE TABLE IF NOT EXISTS builder_headers(mid BLOB PRIMARY KEY, slice INTEGER) WITHOUT ROWID")
    db.execute("DELETE FROM builder_headers WHERE slice <= ?", (end - 1800,))
    inserted = db.execute(
        "INSERT OR IGNORE INTO builder_headers SELECT mid, ? FROM incoming WHERE mid IS NOT NULL", (end,)
    )
    return inserted.rowcount, db.execute("SELECT line FROM incoming ORDER BY stamp IS NULL, stamp, mid, line")


def stage(root, schema, end, rows):
    now = int(time.time())
    db = sqlite3.connect(root / "candidates.sqlite")
    try:
        with db:
            db.execute("""CREATE TABLE IF NOT EXISTS parts(
                name BLOB, part INTEGER, total INTEGER, stamp INTEGER, identity BLOB,
                source BLOB, bytes INTEGER, mid BLOB UNIQUE, slice INTEGER,
                PRIMARY KEY(name, part)) WITHOUT ROWID""")
            db.execute("CREATE TABLE IF NOT EXISTS rejected(name BLOB PRIMARY KEY, slice INTEGER)")
            db.execute("DELETE FROM parts WHERE slice <= ?", (end - 1800,))
            db.execute("DELETE FROM rejected WHERE slice <= ?", (end - 1800,))
            db.execute("""CREATE TABLE IF NOT EXISTS probes(
                mid BLOB PRIMARY KEY, layout BLOB, part INTEGER, source BLOB, slice INTEGER) WITHOUT ROWID""")
            db.execute("DELETE FROM probes WHERE slice <= ?", (end - 1800,))
            new_headers, ordered = ordered_rows(db, rows, end)
            for (line,) in ordered:
                fields = line.rstrip(b"\r\n").split(b"\t")
                if len(fields) != 9:
                    continue
                group, _, subject, author, date, mid, _, length, _ = fields
                probe = re.fullmatch(rb"yenc-([0-9]+-[0-9]+-[0-9]+) opaque [(]([0-9]+)/([0-9]+)[)]", subject)
                if probe:
                    token = ID.fullmatch(mid)
                    if token and mid.count(b"@") == 1 and len(mid) <= 258:
                        db.execute(
                            "INSERT OR IGNORE INTO probes VALUES(?,?,?,?,?)",
                            (token[1], probe[1], int(probe[2]), group, end),
                        )
                    continue
                match = SUBJECT.fullmatch(subject)
                if not match:
                    continue
                prefix, name, part, total = match.groups()
                if db.execute("SELECT 1 FROM rejected WHERE name=?", (name,)).fetchone():
                    continue
                number, count = int(part), int(total)
                token = ID.fullmatch(mid)
                identity = hashlib.sha256(author + b"\0" + prefix).digest()
                try:
                    dt = parsedate_to_datetime(date.decode("ascii"))
                    if (
                        dt.utcoffset() is None
                        or not 0 < int(dt.timestamp()) <= now
                        or not author.strip()
                        or not token
                        or mid.count(b"@") != 1
                        or len(mid) > 258
                        or not 0 < number <= count <= 150000
                        or not 0 < int(length) <= 16777216
                    ):
                        raise ValueError
                    previous = db.execute(
                        "SELECT name,part,total,stamp,identity,bytes FROM parts WHERE mid=?", (token[1],)
                    ).fetchone()
                    if previous:
                        if previous == (name, number, count, int(dt.timestamp()), identity, int(length)):
                            continue
                        db.execute("DELETE FROM parts WHERE name=?", (previous[0],))
                        db.execute("INSERT OR IGNORE INTO rejected VALUES(?,?)", (previous[0], end))
                        raise ValueError
                    db.execute(
                        "INSERT INTO parts VALUES(?,?,?,?,?,?,?,?,?)",
                        (name, number, count, int(dt.timestamp()), identity, group, int(length), token[1], end),
                    )
                except (TypeError, IndexError, ValueError, OverflowError, OSError, sqlite3.IntegrityError):
                    db.execute("DELETE FROM parts WHERE name=?", (name,))
                    db.execute("INSERT OR IGNORE INTO rejected VALUES(?,?)", (name, end))
            candidates = db.execute("""SELECT name, max(total), count(*), count(distinct identity),
                min(total), max(stamp)-min(stamp) FROM parts GROUP BY name""").fetchall()
            for name, total, size, identities, smallest, span in candidates:
                invalid = identities != 1 or smallest != total or span > 1800
                if not invalid and size < total:
                    continue
                if not invalid:
                    group, stamp = db.execute(
                        "SELECT source, stamp FROM parts WHERE name=? AND part=1", (name,)
                    ).fetchone()
                    body = f"{schema}\t{name.decode()}\t{group.decode()}\t{stamp}\t{total}\txover-v1\n".encode()
                    parts = db.execute("SELECT part, bytes, mid FROM parts WHERE name=? ORDER BY part", (name,))
                    body += b"".join(b"%d\t%d\t%s\n" % row for row in parts)
                    if len(body) <= (16 << 20) - 65:
                        digest = hashlib.sha256(body).hexdigest()
                        with (root / "ready" / digest).open("xb") as out:
                            out.write(digest.encode() + b"\n" + body)
                db.execute("DELETE FROM parts WHERE name=?", (name,))
                db.execute("INSERT OR IGNORE INTO rejected VALUES(?,?)", (name, end))
            leads = db.execute("SELECT count(*), count(distinct layout) FROM probes").fetchone()
            names = db.execute("SELECT count(distinct name) FROM parts").fetchone()[0]
        print(f"replay window: {leads[0]} opaque parts, {leads[1]} provisional layouts, {names} partial MKVs", flush=True)
        print(f"remux replay slice {end}: {new_headers} new distinct Message-IDs reached release assembly", flush=True)
    finally:
        db.close()


if __name__ == "__main__":
    stage(Path(sys.argv[1]), sys.argv[2], int(sys.argv[3]), sys.stdin.buffer)
