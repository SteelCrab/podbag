"""Tests for the pull request contribution check."""

from contextlib import redirect_stdout
import io
from pathlib import Path
import sys
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "dev" / "ci"))
import pr_contribution

REPO = "SteelCrab/podbag"
SUMMARY = "<h2>Summary</h2><ul><li>Reduce startup time.</li></ul>"
VERIFICATION = "<h2>Verification</h2><ul><li><code>cargo test</code> passed.</li></ul>"
SCREENSHOT = '<p><a href="https://example.org"><img src="https://example.org/test.png"></a></p>'


def pull_request(**fields):
    return {
        "author": {"__typename": "User"},
        "isDraft": False,
        "headRefName": "fix/123-startup-time",
        "bodyHTML": SUMMARY + VERIFICATION + SCREENSHOT,
        "closingIssuesReferences": {
            "nodes": [{"number": 123, "repository": {"nameWithOwner": REPO}}],
        },
        **fields,
    }


class ContributionTest(unittest.TestCase):
    def test_accepts_required_sections_and_embedded_image(self):
        self.assertEqual(pr_contribution.check(pull_request(), REPO), [])

    def test_accepts_screenshot_inside_collapsed_verification(self):
        description = SUMMARY + VERIFICATION + f"<details>{SCREENSHOT}</details>"
        self.assertEqual(pr_contribution.check(pull_request(bodyHTML=description), REPO), [])

    def test_requires_a_same_repository_issue(self):
        pr = pull_request(closingIssuesReferences={
            "nodes": [None, {"number": 123, "repository": {"nameWithOwner": "example/another-repo"}}],
        })
        problems = pr_contribution.check(pr, REPO)
        self.assertEqual(len(problems), 1)
        self.assertIn("Link a Podbag issue", problems[0])

    def test_requires_the_branch_to_name_a_linked_issue(self):
        for branch, message in [
            ("fix/startup-time-123", "Use type/issue-number-description"),
            ("fix/124-startup-time", "Use a linked Podbag issue number"),
        ]:
            with self.subTest(branch=branch):
                self.assertIn(message, pr_contribution.check(pull_request(headRefName=branch), REPO)[0])

    def test_requires_nonempty_bullets_in_both_sections(self):
        description = "<h2>Summary</h2><p>Reduce startup time.</p>" + (
            "<h2>Verification</h2><ul><li> </li></ul>" + SCREENSHOT
        )
        problems = pr_contribution.check(pull_request(bodyHTML=description), REPO)
        self.assertEqual(problems, [
            "Add a nonempty bullet under ## Summary.",
            "Add a nonempty bullet under ## Verification.",
        ])

    def test_ignores_examples_in_quotes_or_code_blocks(self):
        for sample in [
            f"<blockquote>{SUMMARY}{VERIFICATION}{SCREENSHOT}</blockquote>",
            "<pre><code>## Summary\n- Example\n## Verification\n- Example</code></pre>",
        ]:
            with self.subTest(sample=sample):
                self.assertEqual(len(pr_contribution.check(pull_request(bodyHTML=sample), REPO)), 3)

    def test_requires_an_image_under_verification(self):
        for evidence in [
            SCREENSHOT + "<h2>Other section</h2>" + VERIFICATION,
            VERIFICATION + '<a href="https://example.org/test.png">Test screenshot</a>',
            VERIFICATION + '<img src="https://example.org/emoji.png" class="emoji">',
            VERIFICATION + "<h2>Other section</h2>" + SCREENSHOT,
            VERIFICATION + "<h2>Other " + SCREENSHOT + "</h2>",
        ]:
            with self.subTest(evidence=evidence):
                self.assertEqual(pr_contribution.check(pull_request(bodyHTML=SUMMARY + evidence), REPO), [
                    "Embed a screenshot in the PR body under ## Verification.",
                ])

    def test_only_checks_ready_human_prs(self):
        for fields, status in [
            ({"isDraft": True}, 0),
            ({"author": {"__typename": "Bot"}}, 0),
            ({"isDraft": False}, 1),
        ]:
            with self.subTest(fields=fields), patch.dict("os.environ", {"GITHUB_STEP_SUMMARY": ""}):
                with patch.object(pr_contribution, "load_pr", return_value=pull_request(bodyHTML="", **fields)):
                    with redirect_stdout(io.StringIO()):
                        self.assertEqual(pr_contribution.main([REPO, "123"]), status)


if __name__ == "__main__":
    unittest.main()
