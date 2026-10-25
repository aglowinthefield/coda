#!/usr/bin/env bash
# coda-server for development: rebuilt and restarted on every Rust/SQL change.
# Run from the main checkout or any worktree; see README §Development.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"

# rust-embed needs ui/dist at compile time.
[ -d ui/node_modules ] || npm --prefix ui ci
[ -d ui/dist ] || npm --prefix ui run build

# A worktree gets a snapshot of the main checkout's coda.db, not the file
# itself: an unmerged branch's migrations must never run against the real one.
main="$(dirname "$(git rev-parse --path-format=absolute --git-common-dir)")"
if [ ! -f coda.db ] && [ "$PWD" != "$main" ]; then
  sqlite3 "$main/coda.db" ".backup coda.db"
  echo "dev-server: copied $main/coda.db to $PWD/coda.db"
fi

# --project-origin: watchexec otherwise walks up to the main checkout, whose
# .gitignore lists /.worktrees/, and silently ignores every change here.
exec watchexec --project-origin . --restart --exts rs,toml,sql --watch crates --watch Cargo.toml \
  -- cargo run -p coda-server -- --bind 127.0.0.1:8770
