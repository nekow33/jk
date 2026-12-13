#!/usr/bin/env bash
# Install jk without needing a Rust toolchain.
#
# Uses the prebuilt static binary in dist/jk when present (see
# scripts/build-static.sh), otherwise falls back to `cargo build --release`.
#
# Usage:
#   ./install.sh [DIR]      # DIR defaults to /usr/local/bin
set -eu
cd "$(dirname "$0")" || exit 1

dir="${1:-/usr/local/bin}"

if [ -f dist/jk ]; then
    source=dist/jk
elif command -v cargo >/dev/null 2>&1; then
    echo "no prebuilt binary in dist/, building with cargo ..."
    cargo build --release
    source=target/release/jk
elif [ -f target/release/jk ]; then
    source=target/release/jk
else
    echo "jk: dist/jk is missing and cargo is not installed." >&2
    echo "    build it on a machine with Rust first: ./scripts/build-static.sh" >&2
    exit 1
fi

if [ ! -d "$dir" ]; then
    mkdir -p "$dir" 2>/dev/null || true
fi

target="$dir/jk"
temp="$dir/.jk-install.$$"
if ! cp "$source" "$temp" 2>/dev/null; then
    echo "jk: cannot write to $dir" >&2
    echo "    try: sudo $0 $dir" >&2
    exit 1
fi
chmod 0755 "$temp"
mv -f "$temp" "$target"

echo "installed $target"
"$target" --version

case ":$PATH:" in
    *":$dir:"*) ;;
    *)
        echo
        echo "note: $dir is not in \$PATH. Add this line to your shell profile:"
        echo "    export PATH=\"$dir:\$PATH\""
        ;;
esac

echo
echo "note: to let jk change your shell's directory, run this once in your own shell:"
echo "    eval \"\$(jk shell-init)\""
