"""Tests for the pull request contribution check."""

from contextlib import redirect_stdout
import io
from pathlib import Path
import sys
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "dev" / "ci"))
import pr_contribution
import pr_contribution_feedback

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


class ContributionFeedbackTest(unittest.TestCase):
    def setUp(self):
        self.current_pr = pull_request(state="OPEN", baseRefName="main")

    def test_ignores_missing_closed_or_retargeted_prs(self):
        for pr in (None, {**self.current_pr, "state": "CLOSED"}, {**self.current_pr, "baseRefName": "release"}):
            with (
                self.subTest(pr=pr),
                patch.object(pr_contribution_feedback, "load_pr", return_value=pr),
                patch.object(pr_contribution_feedback, "update_comment") as comment,
                redirect_stdout(io.StringIO()),
            ):
                pr_contribution_feedback.publish(REPO, 11)
                comment.assert_not_called()

    def test_replaces_failed_verdict_with_pass_in_the_same_comment(self):
        marker = pr_contribution_feedback.COMMENT_MARKER
        comments = [{"id": 77, "user": {"login": "contributor"}, "body": marker + "\nSome text."}]
        bot = {"id": 88, "user": {"login": "github-actions[bot]"}}

        def record_write(method, endpoint, body):
            bot["body"] = body
            if method == "POST":
                comments.append(bot)

        incomplete = {**self.current_pr, "bodyHTML": SUMMARY + VERIFICATION}
        with (
            patch.object(pr_contribution_feedback, "load_pr", side_effect=[incomplete, self.current_pr, self.current_pr]),
            patch.object(pr_contribution_feedback, "github_api", return_value=[comments]),
            patch.object(pr_contribution_feedback, "write_comment", side_effect=record_write) as write,
        ):
            pr_contribution_feedback.publish(REPO, 11)
            self.assertIn("**Failed**", bot["body"])
            self.assertIn("Embed a screenshot", bot["body"])
            pr_contribution_feedback.publish(REPO, 11)
            self.assertIn("**Passed**", bot["body"])
            self.assertNotIn("Embed a screenshot", bot["body"])
            pr_contribution_feedback.publish(REPO, 11)

        self.assertEqual(len(comments), 2)
        self.assertEqual(write.call_count, 2)
        self.assertEqual(write.call_args_list[0].args[:2], ("POST", f"repos/{REPO}/issues/11/comments"))
        self.assertEqual(write.call_args_list[1].args[:2], ("PATCH", f"repos/{REPO}/issues/comments/88"))

    def test_a_draft_does_not_get_a_new_comment(self):
        draft = {**self.current_pr, "isDraft": True}
        with (
            patch.object(pr_contribution_feedback, "load_pr", return_value=draft),
            patch.object(pr_contribution_feedback, "github_api", return_value=[[]]),
            patch.object(pr_contribution_feedback, "write_comment") as write,
        ):
            pr_contribution_feedback.publish(REPO, 11)
        write.assert_not_called()


if __name__ == "__main__":
    unittest.main()
