//! Rules of the repository that would otherwise be sentences in a document.

use std::fs;
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(path: &str) -> String {
    fs::read_to_string(root().join(path)).unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// A push must not build packages: that happens when asked, by hand or by a tag.
#[test]
fn packages_are_built_only_when_asked() {
    let workflow = read(".github/workflows/package.yml");
    let on = workflow
        .split_once("\non:\n")
        .and_then(|(_, rest)| rest.split_once("\n\n"))
        .map(|(on, _)| on)
        .expect("an `on:` block");
    assert_eq!(
        on,
        concat!(
            "  workflow_dispatch:\n    inputs:\n      description:\n",
            "        description: The release's description, in Markdown\n",
            "        required: true\n        type: string\n",
            "  push:\n    tags: [\"hydraplus-*\", \"!hydraplus-*.rc*\"]"
        )
    );
}

#[test]
fn both_versions_are_three_numbers() {
    for file in ["VERSION", "HYDRAPLUS_VERSION"] {
        let version = read(file);
        let parts: Vec<_> = version.trim().split('.').collect();
        assert!(
            parts.len() == 3 && parts.iter().all(|p| p.parse::<u32>().is_ok()),
            "{file}: {version:?}"
        );
    }
}

/// The version that follows `before` in a file.
fn version_after(path: &str, before: &str) -> String {
    let text = read(path);
    let (_, rest) = text
        .split_once(before)
        .unwrap_or_else(|| panic!("{path}: no {before}"));
    rest.chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect()
}

#[test]
fn the_build_image_and_the_package_script_name_one_cargo_about() {
    assert_eq!(
        version_after(
            "packaging/container/Containerfile",
            "cargo-about/releases/download/"
        ),
        version_after("tools/package/package-linux.sh", "cargo-about@"),
    );
}

/// Every repository path a document puts in backticks or links to exists.
#[test]
fn documents_name_files_that_exist() {
    let mut missing = Vec::new();
    for doc in [
        "README.md",
        "CONTRIBUTING.md",
        "SECURITY.md",
        "docs/development.md",
        "epic-prerequisite-runner/README.md",
        "third_party/rusty-leveldb/HYDRA-PATCHES.md",
    ] {
        let text = read(doc);
        let folder = root().join(doc).parent().unwrap().to_path_buf();
        let quoted = text.split('`').skip(1).step_by(2);
        let linked = text.split("](").skip(1).filter_map(|s| s.split(')').next());
        for path in quoted.chain(linked) {
            let in_repo = ["crates/", "tools/", "docs/", "packaging/", ".github/"]
                .iter()
                .any(|top| path.starts_with(top))
                || path.ends_with(".md") && !path.contains(':');
            if in_repo
                && !path.contains([' ', '<', '*'])
                && !root().join(path).exists()
                && !folder.join(path).exists()
            {
                missing.push(format!("{doc}: {path}"));
            }
        }
    }
    assert!(missing.is_empty(), "{missing:#?}");
}
