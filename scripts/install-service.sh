#!/usr/bin/env bash
# Install coda and its deploy timer as systemd user units, build the release
# binary, and start both. Rerun after changing anything in deploy/.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
UNITS="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"
mkdir -p "$UNITS"
for u in coda.service coda-deploy.service coda-deploy.timer; do
    ln -sf "$ROOT/deploy/$u" "$UNITS/$u"
done
systemctl --user daemon-reload

# Keep user units running after logout and across reboots.
loginctl show-user "$USER" -p Linger | grep -q yes || loginctl enable-linger "$USER"

if [[ ! -x $ROOT/target/release/coda-server ]]; then
    npm --prefix "$ROOT/ui" ci --no-audit --no-fund --loglevel=error
    npm --prefix "$ROOT/ui" run build
    cargo build --release -p coda-server --manifest-path "$ROOT/Cargo.toml"
fi
systemctl --user enable --now coda.service coda-deploy.timer
systemctl --user --no-pager status coda.service coda-deploy.timer | head -20
