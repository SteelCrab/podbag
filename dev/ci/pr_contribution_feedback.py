"""Publish the current contribution result on the pull request that CI checked."""

import json
from pathlib import Path
import subprocess
import sys

from pr_contribution import assess, contribution_report, github_api, load_pr

CHECK_WORKFLOW = ".github/workflows/pr-contribution.yml"
COMMENT_MARKER = "<!-- podbag-pr-contribution -->"
BOT_LOGIN = "github-actions[bot]"


def find_pr_number(repository, run):
    head_repo = run.get("head_repository")
    if (
        run["event"] != "pull_request"
        or run["path"].partition("@")[0] != CHECK_WORKFLOW
        or not head_repo
    ):
        return None

    # GitHub can leave workflow_run.pull_requests empty for forks.
    head_filter = f'{head_repo["owner"]["login"]}:{run["head_branch"]}'
    pages = github_api(
        "--method", "GET", f"repos/{repository}/pulls",
        "--paginate", "--slurp",
        "-f", "state=open", "-f", "base=main", "-f", f"head={head_filter}",
    )
    for page in pages:
        for pr in page:
            head = pr["head"]
            if (
                pr["base"]["ref"] == "main"
                and head["ref"] == run["head_branch"]
                and head["sha"] == run["head_sha"]
                and (head["repo"] or {}).get("id") == head_repo["id"]
            ):
                return pr["number"]
    return None


def write_comment(method, endpoint, body):
    subprocess.run(
        ["gh", "api", "--method", method, endpoint, "--input", "-", "--silent"],
        input=json.dumps({"body": body}),
        text=True,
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


def publish(repository, run):
    if run["conclusion"] not in ("success", "failure"):
        return

    number = find_pr_number(repository, run)
    if number is None:
        print("No matching open pull request for this run.")
        return

    pr = load_pr(repository, number)
    if (
        not pr or pr["state"] != "OPEN" or pr["baseRefName"] != "main"
        or pr["headRefOid"] != run["head_sha"]
    ):
        print("The pull request changed after this run.")
        return

    problems, reason = assess(pr, repository)
    report = contribution_report(repository, problems, reason)
    report += f"\n[View PR checks](https://github.com/{repository}/pull/{number}/checks)\n"
    update_comment(repository, number, report, existing_only=reason is not None)


def main():
    repository, event_path = sys.argv[1:]
    event = json.loads(Path(event_path).read_text(encoding="utf-8"))
    run = {**event["workflow_run"], "path": event["workflow"]["path"]}
    publish(repository, run)


if __name__ == "__main__":
    main()
