#!/usr/bin/env python3
"""Draft release notes from any git commit range.

Usage:
    python scripts/draft_release_notes.py <range> [--title TITLE] [-o FILE]

<range> is anything `git log` accepts:
    2099242..v0.2.10   the commits that went into v0.2.10 since 2099242
    v0.2.9..v0.2.10    everything between two tags
    main..my-branch    a branch's unique commits

Commits are grouped by Conventional Commit type (`feat:`, `fix:`, ...; a bare
subject lands in "Other") into Keep-a-Changelog style sections, so the draft
can be pasted into CHANGELOG.md or a GitHub release. Bodies are reduced to
their first paragraph and bot sign-off lines are dropped.

The output is a DRAFT: it is derived mechanically from commit messages and
still wants a human pass before shipping.
"""

from __future__ import annotations

import argparse
import re
import subprocess
import sys
from datetime import date

UNIT = "\x1f"
RECORD = "\x1e"

# Conventional Commit type -> Keep a Changelog section, in output order.
TYPE_TO_SECTION = [
    ("feat", "Added"),
    ("fix", "Fixed"),
    ("perf", "Performance"),
    ("refactor", "Changed"),
    ("revert", "Reverted"),
    ("test", "Testing"),
    ("docs", "Documentation"),
    ("build", "Build"),
    ("ci", "CI"),
    ("chore", "Internal"),
]
SECTION_ORDER = [section for _, section in TYPE_TO_SECTION] + ["Other"]
TYPE_TO_SECTION_MAP = dict(TYPE_TO_SECTION)

TYPE_RE = re.compile(r"^(?P<type>[A-Za-z]+)(?:\([^)]*\))?!?:\s")
SIGN_OFF_RE = re.compile(
    r"^(?:\U0001f916|Generated with Codebuff|Co-Authored-By:)", re.MULTILINE
)
SUMMARY_CAP = 240


def run_git_log(commit_range: str) -> str:
    """Return raw `git log` records for the range, or exit with a clear error."""
    fmt = f"%H{UNIT}%s{UNIT}%b{RECORD}"
    try:
        completed = subprocess.run(
            ["git", "log", "--no-merges", f"--format={fmt}", commit_range],
            capture_output=True,
            check=True,
        )
    except FileNotFoundError:
        sys.exit("error: git is not on PATH")
    except subprocess.CalledProcessError as error:
        detail = error.stderr.decode("utf-8", errors="replace").strip()
        sys.exit(f"error: git log rejected range {commit_range!r}: {detail}")
    return completed.stdout.decode("utf-8", errors="replace")


def parse_commits(raw: str) -> list[dict]:
    """Split the record stream into {hash, subject, body} dicts, newest first."""
    commits = []
    for record in raw.split(RECORD):
        record = record.strip("\r\n")
        if not record:
            continue
        commit_hash, subject, body = (record.split(UNIT, 2) + ["", ""])[:3]
        commits.append(
            {"hash": commit_hash.strip(), "subject": subject.strip(), "body": body}
        )
    return commits


def section_for(subject: str) -> str:
    match = TYPE_RE.match(subject)
    if not match:
        return "Other"
    return TYPE_TO_SECTION_MAP.get(match.group("type").lower(), "Other")


def first_paragraph(body: str) -> str:
    """The body's opening paragraph, cleaned of bot sign-offs and capped."""
    body = SIGN_OFF_RE.sub("", body)
    lines = []
    for line in body.splitlines():
        if not line.strip():
            if lines:
                break
            continue
        lines.append(line.strip())
    summary = " ".join(lines)
    if len(summary) > SUMMARY_CAP:
        summary = summary[: SUMMARY_CAP - 1].rstrip() + "\u2026"
    return summary


def render(commits: list[dict], title: str, commit_range: str) -> str:
    today = date.today().isoformat()
    lines = [
        f"# {title}",
        "",
        f"_Draft generated {today} from `{commit_range}` \u2014 "
        f"{len(commits)} commit(s). Human review pending._",
        "",
    ]
    by_section: dict[str, list[dict]] = {}
    for commit in commits:
        by_section.setdefault(section_for(commit["subject"]), []).append(commit)

    for section in SECTION_ORDER:
        entries = by_section.get(section)
        if not entries:
            continue
        lines.append(f"## {section}")
        lines.append("")
        for entry in entries:
            lines.append(f"- **{entry['subject']}** (`{entry['hash'][:7]}`)")
            summary = first_paragraph(entry["body"])
            if summary:
                lines.append(f"  {summary}")
        lines.append("")
    return "\n".join(lines).rstrip() + "\n"


def main() -> None:
    if hasattr(sys.stdout, "reconfigure"):
        # Windows pipes default to the locale codepage (cp1252 here), which
        # mangles non-ASCII in redirected drafts; match the -o file's UTF-8.
        sys.stdout.reconfigure(encoding="utf-8")
    parser = argparse.ArgumentParser(
        description="Draft release notes from any git commit range.",
        epilog="example: python scripts/draft_release_notes.py 2099242..v0.2.10 "
        '--title "Nexora Game Studio v0.2.10"',
    )
    parser.add_argument(
        "range",
        help="commit range passed to git log (e.g. v0.2.9..v0.2.10, 2099242..HEAD)",
    )
    parser.add_argument("--title", help="document title (default: derived from range)")
    parser.add_argument(
        "-o", "--output", help="write the draft to this file instead of stdout"
    )
    args = parser.parse_args()

    commits = parse_commits(run_git_log(args.range))
    if not commits:
        sys.exit(f"error: no commits found in range {args.range!r}")

    title = args.title or f"Release notes \u2014 {args.range}"
    draft = render(commits, title, args.range)

    if args.output:
        with open(args.output, "w", encoding="utf-8", newline="\n") as handle:
            handle.write(draft)
        print(f"wrote {args.output} ({len(commits)} commits)")
    else:
        sys.stdout.write(draft)


if __name__ == "__main__":
    main()
