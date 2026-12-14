#!/usr/bin/env python3
"""Tests for the scoring of `edges.py` and the samples of `callers.py`.

usage: python3 bench/compare/test_edges.py

Python 3 standard library only. It reads no index and runs no binary.
"""

import os
import sys
import unittest
from collections import defaultdict

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
sys.path.insert(0, HERE)
import callers  # noqa: E402
import edges  # noqa: E402

FUTURE = "rust-analyzer cargo core https://example.invalid/core future/Future#"
LOCAL = "rust-analyzer cargo k 0.1.0 m/Future#"


def truth():
    """An index where `a.rs:1:1` and `a.rs:2:1` name a trait of another crate."""
    t = edges.Truth.__new__(edges.Truth)
    t.kinds = {}
    t.defined = defaultdict(set, {LOCAL: {("m.rs", 3, 1)}})
    t.at = defaultdict(set, {("a.rs", 1, 1): {FUTURE}, ("a.rs", 2, 1): {FUTURE}})
    t.indexed = {"a.rs", "m.rs"}
    return t


class Score(unittest.TestCase):
    def test_a_wrong_answer_does_not_make_the_symbol_an_item(self):
        rows = [
            ("a.rs:1:1", "type", "Future", "resolved", "m.rs:3:1", "k::m::Future"),
            ("a.rs:2:1", "type", "Future", "external", "", ""),
        ]
        out, wrong = edges.score(truth(), rows)
        self.assertEqual((out["resolved"], out["right"]), (1, 0))
        # The second site names another crate's trait: `external` is right.
        self.assertEqual(out["external_item"], 0)
        self.assertEqual([w["at"] for w in wrong], ["a.rs:1:1"])



class UseLines(unittest.TestCase):
    def test_every_line_of_a_use_item_is_an_import(self):
        # axum: `pub use self::method_routing::{\n any, ..,\n put, ..\n};`: `put` on the
        # third line is an import, not a call site.
        text = ["pub use self::m::{", "    any, get,", "    put, post,", "};", "fn f() { put(); }"]
        self.assertEqual(callers.use_lines(text), {1, 2, 3, 4})


if __name__ == "__main__":
    unittest.main()
