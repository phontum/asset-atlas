//! The selective-download pipeline shared by the app and `atlas-cli`: where things live on disk,
//! turning names into manifest paths, fetching only the needed files, and converting and
//! exporting a mesh to Unity.
use crate::chunkstore::DiskChunkSource;
use crate::download::{Advance, ChunkCache, ChunkSource, download_asset};
use crate::error::AppError;
use crate::manifest::{AssetManifest, ManifestFile};
use crate::pack::header::{HeaderInfo, HeaderSource, ManifestHeaders};
use crate::pack::index::PackIndex;
use crate::{convert, unity};
use futures::future::{BoxFuture, FutureExt};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

/// The disk chunk cache, shared by every pack.
pub fn chunk_dir(data: &Path) -> PathBuf {
    data.join("packcache").join("chunks")
}

/// A manifest build version made safe as a folder name.
pub fn build_folder(build_version: &str) -> String {
    build_version.replace(
        |c: char| !c.is_ascii_alphanumeric() && c != '.' && c != '-',
        "_",
    )
}

/// Where a pack's selected files are rebuilt, mirroring the manifest's layout.
pub fn stage_dir(data: &Path, artifact: &str, build: &str) -> PathBuf {
    data.join("packcache")
        .join(artifact)
        .join(build_folder(build))
}

/// Where one mesh's converted GLB and PNGs go.
pub fn converted_dir(data: &Path, artifact: &str, build: &str, mesh: &str) -> PathBuf {
    data.join("packcache")
        .join(artifact)
        .join("converted")
        .join(build_folder(build))
        .join(mesh)
}

pub fn thumbs_dir(data: &Path, artifact: &str) -> PathBuf {
    data.join("packcache").join(artifact).join("thumbs")
}

/// Accepts manifest paths, package paths (`/Game/...`) or bare asset names (`SM_Antenna`) and
/// returns manifest paths. A bare name must match exactly one file.
pub fn root_paths(idx: &PackIndex, roots: &[String]) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for r in roots {
        if r.starts_with('/') {
            let f = idx
                .file_for_package(r)
                .ok_or_else(|| format!("{r} is not in this pack."))?;
            out.push(f.path.clone());
            continue;
        }
        if r.contains('/') {
            out.push(r.clone());
            continue;
        }
        let want = format!("/{}.uasset", r.to_lowercase());
        let hits: Vec<_> = idx
            .files
            .iter()
            .filter(|f| f.path.to_lowercase().ends_with(&want))
            .collect();
        match hits.as_slice() {
            [one] => out.push(one.path.clone()),
            [] => return Err(format!("No package named {r} in this pack.")),
            many => {
                return Err(format!(
                    "{r} is ambiguous: {}",
                    many.iter()
                        .map(|f| f.path.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
        }
    }
    Ok(out)
}

/// Adds the pack's `.uproject` and `Config/*.ini` (a few KB) so converters can read the engine
/// version and project settings instead of guessing them.
pub fn with_project_files(m: &AssetManifest, mut files: Vec<String>) -> Vec<String> {
    for f in &m.files {
        let lower = f.path.to_ascii_lowercase();
        let in_root = !lower.contains('/');
        let config = lower.starts_with("config/") || lower.contains("/config/");
        if ((in_root && lower.ends_with(".uproject")) || (config && lower.ends_with(".ini")))
            && !files.contains(&f.path)
        {
            files.push(f.path.clone());
        }
    }
    files
}

/// Rebuilds `paths` (manifest paths) into `folder`, downloading only chunks not on disk. Each file
/// is SHA1-verified by the shared downloader.
pub async fn fetch_files(
    src: Arc<DiskChunkSource>,
    sem: Arc<tokio::sync::Semaphore>,
    m: &AssetManifest,
    paths: &[String],
    folder: &Path,
    cancel: &CancellationToken,
    on_bytes: &(dyn Fn(Advance) + Send + Sync),
) -> Result<(), AppError> {
    let files: Vec<&ManifestFile> = m.files.iter().filter(|f| paths.contains(&f.path)).collect();
    let src: Arc<dyn ChunkSource> = src;
    let cache = ChunkCache::new(src, sem, m.chunk_sha.clone(), &files);
    download_asset(&cache, folder, &files, cancel, on_bytes).await
}

/// What converting and exporting one mesh produced.
pub struct MeshExport {
    pub mesh: convert::ConvertedMesh,
    /// The converter's own failure lines (textures it couldn't decode, …).
    pub failures: Vec<String>,
    pub report: unity::ExportReport,
}

/// Converts `package` (a mesh's package path) from the staged tree and exports it to Unity.
pub fn convert_and_export(
    converter: &Path,
    staged: &Path,
    package: &str,
    out: &Path,
    opts: &unity::ExportOpts,
) -> Result<MeshExport, String> {
    let name = package.rsplit('/').next().unwrap_or(package);
    let failures = convert::run(converter, staged, package, out)?;
    let mesh = convert::read_mesh(out, name)?;
    let report = unity::export(&mesh, opts)?;
    Ok(MeshExport {
        mesh,
        failures,
        report,
    })
}

/// Remembers headers already read, so browsing, thumbnails and dependency checks read each one
/// once per session. Failures aren't cached.
pub struct CachedHeaders {
    inner: ManifestHeaders,
    seen: Mutex<HashMap<String, HeaderInfo>>,
}

impl CachedHeaders {
    pub fn new(src: Arc<dyn ChunkSource>, m: &AssetManifest) -> Self {
        CachedHeaders {
            inner: ManifestHeaders::new(src, m),
            seen: Mutex::new(HashMap::new()),
        }
    }
}

impl HeaderSource for CachedHeaders {
    fn header<'a>(&'a self, f: &'a ManifestFile) -> BoxFuture<'a, Result<HeaderInfo, AppError>> {
        async move {
            if let Some(h) = self.seen.lock().unwrap().get(&f.path) {
                return Ok(h.clone());
            }
            let h = self.inner.header(f).await?;
            self.seen.lock().unwrap().insert(f.path.clone(), h.clone());
            Ok(h)
        }
        .boxed()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(paths: &[&str]) -> AssetManifest {
        AssetManifest {
            files: paths
                .iter()
                .map(|p| ManifestFile {
                    path: p.to_string(),
                    sha1: String::new(),
                    size: 1,
                    parts: vec![],
                })
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn roots_accept_names_packages_and_paths() {
        let m = manifest(&[
            "Content/Props/SM_Antenna.uasset",
            "Content/Props/SM_Box.uasset",
            "Content/Old/SM_Box.uasset",
        ]);
        let idx = PackIndex::new(&m);
        assert_eq!(
            root_paths(&idx, &["sm_antenna".into()]).unwrap(),
            vec!["Content/Props/SM_Antenna.uasset"]
        );
        assert_eq!(
            root_paths(&idx, &["/Game/Old/SM_Box".into()]).unwrap(),
            vec!["Content/Old/SM_Box.uasset"]
        );
        assert!(
            root_paths(&idx, &["SM_Box".into()])
                .unwrap_err()
                .contains("ambiguous")
        );
        assert!(root_paths(&idx, &["SM_None".into()]).is_err());
        assert!(root_paths(&idx, &["/Game/Nope".into()]).is_err());
    }

    #[test]
    fn project_files_are_added_once() {
        let m = manifest(&[
            "Proj.uproject",
            "Config/DefaultEngine.ini",
            "Content/Config/Not.ini",
            "Content/A.uasset",
            "Sub/Other.uproject",
        ]);
        let files = with_project_files(&m, vec!["Content/A.uasset".into()]);
        assert_eq!(
            files,
            vec![
                "Content/A.uasset",
                "Proj.uproject",
                "Config/DefaultEngine.ini",
                "Content/Config/Not.ini"
            ]
        );
        assert_eq!(with_project_files(&m, files.clone()), files);
    }

    #[test]
    fn folders() {
        let d = Path::new("/d");
        assert_eq!(build_folder("5.3.0-1+++UE5"), "5.3.0-1___UE5");
        assert!(stage_dir(d, "Art", "1+x").ends_with("packcache/Art/1_x"));
        assert!(converted_dir(d, "Art", "1", "SM_A").ends_with("packcache/Art/converted/1/SM_A"));
    }
}
