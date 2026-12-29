# Development

A Rust workspace; `crates/hydra-gpui` is the app. Hydra+ stays a light fork:
paid features are cut at their entry points, and shared or Windows code that is
merely unused is left alone so upstream changes still merge. Upstream is
`https://github.com/hydralauncher/hydra`.

## Build

A local test build, the AppImage and the Arch package in `dist/`:

```sh
cp .env.example .env
tools/package/build-local.sh --label 1.0.0-beta.2 --revision 2
```

For the steps one by one, build the image and open a shell in it:

```sh
docker build -t hydraplus-build -f packaging/container/Containerfile .
docker run --rm -it --init -u "$(id -u):$(id -g)" -v "$PWD:/src" -w /src hydraplus-build bash
```

In it:

```sh
bash tools/package/build-epic-prerequisite-runner.sh   # once
bash tools/package/build-wine-helpers.sh               # once
bash tools/package/package-linux.sh --out dist         # AppImage, deb, PKGBUILD
```

`makepkg` makes the Arch package and `tools/package/package-flatpak.sh` the
Flatpak. `CARGO_PROFILE_RELEASE_LTO=false` builds much faster, for a slightly
larger file.

## Check

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets
cargo test --locked --workspace
```

## Beta builds and releases

GitHub builds the packages, only when asked:

- **Beta:** `gh workflow run package.yml --ref hydraplus` becomes the prerelease
  `hydraplus-<version>-beta.<run>`.
- **Release:** push the tag `hydraplus-<HYDRAPLUS_VERSION>`, or the same with
  `-2`, `-3`, ... for another release of that version.

`HYDRAPLUS_VERSION` names releases and packages; `VERSION` is the Hydra it is
based on, which the app reports. A newer build installs over an older one.

## Names

- `hydraplus` is the folder, command, package, desktop file and overlay name.
- `hydraplus://` is the app's own link scheme. `hydralauncher://` links are
  handled too (sign-in ends with one), but Hydra+ never makes itself their
  default handler.
- The translation files keep Hydra's name, as upstream's do; `hydra-i18n` shows
  "Hydra" as "Hydra+" when it loads them.
- `HYDRA_USER_DATA=<folder>` runs a separate instance on another data folder.
