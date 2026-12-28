import os
import struct
import tempfile
import time
import unittest
import zlib
from pathlib import Path
from unittest.mock import patch

from par2_recover import MAGIC, decode, md5, recover


def packet(sid, kind, body):
    data = sid + b"PAR 2.0\0" + kind.ljust(8, b"\0") + body
    return MAGIC + struct.pack("<Q", len(data) + 32) + md5(data) + data


def index(content, *, wrong=False):
    name = b"Film.2160p.REMUX-FraMeSToR.mkv"
    info = md5(content[:16384]) + struct.pack("<Q", len(content)) + name
    fid = md5(info)
    main = struct.pack("<QI", 8, 1) + fid
    sid = md5(main)
    desc = fid + md5(b"bad" if wrong else content) + info + bytes(-len(info) % 4)
    checks = fid
    for pos in range(0, len(content), 8):
        data = content[pos : pos + 8].ljust(8, b"\0")
        checks += md5(data) + struct.pack("<I", zlib.crc32(data))
    return packet(sid, b"Main", main) + packet(sid, b"FileDesc", desc) + packet(sid, b"IFSC", checks)


class Recovery(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.content = b"abcdefghijklmn"
        self.article(1, index(self.content))
        self.article(2, self.content[6:], 2)
        self.article(3, b"xxxxxx", 1)
        self.article(4, self.content[:6], 1)

    def article(self, number, data, part=None, *, span=None):
        group = self.root / f"alt.binaries.test{number}"
        group.mkdir(exist_ok=True)
        path = group / str(number)
        if not path.exists():
            with (group / "overview").open("a") as f:
                f.write(
                    f"{number}\trot{number}\tp{number}\tSat, 1 Jan 2022 12:00:00 GMT\t<{number}@example.invalid>\t\t123\t2\n"
                )
        control = f"part={part} total={span[2] if span else 2} " if part else ""
        size = span[0] if span else len(self.content) if part else len(data)
        head = f"=ybegin {control}line=128 size={size} name=random{number}\r\n"
        if part:
            offset = span[1] if span else 0 if part == 1 else 6
            head += f"=ypart begin={offset + 1} end={offset + len(data)}\r\n"
        wire = bytearray()
        for n in data:
            encoded = (n + 42) % 256
            if encoded in (0, 10, 13, 61):
                wire.append(61)
                encoded = (encoded + 64) % 256
            wire.append(encoded)
        tail = f"\r\n=yend size={len(data)} {'p' if part else ''}crc32={zlib.crc32(data):08x}\r\n"
        path.write_bytes(head.encode() + wire + tail.encode())
        return path

    def split_index(self, cuts):
        data = index(self.content)
        for i, (start, end) in enumerate(zip([0] + cuts, cuts + [len(data)])):
            self.article(
                1 if not i else i + 6, data[start:end], i + 1, span=(len(data), start, len(cuts) + 1)
            )

    def test_split_signature_header_and_checksums(self):
        self.split_index([3, 11, 65, 100, 200, 300])
        stats = recover(self.root, "test", self.root)
        self.assertEqual(stats["verified"], 1)
        self.assertEqual(stats["packets"], 3)

    def test_missing_continuation(self):
        self.split_index([3, 11])
        (self.root / "alt.binaries.test7" / "7").unlink()
        self.assertFalse(recover(self.root, "test", self.root)["verified"])

    def test_conflicting_total_or_corrupt_digest(self):
        self.split_index([40])
        data = index(self.content)
        for total, byte in [(3, data[40]), (2, data[40] ^ 1)]:
            self.article(7, bytes([byte]) + data[41:], 2, span=(len(data), 40, total))
            self.assertFalse(recover(self.root, "test", self.root)["verified"])

    def test_split_read_limit(self):
        self.split_index([40])
        path = self.root / "alt.binaries.test7" / "overview"
        path.write_bytes(path.read_bytes() * 513)
        with self.assertRaisesRegex(ValueError, "split the evidence window"):
            recover(self.root, "test", self.root)

    def test_interleaved_continuations(self):
        self.split_index([40])
        data = index(self.content)
        self.article(6, bytes(len(data) - 40), 2, span=(len(data), 40, 2))
        self.assertEqual(recover(self.root, "test", self.root)["verified"], 1)

    def test_cross_group(self):
        stats = recover(self.root, "test", self.root)
        self.assertEqual(stats["verified"], 1)
        (result,) = (p for p in self.root.iterdir() if p.is_file())
        rows = result.read_text().splitlines()
        self.assertTrue(rows[1].endswith("\tpar2-v1"))
        self.assertEqual(rows[2:], ["1\t123\t4@example.invalid", "2\t123\t2@example.invalid"])

    @unittest.skipUnless(hasattr(time, "tzset"), "requires tzset")
    def test_unknown_timezone(self):
        path = self.root / "alt.binaries.test4" / "overview"
        original = path.read_text()
        try:
            for zone in ("UTC", "EST5EDT"):
                with patch.dict(os.environ, TZ=zone):
                    time.tzset()
                    for suffix in (" -0000", ""):
                        path.write_text(original.replace(" GMT", suffix))
                        self.assertFalse(recover(self.root, "test", self.root)["verified"])
        finally:
            time.tzset()

    def test_unpadded_crc(self):
        data = self.article(5, b"c", 1).read_bytes()
        self.assertIn(b"pcrc32=0", data)
        short = data.replace(b"pcrc32=0", b"pcrc32=")
        self.assertEqual(decode(short)[-1], b"c")
        self.assertIsNone(decode(short.replace(b"pcrc32=", b"pcrc32=1")))

    def test_part_size(self):
        path = self.root / "alt.binaries.test2" / "2"
        data = path.read_bytes()
        path.write_bytes(data.replace(b"end=14", b"end=14 size=7"))
        self.assertFalse(recover(self.root, "test", self.root)["verified"])
        path.write_bytes(data.replace(b"end=14", b"end=14 size=8"))
        self.assertEqual(recover(self.root, "test", self.root)["verified"], 1)

    def test_implicit_total(self):
        path = self.root / "alt.binaries.test4" / "4"
        data = path.read_bytes()
        path.write_bytes(data.replace(b" total=2", b" total=0"))
        self.assertFalse(recover(self.root, "test", self.root)["verified"])
        path.write_bytes(data.replace(b" total=2", b""))
        self.assertEqual(recover(self.root, "test", self.root)["verified"], 1)

    def test_ambiguous(self):
        self.article(5, self.content[:6], 1)
        self.assertFalse(recover(self.root, "test", self.root)["verified"])

    def test_missing(self):
        self.article(2, b"invalid!", 2).unlink()
        self.assertFalse(recover(self.root, "test", self.root)["verified"])

    def test_wrong_whole(self):
        self.article(1, index(self.content, wrong=True))
        self.assertFalse(recover(self.root, "test", self.root)["verified"])

    def test_bad_packet(self):
        self.article(1, index(self.content)[:-1] + b"x")
        self.assertFalse(recover(self.root, "test", self.root)["verified"])


if __name__ == "__main__":
    unittest.main()
