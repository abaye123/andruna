#!/usr/bin/env python3
"""Tests of guard.py: python3 .github/comment-guard/guard_test.py"""

import json
import os
import tempfile
import time
import unittest
from unittest import mock

import guard

with open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "examples.json"), encoding="utf-8") as f:
    EXAMPLES = json.load(f)
BAD, GOOD = EXAMPLES["bad"], EXAMPLES["good"] + [None, ""]


def event(body, association="NONE", action="created", comment=True, own=False, kind="User"):
    issue = {"number": 7, "user": {"id": 1}, "author_association": association, "body": body if not comment else "x"}
    e = {"action": action, "issue": issue, "sender": {"id": 1 if own or not comment else 2}, "repository": {"owner": {"id": 99}}}
    if comment:
        e["comment"] = {
            "node_id": "IC_1", "user": {"id": 1 if own else 2, "type": kind}, "author_association": association, "body": body,
        }
    return e


class Decide(unittest.TestCase):
    def test_what_strangers_may_not_post(self):
        for t in BAD:
            with self.subTest(t):
                self.assertEqual(guard.decide(event(t))[0], "comment")
                self.assertEqual(guard.decide(event(t, action="edited"))[0], "comment")

    def test_what_users_write(self):
        for t in GOOD:
            with self.subTest(t):
                self.assertEqual(guard.decide(event(t)), (None, None))
                self.assertEqual(guard.decide(event(t, comment=False, action="opened")), (None, None))

    def test_trusted_people_and_bots_are_not_checked(self):
        for a in ("OWNER", "MEMBER", "COLLABORATOR", "CONTRIBUTOR"):
            self.assertEqual(guard.decide(event(BAD[0], association=a)), (None, None))
        self.assertEqual(guard.decide(event(BAD[0], kind="Bot")), (None, None))

    def test_a_first_time_contributor_is_a_stranger(self):
        for a in ("FIRST_TIME_CONTRIBUTOR", "FIRST_TIMER", "MANNEQUIN", None):
            self.assertEqual(guard.decide(event(BAD[0], association=a))[0], "comment")

    def test_the_reporter_may_attach_any_archive_but_no_command(self):
        z = "[logs](https://github.com/user-attachments/files/1/logs.zip)"
        self.assertEqual(guard.decide(event(z))[0], "comment")
        self.assertEqual(guard.decide(event(z, own=True)), (None, None))
        self.assertEqual(guard.decide(event(BAD[0], own=True))[0], "comment")

    def test_an_issue_is_held_back_for_a_command_only(self):
        self.assertEqual(guard.decide(event(BAD[0], comment=False, action="opened")), ("issue", "command"))
        self.assertEqual(guard.decide(event("see https://bit.ly/a", comment=False, action="opened")), (None, None))

    def test_the_maintainer_can_put_a_text_back(self):
        for comment in (True, False):
            e = event(BAD[0], comment=comment, action="edited")
            self.assertIsNotNone(guard.decide(e)[0])
            e["sender"] = {"id": 99}
            self.assertEqual(guard.decide(e), (None, None))

    def test_the_owner_is_known_without_the_association(self):
        e = event(BAD[0], association=None)
        e["comment"]["user"]["id"] = e["sender"]["id"] = 99
        self.assertEqual(guard.decide(e), (None, None))

    def test_long_text_is_fast(self):
        attached = "https://github.com/user-attachments/files/"
        for t in ("curl " * 13000, "powershell " * 6000, "`" * 65000, "```a" * 16000, "~~~\n" * 16000, "irm -a " * 9000,
                  "irm " + "a-" * 32000, attached + "andruna" * 4500 + "2026-12-20" * 3200 + ".7z", "https://a/" + "." * 65000):
            start = time.monotonic()
            guard.why_hidden(t, False)
            self.assertLess(time.monotonic() - start, 10, t[:20])


class Main(unittest.TestCase):
    def run_main(self, e, existing=()):
        calls = []

        def gh(*args, data=None):
            calls.append((args, data))
            if args[0] == "graphql":
                return {"data": {"minimizeComment": {"minimizedComment": {"isMinimized": True}}}}
            return list(existing) if data is None else {}

        with tempfile.TemporaryDirectory() as d:
            p = os.path.join(d, "event.json")
            with open(p, "w", encoding="utf-8") as f:
                json.dump(e, f)
            with mock.patch.dict(os.environ, {"GITHUB_EVENT_PATH": p, "GITHUB_REPOSITORY": "a/b"}), mock.patch.object(guard, "gh", gh):
                guard.main()
        return calls

    def test_nothing_is_written_for_a_good_comment(self):
        self.assertEqual(self.run_main(event("thanks")), [])

    def test_a_bad_comment_is_hidden_and_warned_about_once(self):
        calls = self.run_main(event(BAD[0]))
        self.assertEqual(calls[0][1]["variables"], {"id": "IC_1"})
        self.assertEqual([c for c in calls if c[1] and "body" in c[1]], [(("repos/a/b/issues/7/comments",), {"body": guard.WARNING})])
        mine = {"user": {"login": "github-actions[bot]"}, "body": guard.WARNING}
        self.assertEqual(len(self.run_main(event(BAD[0]), [mine])), 2)

    def test_a_copied_marker_does_not_stop_the_warning(self):
        other = {"user": {"login": "stranger"}, "body": guard.MARK}
        self.assertEqual(len(self.run_main(event(BAD[0]), [other])), 3)

    def test_the_warning_never_repeats_the_text(self):
        for _, data in self.run_main(event(BAD[0], comment=False, action="opened")):
            self.assertNotIn("irm", json.dumps(data or {}))


if __name__ == "__main__":
    unittest.main()
