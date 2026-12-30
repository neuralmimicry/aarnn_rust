#!/usr/bin/env python3
# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
#
# Licensed under the MIT License. See LICENSE in the project root.
"""Fail when a branch adds an internal host name, a private address or a home path.

This repository is public. The check reads the lines the branch adds against its base:
the net diff BASE...HEAD, which is what a squash merge into BASE would commit. It reports
each matching line as FILE:LINE: TEXT and exits 1 if there is any.

    scripts/qa/check_internal_hosts.py [--worktree] [BASE]   (BASE defaults to origin/main)

--worktree checks the working tree (staged, unstaged and intent-to-add files) against the
merge base instead of HEAD, before a commit.

Built-in patterns, which need no configuration:
  - private IPv4 addresses (10/8, 172.16/12, 192.168/16);
  - home directory paths (/home/<user>/, /Users/<user>/);
  - user@<private address> ssh targets.

Host names are site specific, so they are not listed in this public file. Give them as
extended regular expressions, one per line, in an untracked .internal-hosts file at the
repository root (copy .internal-hosts.example), and/or in the INTERNAL_HOST_PATTERNS
environment variable (patterns separated by newlines; in CI, a repository variable).
Matching ignores case. Lines starting with # in the file are comments.

Use placeholders in tracked files instead: configuration read from an untracked file or
the environment (for example tools/fly-pair-mujoco/scripts/farm.example.env).
"""

import os
import re
import subprocess
import sys

BUILT_IN = [
    r"\b10\.\d{1,3}\.\d{1,3}\.\d{1,3}\b",
    r"\b172\.(1[6-9]|2\d|3[01])\.\d{1,3}\.\d{1,3}\b",
    r"\b192\.168\.\d{1,3}\.\d{1,3}\b",
    r"/home/[a-z_][a-z0-9_.-]*/",
    r"/Users/[A-Za-z0-9_.-]+/",
]


def site_patterns(root):
    pats = []
    path = os.path.join(root, ".internal-hosts")
    if os.path.exists(path):
        with open(path, encoding="utf-8") as f:
            for line in f:
                line = line.strip()
                if line and not line.startswith("#"):
                    pats.append(line)
    for line in os.environ.get("INTERNAL_HOST_PATTERNS", "").splitlines():
        line = line.strip()
        if line:
            pats.append(line)
    return pats


def added_lines(base, worktree):
    """(file, line number, text) for each line BASE...HEAD (or the working tree) adds."""
    if worktree:
        mb = subprocess.run(
            ["git", "merge-base", base, "HEAD"], check=True, capture_output=True, text=True
        ).stdout.strip()
        rng = [mb]
    else:
        rng = [f"{base}...HEAD"]
    out = subprocess.run(
        ["git", "diff", "-U0", "--no-color", "--no-ext-diff", *rng],
        check=True,
        capture_output=True,
        text=True,
        errors="replace",
    ).stdout
    path, line = None, 0
    for row in out.splitlines():
        if row.startswith("+++ "):
            path = row[6:] if row.startswith("+++ b/") else None
        elif row.startswith("@@"):
            m = re.search(r"\+(\d+)", row)
            line = int(m.group(1)) if m else 0
        elif row.startswith("+") and path is not None:
            yield path, line, row[1:]
            line += 1


def main():
    args = sys.argv[1:]
    worktree = "--worktree" in args
    args = [a for a in args if a != "--worktree"]
    base = args[0] if args else "origin/main"
    root = subprocess.run(
        ["git", "rev-parse", "--show-toplevel"], check=True, capture_output=True, text=True
    ).stdout.strip()
    site = site_patterns(root)
    rx = re.compile("|".join(f"(?:{p})" for p in BUILT_IN + site), re.IGNORECASE)
    hits = [(p, n, t) for p, n, t in added_lines(base, worktree) if rx.search(t)]
    for p, n, t in hits:
        print(f"{p}:{n}: {t.strip()[:160]}")
    note = "" if site else " (no site host-name patterns: .internal-hosts / INTERNAL_HOST_PATTERNS unset)"
    if hits:
        print(f"{len(hits)} added line(s) name an internal host, address or home path{note}")
        return 1
    what = "the working tree" if worktree else "HEAD"
    print(f"no internal host, address or home path in the lines {what} adds against {base}{note}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
