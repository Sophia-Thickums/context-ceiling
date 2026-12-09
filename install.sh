#!/bin/sh
# context-ceiling installer: builds from source, no dependencies, no root.
set -eu

REPO="https://github.com/Sophia-Thickums/context-ceiling"
DEST="${CONTEXT_CEILING_DEST:-$HOME/.local/bin}"

if ! command -v cargo >/dev/null 2>&1; then
    echo "cargo not found. Install Rust (https://rustup.rs) or build elsewhere and copy the binary." >&2
    exit 1
fi

TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT

echo "fetching $REPO"
git clone --depth 1 "$REPO" "$TMP/src" >/dev/null 2>&1
cd "$TMP/src"
cargo build --release --quiet
mkdir -p "$DEST"
install -m 0755 target/release/context-ceiling "$DEST/context-ceiling"

echo "installed: $DEST/context-ceiling"
case ":$PATH:" in
    *":$DEST:"*) ;;
    *) echo "note: $DEST is not on PATH" ;;
esac
