pub mod backup;
pub mod install;
pub mod launch;
pub mod library;
pub mod prefix;
pub mod registry;
pub mod releases;

pub fn own_tools_dir() -> Option<std::path::PathBuf> {
    Some(hydra_db::paths::native_user_data()?.join("compatibilitytools.d"))
}
