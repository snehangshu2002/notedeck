#!/usr/bin/env bash
# Download the pinned Tectonic release and install it as NoteDeck's sidecar:
#   src-tauri/binaries/notedeck-tectonic-<rust host triple>
# The checksum is verified before anything is installed.
set -euo pipefail

VERSION="0.17.0"
cd "$(dirname "$0")/.."
TRIPLE="${1:-$(rustc -vV | sed -n 's/^host: //p')}"

case "$TRIPLE" in
  x86_64-unknown-linux-*)  ASSET="tectonic-$VERSION-x86_64-unknown-linux-musl.tar.gz";  SHA="8533d07f9ccbd7a65824b9e0459041bca34af1eb33daba48f59215593753a3b7" ;;
  aarch64-unknown-linux-*) ASSET="tectonic-$VERSION-aarch64-unknown-linux-musl.tar.gz"; SHA="b10954a95404f3ab2328d2fa59a5ebab8e657f893fab096f98be8db7c0c979b8" ;;
  x86_64-apple-darwin)     ASSET="tectonic-$VERSION-x86_64-apple-darwin.tar.gz";        SHA="7c90ef5b6ddb1eb1937e4337add5237b79338e4b9676459fa91187d24d6cdf80" ;;
  aarch64-apple-darwin)    ASSET="tectonic-$VERSION-aarch64-apple-darwin.tar.gz";       SHA="a3f1cac7c5678f01661a92212f58480ae3b0634115d880dbc59e2953ded45667" ;;
  *) echo "No pinned Tectonic build for $TRIPLE" >&2; exit 1 ;;
esac

URL="https://github.com/tectonic-typesetting/tectonic/releases/download/tectonic%40$VERSION/$ASSET"
OUT="src-tauri/binaries/notedeck-tectonic-$TRIPLE"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

echo "Downloading $ASSET"
curl -fsSL --retry 3 -o "$TMP/$ASSET" "$URL"
# macOS has shasum; its sha256sum, where there is one, is not the GNU tool.
if [ "$(uname -s)" = Darwin ]; then SHA256=(shasum -a 256); else SHA256=(sha256sum); fi
echo "$SHA  $TMP/$ASSET" | "${SHA256[@]}" -c - >/dev/null || { echo "Checksum mismatch for $ASSET" >&2; exit 1; }
tar -xzf "$TMP/$ASSET" -C "$TMP" tectonic
# The symbols are only for debugging Tectonic, and a fifth of its size.
case "$TRIPLE" in
  "$(uname -m)"-unknown-linux-*) if command -v strip >/dev/null; then strip "$TMP/tectonic"; fi ;;
esac
mkdir -p src-tauri/binaries
install -m 755 "$TMP/tectonic" "$OUT"
echo "Installed $OUT ($("$OUT" --version))"
