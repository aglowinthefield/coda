#!/usr/bin/env python3
"""Remove clean, merged project worktrees. Preview unless --apply is supplied."""

import argparse
import os
from pathlib import Path
import subprocess

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("--apply", action="store_true", help="remove eligible worktrees")
args = parser.parse_args()
root = Path(__file__).resolve().parent.parent


def git(*arguments, cwd=root):
    return subprocess.check_output(["git", "-C", str(cwd), *arguments], text=True)


active = []
for process in Path("/proc").iterdir():
    try:
        active.append(Path(os.readlink(process / "cwd")))
    except OSError:
        pass

for record in git("worktree", "list", "--porcelain", "-z").split("\0\0"):
    fields = record.strip("\0").split("\0")
    if not fields[0]:
        continue
    path = Path(fields[0].removeprefix("worktree "))
    if path.parent not in (root / ".worktrees", root / ".claude/worktrees"):
        continue
    if any(field.startswith("locked") for field in fields):
        reason = "locked"
    elif not path.is_dir():
        reason = "missing; inspect with git worktree prune --dry-run"
    elif any(cwd == path or path in cwd.parents for cwd in active):
        reason = "active process"
    elif git("status", "--porcelain", "--untracked-files=all", cwd=path):
        reason = "local changes"
    elif subprocess.run(
        ["git", "-C", str(root), "merge-base", "--is-ancestor",
         git("rev-parse", "HEAD", cwd=path).strip(), "main"],
        check=False,
    ).returncode:
        reason = "not merged into local main"
    else:
        print(f"{'REMOVE' if args.apply else 'WOULD REMOVE'} {path}", flush=True)
        if args.apply:
            # Git refuses unexpected files or submodules; never force removal.
            subprocess.run(["git", "-C", str(root), "worktree", "remove", str(path)],
                           check=True)
        continue
    print(f"KEEP {path}: {reason}", flush=True)
