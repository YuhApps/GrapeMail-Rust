#!/bin/sh
set -eu

cd "$(dirname "$0")/.."
identity=${GRAPEMAIL_CODESIGN_IDENTITY:-}
distribution=${GRAPEMAIL_DISTRIBUTION:-0}
build_number=${GRAPEMAIL_BUILD_NUMBER:-15}
case "$build_number" in
    ''|*[!0-9]*) printf '%s\n' 'GRAPEMAIL_BUILD_NUMBER must be an integer.' >&2; exit 1 ;;
esac
if [ "$distribution" = 1 ]; then
    : "${identity:?Set GRAPEMAIL_CODESIGN_IDENTITY to a Developer ID Application identity.}"
elif [ -z "$identity" ]; then
    identities=$(security find-identity -v -p codesigning)
    identity=$(printf '%s\n' "$identities" | awk '/"Apple Development: / { print $2 }')
    case "$identity" in
        '')
            identity=-
            printf '%s\n' 'No Apple Development identity found. Ad hoc builds may prompt for Keychain access after each rebuild.' >&2
            ;;
        *'
'*)
            printf '%s\n' 'Multiple Apple Development identities found. Set GRAPEMAIL_CODESIGN_IDENTITY to the fingerprint of the one to use.' >&2
            exit 1
            ;;
    esac
fi

sparkle=$(sh scripts/fetch-sparkle.sh)
build_dir=target/macos
if [ "$distribution" = 1 ]; then
    build_dir="$build_dir/distribution"
    cargo build --release --locked --target x86_64-apple-darwin
    cargo build --release --locked --target aarch64-apple-darwin
else
    cargo build --release --locked
fi

bundle="$build_dir/GrapeMail.app"
mkdir -p "$build_dir"
staging=$(mktemp -d "$build_dir/.build.XXXXXX")
trap 'rm -rf "$staging"' EXIT
staged_bundle=$staging/GrapeMail.app
mkdir -p "$staged_bundle/Contents/MacOS" "$staged_bundle/Contents/Resources" "$staged_bundle/Contents/Frameworks"
executable="$staged_bundle/Contents/MacOS/GrapeMail"
if [ "$distribution" = 1 ]; then
    lipo -create target/x86_64-apple-darwin/release/grapemail \
        target/aarch64-apple-darwin/release/grapemail -output "$executable"
    lipo "$executable" -verify_arch x86_64 arm64
else
    cp target/release/grapemail "$executable"
fi
chmod 755 "$executable"
framework="$staged_bundle/Contents/Frameworks/Sparkle.framework"
ditto "$sparkle/Sparkle.framework" "$framework"
cp ui/icons/GrapeMail.icns "$staged_bundle/Contents/Resources/GrapeMail.icns"
cp ui/icons/GrapeMail.car "$staged_bundle/Contents/Resources/Assets.car"
cp LICENSE "$staged_bundle/Contents/Resources/GrapeMail-LICENSE.txt"
cp ui/fonts/OFL-GoogleSansFlex.txt "$staged_bundle/Contents/Resources/GoogleSansFlex-LICENSE.txt"
cp ui/icons/lucide/LICENSE "$staged_bundle/Contents/Resources/Lucide-LICENSE.txt"
cp "$sparkle/LICENSE" "$staged_bundle/Contents/Resources/Sparkle-LICENSE.txt"
cp ui/sounds/*.wav "$staged_bundle/Contents/Resources/"
cat > "$staged_bundle/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleExecutable</key><string>GrapeMail</string>
    <key>CFBundleIdentifier</key><string>dev.yuhapps.grapemail</string>
    <key>CFBundleName</key><string>GrapeMail</string>
    <key>CFBundleDisplayName</key><string>GrapeMail</string>
    <key>CFBundleIconFile</key><string>GrapeMail</string>
    <key>CFBundleIconName</key><string>GrapeMail</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>0.1.0</string>
    <key>LSMinimumSystemVersion</key><string>12.0</string>
    <key>SUFeedURL</key><string>https://github.com/YuhApps/GrapeMail-Rust/releases/latest/download/appcast.xml</string>
    <key>SUPublicEDKey</key><string>qoj1NtS55saC3fByrJAoIOQ2HIkCRh0pTfhOjLn86jU=</string>
    <key>SUEnableAutomaticChecks</key><false/>
    <key>SUAllowsAutomaticUpdates</key><false/>
    <key>SUAllowsPackageUpdates</key><false/>
    <key>SUVerifyUpdateBeforeExtraction</key><true/>
    <key>SURequireSignedFeed</key><true/>
    <key>SURequireFeedBundleIdentifier</key><true/>
    <key>CFBundleURLTypes</key>
    <array>
        <dict>
            <key>CFBundleTypeRole</key><string>Viewer</string>
            <key>CFBundleURLName</key><string>dev.yuhapps.grapemail.mailto</string>
            <key>CFBundleURLSchemes</key><array><string>mailto</string></array>
        </dict>
    </array>
    <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST
/usr/libexec/PlistBuddy -c "Add :CFBundleVersion string $build_number" "$staged_bundle/Contents/Info.plist"
plutil -lint "$staged_bundle/Contents/Info.plist"

sign() {
    if [ "$distribution" = 1 ]; then
        codesign --force --options runtime --timestamp --sign "$identity" "$@"
    else
        codesign --force --sign "$identity" "$@"
    fi
}
version_dir="$framework/Versions/Current"
for service in "$version_dir"/XPCServices/*.xpc; do
    sign --preserve-metadata=identifier,entitlements "$service"
done
sign --preserve-metadata=identifier,entitlements "$version_dir/Autoupdate"
sign --preserve-metadata=identifier,entitlements "$version_dir/Updater.app"
sign --preserve-metadata=identifier,entitlements "$version_dir"
sign "$staged_bundle"
codesign --verify --deep --strict --all-architectures "$staged_bundle"
if [ "$distribution" = 1 ]; then
    codesign -dv --verbose=2 "$staged_bundle" 2>&1 | grep -q '^Authority=Developer ID Application:'
fi

# Replace the bundle after signing so a running copy keeps its original executable.
previous=$staging/previous.app
if [ -e "$bundle" ]; then
    mv "$bundle" "$previous"
fi
if ! mv "$staged_bundle" "$bundle"; then
    if [ -e "$previous" ] && ! mv "$previous" "$bundle"; then
        trap - EXIT
        printf 'Previous build saved at %s\n' "$previous" >&2
    fi
    exit 1
fi
printf '%s\n' "$PWD/$bundle"
