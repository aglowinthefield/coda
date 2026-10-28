#!/usr/bin/env bash
# Deploy coda from origin/main: fast-forward the main checkout, test any new
# migration against a copy of coda.db, build the UI and the release binary,
# and restart the service. Run by coda-deploy.timer; safe to run by hand.
#
# It does nothing when the checkout is off main or has uncommitted changes to
# tracked files, so work in the main checkout is never pulled out from under
# you. A failed migration test or build leaves the running server alone, and
# that commit is not retried until main moves again.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
STATE="$ROOT/target/deploy"
mkdir -p "$STATE"
exec 9>"$STATE/lock"
flock -n 9 || { echo "another deploy is running"; exit 0; }

branch=$(git symbolic-ref --short HEAD 2>/dev/null || echo detached)
if [[ $branch != main ]]; then
    echo "checkout is on $branch, not main; skipping"
    exit 0
fi
if ! git diff --quiet HEAD --; then
    echo "checkout has uncommitted changes; skipping"
    exit 0
fi

git fetch -q origin main
target=$(git rev-parse origin/main)
deployed=$(cat "$STATE/deployed" 2>/dev/null || true)
failed=$(cat "$STATE/failed" 2>/dev/null || true)
if [[ $target == "$deployed" ]] || [[ $target == "$failed" ]]; then
    exit 0
fi

from=$(git rev-parse HEAD)
git merge -q --ff-only origin/main || {
    echo "main has diverged from origin/main; skipping"
    exit 0
}
echo "deploying $(git log --oneline -1 "$target")"

fail() {
    echo "deploy of $target failed: $1; the running server is unchanged"
    echo "$target" >"$STATE/failed"
    exit 1
}

# AGENTS.md: a new migration is tested on a copy of production first. sqlx
# refuses to start on a bad one, so this is the step that prevents an outage.
if [[ -n $(git diff --name-only "$from" "$target" -- crates/coda-core/migrations) ]]; then
    scripts/test-migration.sh || fail "migration test"
fi

# rust-embed bakes ui/dist into the release binary, so the UI builds first.
npm --prefix ui ci --no-audit --no-fund --loglevel=error || fail "npm ci"
npm --prefix ui run build || fail "UI build"
cargo build --release -p coda-server || fail "cargo build"

systemctl --user restart coda.service
echo "$target" >"$STATE/deployed"
rm -f "$STATE/failed"
echo "deployed $target"
