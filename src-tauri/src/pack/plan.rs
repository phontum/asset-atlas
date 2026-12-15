//! What a selection of files costs to download: chunks are the unit of transfer, and one chunk can
//! hold pieces of several files, so the cost is the compressed size of the distinct chunks needed.
use crate::manifest::{AssetManifest, ManifestFile};
use serde::Serialize;
use std::collections::BTreeSet;

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadPlan {
    /// Selected files found in the manifest.
    pub files: Vec<String>,
    /// Selected paths that are not in the manifest.
    pub missing: Vec<String>,
    /// Sum of the selected files' sizes on disk.
    pub file_bytes: u64,
    /// Distinct chunks the selection needs.
    pub chunks: usize,
    /// Compressed bytes to transfer for those chunks, counting chunks already cached as free.
    pub download_bytes: u64,
    /// Compressed bytes of needed chunks that are already cached locally.
    pub cached_bytes: u64,
    /// Compressed size of the whole pack, for comparison.
    pub pack_download_bytes: u64,
}

/// Chunk GUIDs the given files need, without duplicates.
pub fn chunks_for<'a>(files: impl IntoIterator<Item = &'a ManifestFile>) -> BTreeSet<&'a str> {
    files
        .into_iter()
        .flat_map(|f| f.parts.iter().map(|p| p.guid.as_str()))
        .collect()
}

/// Plans downloading `selected` (manifest paths, compared case-insensitively). `is_cached` says
/// whether a chunk GUID is already in the local chunk store.
pub fn plan(
    m: &AssetManifest,
    selected: &[String],
    is_cached: impl Fn(&str) -> bool,
) -> DownloadPlan {
    let mut files = Vec::new();
    let mut missing = Vec::new();
    for s in selected {
        let norm = s.replace('\\', "/");
        match m.files.iter().find(|f| f.path.eq_ignore_ascii_case(&norm)) {
            Some(f) if !files.iter().any(|g: &&ManifestFile| g.path == f.path) => files.push(f),
            Some(_) => {}
            None => missing.push(s.clone()),
        }
    }
    let guids = chunks_for(files.iter().copied());
    let size_of = |g: &str| m.chunk_size.get(g).copied().unwrap_or(0);
    let (cached, todo): (Vec<&str>, Vec<&str>) = guids.iter().partition(|g| is_cached(g));
    DownloadPlan {
        file_bytes: files.iter().map(|f| f.size).sum(),
        files: files.iter().map(|f| f.path.clone()).collect(),
        missing,
        chunks: guids.len(),
        download_bytes: todo.iter().map(|g| size_of(g)).sum(),
        cached_bytes: cached.iter().map(|g| size_of(g)).sum(),
        pack_download_bytes: m.chunk_size.values().sum(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::ChunkRef;
    use std::collections::HashMap;

    fn part(guid: &str, size: u64) -> ChunkRef {
        ChunkRef {
            guid: guid.into(),
            url: format!("https://cdn/{guid}.chunk"),
            offset: 0,
            size,
        }
    }

    fn manifest() -> AssetManifest {
        let file = |path: &str, parts: Vec<ChunkRef>| ManifestFile {
            path: path.into(),
            sha1: String::new(),
            size: parts.iter().map(|p| p.size).sum(),
            parts,
        };
        AssetManifest {
            files: vec![
                file("P/Content/SM_A.uasset", vec![part("C1", 10), part("C2", 5)]),
                file("P/Content/T_A.uasset", vec![part("C2", 7), part("C3", 20)]),
                file("P/Content/Big.umap", vec![part("C4", 100)]),
            ],
            chunk_size: HashMap::from([
                ("C1".into(), 4),
                ("C2".into(), 6),
                ("C3".into(), 9),
                ("C4".into(), 50),
            ]),
            ..Default::default()
        }
    }

    #[test]
    fn shared_chunks_counted_once() {
        let m = manifest();
        let p = plan(
            &m,
            &[
                "P/Content/SM_A.uasset".into(),
                "p\\content\\t_a.uasset".into(),
            ],
            |_| false,
        );
        assert_eq!(p.files.len(), 2);
        assert_eq!(p.file_bytes, 42);
        assert_eq!(p.chunks, 3);
        assert_eq!(p.download_bytes, 4 + 6 + 9);
        assert_eq!(p.pack_download_bytes, 69);
        assert!(p.missing.is_empty());
    }

    #[test]
    fn cached_chunks_are_free_and_missing_reported() {
        let m = manifest();
        let p = plan(
            &m,
            &[
                "P/Content/SM_A.uasset".into(),
                "P/Content/SM_A.uasset".into(),
                "nope".into(),
            ],
            |g| g == "C1",
        );
        assert_eq!(p.files, vec!["P/Content/SM_A.uasset"]);
        assert_eq!(p.download_bytes, 6);
        assert_eq!(p.cached_bytes, 4);
        assert_eq!(p.missing, vec!["nope"]);
    }
}
