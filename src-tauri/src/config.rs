//! Persistent app configuration.
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Config {
    pub vault_override: Option<PathBuf>,
    pub max_concurrent_assets: u8,
    pub extra_projects: Vec<PathBuf>,
    /// Folder for free-library downloads (asked on the first download).
    pub free_library: Option<PathBuf>,
    /// Size picked in the free-library tabs (1K/2K/4K/8K).
    pub free_size: String,
    /// Tab shown at startup: "fab" or a library key.
    pub last_tab: String,
    /// Answer to the "Use fab.com from the app?" notice: "accepted", "declined" or not asked.
    pub fab_store: Option<String>,
    /// Size cap for the pack browser's chunk cache, in MB (least recently used chunks go first).
    pub pack_cache_limit_mb: u64,
    /// The Unreal converter executable, when not in its default place.
    pub converter: Option<PathBuf>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            vault_override: None,
            max_concurrent_assets: 3,
            extra_projects: vec![],
            free_library: None,
            free_size: "2K".into(),
            last_tab: "fab".into(),
            fab_store: None,
            pack_cache_limit_mb: 5000,
            converter: None,
        }
    }
}

impl Config {
    pub fn load(dir: &Path) -> Config {
        std::fs::read_to_string(dir.join("config.json"))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }
    pub fn save(&self, dir: &Path) -> std::io::Result<()> {
        write_json(dir, "config.json", self)
    }
}

pub fn app_data_dir() -> PathBuf {
    let d = dirs::data_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("fab-multi-downloader");
    let _ = std::fs::create_dir_all(&d);
    d
}

/// Atomically writes `value` as JSON to `dir/name` (temp file + rename).
pub fn write_json<T: Serialize>(dir: &Path, name: &str, value: &T) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!("{name}.tmp"));
    std::fs::write(&tmp, serde_json::to_vec_pretty(value)?)?;
    std::fs::rename(tmp, dir.join(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_roundtrip_and_corrupt_default() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(Config::load(d.path()).max_concurrent_assets, 3);
        let c = Config {
            vault_override: Some(PathBuf::from("X:\\v")),
            max_concurrent_assets: 5,
            extra_projects: vec![PathBuf::from("E:\\P\\P.uproject")],
            free_library: Some(PathBuf::from("D:\\Free")),
            free_size: "4K".into(),
            last_tab: "polyhaven".into(),
            fab_store: Some("accepted".into()),
            pack_cache_limit_mb: 1234,
            converter: Some(PathBuf::from("C:\\c.exe")),
        };
        c.save(d.path()).unwrap();
        assert_eq!(Config::load(d.path()), c);
        std::fs::write(d.path().join("config.json"), "{not json").unwrap();
        assert_eq!(Config::load(d.path()), Config::default());
    }

    #[test]
    fn old_config_gets_free_library_defaults() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("config.json"), r#"{"maxConcurrentAssets":4}"#).unwrap();
        let c = Config::load(d.path());
        assert_eq!(c.max_concurrent_assets, 4);
        assert_eq!(c.free_library, None);
        assert_eq!(c.free_size, "2K");
        assert_eq!(c.last_tab, "fab");
        assert_eq!(c.fab_store, None);
    }
}
