"""Check Podbag's contribution guidelines against GitHub pull request metadata."""

import argparse
from html.parser import HTMLParser
import json
import os
from pathlib import Path
import re
import subprocess

BRANCH = re.compile(r"[a-z][a-z0-9-]*/([1-9][0-9]*)-[^/]+")
SECTIONS = ("Summary", "Verification")
IGNORED_BLOCKS = ("blockquote", "pre")
# GitHub gives these associations once an author has a commit on the default branch.
RETURNING_AUTHORS = {"OWNER", "MEMBER", "COLLABORATOR", "CONTRIBUTOR"}
# The one-open-PR limit leaves out authors who opened a pull request before it started.
LIMIT_START = "2026-12-17T04:40:00Z"

QUERY = """
query($owner: String!, $repo: String!, $number: Int!) {
  repository(owner: $owner, name: $repo) {
    pullRequest(number: $number) {
      number
      author { __typename login }
      authorAssociation
      isDraft
      headRefName
      baseRefName
      state
      bodyHTML
      closingIssuesReferences(first: 100) {
        nodes { number repository { nameWithOwner } }
      }
    }
  }
}
"""


class Description(HTMLParser):
    """Find contribution sections, bullets, and evidence in rendered Markdown."""

    def __init__(self):
        super().__init__()
        self.section = ""
        self.heading = None
        self.ignored = 0
        self.lists = 0
        self.items = 0
        self.sections_with_bullets = set()
        self.has_screenshot = False

    def handle_starttag(self, tag, attrs):
        if tag in IGNORED_BLOCKS:
            self.ignored += 1
        if self.ignored:
            return
        if tag == "h1":
            self.section = ""
        elif tag == "h2":
            self.heading = []
        elif tag == "ul":
            self.lists += 1
        elif tag == "li" and self.lists:
            self.items += 1
        elif tag == "img" and self.heading is None and self.section == "Verification":
            image = dict(attrs)
            classes = (image.get("class") or "").split()
            if image.get("src") and "emoji" not in classes:
                self.has_screenshot = True

    def handle_endtag(self, tag):
        if tag in IGNORED_BLOCKS:
            self.ignored -= 1
            return
        if self.ignored:
            return
        if tag == "h2":
            self.section = "".join(self.heading).strip()
            self.heading = None
        elif tag == "ul":
            self.lists -= 1
        elif tag == "li" and self.lists:
            self.items -= 1

    def handle_data(self, data):
        if self.ignored or not data.strip():
            return
        if self.heading is not None:
            self.heading.append(data)
        elif self.items:
            self.sections_with_bullets.add(self.section)


def check(pr, repository):
    issues = {
        str(issue["number"])
        for issue in pr["closingIssuesReferences"]["nodes"]
        if issue and issue["repository"]["nameWithOwner"].lower() == repository.lower()
    }
    problems = []
    if not issues:
        problems.append(
            "Link a Podbag issue in the PR description, for example Closes #123."
        )

    branch = BRANCH.fullmatch(pr["headRefName"])
    if not branch:
        problems.append("Use type/issue-number-description for the branch name.")
    elif issues and branch[1] not in issues:
        problems.append("Use a linked Podbag issue number in the branch name.")

    body = Description()
    body.feed(pr["bodyHTML"])
    body.close()
    for section in SECTIONS:
        if section not in body.sections_with_bullets:
            problems.append(f"Add a nonempty bullet under ## {section}.")
    if not body.has_screenshot:
        problems.append("Embed a screenshot in the PR body under ## Verification.")
    return problems


def assess(pr, repository):
    if pr["isDraft"]:
        return [], "Contribution checks start when this draft is marked ready."
    if (pr["author"] or {}).get("__typename") == "Bot":
        return [], "Contribution checks apply to human-authored pull requests."
    return check(pr, repository), None


def earlier_open_pr(pr, repository):
    """Return the oldest open pull request a new first-time author opened before this one."""
    author = pr["author"] or {}
    if author.get("__typename") != "User" or pr["authorAssociation"] in RETURNING_AUTHORS:
        return None
    pages = github_api(f"repos/{repository}/pulls?state=open&per_page=100", "--paginate", "--slurp")
    earlier = [
        other["number"] for page in pages for other in page
        if (other.get("user") or {}).get("login") == author["login"]
        and other["number"] < pr["number"]
    ]
    if not earlier or opened_before_limit(repository, author["login"]):
        return None
    return min(earlier)


def opened_before_limit(repository, login):
    query = f"repo:{repository} is:pr author:{login} created:<{LIMIT_START}"
    found = github_api("--method", "GET", "search/issues", "-f", f"q={query}", "-f", "per_page=1")
    return found["total_count"] > 0


def report(repository, verdict, lines):
    link = f"https://github.com/{repository}/blob/main/CONTRIBUTING.md#pull-requests"
    lines = ["## Contribution guidelines", "", f"**{verdict}**", "", *lines]
    lines += ["", f"[Podbag contribution guide]({link})"]
    return "\n".join(lines) + "\n"


def contribution_report(repository, problems, reason=None):
    if reason:
        return report(repository, "Skipped", [reason])
    if problems:
        return report(repository, "Failed", [f"- {problem}" for problem in problems])
    return report(repository, "Passed", ["All contribution requirements are met."])


def one_pr_report(repository, earlier):
    return report(repository, "Closed", [
        f"First-time contributors can have one open pull request at a time. #{earlier} is still open.",
        "",
        f"You can open this pull request again after #{earlier} is merged or closed.",
    ])


def github_api(*args):
    return json.loads(subprocess.check_output(["gh", "api", *args], text=True))


def load_pr(repository, number):
    owner, repo = repository.split("/", 1)
    return github_api(
        "graphql",
        "-f", f"query={QUERY}",
        "-f", f"owner={owner}",
        "-f", f"repo={repo}",
        "-F", f"number={number}",
        "--jq", ".data.repository.pullRequest",
    )


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("repository", help="GitHub owner/repository")
    parser.add_argument("number", type=int, help="Pull request number")
    args = parser.parse_args(argv)
    try:
        pr = load_pr(args.repository, args.number)
    except (subprocess.CalledProcessError, json.JSONDecodeError):
        print("::error::Could not read pull request metadata from GitHub.")
        return 1
    if not pr:
        print("::error::GitHub did not return the requested pull request.")
        return 1

    problems, reason = assess(pr, args.repository)
    summary = contribution_report(args.repository, problems, reason)
    if output := os.environ.get("GITHUB_STEP_SUMMARY"):
        with Path(output).open("a", encoding="utf-8") as file:
            file.write(summary)
        for problem in problems:
            print(f"::error::{problem}")
    else:
        print(summary, end="")
    return int(bool(problems))


if __name__ == "__main__":
    raise SystemExit(main())
