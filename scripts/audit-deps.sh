#!/usr/bin/env bash
# Developer-only dependency check. Not part of the binary.
#
# For every crate version in Cargo.lock:
#   1. asks OSV (which includes the RustSec database) for known advisories
#   2. asks crates.io when that version was published, and flags any version
#      newer than MIN_AGE_DAYS (default 14). Brand-new releases are where
#      supply-chain attacks land before anyone notices.
#
# Needs only bash, python3 and network access. Nothing is installed.
# Exits non-zero if anything is found.
#
# To hold back a crate that is too new:
#   cargo update -p <crate> --precise <older-version>
set -euo pipefail

cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"

MIN_AGE_DAYS="${MIN_AGE_DAYS:-14}"
HOST="$(rustc -vV | sed -n 's/^host: //p')"

cargo metadata --locked --format-version 1 --filter-platform "$HOST" \
  | python3 -I -c '
import json, sys, time, urllib.request
from datetime import datetime, timezone, timedelta

min_age = timedelta(days=int(sys.argv[1]))
meta = json.load(sys.stdin)
resolved = {n["id"] for n in meta["resolve"]["nodes"]}
pkgs = sorted({(p["name"], p["version"]) for p in meta["packages"]
               if p["id"] in resolved and p["source"]})

UA = {"User-Agent": "dep-audit-script", "Content-Type": "application/json"}

def get(url, data=None):
    req = urllib.request.Request(url, data=data, headers=UA)
    with urllib.request.urlopen(req, timeout=30) as r:
        return json.load(r)

problems = 0

# 1) Known advisories (OSV includes RustSec, also "unmaintained" notices)
query = {"queries": [{"package": {"name": n, "ecosystem": "crates.io"}, "version": v}
                     for n, v in pkgs]}
results = get("https://api.osv.dev/v1/querybatch", json.dumps(query).encode())["results"]
for (n, v), res in zip(pkgs, results):
    for vuln in res.get("vulns") or []:
        problems += 1
        vid = vuln["id"]
        print(f"ADVISORY   {n} {v}: {vid}  https://osv.dev/vulnerability/{vid}")

# 2) Publish age (crates.io asks for at most 1 request per second)
now = datetime.now(timezone.utc)
for n, v in pkgs:
    info = get(f"https://crates.io/api/v1/crates/{n}/{v}")["version"]
    published = datetime.fromisoformat(info["created_at"].replace("Z", "+00:00"))
    age = now - published
    if info.get("yanked"):
        problems += 1
        print(f"YANKED     {n} {v}")
    if age < min_age:
        problems += 1
        print(f"TOO NEW    {n} {v}: published {published:%Y-%m-%d} ({age.days} days ago)")
    time.sleep(1.05)

print(f"checked {len(pkgs)} crates: {problems} problem(s)")
sys.exit(1 if problems else 0)
' "$MIN_AGE_DAYS"
