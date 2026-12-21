#!/usr/bin/env python3
"""Append the SHA-256 digests of words (arguments or stdin, one per line) to the untracked
.git/info/leak-denylist.sha256. Run it locally: the words are never written to the repository, only their digests."""
import hashlib, os, sys
path = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), ".git", "info", "leak-denylist.sha256")
words = sys.argv[1:] or [l.strip() for l in sys.stdin]
have = set()
if os.path.exists(path):
    have = {l.split()[0] for l in open(path) if l.strip() and not l.startswith("#")}
new = {hashlib.sha256(w.lower().encode()).hexdigest() for w in words if w.strip()} - have
with open(path, "a") as f:
    if not have: f.write("# SHA-256 digests of forbidden words, hostnames and addresses (see scripts/leak-check.py)\n")
    for d in sorted(new): f.write(d + "\n")
print(f"added {len(new)} digest(s)")
