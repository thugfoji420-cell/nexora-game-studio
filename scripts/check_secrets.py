"""Fail when a real-looking secret lands in `.env.example` or any tracked file.

Scans the working-tree content of every git-tracked file — so a pasted key
cannot hide in `.env.example`, docs, tests, or a lockfile — for:

* known credential formats: AWS key IDs, GitHub tokens/PATs, `sk-...` LLM
  API keys (OpenAI / Anthropic / OpenRouter style), Google `AIza...`,
  Slack, Stripe live/test secret keys, SendGrid, npm, PyPI, and Hugging
  Face tokens, PEM private-key blocks, and JWTs;
* generic high-entropy assignments next to secret-ish names
  (`API_KEY=...`, `token: "..."`, ...).

Untracked local files (`.env` with real keys, per `.gitignore`) are
deliberately never scanned — only what would ship in a clone. Values that
only look like documentation placeholders (`your-key-here`, `changeme`,
obvious test dummies) pass. For a deliberate, reviewed exception put
`pragma: allowlist secret` on the line.

Usage:
    python scripts/check_secrets.py     # repo check; exit 1 on findings
"""
from __future__ import annotations

import math
import re
import subprocess
import sys
from collections import Counter
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent

PRAGMA = "pragma: allowlist secret"

# Known credential formats — strong, prefix-based signals. Checked in every
# tracked file (binaries are latin-1 decoded for this pass) because a token
# pasted anywhere is a leaked token.
STRONG_RULES: list[tuple[str, re.Pattern[str]]] = [
    ("aws-access-key-id", re.compile(r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b")),
    ("github-token", re.compile(r"\bgh[pousr]_[A-Za-z0-9]{36,}\b")),
    ("github-pat", re.compile(r"\bgithub_pat_[A-Za-z0-9_]{22,}\b")),
    ("sk-api-key", re.compile(r"\bsk-[A-Za-z0-9_-]{20,}\b")),  # sk-proj-, sk-ant-, sk-or-
    ("google-api-key", re.compile(r"\bAIza[0-9A-Za-z_-]{35}\b")),
    ("google-oauth-token", re.compile(r"\bya29\.[0-9A-Za-z_-]{20,}\b")),
    ("slack-token", re.compile(r"\bxox[baprs]-[0-9A-Za-z-]{20,}\b")),
    ("stripe-secret-key", re.compile(r"\b[sr]k_(?:live|test)_[0-9a-zA-Z]{24,}\b")),
    ("sendgrid-api-key", re.compile(r"\bSG\.[A-Za-z0-9_-]{22}\.[A-Za-z0-9_-]{43}\b")),
    ("npm-token", re.compile(r"\bnpm_[A-Za-z0-9]{36}\b")),
    ("pypi-token", re.compile(r"\bpypi-[A-Za-z0-9_-]{20,}\b")),
    ("huggingface-token", re.compile(r"\bhf_[A-Za-z0-9]{30,}\b")),
    (
        "private-key-block",
        re.compile(r"-----BEGIN (?:RSA |EC |DSA |OPENSSH |PGP )?PRIVATE KEY(?: BLOCK)?-----"),
    ),
    ("jwt", re.compile(r"\beyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\b")),
]

# Generic secret-ish assignment. Text files only — entropy heuristics over
# binary noise produce nothing but false alarms.
GENERIC_ASSIGNMENT = re.compile(
    r"(?i)\b[\w.-]*(?:api[_-]?keys?|secrets?|tokens?|passwords?|passphrases?"
    r"|credentials?|private[_-]?keys?|access[_-]?keys?)[\w.-]*"
    # Value charset has no `.` on purpose: raw key material is dot-free
    # (dotted tokens like `ya29.` are strong rules above), while code chains
    # such as `x: request.max_tokens.unwrap_or(...)` are full of dots and
    # must not be captured as values.
    r"\s*[=:]\s*[\"']?([A-Za-z0-9+/_\-=]{20,})[\"']?"
)

# Documentation / test placeholders that must never fail the check. Real
# random keys do not contain dictionary words, so matching these on the
# value is safe.
PLACEHOLDER_MARKERS = (
    "example", "sample", "dummy", "fake", "placeholder", "redact", "masked",
    "your", "you_", "here", "changeme", "change_me", "replace", "insert",
    "mykey", "my_key", "mysecret", "verysecret", "supersecret", "secretkey",
    "secret_key", "123456", "abcdef", "qwerty", "xxxx", "zzzz", "todo",
    "fixme", "notreal", "not_real", "randomkey", "random_key", "default",
)

MIN_VALUE_LEN = 20
MIN_ENTROPY = 3.5
MIN_UNIQUE_CHARS = 8


def is_placeholder(text: str) -> bool:
    low = text.lower()
    return any(marker in low for marker in PLACEHOLDER_MARKERS)


def entropy(text: str) -> float:
    counts = Counter(text)
    n = len(text)
    return -sum((c / n) * math.log2(c / n) for c in counts.values())


def looks_real(value: str) -> bool:
    """True when a generic assignment value is shaped like a real secret."""
    return (
        len(value) >= MIN_VALUE_LEN
        and len(set(value)) >= MIN_UNIQUE_CHARS
        and entropy(value) >= MIN_ENTROPY
        and not is_placeholder(value)
    )


def mask(secret: str) -> str:
    if len(secret) <= 12:
        return secret[:2] + "..." + secret[-2:]
    return f"{secret[:6]}...{secret[-4:]} (len {len(secret)})"


def tracked_files() -> list[Path]:
    proc = subprocess.run(["git", "ls-files", "-z"], cwd=REPO, capture_output=True)
    if proc.returncode != 0:
        sys.exit("secrets:check: `git ls-files` failed — run inside the git repository.")
    return [Path(p.decode("utf-8", "surrogateescape")) for p in proc.stdout.split(b"\0") if p]


def scan_file(path: Path) -> list[tuple[int, str, str]]:
    """Return (line_number, rule_name, matched_text) findings for one file."""
    data = (REPO / path).read_bytes()
    binary = b"\0" in data[:8192]
    text = data.decode("latin-1" if binary else "utf-8", errors="replace")
    findings: list[tuple[int, str, str]] = []
    for line_no, line in enumerate(text.splitlines(), 1):
        if PRAGMA in line:
            continue
        seen: set[str] = set()
        for rule, pattern in STRONG_RULES:
            for match in pattern.finditer(line):
                if not is_placeholder(match.group(0)):
                    seen.add(match.group(0))
                    findings.append((line_no, rule, match.group(0)))
        if binary:
            continue
        for match in GENERIC_ASSIGNMENT.finditer(line):
            value = match.group(1)
            if value not in seen and looks_real(value):
                seen.add(value)
                findings.append((line_no, "generic-secret-assignment", value))
    return findings


def main(argv: list[str]) -> int:
    files = tracked_files()
    total_findings = 0
    files_with_findings = 0
    for path in files:
        findings = scan_file(path)
        if not findings:
            continue
        files_with_findings += 1
        for line_no, rule, value in findings:
            total_findings += 1
            print(f"{path.as_posix()}:{line_no}: [{rule}] {mask(value)}")
    if total_findings:
        print(
            f"secrets:check FAILED — {total_findings} secret-looking value(s) "
            f"in {files_with_findings} tracked file(s)."
        )
        print("Remove the value, or mark the line with `pragma: allowlist secret` if it is a reviewed exception.")
        return 1
    print(f"secrets:check ok — scanned {len(files)} tracked files, no secret-looking values.")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
