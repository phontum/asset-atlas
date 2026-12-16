//! Shared application state managed by Tauri.
use crate::auth::{KeyringStore, SessionStore};
use crate::config::{Config, app_data_dir};
use std::path::PathBuf;

pub struct AppState {
    pub egs: tokio::sync::Mutex<egs_api::EpicGames>,
    pub config: std::sync::Mutex<Config>,
    pub data_dir: PathBuf,
    pub session: Box<dyn SessionStore>,
    pub downloads: crate::download::DownloadManager,
    pub chunk_src: std::sync::Arc<dyn crate::download::ChunkSource>,
    pub chunk_sem: std::sync::Arc<tokio::sync::Semaphore>,
    pub index_lock: std::sync::Mutex<()>,
    /// Serializes writes to one asset's cache folder across jobs.
    pub asset_locks: crate::download::AssetLocks,
    /// Search corpus, with the cache modified times it was built from.
    pub search_corpus: std::sync::Mutex<Option<crate::search::Corpus>>,
    /// The hidden fab.com page, created on first use.
    pub fab: tokio::sync::Mutex<Option<std::sync::Arc<crate::fabweb::page::FabPage>>>,
    /// The last claim runs' reports, by queue key.
    pub claim_reports:
        std::sync::Mutex<std::collections::HashMap<String, crate::fabweb::claim::ReportView>>,
    /// Packs open in the pack browser, and the shared chunk cache.
    pub packs: crate::packui::Packs,
}

impl AppState {
    pub fn new() -> Self {
        let data_dir = app_data_dir();
        let config = Config::load(&data_dir);
        let max = config.max_concurrent_assets.clamp(1, 8) as usize;
        AppState {
            egs: tokio::sync::Mutex::new(egs_api::EpicGames::new()),
            config: std::sync::Mutex::new(config),
            data_dir,
            session: Box::new(KeyringStore),
            downloads: crate::download::DownloadManager::new(
                max,
                tauri::async_runtime::handle().inner().clone(),
            ),
            chunk_src: std::sync::Arc::new(crate::download::HttpChunkSource::new()),
            chunk_sem: std::sync::Arc::new(tokio::sync::Semaphore::new(
                crate::download::CHUNK_CONCURRENCY,
            )),
            index_lock: std::sync::Mutex::new(()),
            asset_locks: Default::default(),
            search_corpus: std::sync::Mutex::new(None),
            fab: tokio::sync::Mutex::new(None),
            claim_reports: Default::default(),
            packs: Default::default(),
        }
    }
}

impl Default for AppState {
    fn default() -> Self {
        Self::new()
    }
}
