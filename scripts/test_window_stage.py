import sqlite3
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from window_stage import ordered_rows, stage


class Window(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        (self.root / "ready").mkdir()

    def row(self, number, poster="author"):
        return (
            f'alt.binaries.test\t{number}\t"film.mkv" yEnc ({number}/2)\t{poster}\t'
            f"Mon, 01 Jun 2026 10:00:00 +0000\t<{number}@test>\t\t200\t1\n"
        ).encode()

    def run_slice(self, end, *rows):
        with patch("window_stage.time.time", return_value=1800000000):
            stage(self.root, "atlas_test", 1780308000 + end, rows)
        db = sqlite3.connect(self.root / "candidates.sqlite")
        try:
            return db.execute("select count(*) from parts").fetchone()[0], len(list((self.root / "ready").iterdir()))
        finally:
            db.close()

    def test_group_order_does_not_control_builder_order(self):
        late = self.row(1).replace(b"10:00:00", b"10:04:00")
        early = self.row(2).replace(b"binaries.test", b"binaries.other")
        cross_post = early.replace(b"binaries.other", b"binaries.third")
        db = sqlite3.connect(":memory:")
        self.addCleanup(db.close)
        count, ordered = ordered_rows(db, [late, early, cross_post])
        self.assertEqual(count, 2)
        self.assertEqual([row for row, in ordered], [early, cross_post, late])

    def test_rotating_layout_is_never_published(self):
        row = self.row(1).replace(b'"film.mkv" yEnc (1/2)', b'yenc-9000-9-1000 opaque (1/1000)')
        self.assertEqual(self.run_slice(300, row, row), (0, 0))
        db = sqlite3.connect(self.root / "candidates.sqlite")
        self.addCleanup(db.close)
        self.assertEqual(db.execute("select count(*) from probes").fetchone()[0], 1)
        self.assertEqual(self.run_slice(2100), (0, 0))
        for table in ("probes", "builder_headers"):
            self.assertEqual(db.execute(f"select count(*) from {table}").fetchone()[0], 0)

    def test_named_probe_requires_both_layout_and_poster(self):
        def evidence(n, poster, layout):
            return self.row(n, poster).replace(b'"film', b'yenc-' + layout + b' "film')

        first = evidence(1, 'A', b'400-200-2')
        second = evidence(2, 'B', b'400-200-2')
        self.assertEqual(self.run_slice(300, first, second), (0, 0))
        other = evidence(2, 'A', b'399-200-2')
        self.assertEqual(self.run_slice(2100, first, other), (0, 0))
        self.assertEqual(self.run_slice(3900, first, evidence(2, 'A', b'400-200-2')), (0, 1))

    def test_cross_slice(self):
        self.assertEqual(self.run_slice(300, self.row(2)), (1, 0))
        self.assertEqual(self.run_slice(1800, self.row(1)), (0, 1))
        self.assertEqual(self.run_slice(2100, self.row(1), self.row(2)), (0, 1))

    def test_expire_relative_to_cursor(self):
        self.run_slice(300, self.row(1))
        self.assertEqual(self.run_slice(2100, self.row(2)), (1, 0))

    def test_conflict(self):
        self.assertEqual(self.run_slice(300, self.row(1), self.row(2, "other")), (0, 0))

    def test_skew(self):
        before = self.row(1).replace(b"10:00:00", b"10:04:59")
        after = self.row(2).replace(b"10:00:00", b"10:05:01")
        self.assertEqual(self.run_slice(300, before, after), (0, 1))

    def test_future_date(self):
        self.assertEqual(self.run_slice(300, self.row(1).replace(b"2026", b"2029"), self.row(2)), (0, 0))

    def test_pre_epoch(self):
        self.assertEqual(self.run_slice(300, self.row(1).replace(b"2026", b"1960"), self.row(2)), (0, 0))

    def test_cross_post(self):
        rows = [self.row(n) for n in (1, 2)]
        self.assertEqual(
            self.run_slice(300, *rows, *(r.replace(b"binaries.test", b"binaries.other") for r in rows)), (0, 1)
        )

    def test_duplicate(self):
        self.assertEqual(self.run_slice(300, self.row(1), self.row(1), self.row(2)), (0, 1))
