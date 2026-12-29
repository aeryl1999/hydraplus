#!/usr/bin/env bash
# A local test build in the build image: the AppImage and the Arch package,
# in dist/. The deb and the Flatpak are built for releases only
# (.github/workflows/package.yml); the deb is made here because the Arch
# package repackages it, then removed.
# Needs Docker and makepkg. Arguments go to package-linux.sh; pacman upgrades
# an installed build only with a higher --revision.
set -euo pipefail
cd "$(dirname "$0")/../.."
mkdir -p dist target/container-cargo/registry target/container-cargo/git
docker build -q -t hydraplus-build -f packaging/container/Containerfile .
# keep in sync with the build steps of .github/workflows/package.yml
docker run --rm --init -u "$(id -u):$(id -g)" -v "$PWD:/src" -w /src \
  -v "$PWD/target/container-cargo/registry:/opt/cargo/registry" \
  -v "$PWD/target/container-cargo/git:/opt/cargo/git" \
  -e CARGO_PROFILE_RELEASE_LTO=false hydraplus-build \
  bash tools/package/package-linux.sh --out dist "$@"
cd dist
deb=$(sed -n 's/^source=("\(.*\)")$/\1/p' PKGBUILD)
makepkg -fc
[ -n "$deb" ] && rm -f -- "$deb"
rm -f PKGBUILD
