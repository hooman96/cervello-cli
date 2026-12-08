#!/usr/bin/env bash
# Build a throwaway git repo from an example: commit pre/, then overlay change/
# (left uncommitted, as a developer's work in progress would be).
# Usage: examples/make-repo.sh examples/payments-idempotency /path/to/new/dir
set -euo pipefail
example=$(cd "$1" && pwd)
dest=$2
[ -e "$dest" ] && { echo "refusing to overwrite existing $dest" >&2; exit 1; }
mkdir -p "$dest"
cp -R "$example/pre/." "$dest/"
git -C "$dest" init -q -b main
git -C "$dest" -c user.email=demo@example.com -c user.name=demo add .
git -C "$dest" -c user.email=demo@example.com -c user.name=demo -c commit.gpgsign=false commit -q -m "pre-change state"
cp -R "$example/change/." "$dest/"
mkdir -p "$dest/.cervello"
cat > "$dest/.cervello/config.toml" <<CFG
default_provider = "mock"

[providers.mock]
kind = "mock"
fixture = "$example/mock.json"
CFG
echo "Demo repo ready at $dest. Try: cervello --repo $dest review"
