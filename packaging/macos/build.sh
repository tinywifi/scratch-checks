#!/bin/bash
# Builds hoardling for Apple silicon and Intel and joins the two into one file.
set -euo pipefail
cd "$(dirname "$0")/../.."

MACOSX_DEPLOYMENT_TARGET=$(plutil -extract LSMinimumSystemVersion raw packaging/macos/Info.plist)
export MACOSX_DEPLOYMENT_TARGET

parts=()
for target in aarch64-apple-darwin x86_64-apple-darwin; do
  cargo build --release --locked -p hoardling --bin hoardling --target "$target"
  parts+=("target/$target/release/hoardling")
done
mkdir -p target/packaging
lipo -create "${parts[@]}" -output target/packaging/hoardling
