//! Fetching Fab download manifests and turning them into a flat file list.
use crate::error::AppError;
use egs_api::api::error::EpicAPIError;
use egs_api::api::types::download_manifest::DownloadManifest;
use egs_api::api::types::fab_asset_manifest::DownloadInfo;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::time::Duration;

pub const PLATFORM: &str = "Windows";
const MANIFEST_RETRIES: u32 = 3;
const MANIFEST_BACKOFF: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChunkRef {
    pub guid: String,
    pub url: String,
    pub offset: u64,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ManifestFile {
    pub path: String,
    pub sha1: String,
    pub size: u64,
    pub parts: Vec<ChunkRef>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct AssetManifest {
    pub build_version: String,
    pub download_size: u64,
    pub files: Vec<ManifestFile>,
    pub chunk_sha: HashMap<String, String>,
    /// Compressed (on-the-wire) size of each chunk, by GUID. Used to show what a selection costs to
    /// download before downloading it.
    pub chunk_size: HashMap<String, u64>,
}

impl AssetManifest {
    pub fn total_size(&self) -> u64 {
        self.files.iter().map(|f| f.size).sum()
    }
}

#[allow(async_fn_in_trait)]
pub trait ManifestApi {
    async fn asset_manifest(
        &self,
        artifact: &str,
        ns: &str,
        asset: &str,
    ) -> Result<Vec<DownloadInfo>, EpicAPIError>;
    async fn download_manifest(
        &self,
        info: DownloadInfo,
        base: &str,
    ) -> Result<DownloadManifest, EpicAPIError>;
}

impl ManifestApi for egs_api::EpicGames {
    async fn asset_manifest(
        &self,
        artifact: &str,
        ns: &str,
        asset: &str,
    ) -> Result<Vec<DownloadInfo>, EpicAPIError> {
        self.fab_asset_manifest(artifact, ns, asset, Some(PLATFORM))
            .await
    }
    async fn download_manifest(
        &self,
        info: DownloadInfo,
        base: &str,
    ) -> Result<DownloadManifest, EpicAPIError> {
        self.fab_download_manifest(info, base).await
    }
}

/// Locks the client only for each individual request, so back-off sleeps don't block
/// other users of the session (queue, verify, library refresh).
impl<T: ManifestApi + Send> ManifestApi for tokio::sync::Mutex<T> {
    async fn asset_manifest(
        &self,
        artifact: &str,
        ns: &str,
        asset: &str,
    ) -> Result<Vec<DownloadInfo>, EpicAPIError> {
        self.lock().await.asset_manifest(artifact, ns, asset).await
    }
    async fn download_manifest(
        &self,
        info: DownloadInfo,
        base: &str,
    ) -> Result<DownloadManifest, EpicAPIError> {
        self.lock().await.download_manifest(info, base).await
    }
}

/// Converts a parsed manifest into our flat representation, rejecting missing chunk links.
pub fn to_asset_manifest(m: &DownloadManifest) -> Result<AssetManifest, AppError> {
    let linked = m.files();
    let mut missing = 0usize;
    let mut files = Vec::with_capacity(m.file_manifest_list.len());
    for original in &m.file_manifest_list {
        let Some(f) = linked.get(&original.filename) else {
            missing += original.file_chunk_parts.len();
            continue;
        };
        missing += original.file_chunk_parts.len() - f.file_chunk_parts.len();
        let parts = f
            .file_chunk_parts
            .iter()
            .filter_map(|p| {
                Some(ChunkRef {
                    guid: p.guid.clone(),
                    url: p.link.as_ref()?.to_string(),
                    offset: p.offset as u64,
                    size: p.size as u64,
                })
            })
            .collect();
        files.push(ManifestFile {
            path: f.filename.replace('\\', "/"),
            sha1: f.file_hash.to_lowercase(),
            size: f.size() as u64,
            parts,
        });
    }
    if missing > 0 {
        return Err(AppError::ManifestIncomplete(missing));
    }
    Ok(AssetManifest {
        build_version: m.build_version_string.clone(),
        download_size: m.total_download_size() as u64,
        files,
        chunk_sha: m
            .chunk_sha_list
            .clone()
            .unwrap_or_default()
            .into_iter()
            .map(|(k, v)| (k, v.to_lowercase()))
            .collect(),
        chunk_size: m
            .chunk_filesize_list
            .iter()
            .map(|(k, v)| (k.clone(), u64::try_from(*v).unwrap_or(u64::MAX)))
            .collect(),
    })
}

fn map_err(e: EpicAPIError) -> AppError {
    match e {
        EpicAPIError::FabTimeout => AppError::ManifestBlocked,
        EpicAPIError::HttpError { status, .. } if status == reqwest::StatusCode::FORBIDDEN => {
            AppError::ManifestBlocked
        }
        EpicAPIError::HttpError { status, .. } if status == reqwest::StatusCode::UNAUTHORIZED => {
            AppError::NotLoggedIn
        }
        EpicAPIError::InvalidCredentials => AppError::NotLoggedIn,
        EpicAPIError::NetworkError(e) => AppError::Network(e.to_string()),
        other => AppError::Other(format!("Fab API error: {other}")),
    }
}

fn retryable(e: &AppError) -> bool {
    matches!(e, AppError::ManifestBlocked | AppError::Network(_))
}

pub async fn fetch_manifest(
    api: &impl ManifestApi,
    artifact: &str,
    ns: &str,
    asset: &str,
) -> Result<AssetManifest, AppError> {
    fetch_with_retries(api, artifact, ns, asset, MANIFEST_RETRIES).await
}

/// Single attempt, for background lookups that must not hold the session lock through backoff.
pub async fn fetch_manifest_once(
    api: &impl ManifestApi,
    artifact: &str,
    ns: &str,
    asset: &str,
) -> Result<AssetManifest, AppError> {
    fetch_with_retries(api, artifact, ns, asset, 0).await
}

async fn fetch_with_retries(
    api: &impl ManifestApi,
    artifact: &str,
    ns: &str,
    asset: &str,
    retries: u32,
) -> Result<AssetManifest, AppError> {
    let mut attempt = 0;
    let infos = loop {
        match api
            .asset_manifest(artifact, ns, asset)
            .await
            .map_err(map_err)
        {
            Ok(i) => break i,
            Err(e) if retryable(&e) && attempt < retries => {
                tokio::time::sleep(MANIFEST_BACKOFF * 2u32.pow(attempt)).await;
                attempt += 1;
            }
            Err(e) => return Err(e),
        }
    };
    let mut last = AppError::Other("Fab returned no download information for this asset.".into());
    for info in infos {
        for base in info.distribution_point_base_urls.clone() {
            match api.download_manifest(info.clone(), &base).await {
                Ok(m) => return to_asset_manifest(&m),
                Err(e) => last = map_err(e),
            }
        }
    }
    Err(last)
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use super::*;
    use egs_api::api::types::download_manifest::{FileChunkPart, FileManifestList};
    use std::cell::Cell;

    pub fn sample_manifest(with_links: bool) -> DownloadManifest {
        let mut m = DownloadManifest::default();
        m.manifest_file_version = 21;
        m.build_version_string = "1.0.0-Windows".into();
        m.file_manifest_list = vec![FileManifestList {
            filename: "Content/A.uasset".into(),
            file_hash: "aa".repeat(20),
            file_chunk_parts: vec![
                FileChunkPart {
                    guid: "G1".into(),
                    link: None,
                    offset: 0,
                    size: 10,
                },
                FileChunkPart {
                    guid: "G2".into(),
                    link: None,
                    offset: 5,
                    size: 7,
                },
            ],
        }];
        m.chunk_hash_list.insert("G1".into(), 0xABCD);
        m.data_group_list.insert("G1".into(), 3);
        if with_links {
            m.chunk_hash_list.insert("G2".into(), 0x1);
            m.data_group_list.insert("G2".into(), 4);
        }
        m.chunk_sha_list = Some(HashMap::from([("G1".to_string(), "11".repeat(20))]));
        m.chunk_filesize_list.insert("G1".into(), 1000);
        m.chunk_filesize_list.insert("G2".into(), 234);
        m.custom_fields = Some(HashMap::from([(
            "SourceURL".to_string(),
            "https://cdn.example/base".to_string(),
        )]));
        m
    }

    #[test]
    fn converts_manifest_with_links() {
        let a = to_asset_manifest(&sample_manifest(true)).unwrap();
        assert_eq!(a.build_version, "1.0.0-Windows");
        assert_eq!(a.files.len(), 1);
        let f = &a.files[0];
        assert_eq!(f.path, "Content/A.uasset");
        assert_eq!(f.size, 17);
        assert_eq!(
            f.parts[0].url,
            "https://cdn.example/base/ChunksV4/03/000000000000ABCD_G1.chunk"
        );
        assert_eq!(f.parts[1].offset, 5);
        assert_eq!(a.chunk_sha.get("G1"), Some(&"11".repeat(20)));
        assert_eq!(a.total_size(), 17);
        assert_eq!(a.download_size, 1234);
        assert_eq!(a.chunk_size.get("G1"), Some(&1000));
        assert_eq!(a.chunk_size.get("G2"), Some(&234));
    }

    #[test]
    fn missing_chunk_links_rejected() {
        assert_eq!(
            to_asset_manifest(&sample_manifest(false)),
            Err(AppError::ManifestIncomplete(1))
        );
    }

    struct Fake {
        calls: Cell<u32>,
        fail_asset: Option<fn() -> EpicAPIError>,
        bad_base: &'static str,
    }

    impl ManifestApi for Fake {
        async fn asset_manifest(
            &self,
            _: &str,
            _: &str,
            _: &str,
        ) -> Result<Vec<DownloadInfo>, EpicAPIError> {
            self.calls.set(self.calls.get() + 1);
            if let Some(f) = self.fail_asset {
                return Err(f());
            }
            let mut info = DownloadInfo::default();
            info.distribution_point_base_urls = vec!["https://bad".into(), "https://good".into()];
            Ok(vec![info])
        }
        async fn download_manifest(
            &self,
            _: DownloadInfo,
            base: &str,
        ) -> Result<DownloadManifest, EpicAPIError> {
            if base == self.bad_base {
                return Err(EpicAPIError::Server);
            }
            Ok(sample_manifest(true))
        }
    }

    #[tokio::test(start_paused = true)]
    async fn manifest_403_retries_then_errors() {
        let f = Fake {
            calls: Cell::new(0),
            fail_asset: Some(|| EpicAPIError::FabTimeout),
            bad_base: "",
        };
        assert_eq!(
            fetch_manifest(&f, "a", "n", "i").await,
            Err(AppError::ManifestBlocked)
        );
        assert_eq!(f.calls.get(), 4);
    }

    #[tokio::test(start_paused = true)]
    async fn session_lock_is_free_during_backoff() {
        let m = tokio::sync::Mutex::new(Fake {
            calls: Cell::new(0),
            fail_asset: Some(|| EpicAPIError::FabTimeout),
            bad_base: "",
        });
        let fetch = fetch_manifest(&m, "a", "n", "i");
        let probe = async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            m.try_lock().is_ok()
        };
        let (r, free) = tokio::join!(fetch, probe);
        assert_eq!(r, Err(AppError::ManifestBlocked));
        assert!(free, "lock must not be held while sleeping between retries");
    }

    #[tokio::test(start_paused = true)]
    async fn fetch_once_does_not_retry() {
        let f = Fake {
            calls: Cell::new(0),
            fail_asset: Some(|| EpicAPIError::FabTimeout),
            bad_base: "",
        };
        assert_eq!(
            fetch_manifest_once(&f, "a", "n", "i").await,
            Err(AppError::ManifestBlocked)
        );
        assert_eq!(f.calls.get(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn falls_back_to_second_distribution_point() {
        let f = Fake {
            calls: Cell::new(0),
            fail_asset: None,
            bad_base: "https://bad",
        };
        let m = fetch_manifest(&f, "a", "n", "i").await.unwrap();
        assert_eq!(m.files.len(), 1);
        assert_eq!(f.calls.get(), 1);
    }
}
