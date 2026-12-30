# Development

A Rust workspace; `crates/hydra-gpui` is the app. Hydra+ stays a light fork:
the sales screens are cut at their entry points, Hydra Cloud features show only
to subscribers, and shared or Windows code that is merely unused is left alone
so upstream changes still merge. Upstream is
`https://github.com/hydralauncher/hydra`.

## Build

Copy `.env.example` to `.env` first. `cargo build -p hydra-gpui` makes the debug
app, `target/debug/hydra`.

A local test build, the AppImage and the Arch package in `dist/`. Build the two
Windows helpers below once before it: without them it only warns, and the
package lacks Proton achievements and Epic prerequisites.

```sh
tools/package/build-local.sh --label v1.0.1.rc1-2 --revision 2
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
cargo test --locked --manifest-path epic-prerequisite-runner/Cargo.toml
```

## Release candidates and releases

GitHub builds the packages, only when asked:

- **Release candidate:** running `package.yml` by hand makes the
  prerelease `hydraplus-v<version>.rc<candidate>-<rebuild>`, starting at
  `rc1-1`. The workflow picks the next number; after `rc1-10` comes `rc2-1`.
- **Release:** push the tag `hydraplus-v<HYDRAPLUS_VERSION>`, such as
  `hydraplus-v1.0.0`. The release is titled "Hydra+ v1.0.0", and its files start with
  `hydraplus-v1.0.0-`.
- **Patch:** push the same tag with `-2`, `-3`, ... It reaches people only
  through Settings > About, and does not show on the Releases page.

The updater's files go to `aeryl1999/hydraplus-updates`, through the
`UPDATES_TOKEN` secret.

All need a description, and the build stops without one:

```sh
gh workflow run package.yml --ref hydraplus -f description="$(cat <file>)"
git tag -a hydraplus-v<version> --cleanup=whitespace -F <file>
```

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
