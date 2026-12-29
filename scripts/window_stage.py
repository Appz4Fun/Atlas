"""Private disposable staging. One transaction per synchronized provider slice."""

import hashlib
import sqlite3
import sys
import time
from email.utils import parsedate_to_datetime
from pathlib import Path

from overview_recover import ID, SUBJECT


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
            for line in rows:
                fields = line.rstrip(b"\r\n").split(b"\t")
                if len(fields) != 9:
                    continue
                group, _, subject, author, date, mid, _, length, _ = fields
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
    finally:
        db.close()


if __name__ == "__main__":
    stage(Path(sys.argv[1]), sys.argv[2], int(sys.argv[3]), sys.stdin.buffer)
