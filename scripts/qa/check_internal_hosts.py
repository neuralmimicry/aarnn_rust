#!/usr/bin/env python3
# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
#
# Licensed under the MIT License. See LICENSE in the project root.
"""Fail when tracked text names an internal host, a private address or a home path.

This repository is public. Three modes:

    scripts/qa/check_internal_hosts.py [BASE]             lines HEAD adds against BASE
    scripts/qa/check_internal_hosts.py --worktree [BASE]  lines the working tree adds
    scripts/qa/check_internal_hosts.py --tree             every tracked file (CI)

BASE defaults to origin/main. The diff modes read the net diff BASE...HEAD, which is what
a squash merge into BASE commits; --worktree includes staged, unstaged and intent-to-add
files. --tree reads every tracked text file and every tracked path, so main stays clean.
Each finding prints as FILE:LINE: KIND and the exit status is 1 if there is any. The
matched text is not printed, so CI logs do not repeat it; --show prints it (local use).
--self-test probes the checker itself (CI runs it before --tree).

What is flagged:
  - private IPv4 addresses (10/8, 172.16/12, 192.168/16) outside the allowlist below, and
    192.168/16 addresses written with dashes or underscores or as a list of octets;
  - home directory paths (/home/<user>, /Users/<user>) other than placeholder users;
  - tokens whose sha256 is listed in scripts/qa/internal_hosts.sha256 (the estate's host
    names and the like);
  - optional site patterns: extended regular expressions, one per line, in an untracked
    .internal-hosts file at the repository root (see .internal-hosts.example) and/or in
    the INTERNAL_HOST_PATTERNS environment variable. CI needs neither.

The denylist is hashed so that this public repository does not list the estate in plain
text. The hashes are NOT a secret: a short host name is recovered from its sha256 by a
dictionary search in moments. They stop casual reading and copy-paste, nothing more.
Tokens are runs of [a-z0-9] in the lower-cased text, so "Node-AB01_x" yields "node",
"ab01" and "x". To add a name, append the output of `--hash NAME` and keep the file sorted.

Allowed: 127/8, 0.0.0.0, the RFC 5737 documentation ranges (192.0.2/24, 198.51.100/24,
203.0.113/24, which are not private anyway), the k3s default pod and service ranges
10.42/16 and 10.43/16 (generic in-cluster addresses), 10.0.0/24 (example private
addresses in tests; the estate does not use it), and any network written in CIDR form
with a prefix of /16 or shorter. Placeholder home users: user, username, runner, ubuntu,
pi, example, you, me, name, shared.

To skip a path, add a glob to scripts/qa/internal_hosts.allow (vendored upstream code,
third-party assets). To accept one line, for example a citation URL with a denylisted word
in it, put "check-internal-hosts: allow" in that line.

Use placeholders in tracked files: example addresses from RFC 5737, role names such as
cpu-a or gpu-b, and configuration read from an untracked file or the environment (see
site.example.env and scripts/site_env.sh).
"""

import fnmatch
import hashlib
import ipaddress
import os
import re
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
DENYLIST = os.path.join(HERE, "internal_hosts.sha256")
ALLOWFILE = os.path.join(HERE, "internal_hosts.allow")
PRAGMA = "check-internal-hosts: allow"

IPV4 = re.compile(r"(?<![\w.])(\d{1,3}(?:\.\d{1,3}){3})(?:/(\d{1,2}))?(?!\.?\d)")
# Only 192.168: four small numbers in a row are otherwise too common to flag.
OCTETS = re.compile(r"(?<![\d.])192\s*[,_-]\s*168(?:\s*[,_-]\s*\d{1,3}){2}(?!\d)")
HOME = re.compile(r"(?:^|(?<=[\s\"'`=:(\[,;|>]))/(?:home|Users)/([A-Za-z_][\w.-]*)")
TOKEN = re.compile(r"[a-z0-9]+")
# A \n, \t, \r or \b escape in a string or a regular expression glues its letter to the
# next word ("\nhost" would read as "nhost"), so text is also read with escapes blanked.
ESCAPE = re.compile(r"\\[bnrt]")
PRIVATE = [ipaddress.ip_network(n) for n in ("10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16")]
ALLOWED_NETS = [ipaddress.ip_network(n) for n in ("10.42.0.0/16", "10.43.0.0/16", "10.0.0.0/24")]
PLACEHOLDER_USERS = {
    "user", "username", "runner", "ubuntu", "pi", "example", "you", "me", "name", "shared",
}


def sha(token):
    return hashlib.sha256(token.encode()).hexdigest()


def load_list(path):
    if not os.path.exists(path):
        return []
    with open(path, encoding="utf-8") as f:
        return [s for s in (line.strip() for line in f) if s and not s.startswith("#")]


def site_patterns(root):
    pats = load_list(os.path.join(root, ".internal-hosts"))
    for line in os.environ.get("INTERNAL_HOST_PATTERNS", "").splitlines():
        if line.strip():
            pats.append(line.strip())
    return pats


class Checker:
    def __init__(self, denylist, site=()):
        self.deny = {h.lower() for h in denylist}
        self.cache = {}
        self.site = re.compile("|".join(f"(?:{p})" for p in site), re.IGNORECASE) if site else None

    def denied(self, token):
        hit = self.cache.get(token)
        if hit is None:
            hit = self.cache[token] = sha(token) in self.deny
        return hit

    def findings(self, text):
        """The kinds of finding in TEXT (one line, or a path)."""
        if PRAGMA in text:
            return []
        kinds = self.kinds(text)
        plain = ESCAPE.sub("  ", text)
        if plain != text:
            kinds += [k for k in self.kinds(plain) if k not in kinds]
        return kinds

    def kinds(self, text):
        kinds = []
        for m in IPV4.finditer(text):
            try:
                addr = ipaddress.ip_address(m.group(1))
            except ValueError:
                continue
            if not any(addr in n for n in PRIVATE) or any(addr in n for n in ALLOWED_NETS):
                continue
            if m.group(2) is not None and int(m.group(2)) <= 16:
                continue
            kinds.append("private IPv4 address")
        if OCTETS.search(text):
            kinds.append("private IPv4 address (octets)")
        for m in HOME.finditer(text):
            if m.group(1).lower() not in PLACEHOLDER_USERS:
                kinds.append("home directory path")
        if any(self.denied(t) for t in set(TOKEN.findall(text.lower()))):
            kinds.append("internal host name (hashed denylist)")
        if self.site is not None and self.site.search(text):
            kinds.append("site host-name pattern")
        return kinds

    def quick_reject(self, text):
        """True when TEXT (a whole file) cannot contain a finding."""
        plain = ESCAPE.sub("  ", text)
        return self.clean(text) and (plain == text or self.clean(plain))

    def clean(self, text):
        if self.site is not None and self.site.search(text):
            return False
        if "/home/" in text or "/Users/" in text or IPV4.search(text) or OCTETS.search(text):
            return False
        return not any(self.denied(t) for t in set(TOKEN.findall(text.lower())))


def git(*args):
    return subprocess.run(
        ["git", *args], check=True, capture_output=True, text=True, errors="replace"
    ).stdout


def added_lines(base, worktree):
    """(file, line, text) for each line BASE...HEAD (or the working tree) adds, and
    (file, 0, file) for each file path it touches."""
    rng = [git("merge-base", base, "HEAD").strip()] if worktree else [f"{base}...HEAD"]
    out = git("diff", "-U0", "--no-color", "--no-ext-diff", *rng)
    path, line = None, 0
    for row in out.splitlines():
        if row.startswith("+++ "):
            path = row[6:] if row.startswith("+++ b/") else None
            if path is not None:
                yield path, 0, path
        elif row.startswith("@@"):
            m = re.search(r"\+(\d+)", row)
            line = int(m.group(1)) if m else 0
        elif row.startswith("+") and path is not None:
            yield path, line, row[1:]
            line += 1


def tree_lines(root, checker, skip):
    """(file, 0, file) for each tracked path and (file, line, text) for each line of a
    tracked text file that may hold a finding."""
    for path in git("-C", root, "ls-files", "-z").split("\0"):
        if not path or any(fnmatch.fnmatch(path, g) for g in skip):
            continue
        yield path, 0, path
        full = os.path.join(root, path)
        if os.path.islink(full) or not os.path.isfile(full):
            continue
        with open(full, "rb") as f:
            data = f.read()
        if b"\0" in data[:8192]:
            continue
        text = data.decode("utf-8", errors="replace")
        if checker.quick_reject(text):
            continue
        for n, line in enumerate(text.splitlines(), 1):
            yield path, n, line


def self_test(checker):
    """Probe the checker with strings built at run time, so this file passes --tree."""
    dot = "."
    canary = "estate" + "canary"
    must_flag = [
        dot.join(["192", "168", "77", "7"]),
        "ssh admin@" + dot.join(["172", "20", "1", "9"]),
        dot.join(["10", "7", "0", "3"]) + ":50051",
        "lan " + dot.join(["192", "168", "77", "0"]) + "/24",
        "/home/" + "someone/src",
        "cd /Users/" + "someone/x",
        "host=" + canary.upper() + "-1",
        "node-" + canary + "_mpi0",
        '"a\\n' + canary + ' x\\n"',
        '"\\n' + dot.join(["192", "168", "77", "7"]) + '"',
        "agent-" + "-".join(["192", "168", "77", "7"]),
        "from([" + ", ".join(["192", "168", "77", "7"]) + "])",
        "ip_" + "_".join(["192", "168", "77", "7"]) + "_x",
    ]
    must_pass = [
        "doi:10.1038/s41586-026-10735-w and doi=10.1.1.138.3811",
        dot.join(["10", "42", "7", "9"]) + " " + dot.join(["10", "43", "0", "1"]),
        dot.join(["10", "0", "0", "5"]) + ":50051 and 192.0.2.60 and 127.0.0.1",
        "ranges 10.0.0.0/8, 172.16.0.0/12 and " + dot.join(["192", "168", "0", "0"]) + "/16",
        "/home/user/x and /home/runner/work and $HOME/Developer",
        "https://example.org/home/index.html",
        "version 10.4.0 and 1.10.20.3.4",
        "sizes [64, 128, 192, 256] and [10, 0, 0, 5] and 192, 168",
        "estate canary " + canary + " " + PRAGMA,
    ]
    if len(checker.deny) < 2:
        print("self-test: the hashed denylist is missing or empty")
        return 1
    bad = [f"flag probe {i}" for i, s in enumerate(must_flag) if not checker.findings(s)]
    bad += [f"pass probe {s!r}" for s in must_pass if checker.findings(s)]
    for b in bad:
        print(f"self-test: wrong verdict on {b}")
    print("self-test: " + ("FAILED" if bad else f"ok ({len(must_flag)} flagged, {len(must_pass)} passed)"))
    return 1 if bad else 0


def main():
    args = sys.argv[1:]
    if args[:1] == ["--hash"]:
        for name in args[1:]:
            print(sha(name.lower()))
        return 0
    flags = {a for a in args if a.startswith("--")}
    args = [a for a in args if not a.startswith("--")]
    unknown = flags - {"--worktree", "--tree", "--show", "--self-test"}
    if unknown:
        print(f"unknown option(s): {' '.join(sorted(unknown))}", file=sys.stderr)
        return 2
    root = git("rev-parse", "--show-toplevel").strip()
    site = site_patterns(root)
    checker = Checker(load_list(DENYLIST), site)
    if "--self-test" in flags:
        return self_test(checker)
    skip = load_list(ALLOWFILE)
    if "--tree" in flags:
        rows = tree_lines(root, checker, skip)
        what = "the tracked tree"
    else:
        base = args[0] if args else "origin/main"
        rows = added_lines(base, "--worktree" in flags)
        what = "the lines the " + ("working tree" if "--worktree" in flags else "branch") + f" adds against {base}"
    hits = 0
    for path, n, text in rows:
        if any(fnmatch.fnmatch(path, g) for g in skip):
            continue
        for kind in checker.findings(text):
            hits += 1
            where = f"{path}:{n}" if n else f"{path} (file name)"
            shown = f": {text.strip()[:160]}" if "--show" in flags else ""
            print(f"{where}: {kind}{shown}")
    note = f" (with {len(site)} site pattern(s))" if site else ""
    if hits:
        print(f"{hits} finding(s) in {what}{note}; use placeholders, see scripts/qa/check_internal_hosts.py")
        return 1
    print(f"no internal host, private address or home path in {what}{note}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
