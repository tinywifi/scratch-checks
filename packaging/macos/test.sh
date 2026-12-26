#!/bin/bash
# usage: test.sh VERSION
#
# Opens the finished disk image, checks the app in it, starts it and quits it.
set -euo pipefail
version=$1
cd "$(dirname "$0")/../.."

mount=$PWD/target/packaging/mount
mkdir -p "$mount"
hdiutil attach -quiet -nobrowse -readonly -mountpoint "$mount" "target/dist/Hoardling-$version-macos.dmg"
trap 'kill "${started:-}" 2> /dev/null || true; hdiutil detach -quiet "$mount"' EXIT
app=$mount/Hoardling.app
program=$app/Contents/MacOS/hoardling

check() {
  if [ "$2" != "$3" ]; then
    echo "FAILED: $1 is '$2', not '$3'"
    exit 1
  fi
  echo "ok: $1 is $2"
}
value() { plutil -extract "$1" raw "$app/Contents/Info.plist"; }

plutil -lint "$app/Contents/Info.plist"
check "the identifier" "$(value CFBundleIdentifier)" cc.tinywifi.hoardling
check "the version" "$(value CFBundleShortVersionString)" "${version%%-*}"
check "hiding from the Dock" "$(value LSUIElement)" true
check "the Applications link" "$(readlink "$mount/Applications")" /Applications
for file in Hoardling.icns LICENSE.txt THIRD-PARTY-NOTICES.txt; do
  check "the size of $file" "$([ -s "$app/Contents/Resources/$file" ] && echo above zero)" "above zero"
done

for arch in arm64 x86_64; do
  oldest=$(vtool -arch "$arch" -show-build "$program" | awk '$1 == "minos" { print $2 }')
  check "the oldest macOS for $arch" "$oldest" "$(value LSMinimumSystemVersion)"
  if arch "-$arch" /usr/bin/true 2> /dev/null; then
    # A program that does nothing also ends with 0, so what it says counts.
    check "what it says as $arch" "$(arch "-$arch" "$program" --version)" "hoardling $version"
  else
    echo "not tested: this Mac cannot run $arch programs"
  fi
done

codesign --verify --strict --verbose=2 "$app"

# With a folder of its own for the clips, so it is not the Hoardling somebody uses here.
HOARDLING_DATA=$(mktemp -d)
export HOARDLING_DATA
state() { if kill -0 "$started" 2> /dev/null; then echo running; else echo ended; fi; }
"$program" --hidden &
started=$!
sleep 10
check "the program after ten seconds" "$(state)" running
"$program" quit
for _ in {1..30}; do [ "$(state)" = ended ] || sleep 1; done
check "the program after the command to quit" "$(state)" ended
