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

/// The mesh format to export, by name (`glb` or `fbx`). FBX needs glb2fbx next to the converter.
pub fn mesh_format(converter: &Path, name: &str) -> Result<unity::MeshFormat, String> {
    match name {
        "glb" | "" => Ok(unity::MeshFormat::Glb),
        "fbx" => convert::fbx_tool(converter)
            .map(|tool| unity::MeshFormat::Fbx { tool })
            .ok_or_else(|| {
                "FBX export needs glb2fbx next to the converter. Install the converter again to add it."
                    .to_string()
            }),
        other => Err(format!("Unknown mesh format {other}: use glb or fbx.")),
    }
}

/// What converting and exporting one mesh produced.
pub struct MeshExport {
    pub mesh: convert::ConvertedMesh,
    /// The converter's own failure lines (textures it couldn't decode, …).
    pub failures: Vec<String>,
    pub report: unity::ExportReport,
}

/// One mesh to convert: its package path, its manifest path in the staged tree, and the reader
/// for the engine that saved it ([`convert::backend_for`]).
pub struct MeshSource<'a> {
    pub package: &'a str,
    pub path: &'a str,
    pub backend: convert::Backend,
}

/// Converts a mesh from the staged tree with the reader for its engine and exports it to Unity.
pub fn convert_and_export(
    converter: &Path,
    staged: &Path,
    mesh: &MeshSource,
    out: &Path,
    opts: &unity::ExportOpts,
) -> Result<MeshExport, String> {
    let package = mesh.package;
    let name = package.rsplit('/').next().unwrap_or(package);
    let failures = match mesh.backend {
        convert::Backend::Cue4Parse => convert::run(converter, staged, package, out)?,
        convert::Backend::Ue4Source => {
            let reader = convert::ue4::reader(converter)
                .ok_or_else(|| mesh_error(name, convert::ue4::MISSING))?;
            convert::ue4::run(&reader, converter, staged, mesh.path, out)
                .map_err(|why| mesh_error(name, &why))?
        }
    };
    // When the converter writes no mesh it says why on its output; "produced no mesh" alone
    // sends people hunting for a bug that isn't there.
    let mesh = convert::read_mesh(out, name).map_err(|e| {
        match convert::mesh_failure(&failures, name) {
            Some(why) => mesh_error(name, &why),
            None => e,
        }
    })?;
    let report = unity::export(&mesh, opts)?;
    Ok(MeshExport {
        mesh,
        failures,
        report,
    })
}

/// How [`convert_and_export`] words a mesh's failure when it knows the reason.
fn mesh_error(name: &str, why: &str) -> String {
    format!("{name}: {why}")
}

/// The reason inside an error from [`convert_and_export`], without the mesh name it may lead with.
pub fn mesh_error_reason<'a>(name: &str, err: &'a str) -> &'a str {
    err.strip_prefix(&mesh_error(name, "")).unwrap_or(err)
}

/// One line for a batch of meshes that couldn't be exported, from `(mesh, reason)` pairs: the
/// meshes that share a reason are listed together, so 24 identical failures read as one.
pub fn summarize_failures(failed: &[(String, String)]) -> String {
    const SHOWN: usize = 4;
    let mut groups: Vec<(&str, Vec<&str>)> = Vec::new();
    for (mesh, reason) in failed {
        match groups.iter_mut().find(|(r, _)| r == reason) {
            Some((_, meshes)) => meshes.push(mesh),
            None => groups.push((reason, vec![mesh])),
        }
    }
    groups
        .iter()
        .map(|(reason, meshes)| {
            let list = meshes
                .iter()
                .take(SHOWN)
                .copied()
                .collect::<Vec<_>>()
                .join(", ");
            let more = meshes.len().saturating_sub(SHOWN);
            let n = meshes.len();
            let noun = if n == 1 { "mesh" } else { "meshes" };
            if more > 0 {
                format!("{n} {noun} couldn't be exported ({list} and {more} more): {reason}")
            } else {
                format!("{n} {noun} couldn't be exported ({list}): {reason}")
            }
        })
        .collect::<Vec<_>>()
        .join(" · ")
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

    fn failed(items: &[(&str, &str)]) -> Vec<(String, String)> {
        items
            .iter()
            .map(|(m, r)| (m.to_string(), r.to_string()))
            .collect()
    }

    #[test]
    fn the_reason_comes_back_out_of_a_mesh_error() {
        let e = mesh_error("SM_A", "old format");
        assert_eq!(mesh_error_reason("SM_A", &e), "old format");
        // Errors that don't lead with the name (I/O, converter crashes) are kept whole.
        assert_eq!(
            mesh_error_reason("SM_A", "The converter failed (exit 1)"),
            "The converter failed (exit 1)"
        );
        assert_eq!(mesh_error_reason("SM_B", &e), e);
    }

    #[test]
    fn failures_with_one_reason_read_as_one() {
        let many: Vec<(&str, &str)> = ["A", "B", "C", "D", "E", "F"]
            .iter()
            .map(|m| (*m, "old format"))
            .collect();
        assert_eq!(
            summarize_failures(&failed(&many)),
            "6 meshes couldn't be exported (A, B, C, D and 2 more): old format"
        );
        assert_eq!(
            summarize_failures(&failed(&[("SM_A", "old format")])),
            "1 mesh couldn't be exported (SM_A): old format"
        );
    }

    #[test]
    fn failures_with_different_reasons_stay_apart() {
        assert_eq!(
            summarize_failures(&failed(&[("A", "x"), ("B", "y"), ("C", "x")])),
            "2 meshes couldn't be exported (A, C): x · 1 mesh couldn't be exported (B): y"
        );
        assert_eq!(summarize_failures(&[]), "");
    }
}
