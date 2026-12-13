#!/usr/bin/env bash
# Build a statically linked jk into dist/jk.
#
# The result has no dynamic dependencies at all, so it runs on any x86_64 Linux
# without Rust or a matching glibc. Requires a Rust toolchain on *this* machine.
set -euo pipefail
cd "$(dirname "$0")/.."

target=x86_64-unknown-linux-musl
output=dist/jk

if command -v rustup >/dev/null 2>&1; then
    if ! rustup target list --installed 2>/dev/null | grep -qx "$target"; then
        echo "adding rust target $target ..."
        rustup target add "$target"
    fi
else
    echo "note: rustup not found, assuming $target is already installed" >&2
fi

cargo build --release --target "$target"

mkdir -p dist
cp "target/$target/release/jk" "$output"
chmod 0755 "$output"

echo
echo "built $output ($(du -h "$output" | cut -f1))"
file "$output" | sed 's/^/  /'
if command -v ldd >/dev/null 2>&1; then
    ldd "$output" 2>&1 | sed 's/^/  /'
fi
echo
echo "copy this directory to the target machine and run: ./install.sh"
