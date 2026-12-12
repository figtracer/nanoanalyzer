#!/usr/bin/env python3
"""Tests for `score.py --check`: it must fail on any per-commit change against the baseline.

usage: python3 bench/itemdiff/test_score.py

Python 3 standard library only. It reads baseline.json and runs no binary.
"""

import contextlib
import copy
import io
import json
import os
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import score  # noqa: E402

FIELDS = ("truth", "reported", "tp", "op_ok", "changed_tp", "types_ok")


class Check(unittest.TestCase):
    def setUp(self):
        with open(score.BASELINE) as f:
            self.base = json.load(f)
        # The run that reproduces the baseline exactly.
        self.rows = []
        for cid, c in sorted(self.base["commits"].items()):
            row = {k: copy.deepcopy(v) for k, v in c.items()}
            for k in ("fp", "fn", "wrong"):
                row.setdefault(k, [])
            row["id"] = cid
            self.rows.append(row)
        self.cid = "reth-94cda3c9c3"
        self.row = next(r for r in self.rows if r["id"] == self.cid)

    def check(self, base=None):
        """Runs `check` against `base` (default: the real baseline) and returns its exit code
        and output."""
        base = self.base if base is None else base
        with tempfile.TemporaryDirectory() as d:
            path = os.path.join(d, "baseline.json")
            with open(path, "w") as f:
                json.dump(base, f)
            saved, score.BASELINE = score.BASELINE, path
            out = io.StringIO()
            try:
                with contextlib.redirect_stdout(out):
                    code = score.check(self.rows, score.totals(self.rows))
            finally:
                score.BASELINE = saved
        return code, out.getvalue()

    def test_the_baseline_passes(self):
        code, out = self.check()
        self.assertEqual(code, 0, out)

    def test_one_more_false_negative_fails(self):
        # One truth entry is no longer reported: recall 1.0 -> 0.9997, within the old tolerance.
        self.row["tp"] -= 1
        self.row["op_ok"] -= 1
        self.row["reported"] -= 1
        self.row["fn"] = ["~ docs/x.rs  fn main [body]"]
        code, out = self.check()
        self.assertEqual(code, 1, out)
        self.assertIn(f"{self.cid}: new FN: ~ docs/x.rs  fn main [body]", out)

    def test_one_more_false_positive_fails(self):
        # The baseline lacks a false positive that the run reports.
        self.row["reported"] += 1
        self.row["fp"] = ["+ docs/x.rs  fn main"]
        code, out = self.check()
        self.assertEqual(code, 1, out)
        self.assertIn(f"{self.cid}: new FP: + docs/x.rs  fn main", out)

    def test_a_false_negative_of_the_baseline_that_goes_away_fails(self):
        # The baseline has one more FN than the run: the truth or the tool changed, so the
        # baseline must be updated on purpose.
        base = copy.deepcopy(self.base)
        c = base["commits"][self.cid]
        c["tp"] -= 1
        c["op_ok"] -= 1
        c["reported"] -= 1
        c["fn"] = ["~ docs/x.rs  fn main [body]"]
        code, out = self.check(base)
        self.assertEqual(code, 1, out)
        self.assertIn(f"{self.cid}: FN gone: ~ docs/x.rs  fn main [body]", out)

    def test_another_false_negative_with_the_same_counts_fails(self):
        base = copy.deepcopy(self.base)
        for c in (base["commits"][self.cid], self.row):
            c["tp"] -= 1
            c["op_ok"] -= 1
            c["reported"] -= 1
        base["commits"][self.cid]["fn"] = ["- a.rs  fn a"]
        self.row["fn"] = ["- b.rs  fn b"]
        code, out = self.check(base)
        self.assertEqual(code, 1, out)
        self.assertIn(f"{self.cid}: new FN: - b.rs  fn b", out)
        self.assertIn(f"{self.cid}: FN gone: - a.rs  fn a", out)

    def test_a_wrong_change_type_fails(self):
        self.row["types_ok"] -= 1
        self.row["wrong"] = ["~ a.rs  fn a [attrs]  (truth: ~ [body])"]
        code, out = self.check()
        self.assertEqual(code, 1, out)
        self.assertIn(f"{self.cid}: new wrong op or types: ~ a.rs  fn a [attrs]", out)

    def test_a_counter_change_fails(self):
        self.row["counters"]["nodes_read"] += 1
        code, out = self.check()
        self.assertEqual(code, 1, out)
        self.assertIn(f"{self.cid}: counters changed: nodes_read", out)


if __name__ == "__main__":
    unittest.main()
