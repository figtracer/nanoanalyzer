"""Small scorer fixtures. No engines, downloads or indexes."""

import json
import tempfile
import unittest
from collections import defaultdict
from pathlib import Path
from types import SimpleNamespace

import compare


class Score(unittest.TestCase):
    def test_ranges_count_sites_once_but_each_entity_for_precision(self):
        counts = defaultdict(int)
        truth = SimpleNamespace(indexed={"a.rs"})
        sites = {("a.rs", 2), ("a.rs", 4), ("a.rs", 10)}
        ranges = [("a.rs", 1, 4), ("a.rs", 2, 2), ("a.rs", 5, 6), ("skip.rs", 1, 10)]
        compare.callers.tally_ranges(counts, "peer", truth, sites, ranges, set())
        self.assertEqual(counts["peer_covered"], 2)
        self.assertEqual(counts["peer_entities_right"], 2)
        self.assertEqual(counts["peer_entities"], 3)

    def test_trace_keeps_only_direct_neighbors_in_the_named_file(self):
        tool = compare.Memory("memory", "", "", "")
        tool.nodes = {"m.run": ("run", "a.rs", 1, 2), "n.run": ("run", "b.rs", 1, 2)}
        text = json.dumps({"callers": {"groups": [
            {"qn_prefix": "m", "rows": [["run", 1, True]]},
            {"qn_prefix": "n", "rows": [["run", 2, False]]},
        ]}})
        covers = tool.covers(text)
        self.assertTrue(covers("a.rs", 1, "run"))
        self.assertFalse(covers("b.rs", 1, "run"))
        self.assertFalse(tool.covers("")("a.rs", 1, "run"))

    def test_context_does_not_count_a_namesake(self):
        tool = compare.Graph("graph", "", "", "")
        covers = tool.covers(json.dumps({"calls": [{"file": "a.rs", "name": "new"}]}))
        self.assertTrue(covers("a.rs", 3, "new"))
        self.assertFalse(covers("other.rs", 3, "new"))

    def test_axum_generates_a_second_test_for_nest_service(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            (root / "axum/src").mkdir(parents=True)
            (root / "axum/src/lib.rs").write_text("mod tests { #[crate::test] fn check() {} }")
            test = "axum::axum$tests::check_with_nest_service"
            self.assertEqual(compare.mutants.test_file(root, test), "axum/src/lib.rs")

    def test_axum_nest_variant_can_come_from_a_macro_argument(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            (root / "axum/src").mkdir(parents=True)
            (root / "axum/src/lib.rs").write_text("nested_route_test!(nest_1, ...);")
            test = "axum::axum$nest_1_with_nest_service"
            self.assertEqual(compare.mutants.test_file(root, test), "axum/src/lib.rs")

    def test_macro_test_and_inline_module(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            (root / "tests").mkdir()
            (root / "tests/binary.rs").write_text("rgtest!(check, |dir, cmd| {});")
            (root / "axum/src").mkdir(parents=True)
            (root / "axum/src/json.rs").write_text("mod tests { fn check() {} }")
            locate = compare.mutants.test_file
            self.assertEqual(locate(root, "ripgrep::integration$binary::check"), "tests/binary.rs")
            self.assertEqual(locate(root, "axum::axum$json::tests::check"), "axum/src/json.rs")
            with self.assertRaises(ValueError):
                locate(root, "axum::axum$json::tests::heck")


if __name__ == "__main__":
    unittest.main()
