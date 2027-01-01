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
  - entries of an optional private site list, one per line: "addr: ADDRESS-OR-NETWORK" for
    a public IPv4 or IPv6 address of the site, anything else an extended regular
    expression. The list is read from an untracked .internal-hosts file at the repository
    root (see .internal-hosts.example), from ~/.config/check-internal-hosts/site (one file
    for all checkouts, also on a CI runner's own host) and from the INTERNAL_HOST_PATTERNS
    environment variable. A run without a list says so.

The denylist is hashed so that this public repository does not list the estate in plain
text. The hashes are NOT a secret: a short host name is recovered from its sha256 by a
dictionary search in moments. They stop casual reading and copy-paste, nothing more.

Public addresses are deliberately NOT in a tracked list, hashed or not. IPv4 has 2^32
values: a plain hash is reversed in seconds, a salt does not help because it would be
published next to the hash, a slow hash only makes the search a matter of rented hardware
(hours for one provider block), and a hash cut short enough to be ambiguous
leaves few enough candidates to try them all. They live in the private site list only. So:
  - a run on a machine without the list does NOT check public addresses;
  - a public log must not confirm which address is on the list, so a match prints neither
    its file nor its line. A maintainer who has the list repeats the command with --show.

Tokens are runs of [a-z0-9] in the lower-cased text, so "Node-AB01_x" yields "node",
"ab01" and "x". The words of a mixed-case name count as well: "PoolAB01" also yields
"ab01". A name glued to lower-case text ("poolab01") is not found. To add a name, append
the output of `--hash NAME` and keep the file sorted.

Allowed: 127/8, 0.0.0.0, the RFC 5737 documentation ranges (192.0.2/24, 198.51.100/24,
203.0.113/24, which are not private anyway), the k3s default pod and service ranges
10.42/16 and 10.43/16 (generic in-cluster addresses), 10.0.0/24 (example private
addresses in tests; the estate does not use it), any network written in CIDR form with a
prefix of /16 or shorter, and networks named by a "net: NETWORK" line in the allow file. Placeholder home users: user, username, runner, ubuntu,
pi, example, you, me, name, shared.

To skip a path, add a glob on its own line to scripts/qa/internal_hosts.allow (vendored
upstream code, third-party assets). To accept one line, for example a citation URL with a
denylisted word in it, put "check-internal-hosts: allow" in that line; this does not
silence the private site list.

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
# Any IPv4 spelling (dots, dashes, underscores, a list of octets), for the private site list.
ANY4 = re.compile(r"(?<![\d.])(\d{1,3})(?:\s*,\s*|[._-])(\d{1,3})(?:\s*,\s*|[._-])(\d{1,3})"
                  r"(?:\s*,\s*|[._-])(\d{1,3})(?!\d)")
ANY6 = re.compile(r"(?<![\w:.])[0-9a-fA-F]{0,4}(?::[0-9a-fA-F]{0,4}){2,7}(?![\w:])")
SITE = "entry of the private site list"
HIDDEN = """{n} finding(s) come from the private site list. This log does not say what matched or where.
To see it, a maintainer checks out this commit on a machine that has the list in
~/.config/check-internal-hosts/site and runs:
    python3 scripts/qa/check_internal_hosts.py {args}"""
HOME = re.compile(r"(?:^|(?<=[\s\"'`=:(\[,;|>]))/(?:home|Users)/([A-Za-z_][\w.-]*)")
TOKEN = re.compile(r"[a-z0-9]+")
# Where a new word starts inside a mixed-case name: "LlamaCppAB01", "Ab01Pool", "GPUAb01".
CAMEL = re.compile(r"(?<=[a-z0-9])(?=[A-Z])|(?<=[A-Z])(?=[A-Z][a-z])")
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


def site_list(root):
    """(regular expressions, networks) of the private site list."""
    config = os.environ.get("XDG_CONFIG_HOME") or os.path.expanduser("~/.config")
    lines = load_list(os.path.join(root, ".internal-hosts"))
    lines += load_list(os.path.join(config, "check-internal-hosts", "site"))
    env = (s.strip() for s in os.environ.get("INTERNAL_HOST_PATTERNS", "").splitlines())
    lines += [s for s in env if s and not s.startswith("#")]
    pats, nets = [], []
    for n, line in enumerate(dict.fromkeys(lines), 1):
        try:
            if line.startswith("addr:"):
                nets.append(ipaddress.ip_network(line[5:].strip(), strict=False))
            else:
                re.compile(line)
                pats.append(line)
        except (ValueError, re.error):
            # Name the entry by number only: this may be a public log.
            sys.exit(f"private site list: entry {n} is neither an address nor a regular expression")
    return pats, nets


def allow_list():
    """(path globs, networks) of the tracked allow file."""
    lines = load_list(ALLOWFILE)
    nets = [ipaddress.ip_network(s[4:].strip()) for s in lines if s.startswith("net:")]
    return [s for s in lines if not s.startswith("net:")], nets


class Checker:
    def __init__(self, denylist, site=(), site_nets=(), allowed_nets=()):
        self.deny = {h.lower() for h in denylist}
        self.cache = {}
        self.site_nets = list(site_nets)
        self.allowed = ALLOWED_NETS + list(allowed_nets)
        self.site = re.compile("|".join(f"(?:{p})" for p in site), re.IGNORECASE) if site else None

    def denied(self, token):
        hit = self.cache.get(token)
        if hit is None:
            hit = self.cache[token] = sha(token) in self.deny
        return hit

    def names_host(self, text):
        """True when a token of TEXT, or a word of a mixed-case name in it, is on the denylist."""
        return any(self.denied(t) for s in (text, CAMEL.sub(" ", text)) for t in set(TOKEN.findall(s.lower())))

    def findings(self, text):
        """The kinds of finding in TEXT (one line, or a path)."""
        if PRAGMA in text:
            # The private list has no line-level exception.
            return [SITE] if self.on_site_list(text) else []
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
            if not any(addr in n for n in PRIVATE) or any(addr in n for n in self.allowed):
                continue
            if m.group(2) is not None and int(m.group(2)) <= 16:
                continue
            kinds.append("private IPv4 address")
        if OCTETS.search(text):
            kinds.append("private IPv4 address (octets)")
        for m in HOME.finditer(text):
            if m.group(1).lower() not in PLACEHOLDER_USERS:
                kinds.append("home directory path")
        if self.names_host(text):
            kinds.append("internal host name (hashed denylist)")
        if self.on_site_list(text):
            kinds.append(SITE)
        return kinds

    def on_site_list(self, text):
        if self.site is not None and self.site.search(text):
            return True
        if not self.site_nets:
            return False
        found = [".".join(m.groups()) for m in ANY4.finditer(text)]
        found += [m.group(0) for m in ANY6.finditer(text)]
        for raw in found:
            try:
                addr = ipaddress.ip_address(raw)
            except ValueError:
                continue
            addr = getattr(addr, "ipv4_mapped", None) or addr
            if any(addr in n for n in self.site_nets):
                return True
        return False

    def quick_reject(self, text):
        """True when TEXT (a whole file) cannot contain a finding."""
        plain = ESCAPE.sub("  ", text)
        return self.clean(text) and (plain == text or self.clean(plain))

    def clean(self, text):
        if self.on_site_list(text):
            return False
        if "/home/" in text or "/Users/" in text or IPV4.search(text) or OCTETS.search(text):
            return False
        return not self.names_host(text)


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
        "LlamaCpp" + canary.upper(),
        canary.capitalize() + "Pool",
        "GPU" + canary.capitalize(),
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
    # The private list is probed with documentation addresses, in every spelling.
    four, six = ["203", "0", "113", "7"], "2001:db8::" + "7"
    private = Checker([], ["zz" + "probe"], [ipaddress.ip_network(dot.join(four)), ipaddress.ip_network(six)])
    site_flag = [
        dot.join(four), dot.join(four) + ":47990", "host" + "-".join(four) + ".example",
        "from([" + ", ".join(four) + "])", "x_" + "_".join(four), dot.join(four) + " " + PRAGMA, "[::ffff:" + dot.join(four) + "]:80",
        "[" + six + "]:80", "2001:DB8:0:0:0:0:0:" + "7", "a zz" + "probe b",
    ]
    site_pass = ["203.0.113.70", "2001:db8::70", "std::fmt::Debug", "12:30:07", "v203.0.113"]
    if len(checker.deny) < 2:
        print("self-test: the hashed denylist is missing or empty")
        return 1
    bad = [f"flag probe {i}" for i, s in enumerate(must_flag) if not checker.findings(s)]
    bad += [f"pass probe {s!r}" for s in must_pass if checker.findings(s)]
    bad += [f"site flag probe {i}" for i, s in enumerate(site_flag)
            if SITE not in private.findings(s) or private.quick_reject(s)]
    bad += [f"site pass probe {s!r}" for s in site_pass if private.findings(s)]
    flagged, passed = len(must_flag) + len(site_flag), len(must_pass) + len(site_pass)
    for b in bad:
        print(f"self-test: wrong verdict on {b}")
    print("self-test: " + ("FAILED" if bad else f"ok ({flagged} flagged, {passed} passed)"))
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
    site, site_nets = site_list(root)
    skip, allowed_nets = allow_list()
    checker = Checker(load_list(DENYLIST), site, site_nets, allowed_nets)
    if "--self-test" in flags:
        return self_test(checker)
    if "--tree" in flags:
        rows = tree_lines(root, checker, skip)
        what = "the tracked tree"
    else:
        base = args[0] if args else "origin/main"
        rows = added_lines(base, "--worktree" in flags)
        what = "the lines the " + ("working tree" if "--worktree" in flags else "branch") + f" adds against {base}"
    hits = hidden = 0
    for path, n, text in rows:
        if any(fnmatch.fnmatch(path, g) for g in skip):
            continue
        for kind in checker.findings(text):
            hits += 1
            if kind == SITE and "--show" not in flags:
                hidden += 1
                continue
            where = f"{path}:{n}" if n else f"{path} (file name)"
            shown = f": {text.strip()[:160]}" if "--show" in flags else ""
            print(f"{where}: {kind}{shown}")
    note = "" if site or site_nets else " (no private site list: public addresses are not checked)"
    if hidden:
        print(HIDDEN.format(n=hidden, args=" ".join(sys.argv[1:] + ["--show"])))
    if hits:
        print(f"{hits} finding(s) in {what}{note}; use placeholders, see scripts/qa/check_internal_hosts.py")
        return 1
    print(f"no internal host, private address or home path in {what}{note}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
