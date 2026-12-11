"""Tests of tests/guest_tests.py. usage: python tests/guest_tests_test.py"""

import sys
import unittest

sys.dont_write_bytecode = True
import guest_tests as g

SOURCES = {
    "listed": "mod common;\n",
    "own": 'std::env::var_os("ANDRUNA_REQUIRE_GUEST")',
    "out": 'std::env::var_os("ANDRUNA_REQUIRE_FRAMEWORK")',
    "plain": "//! Nothing common to see here.\n",
}
LISTS = {"shards": {"a": ["listed"]}, "excluded": {"out": "needs a camera"}}
WORKFLOWS = {"framework.yml": "\n".join([
    "        shard: [a, b]",
    "      # cargo test -p andruna-sysd --test ghost",
    "          cargo test -p andruna-app --test other",
    "          cargo test -p andruna-sysd --release --test own -- --nocapture"])}


class Problems(unittest.TestCase):
    def one(self, words, sources=SOURCES, lists=LISTS):
        found = g.problems(sources, lists, WORKFLOWS)
        self.assertEqual(len(found), 1, found)
        self.assertIn(words, found[0])

    def test_every_guest_test_has_a_place(self):
        self.assertEqual(g.problems(SOURCES, LISTS, WORKFLOWS), [])

    def test_a_forgotten_test(self):
        self.one("tests/new.rs", {**SOURCES, "new": "use x;\nmod common;\n"})

    def test_a_test_in_two_places(self):
        self.one("more than one", lists={**LISTS, "shards": {"a": ["listed", "own"]}})

    def test_an_exclusion_without_a_reason(self):
        self.one("without a reason", lists={**LISTS, "excluded": {"out": " "}})

    def test_a_shard_nobody_runs(self):
        self.one("not run by", lists={**LISTS, "shards": {"a": ["listed"], "c": []}})

    def test_a_test_that_is_gone(self):
        self.one("no tests/gone.rs", lists={**LISTS, "shards": {"a": ["listed", "gone"]}})

    def test_an_allowed_skip_says_which_and_why(self):
        self.one("without the line", lists={**LISTS, "may_skip": {"listed": {"line": "no x"}}})


class Verdict(unittest.TestCase):
    def test_results(self):
        ok = "test result: ok. 2 passed; 0 failed"
        for want, args in [
            ("ok", (0, ok, None)),
            ("ok", (0, "ts=1 line=\"\nskipped: no camera\n" + ok, "no camera")),
            ("SKIPPED", (0, "skipped: no camera\n" + ok, None)),
            ("SKIPPED", (0, "skipped: no camera\nskipped: no guest\n" + ok, "no camera")),
            ("SKIPPED", (0, "test result: ok. 0 passed; 0 failed; 1 ignored", None)),
            ("FAILED", (101, "test a::b ... FAILED", None)),
            ("FAILED", (3, "", None)),
            ("timeout", (None, "", None)),
        ]:
            self.assertEqual(g.verdict(*args)[0], want, args)

    def test_a_step_left_out_is_shown(self):
        out = "paste: no foreground; skipped\ntest result: ok. 1 passed; 0 failed"
        self.assertEqual(g.verdict(0, out, None), ("ok", "1 passed; paste: no foreground; skipped"))


if __name__ == "__main__":
    unittest.main()
