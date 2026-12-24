#!/usr/bin/env python3
"""Tests for generate_release_notes.py: python3 scripts/test_generate_release_notes.py"""

import os
import unittest

import generate_release_notes as notes


def change(title, body="", labels=(), number=None):
    return {"title": title, "body": body, "labels": list(labels), "number": number}


HIGHLIGHT = "Why\n\n## Release note\n<!-- highlight -->\n### Big thing\n\nIt does this.\n\n- a\n- b\n\n## Tests\nx"


class ParseReleaseNote(unittest.TestCase):
    def test_missing_or_empty(self):
        for body in (None, "", "Text only", "## Release note\n\n## Tests\nran", "## Release note\n<!-- a\nb -->"):
            self.assertIsNone(notes.parse_release_note(body), body)
            self.assertTrue(notes.note_problem(body))

    def test_untouched_template_is_empty(self):
        root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
        with open(os.path.join(root, ".github/pull_request_template.md"), encoding="utf-8") as handle:
            self.assertIsNone(notes.parse_release_note(handle.read()))

    def test_none(self):
        for word in ("none", "None.", "`none`", "N/A"):
            body = f"## Release note\r\n{word}\r\n"
            self.assertTrue(notes.parse_release_note(body)["none"], word)
            self.assertIsNone(notes.note_problem(body))

    def test_stops_at_next_section_and_footer(self):
        for end in ("## Tests\nran", "🤖 Generated with [Claude Code](x)\n\nhttps://x", "---\nmore"):
            note = notes.parse_release_note(f"## Release note\nOne line.\n\n{end}")
            self.assertEqual(note["text"], "One line.")

    def test_highlight(self):
        note = notes.parse_release_note(HIGHLIGHT)
        self.assertTrue(note["highlight"])
        self.assertEqual(note["headline"], "Big thing")
        self.assertEqual(note["text"], "It does this.\n\n- a\n- b")
        self.assertIsNone(notes.note_problem(HIGHLIGHT))

    def test_section_inside_a_code_block_is_an_example(self):
        self.assertIsNone(notes.parse_release_note("```\n## Release note\nexample\n```"))

    def test_incomplete_notes_are_reported(self):
        self.assertTrue(notes.note_problem("## Release note\n<!-- highlight -->\nNo headline"))
        self.assertTrue(notes.note_problem("## Release note\n### Headline only"))


class BuildSummary(unittest.TestCase):
    def test_title_is_the_fallback(self):
        summary = notes.build_summary([change("fix(plugin): apply keyword (#1)")])
        self.assertIn("### Fixed\n- Apply keyword", summary)
        self.assertNotIn("Highlights", summary)

    def test_note_replaces_title_and_keeps_section(self):
        summary = notes.build_summary([change("feat: x", "## Release note\nFirst.\n\nSecond.")])
        self.assertIn("### New\n- First.\n\n  Second.", summary)

    def test_highlight_comes_first_and_counts(self):
        summary = notes.build_summary([change("fix: small"), change("feat: big", HIGHLIGHT)])
        self.assertIn("1 new feature and 1 fix", summary)
        self.assertLess(summary.index("### Big thing"), summary.index("## Also in this update"))
        self.assertNotIn("### New", summary)

    def test_none_wins_over_feat_and_a_note_over_chore(self):
        self.assertIsNone(notes.build_summary([change("feat: x", "## Release note\nnone")]))
        self.assertIsNone(notes.build_summary([change("chore: x")]))
        self.assertIn("- Faster.", notes.build_summary([change("chore: x", "## Release note\nFaster.")]))


if __name__ == "__main__":
    unittest.main()
