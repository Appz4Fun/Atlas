import hashlib
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from overview_recover import recover


class Overview(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.path = self.root / "alt.binaries.test" / "overview"
        self.path.parent.mkdir()

    def row(self, n):
        return (
            f'{n}\t[1/1] "Film.1080p.REMUX-PmP.mkv" yEnc ({n}/2)\tposter\t'
            f"Sat, 1 Jan 2022 12:00:00 GMT\t<{n}@example.invalid>\t\t123\t1\r\n"
        )

    def run_rows(self, data):
        self.path.write_bytes(data.encode())
        return recover(self.path, "test", self.root)

    def test_ordered(self):
        self.assertEqual(self.run_rows(self.row(2) + self.row(1)), 1)
        (path,) = (p for p in self.root.iterdir() if p.is_file())
        digest, body = path.read_bytes().split(b"\n", 1)
        self.assertEqual(hashlib.sha256(body).hexdigest(), path.name)
        self.assertEqual(digest.decode(), path.name)
        self.assertTrue(
            body.endswith(b"\t2\txover-v1\n1\t123\t1@example.invalid\n2\t123\t2@example.invalid\n")
        )

    def test_incomplete_or_inconsistent(self):
        for old, new in [
            ("poster", "other"),
            ("[1/1]", "[2/2]"),
            ("12:00", "16:00"),
            ("2/2", "2/3"),
            ("2/2", "1/2"),
            ("123", "0"),
            ("@", "@@"),
            ("mkv", "rar"),
        ]:
            with self.subTest(old=old, new=new):
                self.assertEqual(self.run_rows(self.row(1) + self.row(2).replace(old, new)), 0)
        self.assertEqual(self.run_rows(self.row(1)), 0)
        self.assertEqual(self.run_rows(self.row(1) + self.row(2) + self.row(1)), 0)

    def test_invalid_dates_only_reject_the_affected_file(self):
        bad = self.row(3).replace("Film", "Other").replace("(3/2)", "(1/2)")
        data = self.row(1) + self.row(2)
        data += bad.replace("GMT", "-0000")
        data += bad.replace("Other", "Third").replace("3", "4").replace("12:00:00 GMT", "invalid")
        self.assertEqual(self.run_rows(data), 1)

    def test_ambiguous_identity(self):
        for old, new in [("<2@", "<1@"), ("2\t[", "1\t[")]:
            with self.assertRaises(ValueError):
                self.run_rows(self.row(1) + self.row(2).replace(old, new))

    def test_bounds(self):
        for bound in ("MAX_ROWS", "MAX_BYTES"):
            with patch("overview_recover." + bound, 1), self.assertRaises(ValueError):
                self.run_rows(self.row(1) + self.row(2))
        with self.assertRaises(ValueError):
            self.run_rows("x" * 16385)


if __name__ == "__main__":
    unittest.main()
