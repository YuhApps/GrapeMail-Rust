#!/bin/sh
set -eu

if [ "$#" -ne 2 ]; then
    printf '%s\n' "Usage: $0 <GitHub release tag> <notarized GrapeMail ZIP>" >&2
    exit 1
fi
tag="$1"
case "$tag" in
    ''|*[!A-Za-z0-9._-]*)
        printf '%s\n' 'Use a release tag such as v0.1.0-build.15.' >&2
        exit 1 ;;
esac
archive_dir=$(cd "$(dirname "$2")" && pwd)
archive_name=$(basename "$2")
case "$archive_name" in
    *.zip) ;;
    *) printf '%s\n' 'The release asset must be a ZIP file.' >&2; exit 1 ;;
esac
archive="$archive_dir/$archive_name"
sparkle=$(sh "$(dirname "$0")/fetch-sparkle.sh")
workspace=$(mktemp -d "$archive_dir/.appcast.XXXXXX")
trap 'rm -rf "$workspace"' EXIT
ditto -x -k "$archive" "$workspace/verify"
app="$workspace/verify/GrapeMail.app"
xcrun stapler validate "$app"
codesign --verify --deep --strict --all-architectures "$app"
lipo "$app/Contents/MacOS/GrapeMail" -verify_arch x86_64 arm64
plist="$app/Contents/Info.plist"
bundle_id=$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$plist")
test "$bundle_id" = dev.yuhapps.grapemail
public_key=$(/usr/libexec/PlistBuddy -c 'Print :SUPublicEDKey' "$plist")
test "$public_key" = "$("$sparkle/bin/generate_keys" --account "$bundle_id" -p)"

mkdir "$workspace/assets"
cp "$archive" "$workspace/assets/$archive_name"
notes="$archive_dir/${archive_name%.zip}.md"
if [ -f "$notes" ]; then
    cp "$notes" "$workspace/assets/"
fi
releases=https://github.com/YuhApps/GrapeMail-Rust/releases
"$sparkle/bin/generate_appcast" --account "$bundle_id" --maximum-deltas 0 \
    --embed-release-notes --link "$releases/tag/$tag" \
    --download-url-prefix "$releases/download/$tag/" "$workspace/assets"
"$sparkle/bin/sign_update" --account "$bundle_id" --verify "$workspace/assets/appcast.xml"
mv "$workspace/assets/appcast.xml" "$archive_dir/appcast.xml"
printf '%s\n' "$archive_dir/appcast.xml"
