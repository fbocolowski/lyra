#!/usr/bin/env bash
# Assemble the website from site/, the README screenshots and the app icon.
# Usage: scripts/build-site.sh OUTPUT_DIR   (the directory must not exist yet)
set -euo pipefail

out=${1:?usage: scripts/build-site.sh OUTPUT_DIR}
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)

if [ -e "$out" ]; then
  echo "error: $out already exists" >&2
  exit 1
fi

mkdir -p "$out/images"
cp -R "$root/site/." "$out/"
cp "$root"/assets/screenshots/*.webp "$out/images/"
cp "$root/packaging/lyra.svg" "$out/lyra.svg"
