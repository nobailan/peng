"""Preload missing .crate files into the cargo cache using curl.

Cargo's own HTTP client is hanging behind a dead local proxy in this
environment, but curl reaches static.crates.io fine. Cargo is happy to build
offline once every locked crate is present in the cache.
"""

import re
import subprocess
import sys
from pathlib import Path

CACHE = Path(r"E:\rust\cargo\registry\cache\index.crates.io-1949cf8c6b5b557f")
LOCK = Path(r"E:\agentProject\peng\Cargo.lock")

text = LOCK.read_text(encoding="utf-8")
packages = re.findall(
    r'\[\[package\]\]\s*\nname = "([^"]+)"\s*\nversion = "([^"]+)"', text
)
pkgs = [(n, v) for n, v in packages if n != "peng"]
print(f"locked packages: {len(pkgs)}")

missing = [(n, v) for n, v in pkgs if not (CACHE / f"{n}-{v}.crate").exists()]
print(f"missing: {len(missing)}")

failed = []
for i, (name, ver) in enumerate(missing, 1):
    url = f"https://static.crates.io/crates/{name}/{name}-{ver}.crate"
    dest = CACHE / f"{name}-{ver}.crate"
    print(f"  [{i}/{len(missing)}] {name}-{ver}", end=" ... ", flush=True)
    r = subprocess.run(
        ["curl.exe", "-sS", "-L", "--max-time", "90", "-o", str(dest), url],
        capture_output=True,
        text=True,
    )
    if r.returncode != 0 or not dest.exists() or dest.stat().st_size == 0:
        failed.append((name, ver, r.stderr.strip()[:120]))
        print("FAIL")
        if dest.exists():
            dest.unlink()
    else:
        print(f"ok {dest.stat().st_size} bytes")

print()
print(f"downloaded {len(missing) - len(failed)}/{len(missing)}")
if failed:
    for f in failed:
        print("  failed:", f)
    sys.exit(1)
