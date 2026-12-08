#!/bin/sh
# Install the cervello CLI and, if Claude Code is installed, its plugin.
#
#   curl -fsSL https://raw.githubusercontent.com/hooman96/cervello-cli/main/install.sh | sh
#
# Environment:
#   CERVELLO_VERSION      tag to install (default: latest release)
#   CERVELLO_INSTALL_DIR  where the binary goes (default: ~/.local/bin)
#   CERVELLO_NO_PLUGIN=1  skip the Claude Code plugin
#   CERVELLO_DOWNLOAD_URL base URL of a mirror holding the release assets
set -eu

REPO="hooman96/cervello-cli"

say() { printf '%s\n' "$*"; }
die() {
  printf 'cervello install: %s\n' "$*" >&2
  exit 1
}
need() { command -v "$1" >/dev/null 2>&1 || die "needs $1"; }

detect_target() {
  case "$(uname -s)" in
    Darwin) os=apple-darwin ;;
    Linux) os=unknown-linux-musl ;;
    *) die "unsupported OS $(uname -s); build from source: cargo install --git https://github.com/$REPO cervello-cli" ;;
  esac
  case "$(uname -m)" in
    arm64 | aarch64) arch=aarch64 ;;
    x86_64 | amd64) arch=x86_64 ;;
    *) die "unsupported CPU $(uname -m)" ;;
  esac
  printf '%s-%s' "$arch" "$os"
}

sha256() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | cut -d' ' -f1
  else
    shasum -a 256 "$1" | cut -d' ' -f1
  fi
}

install_plugin() {
  say "Installing the Claude Code plugin"
  claude plugin marketplace add "$REPO" </dev/null >/dev/null 2>&1 || true
  if claude plugin install cervello@cervello </dev/null >/dev/null 2>&1; then
    say "Claude Code plugin installed: /verify and the cervello MCP tools"
  else
    say "Plugin install failed. Run: claude plugin marketplace add $REPO && claude plugin install cervello@cervello"
  fi
}

main() {
  need curl
  need tar
  need uname

  dir="${CERVELLO_INSTALL_DIR:-$HOME/.local/bin}"
  target="$(detect_target)"
  if [ -n "${CERVELLO_DOWNLOAD_URL:-}" ]; then
    base="$CERVELLO_DOWNLOAD_URL"
  elif [ -n "${CERVELLO_VERSION:-}" ]; then
    base="https://github.com/$REPO/releases/download/$CERVELLO_VERSION"
  else
    base="https://github.com/$REPO/releases/latest/download"
  fi
  asset="cervello-$target.tar.gz"

  tmp="$(mktemp -d)"
  trap 'rm -rf "$tmp"' EXIT INT TERM

  say "Downloading $asset"
  curl -fsSL "$base/$asset" -o "$tmp/$asset" || die "download failed: $base/$asset"
  curl -fsSL "$base/$asset.sha256" -o "$tmp/$asset.sha256" || die "checksum download failed"
  [ "$(cut -d' ' -f1 <"$tmp/$asset.sha256")" = "$(sha256 "$tmp/$asset")" ] || die "checksum mismatch for $asset"

  tar -xzf "$tmp/$asset" -C "$tmp"
  mkdir -p "$dir"
  install -m 0755 "$tmp/cervello" "$dir/cervello"
  say "Installed $("$dir/cervello" --version) to $dir/cervello"

  on_path=1
  case ":$PATH:" in
    *":$dir:"*) ;;
    *) on_path=0 ;;
  esac

  if [ "${CERVELLO_NO_PLUGIN:-}" != "1" ] && command -v claude >/dev/null 2>&1; then
    install_plugin
  fi

  say ""
  user_config="${CERVELLO_HOME:-$HOME/.cervello}/config.toml"
  if grep -qs '^default_provider' "$user_config"; then
    say "Keeping your provider from $user_config"
  elif [ -n "${ANTHROPIC_API_KEY:-}" ]; then
    "$dir/cervello" init --provider anthropic </dev/null >/dev/null
    say "Reviews will use Claude (ANTHROPIC_API_KEY). Change it with: cervello init --provider <name>"
  else
    say "Pick a model provider (your own key, read from the environment):"
    say "  export ANTHROPIC_API_KEY=...  then  cervello init --provider anthropic"
    say "  every option:                       cervello models"
  fi
  say "Then, in any git repository with changes:  cervello review"

  if [ "$on_path" = 0 ]; then
    say ""
    say "IMPORTANT: $dir is not on your PATH. The cervello command and the Claude Code plugin need it."
    say "Add this line to your shell profile (~/.zshrc or ~/.bashrc), then open a new terminal:"
    say "  export PATH=\"$dir:\$PATH\""
  fi
}

main "$@"
