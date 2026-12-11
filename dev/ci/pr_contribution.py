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

QUERY = """
query($owner: String!, $repo: String!, $number: Int!) {
  repository(owner: $owner, name: $repo) {
    pullRequest(number: $number) {
      author { __typename }
      isDraft
      headRefName
      headRefOid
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


def contribution_report(repository, problems, reason=None):
    lines = ["## Contribution guidelines", ""]
    if reason:
        lines += ["**Skipped**", "", reason]
    elif problems:
        lines += ["**Failed**", "", *[f"- {problem}" for problem in problems]]
    else:
        lines += ["**Passed**", "", "All contribution requirements are met."]
    link = f"https://github.com/{repository}/blob/main/CONTRIBUTING.md#pull-requests"
    lines += ["", f"[Podbag contribution guide]({link})"]
    return "\n".join(lines) + "\n"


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
