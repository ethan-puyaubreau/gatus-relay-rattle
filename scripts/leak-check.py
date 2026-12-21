#!/usr/bin/env python3
"""Fail if any word, hostname or IPv4 address in the checked text hashes to a digest in
.leak-denylist.sha256, or in the untracked .git/info/leak-denylist.sha256.

    scripts/leak-check.py                  # every tracked text file
    scripts/leak-check.py --diff A..B      # lines added, and messages, of the commits in a range
    scripts/leak-check.py --stdin          # text from standard input

Digests of short or common words can be guessed: this prevents accidents, not a determined reader.
"""
import hashlib, os, re, subprocess, sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
LIST = os.path.join(ROOT, ".leak-denylist.sha256")
LOCAL = os.path.join(ROOT, ".git", "info", "leak-denylist.sha256")
WORD = re.compile(r"[a-z0-9]+")
HOST = re.compile(r"[a-z0-9-]+(?:\.[a-z0-9-]+)+")
IPV4 = re.compile(r"\d{1,3}(?:\.\d{1,3}){3}")


def digest(s):
    return hashlib.sha256(s.encode()).hexdigest()


def denylist():
    # The committed list is minimal. Guessable values (addresses, service names) go in an untracked
    # one: hashing an IPv4 address hides nothing, since all of them can be tried.
    found = set()
    for path in (LIST, LOCAL):
        if os.path.exists(path):
            with open(path) as f:
                found |= {l.split()[0] for l in f if l.strip() and not l.startswith("#")}
    if not found:
        sys.exit("leak-check: no denylist found")
    return found


def hits(text, deny):
    text = text.lower()
    found = set()
    for rx in (WORD, HOST, IPV4):
        for m in rx.finditer(text):
            if digest(m.group(0)) in deny:
                found.add(digest(m.group(0))[:10])
    return found


def git(*a):
    return subprocess.run(["git", "-C", ROOT, *a], capture_output=True, encoding="utf-8", errors="replace", check=True).stdout


def main():
    deny = denylist()
    bad = {}
    if "--stdin" in sys.argv:
        h = hits(sys.stdin.read(), deny)
        if h: bad["<stdin>"] = h
    elif "--diff" in sys.argv:
        rng = sys.argv[sys.argv.index("--diff") + 1]
        out = git("log", "--format=%H%n%an%n%ae%n%B%x00", "-p", "--unified=0", *rng.split())
        h = hits(out, deny)
        if h: bad[rng] = h
    else:
        for name in git("ls-files").splitlines():
            if name == ".leak-denylist.sha256": continue
            path = os.path.join(ROOT, name)
            try:
                data = open(path, "rb").read()
                if b"\0" in data[:4096]: continue
                h = hits(data.decode("utf-8", "replace"), deny)
            except OSError:
                continue
            if h: bad[name] = h
    for where, h in sorted(bad.items()):
        print(f"leak-check: {where}: {len(h)} denylisted token(s) (digest prefixes: {', '.join(sorted(h))})")
    if bad:
        sys.exit(1)
    print("leak-check: clean")


main()
