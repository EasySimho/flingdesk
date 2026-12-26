#!/bin/sh
# Tests, then the programs for both systems, side by side. Runs on a Mac.
set -e
cd "$(dirname "$0")"
export PATH="/opt/homebrew/opt/rustup/bin:$PATH"
win=x86_64-pc-windows-gnu
[ "$1" = --no-tests ] || cargo test -q
cargo build -q --release & a=$!
CARGO_TARGET_DIR=target/w cargo build -q --release --target $win & b=$!
wait $a; wait $b
mkdir -p dist
# Replace the files instead of rewriting them: rewriting an open program would crash it.
put() { cp "$1" dist/new && mv -f dist/new "dist/$2"; }
put target/release/flingdesk flingdesk
put "target/w/$win/release/flingdesk.exe" Flingdesk.exe
echo "Ready in dist/"
