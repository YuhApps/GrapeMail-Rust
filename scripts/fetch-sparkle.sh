#!/bin/sh
set -eu
cd "$(dirname "$0")/.."

version=2.11.2
checksum=5bf1bedbee125ed4de7fa2499969976ba5bd8e2a5bd0c2e3a6ad8757178ac528
cache="$PWD/target/sparkle"
distribution="$cache/Sparkle-$version"

if [ ! -x "$distribution/bin/generate_appcast" ]; then
    mkdir -p "$cache"
    staging=$(mktemp -d "$cache/.download.XXXXXX")
    trap 'rm -rf "$staging"' EXIT
    archive="$staging/Sparkle.tar.xz"
    curl --fail --silent --show-error --location --retry 2 --max-time 90 \
        "https://github.com/sparkle-project/Sparkle/releases/download/$version/Sparkle-$version.tar.xz" \
        -o "$archive"
    printf '%s  %s\n' "$checksum" "$archive" | shasum -a 256 -c >&2
    mkdir "$staging/distribution"
    tar -xf "$archive" -C "$staging/distribution"
    test -x "$staging/distribution/bin/generate_appcast"
    # Publish the complete cache entry, allowing another build to finish first.
    python3 - "$staging/distribution" "$distribution" <<'PY'
import os
import sys

try:
    os.rename(sys.argv[1], sys.argv[2])
except OSError:
    if not os.access(os.path.join(sys.argv[2], "bin", "generate_appcast"), os.X_OK):
        raise
PY
fi
printf '%s\n' "$distribution"
