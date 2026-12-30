// Build-time configuration: values come from the environment or from the
// repository's `.env` (never committed), and the app version from the
// repository's root `VERSION` file.

use std::path::Path;

include!("../../tools/build-support/dotenv.rs");

const KEYS: &[&str] = &[
    "MAIN_VITE_API_URL",
    "MAIN_VITE_AUTH_URL",
    "MAIN_VITE_WEB_URL",
];

fn main() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    emit_build_env(manifest, KEYS);

    let version_file = manifest.join("../../VERSION");
    println!("cargo:rerun-if-changed={}", version_file.display());
    let version = std::fs::read_to_string(&version_file)
        .ok()
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| "0.0.0".into());
    println!("cargo:rustc-env=HYDRA_APP_VERSION={version}");

    let ours = manifest.join("../../HYDRAPLUS_VERSION");
    println!("cargo:rerun-if-changed={}", ours.display());
    println!("cargo:rerun-if-env-changed=HYDRAPLUS_BUILD_LABEL");
    let label = std::env::var("HYDRAPLUS_BUILD_LABEL")
        .ok()
        .filter(|text| !text.is_empty())
        .or_else(|| {
            let version = std::fs::read_to_string(&ours).ok()?;
            Some(format!("{}-beta-local", version.trim()))
        })
        .unwrap_or_default();
    println!("cargo:rustc-env=HYDRAPLUS_BUILD_LABEL={label}");
}
