#!/bin/bash
# usage: package.sh VERSION NOTICES
#
# Makes the app and its disk image from what build.sh built. Signs both if
# MACOS_CERTIFICATE (a base64 .p12 with a Developer ID Application certificate)
# and MACOS_CERTIFICATE_PASSWORD are set. Has Apple notarize them if
# MACOS_NOTARY_KEY (an App Store Connect .p8 key), MACOS_NOTARY_KEY_ID and
# MACOS_NOTARY_ISSUER are set as well.
set -euo pipefail
version=$1
notices=$2
cd "$(dirname "$0")/../.."

work=$PWD/target/packaging
app=$work/disk/Hoardling.app
dmg=$PWD/target/dist/Hoardling-$version-macos.dmg
rm -rf "$work/disk"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources" target/dist

cp "$work/hoardling" "$app/Contents/MacOS/hoardling"
# macOS wants plain numbers here, so 1.2.0-beta.1 becomes 1.2.0.
sed "s/VERSION/${version%%-*}/" packaging/macos/Info.plist > "$app/Contents/Info.plist"
iconutil -c icns packaging/icon/hoardling.iconset -o "$app/Contents/Resources/Hoardling.icns"
cp LICENSE "$app/Contents/Resources/LICENSE.txt"
cp "$notices" "$app/Contents/Resources/THIRD-PARTY-NOTICES.txt"
ln -s /Applications "$work/disk/Applications"

if [ -n "${MACOS_CERTIFICATE:-}" ]; then
  keychain=$work/sign.keychain-db
  lock=$(uuidgen)
  # Deleting a keychain also takes it off the search list.
  trap 'security delete-keychain "$keychain"; rm -f "$work/sign.p12" "$work/notary.p8"' EXIT
  security create-keychain -p "$lock" "$keychain"
  security unlock-keychain -p "$lock" "$keychain"
  base64 --decode <<< "$MACOS_CERTIFICATE" > "$work/sign.p12"
  security import "$work/sign.p12" -k "$keychain" -P "$MACOS_CERTIFICATE_PASSWORD" -T /usr/bin/codesign
  security set-key-partition-list -S apple-tool:,apple: -s -k "$lock" "$keychain" > /dev/null
  security list-keychains -d user | xargs security list-keychains -d user -s "$keychain"
  identity=$(security find-identity -p codesigning "$keychain" | awk '$1 == "1)" { print $2; exit }')
  codesign --force --options runtime --timestamp --sign "$identity" "$app"
else
  echo "Not signed: there is no MACOS_CERTIFICATE secret."
  # Apple silicon refuses to run code without at least this kind of signature.
  # The hardened runtime stops other programs from loading code into the app,
  # which would get its Accessibility permission.
  codesign --force --options runtime --sign - "$app"
fi

hdiutil create -volname Hoardling -srcfolder "$work/disk" -fs HFS+ -format UDZO -ov "$dmg"

if [ -n "${MACOS_CERTIFICATE:-}" ]; then
  codesign --timestamp --sign "$identity" "$dmg"
fi
if [ -n "${MACOS_CERTIFICATE:-}" ] && [ -n "${MACOS_NOTARY_KEY:-}" ]; then
  printf '%s\n' "$MACOS_NOTARY_KEY" > "$work/notary.p8"
  xcrun notarytool submit "$dmg" --wait \
    --key "$work/notary.p8" --key-id "$MACOS_NOTARY_KEY_ID" --issuer "$MACOS_NOTARY_ISSUER"
  xcrun stapler staple "$dmg"
else
  echo "Not notarized: there is no certificate or no MACOS_NOTARY_KEY secret."
fi
