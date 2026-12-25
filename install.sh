#!/bin/sh
# vhs-rs installer
#
#   curl -fsSL https://raw.githubusercontent.com/cbxss/vhs-rs/main/install.sh | sh
#
# Downloads the latest release binary for your platform and installs it to
# ~/.local/bin (override with VHS_RS_INSTALL_DIR). Set VHS_RS_VERSION (e.g.
# v0.4.0) to pin a release.
set -eu

REPO="cbxss/vhs-rs"
INSTALL_DIR="${VHS_RS_INSTALL_DIR:-$HOME/.local/bin}"

say() { printf 'vhs-rs install: %s\n' "$1" >&2; }
die() { say "error: $1"; exit 1; }

os=$(uname -s)
arch=$(uname -m)
case "$os/$arch" in
  Linux/x86_64)  target="x86_64-unknown-linux-musl" ;;
  Linux/aarch64|Linux/arm64) target="aarch64-unknown-linux-musl" ;;
  Darwin/arm64)  target="aarch64-apple-darwin" ;;
  Darwin/x86_64) target="x86_64-apple-darwin" ;;
  *) die "no prebuilt binary for $os/$arch yet — build from source: cargo install --locked vhs-rs" ;;
esac

# Resolve the release tag from where the "latest" page redirects. The GitHub API
# would allow only 60 lookups an hour per address, which shared CI machines use up.
if [ -n "${VHS_RS_VERSION:-}" ]; then
  tag="$VHS_RS_VERSION"
else
  latest="https://github.com/$REPO/releases/latest"
  url=$(curl -fsSLI -o /dev/null -w '%{url_effective}' "$latest") ||
    die "could not open $latest — offline?
  Retry later, or pin a release: VHS_RS_VERSION=v0.4.0 sh install.sh"
  case "$url" in
    */releases/tag/v*) tag=${url##*/} ;;
    *) die "could not find the latest release at $latest" ;;
  esac
fi

asset="vhs-rs-$target.tar.gz"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

say "downloading $asset ($tag)"
curl -fsSL "https://github.com/$REPO/releases/download/$tag/$asset" -o "$tmp/$asset" ||
  die "download failed: https://github.com/$REPO/releases/download/$tag/$asset"

# Verify the download against its published checksum. Releases before v0.3.1
# have none.
if curl -fsSL "https://github.com/$REPO/releases/download/$tag/$asset.sha256" -o "$tmp/$asset.sha256" 2>/dev/null; then
  if command -v sha256sum >/dev/null 2>&1; then
    (cd "$tmp" && sha256sum -c "$asset.sha256" >/dev/null) || die "checksum mismatch for $asset"
  elif command -v shasum >/dev/null 2>&1; then
    (cd "$tmp" && shasum -a 256 -c "$asset.sha256" >/dev/null) || die "checksum mismatch for $asset"
  else
    say "note: no sha256sum or shasum found; checksum not verified"
  fi
else
  say "note: $tag has no published checksum; not verified"
fi

tar -xzf "$tmp/$asset" -C "$tmp"
mkdir -p "$INSTALL_DIR"
install -m 755 "$tmp/vhs-rs-$target/vhs-rs" "$INSTALL_DIR/vhs-rs"

say "installed $("$INSTALL_DIR/vhs-rs" --version) to $INSTALL_DIR/vhs-rs"
case ":$PATH:" in
  *":$INSTALL_DIR:"*) ;;
  *) say "note: $INSTALL_DIR is not on your PATH" ;;
esac
