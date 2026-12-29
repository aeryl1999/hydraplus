#!/usr/bin/env bash
# The Flatpak bundle from a release deb, beside it.
# Usage: tools/package/package-flatpak.sh <dir>/hydraplus-<label>-amd64.deb
# Needs flatpak-builder and the flathub remote (--user).
set -euo pipefail
REPO=$(cd "$(dirname "$0")/../.." && pwd)
APP=io.github.aeryl1999.hydraplus
deb=$(realpath "$1")
out=${deb%-amd64.deb}-x86_64.flatpak
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cp "$REPO/packaging/flatpak/$APP.yml" "$work/"
cp "$deb" "$work/hydraplus.deb"
flatpak-builder --user --force-clean --install-deps-from=flathub \
  --state-dir="$work/state" --repo="$work/repo" "$work/build" "$work/$APP.yml"
flatpak build-bundle --runtime-repo=https://dl.flathub.org/repo/flathub.flatpakrepo \
  "$work/repo" "$out" "$APP"
echo "$out"
