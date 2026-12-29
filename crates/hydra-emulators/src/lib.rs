//! Classics: the emulators and RetroArch, launching classics games and the
//! ROM import.

pub mod achievement_log;
pub mod bios;
pub mod chd;
pub mod cloud_save_catalogue;
pub mod cloud_save_recompilation;
pub mod cloud_save_retroarch;
pub mod cloud_save_rpcs3;
pub mod cloud_save_shadps4;
pub mod config;
pub mod detect;
pub mod discs;
pub mod emulation_saves;
pub mod emulator_actions;
pub mod emulator_trophies;
pub mod file_saves;
pub mod import;
pub mod install;
pub mod known;
pub mod launch;
pub mod memcard;
pub mod param_sfo;
pub mod paths;
pub mod process_tree;
pub mod ps4_pkg;
pub mod ra_credentials;
pub mod ra_sync;
pub mod realtime_unlocks;
pub mod recompilation;
pub mod recompilation_folder_check;
pub mod recompilation_mods;
pub mod recompilation_port_settings;
pub mod recompilation_proton;
pub mod recompilation_settings;
pub mod recompilation_trophies;
pub mod recompilation_trophy_reset;
pub mod recompilation_trophy_watcher;
pub mod retroarch;
pub mod retroarch_import;
pub mod retroarch_install;
pub mod rom_paths;
pub mod rpcs3_session_config;
pub mod rpcs3_trophies;
pub mod rpcs3_trophy_watcher;
pub mod save_location;
mod save_scan_fs;
pub mod scan;
pub mod session;
pub mod shadps4;
pub mod shadps4_trophies;
pub mod sku;
pub mod souvenir_config;
pub mod souvenir_watcher;
pub mod trophy_file_watcher;
pub mod trophy_merge;

/// `HYDRA_CLASSICS_DRY_RUN=1`: profile writes (the import's batch sync,
/// emulator playtime and presence pings) are logged instead of sent, so test
/// runs against a real account leave it untouched.
pub fn dry_run() -> bool {
    std::env::var_os("HYDRA_CLASSICS_DRY_RUN").is_some_and(|v| v == "1")
}
