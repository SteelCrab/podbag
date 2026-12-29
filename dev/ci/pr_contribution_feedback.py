"""Publish the current contribution result as a single pull request comment."""

import json
import subprocess
import sys

from pr_contribution import (
    assess,
    contribution_report,
    earlier_open_pr,
    github_api,
    load_pr,
    one_pr_report,
)

COMMENT_MARKER = "<!-- podbag-pr-contribution -->"
BOT_LOGIN = "github-actions[bot]"


def write_comment(method, endpoint, body):
    subprocess.run(
        ["gh", "api", "--method", method, endpoint, "--input", "-", "--silent"],
        input=json.dumps({"body": body}),
        text=True,
        check=True,
    )


def close_pr(repository, number):
    subprocess.run(
        ["gh", "api", "--method", "PATCH", f"repos/{repository}/pulls/{number}",
         "-f", "state=closed", "--silent"],
        check=True,
    )


def update_comment(repository, number, report, *, existing_only=False):
    endpoint = f"repos/{repository}/issues/{number}/comments"
    pages = github_api(endpoint, "--paginate", "--slurp")
    existing = next(
        (
            comment for page in pages for comment in page
            if (comment.get("user") or {}).get("login") == BOT_LOGIN
            and (comment.get("body") or "").startswith(COMMENT_MARKER + "\n")
        ),
        None,
    )
    body = f"{COMMENT_MARKER}\n{report}"
    if existing:
        if existing["body"] != body:
            write_comment("PATCH", f'repos/{repository}/issues/comments/{existing["id"]}', body)
    elif not existing_only:
        write_comment("POST", endpoint, body)


def publish(repository, number):
    # Fetch current metadata even when an old event is replayed.
    pr = load_pr(repository, number)
    if not pr or pr["state"] != "OPEN" or pr["baseRefName"] != "main":
        print("No matching open pull request targeting main.")
        return

    # Drafts count too: a first-time author keeps only their oldest open pull request.
    if earlier := earlier_open_pr(pr, repository):
        report = one_pr_report(repository, earlier)
        print(f"PR #{number}\n{report}")
        # Comment first, so a rerun still closes the pull request if closing fails.
        update_comment(repository, number, report)
        close_pr(repository, number)
        return

    problems, reason = assess(pr, repository)
    report = contribution_report(repository, problems, reason)
    print(f"PR #{number}\n{report}")
    report += f"\n[View PR checks](https://github.com/{repository}/pull/{number}/checks)\n"
    update_comment(repository, number, report, existing_only=reason is not None)


if __name__ == "__main__":
    publish(sys.argv[1], int(sys.argv[2]))
