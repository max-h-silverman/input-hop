#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
cargo build --locked --release
bundle="dist/Input Hop.app"
mkdir -p "$bundle/Contents/MacOS"
cp target/release/input-hop "$bundle/Contents/MacOS/input-hop"
cp native/Info.plist "$bundle/Contents/Info.plist"
codesign --force --sign "${INPUT_HOP_SIGN_IDENTITY:--}" "$bundle"
codesign --verify --strict "$bundle"
printf '%s\n' "$bundle"
