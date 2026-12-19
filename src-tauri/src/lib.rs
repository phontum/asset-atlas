pub mod add;
pub mod auth;
pub mod chunkstore;
pub mod config;
pub mod convert;
pub mod copy;
pub mod download;
pub mod error;
pub mod fabweb;
pub mod freecopy;
pub mod index;
pub mod library;
pub mod manifest;
pub mod normals;
pub mod pack;
pub mod packui;
pub mod platform;
pub mod projects;
pub mod search;
pub mod sizes;
pub mod sources;
pub mod state;
pub mod unity;
pub mod vault;
pub mod verify;

pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_opener::init())
        .manage(state::AppState::new())
        .setup(|app| {
            use tauri::{Emitter, Manager};
            let handle = app.handle().clone();
            app.state::<state::AppState>()
                .downloads
                .set_on_panic(move |key| {
                    let _ = handle.emit(
                        "download-progress",
                        serde_json::json!({
                            "key": key,
                            "state": "failed",
                            "message": "Internal error (see log). You can retry.",
                        }),
                    );
                });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            auth::auth_status,
            auth::submit_auth_code,
            auth::open_login_window,
            auth::logout,
            library::get_library,
            library::get_cached_library,
            search::search_all,
            library::get_vault,
            library::set_vault,
            verify::verify_asset,
            download::start_downloads,
            download::cancel_download,
            download::set_parallel,
            download::get_parallel,
            download::repair_asset,
            sizes::get_asset_size,
            sizes::get_cached_sizes,
            projects::list_projects,
            projects::add_project,
            add::check_add_to_project,
            add::start_add_to_project,
            freecopy::check_free_add,
            freecopy::start_free_add,
            fabweb::page::fab_debug_get,
            fabweb::page::fab_show,
            fabweb::store_search,
            fabweb::get_fab_store,
            fabweb::set_fab_store,
            fabweb::fab_account_check,
            fabweb::fab_debug_claim,
            fabweb::start_claim,
            fabweb::claim_report,
            fabweb::picks_badge,
            fabweb::free_picks,
            sources::commands::get_catalog,
            sources::commands::get_free_states,
            sources::commands::get_free_library,
            sources::commands::set_free_library,
            sources::commands::get_free_size,
            sources::commands::set_free_size,
            sources::commands::get_last_tab,
            sources::commands::set_last_tab,
            sources::commands::start_free_download,
            packui::pack_open,
            packui::pack_deps,
            packui::pack_thumbnail,
            packui::pack_start,
            packui::pack_cache_usage,
            packui::pack_cache_set_limit,
            packui::pack_cache_clear,
            packui::converter_status,
            packui::set_converter,
            packui::install_converter,
            packui::pack_reveal,
            packui::pack_reveal_job,
            packui::reveal_download,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
