//! Tauri commands behind the pack browser: open a pack's file list, resolve a selection's
//! dependencies and download size, read embedded thumbnails, run selective downloads and Unity
//! exports as queue jobs, and manage the pack cache.
use crate::chunkstore::{self, DiskChunkSource};
use crate::download::{JobInfo, Tracker, emit};
use crate::manifest::AssetManifest;
use crate::pack::index::{Kind, PackFile, PackIndex};
use crate::pack::{deps, ops, plan};
use crate::state::AppState;
use base64::Engine as _;
use serde::Serialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use tauri::{AppHandle, Manager, State};
use tokio_util::sync::CancellationToken;

/// A pack the browser has open: its manifest, index and the headers read so far.
pub struct OpenPack {
    pub asset_id: String,
    pub title: String,
    pub artifact: String,
    pub engine: String,
    pub manifest: AssetManifest,
    pub index: PackIndex,
    pub headers: ops::CachedHeaders,
}

#[derive(Default)]
pub struct Packs {
    open: Mutex<HashMap<String, Arc<OpenPack>>>,
    /// Where each finished pack job put its files, by queue key, for "Open".
    outputs: Mutex<HashMap<String, PathBuf>>,
    disk: OnceLock<Arc<DiskChunkSource>>,
}

fn disk(state: &AppState) -> Arc<DiskChunkSource> {
    state
        .packs
        .disk
        .get_or_init(|| {
            Arc::new(DiskChunkSource::new(
                state.chunk_src.clone(),
                ops::chunk_dir(&state.data_dir),
            ))
        })
        .clone()
}

fn opened(state: &AppState, artifact: &str) -> Result<Arc<OpenPack>, String> {
    state
        .packs
        .open
        .lock()
        .unwrap()
        .get(artifact)
        .cloned()
        .ok_or_else(|| "This pack isn't open any more. Open it again.".into())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PackView {
    pub artifact: String,
    pub build: String,
    pub engine: String,
    pub files: Vec<PackFile>,
    /// Manifest paths already rebuilt in the pack cache.
    pub staged: Vec<String>,
    pub pack_bytes: u64,
    pub pack_download_bytes: u64,
}

/// Loads a pack's manifest (no file data) and lists its files.
#[tauri::command]
pub async fn pack_open(
    state: State<'_, AppState>,
    asset_id: String,
    namespace: String,
    title: String,
    artifact_id: String,
    engine_version: String,
) -> Result<PackView, String> {
    {
        let mut egs = state.egs.lock().await;
        crate::auth::ensure_session(&state, &mut egs)
            .await
            .map_err(|e| e.to_string())?;
    }
    let m = crate::manifest::fetch_manifest(&state.egs, &artifact_id, &namespace, &asset_id)
        .await
        .map_err(|e| e.to_string())?;
    let index = PackIndex::new(&m);
    let stage = ops::stage_dir(&state.data_dir, &artifact_id, &m.build_version);
    let staged = m
        .files
        .iter()
        .filter(|f| std::fs::metadata(stage.join(&f.path)).is_ok_and(|md| md.len() == f.size))
        .map(|f| f.path.clone())
        .collect();
    let view = PackView {
        artifact: artifact_id.clone(),
        build: m.build_version.clone(),
        engine: engine_version.clone(),
        files: index.files.clone(),
        staged,
        pack_bytes: m.files.iter().map(|f| f.size).sum(),
        pack_download_bytes: m.chunk_size.values().sum(),
    };
    let headers = ops::CachedHeaders::new(disk(&state), &m);
    let pack = OpenPack {
        asset_id,
        title,
        artifact: artifact_id.clone(),
        engine: engine_version,
        manifest: m,
        index,
        headers,
    };
    state
        .packs
        .open
        .lock()
        .unwrap()
        .insert(artifact_id, Arc::new(pack));
    Ok(view)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DepRow {
    pub package: String,
    pub path: String,
    pub kind: Kind,
    /// The asset's Unreal class, from its header (e.g. `MaterialInstanceConstant`).
    pub class: String,
    pub size: u64,
    /// Short names of the packages in the selection that reference this one.
    pub used_by: Vec<String>,
    pub root: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DepView {
    pub rows: Vec<DepRow>,
    /// Referenced content that isn't in the pack (`/Engine/...`).
    pub external: Vec<String>,
    /// Material graph internals left out (see `ResolveOpts::for_export`).
    pub skipped: Vec<String>,
    pub failed: Vec<String>,
    /// Selected static meshes that can't be exported to Unity, and why.
    pub blocked: Vec<BlockedMesh>,
    pub plan: plan::DownloadPlan,
    pub header_bytes: u64,
}

/// A selected static mesh the converter can't read.
#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct BlockedMesh {
    pub path: String,
    pub name: String,
    pub reason: String,
}

/// The reader for each static mesh among `roots`, and those no installed reader can read, from the
/// engine version in their headers (cached, so cheap after the dependency pass). `ue4_reader` says
/// whether the Unreal 4 reader is installed. A header that can't be read isn't a reason to refuse:
/// dependency resolution reports it, and the mesh goes to the CUE4Parse converter.
async fn mesh_backends(
    pack: &OpenPack,
    roots: &[String],
    ue4_reader: bool,
) -> (HashMap<String, crate::convert::Backend>, Vec<BlockedMesh>) {
    use crate::convert::{Backend, backend_for, unsupported_source};
    use crate::pack::header::HeaderSource;
    let mut backends = HashMap::new();
    let mut out = Vec::new();
    for path in roots {
        let is_mesh = pack
            .index
            .files
            .iter()
            .any(|f| &f.path == path && f.kind == Kind::StaticMesh);
        let Some(mf) = pack.manifest.files.iter().find(|f| &f.path == path) else {
            continue;
        };
        if !is_mesh {
            continue;
        }
        let Ok(h) = pack.headers.header(mf).await else {
            backends.insert(path.clone(), Backend::Cue4Parse);
            continue;
        };
        match unsupported_source(&h.saved_by, ue4_reader) {
            Some(reason) => out.push(BlockedMesh {
                path: path.clone(),
                name: short(path).replace(".uasset", ""),
                reason,
            }),
            None => {
                let backend = backend_for(&h.saved_by).unwrap_or(Backend::Cue4Parse);
                backends.insert(path.clone(), backend);
            }
        }
    }
    (backends, out)
}

/// Whether the Unreal 4 reader is installed next to the converter.
fn ue4_reader(state: &AppState) -> bool {
    converter(state)
        .and_then(|c| crate::convert::ue4::reader(&c))
        .is_some()
}

fn short(p: &str) -> String {
    p.rsplit('/').next().unwrap_or(p).to_string()
}

fn opts(full: bool) -> deps::ResolveOpts {
    if full {
        deps::ResolveOpts::full(false)
    } else {
        deps::ResolveOpts::for_export()
    }
}

/// Everything the selected files need, and what downloading it costs. Reads package headers
/// (a few chunks each, cached on disk).
#[tauri::command]
pub async fn pack_deps(
    state: State<'_, AppState>,
    artifact: String,
    roots: Vec<String>,
    full: bool,
) -> Result<DepView, String> {
    let pack = opened(&state, &artifact)?;
    let roots = ops::root_paths(&pack.index, &roots)?;
    let c = deps::resolve(
        &pack.manifest,
        &pack.index,
        &pack.headers,
        &roots,
        &opts(full),
    )
    .await
    .map_err(|e| e.to_string())?;
    let src = disk(&state);
    let plan = plan::plan(
        &pack.manifest,
        &ops::with_project_files(&pack.manifest, c.files()),
        |g| src.contains(g),
    );
    let rows = c
        .nodes
        .values()
        .map(|n| {
            let f = pack.index.files.iter().find(|f| f.path == n.path);
            DepRow {
                package: n.package.clone(),
                path: n.path.clone(),
                kind: f.map(|f| f.kind).unwrap_or(Kind::OtherAsset),
                class: n.header.asset_classes.first().cloned().unwrap_or_default(),
                size: f.map(|f| f.size).unwrap_or(0),
                used_by: c
                    .nodes
                    .values()
                    .filter(|o| o.deps.contains(&n.package))
                    .map(|o| short(&o.package))
                    .collect(),
                root: roots.contains(&n.path),
            }
        })
        .collect();
    Ok(DepView {
        rows,
        external: c
            .external
            .keys()
            .filter(|p| !p.starts_with("/Script/"))
            .cloned()
            .collect(),
        skipped: c.skipped.keys().cloned().collect(),
        failed: c.failed.iter().map(|(p, e)| format!("{p}: {e}")).collect(),
        blocked: mesh_backends(&pack, &roots, ue4_reader(&state)).await.1,
        header_bytes: c.header_bytes(),
        plan,
    })
}

fn thumb_name(path: &str) -> String {
    path.replace(['/', '\\', ':'], "_")
}

fn data_url(format: &str, bytes: &[u8]) -> String {
    let mime = if format == "png" {
        "image/png"
    } else {
        "image/jpeg"
    };
    format!(
        "data:{mime};base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    )
}

/// The editor thumbnail saved inside a package, as a data URL; None when it has none. Cached on
/// disk, including "none".
#[tauri::command]
pub async fn pack_thumbnail(
    state: State<'_, AppState>,
    artifact: String,
    path: String,
) -> Result<Option<String>, String> {
    let dir = ops::thumbs_dir(&state.data_dir, &artifact);
    let name = thumb_name(&path);
    for ext in ["png", "jpg"] {
        if let Ok(b) = std::fs::read(dir.join(format!("{name}.{ext}"))) {
            return Ok(Some(data_url(ext, &b)));
        }
    }
    if dir.join(format!("{name}.none")).exists() {
        return Ok(None);
    }
    let pack = opened(&state, &artifact)?;
    let Some(mf) = pack.manifest.files.iter().find(|f| f.path == path) else {
        return Ok(None);
    };
    use crate::pack::header::HeaderSource;
    let h = pack.headers.header(mf).await.map_err(|e| e.to_string())?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(match h.thumbnail {
        Some(t) => {
            let _ = std::fs::write(dir.join(format!("{name}.{}", t.format)), &t.bytes);
            Some(data_url(&t.format, &t.bytes))
        }
        None => {
            let _ = std::fs::write(dir.join(format!("{name}.none")), b"");
            None
        }
    })
}

/// The converter executable: the one set in Settings, else the default install.
fn converter(state: &AppState) -> Option<PathBuf> {
    let set = state.config.lock().unwrap().converter.clone();
    set.filter(|p| p.is_file())
        .or_else(crate::convert::converter_path)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConverterStatus {
    pub path: Option<String>,
    /// Whether glb2fbx is installed next to the converter (needed for FBX export).
    pub fbx: bool,
    /// Whether the Unreal 4 reader is installed next to the converter (needed for meshes saved
    /// by Unreal 4.26/4.27).
    pub ue4: bool,
}

fn status_of(path: &Path) -> ConverterStatus {
    ConverterStatus {
        path: Some(path.display().to_string()),
        fbx: crate::convert::fbx_tool(path).is_some(),
        ue4: crate::convert::ue4::reader(path).is_some(),
    }
}

#[tauri::command]
pub fn converter_status(state: State<'_, AppState>) -> ConverterStatus {
    converter(&state)
        .map(|c| status_of(&c))
        .unwrap_or(ConverterStatus {
            path: None,
            fbx: false,
            ue4: false,
        })
}

/// Points the app at a converter executable (from `tools/ue-convert/build.mjs`).
#[tauri::command]
pub fn set_converter(state: State<'_, AppState>, path: String) -> Result<ConverterStatus, String> {
    let p = PathBuf::from(&path);
    if !p.is_file() {
        return Err(format!("{path} is not a file."));
    }
    let mut cfg = state.config.lock().unwrap();
    cfg.converter = Some(p);
    cfg.save(&state.data_dir).map_err(|e| e.to_string())?;
    Ok(status_of(Path::new(&path)))
}

/// The build script, embedded so the app can install the converter itself.
const BUILD_SCRIPT: &str = include_str!("../../tools/ue-convert/build.mjs");

/// Builds the converter (needs Node.js, git and the .NET 10 SDK) as a queue job.
#[tauri::command]
pub fn install_converter(app: AppHandle) -> Result<bool, String> {
    let info = JobInfo {
        key: "pack:converter".into(),
        kind: "pack",
        target: None,
        asset_id: String::new(),
        title: "Unreal converter".into(),
        engine_version: String::new(),
    };
    let state = app.state::<AppState>();
    let data = state.data_dir.clone();
    let app2 = app.clone();
    Ok(state
        .downloads
        .spawn(&info.key.clone(), move |_tok| async move {
            emit(
                &app2,
                &info,
                "copying",
                0,
                0,
                0,
                Some("Building (a few minutes, once)".into()),
            );
            let res = tokio::task::spawn_blocking(move || build_converter(&data)).await;
            match res.map_err(|e| e.to_string()).and_then(|r| r) {
                Ok(exe) => {
                    let st = app2.state::<AppState>();
                    let mut cfg = st.config.lock().unwrap();
                    cfg.converter = Some(exe);
                    let _ = cfg.save(&st.data_dir);
                    emit(&app2, &info, "done", 0, 0, 0, Some("Installed".into()));
                }
                Err(e) => emit(&app2, &info, "failed", 0, 0, 0, Some(e)),
            }
        }))
}

fn build_converter(data: &Path) -> Result<PathBuf, String> {
    let tools = data.join("tools");
    std::fs::create_dir_all(&tools).map_err(|e| e.to_string())?;
    let script = tools.join("build-ue-convert.mjs");
    std::fs::write(&script, BUILD_SCRIPT).map_err(|e| e.to_string())?;
    let work = tools.join("ue-convert");
    let mut cmd = std::process::Command::new("node");
    cmd.arg(&script).arg(&work);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let out = cmd.output().map_err(|_| {
        "Building the converter needs Node.js, git and the .NET 10 SDK on PATH.".to_string()
    })?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let tail: Vec<&str> = err.lines().rev().take(4).collect();
        return Err(format!(
            "Converter build failed: {}",
            tail.into_iter().rev().collect::<Vec<_>>().join(" ")
        ));
    }
    let exe = String::from_utf8_lossy(&out.stdout)
        .lines()
        .last()
        .map(|l| PathBuf::from(l.trim()))
        .filter(|p| p.is_file())
        .ok_or("The converter build finished but produced no executable.")?;
    Ok(exe)
}

/// What a pack job does with the selection.
#[derive(serde::Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct PackJob {
    pub artifact: String,
    /// Manifest paths the user picked.
    pub roots: Vec<String>,
    pub full: bool,
    /// Unity project folder to export into; None only downloads.
    pub unity_project: Option<String>,
    pub unity_name: Option<String>,
    /// `auto`, `hdrp`, `urp` or `builtin`.
    pub pipeline: Option<String>,
    /// Mesh format: `glb` (default) or `fbx`.
    pub format: Option<String>,
}

/// Starts a selective download (and export) as a queue job. Returns its queue key.
#[tauri::command]
pub fn pack_start(app: AppHandle, job: PackJob) -> Result<String, String> {
    let state = app.state::<AppState>();
    let pack = opened(&state, &job.artifact)?;
    if job.unity_project.is_some() && converter(&state).is_none() {
        return Err(
            "Exporting needs the Unreal converter. Install it first (Cache & converter).".into(),
        );
    }
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let names: Vec<String> = job
        .roots
        .iter()
        .map(|r| short(r).replace(".uasset", ""))
        .collect();
    let what = match names.as_slice() {
        [one] => one.clone(),
        many => format!("{} assets", many.len()),
    };
    let info = JobInfo {
        key: format!("pack:{}:{stamp}", job.artifact),
        kind: "pack",
        target: Some(
            job.unity_name
                .clone()
                .unwrap_or_else(|| "pack cache".into()),
        ),
        asset_id: pack.asset_id.clone(),
        title: format!("{what} · {}", pack.title),
        engine_version: pack.engine.clone(),
    };
    let key = info.key.clone();
    let app2 = app.clone();
    state.downloads.spawn(&key, move |tok| async move {
        emit(
            &app2,
            &info,
            "checking",
            0,
            0,
            0,
            Some("Resolving dependencies".into()),
        );
        match run_job(&app2, &info, &pack, &job, &tok).await {
            Ok((msg, dir)) => {
                let st = app2.state::<AppState>();
                st.packs
                    .outputs
                    .lock()
                    .unwrap()
                    .insert(info.key.clone(), dir);
                emit(&app2, &info, "done", 0, 0, 0, Some(msg))
            }
            Err(_) if tok.is_cancelled() => emit(&app2, &info, "cancelled", 0, 0, 0, None),
            Err(e) => emit(&app2, &info, "failed", 0, 0, 0, Some(e)),
        }
        let st = app2.state::<AppState>();
        let limit = st.config.lock().unwrap().pack_cache_limit_mb * 1_000_000;
        chunkstore::evict_to(&ops::chunk_dir(&st.data_dir), limit);
    });
    Ok(key)
}

async fn run_job(
    app: &AppHandle,
    info: &JobInfo,
    pack: &OpenPack,
    job: &PackJob,
    tok: &CancellationToken,
) -> Result<(String, PathBuf), String> {
    let state = app.state::<AppState>();
    let m = &pack.manifest;
    let mut roots = ops::root_paths(&pack.index, &job.roots)?;
    // Meshes the converter can't read are left out before anything is downloaded: if that is
    // every mesh there is nothing to export, and the download would be wasted.
    let mut failed: Vec<(String, String)> = Vec::new();
    let mut backends = HashMap::new();
    if job.unity_project.is_some() {
        let (chosen, blocked) = mesh_backends(pack, &roots, ue4_reader(&state)).await;
        backends = chosen;
        if !blocked.is_empty() {
            roots.retain(|r| !blocked.iter().any(|b| &b.path == r));
            failed.extend(blocked.into_iter().map(|b| (b.name, b.reason)));
            let any_mesh = pack
                .index
                .files
                .iter()
                .any(|f| f.kind == Kind::StaticMesh && roots.contains(&f.path));
            if !any_mesh {
                return Err(format!(
                    "Nothing to export. {}",
                    ops::summarize_failures(&failed)
                ));
            }
        }
    }
    let c = deps::resolve(m, &pack.index, &pack.headers, &roots, &opts(job.full))
        .await
        .map_err(|e| e.to_string())?;
    let src = disk(&state);
    let p = plan::plan(m, &ops::with_project_files(m, c.files()), |g| {
        src.contains(g)
    });
    let folder = ops::stage_dir(&state.data_dir, &pack.artifact, &m.build_version);
    let tracker = Tracker::new(p.file_bytes);
    let before = chunkstore::usage(&ops::chunk_dir(&state.data_dir));
    ops::fetch_files(
        src,
        state.chunk_sem.clone(),
        m,
        &p.files,
        &folder,
        tok,
        &|a| tracker.add(app, info, "downloading", a),
    )
    .await
    .map_err(|e| e.to_string())?;
    let fetched = chunkstore::usage(&ops::chunk_dir(&state.data_dir)).saturating_sub(before);
    let Some(project) = &job.unity_project else {
        return Ok((
            format!("{} files ready ({} downloaded)", p.files.len(), mb(fetched)),
            folder,
        ));
    };

    let converter = converter(&state).ok_or("The Unreal converter isn't installed.")?;
    let project = PathBuf::from(project);
    crate::unity::install_bridge(&project)?;
    let meshes: Vec<&str> = roots
        .iter()
        .filter(|r| {
            pack.index
                .files
                .iter()
                .any(|f| &f.path == *r && f.kind == Kind::StaticMesh)
        })
        .map(String::as_str)
        .collect();
    if meshes.is_empty() {
        return Err("Nothing to export: pick at least one static mesh.".into());
    }
    let mut notes = Vec::new();
    let mut dirs: Vec<PathBuf> = Vec::new();
    for (i, path) in meshes.iter().enumerate() {
        if tok.is_cancelled() {
            return Err("cancelled".into());
        }
        let package = pack
            .index
            .files
            .iter()
            .find(|f| &f.path == path)
            .and_then(|f| f.package.clone())
            .ok_or("not a package")?;
        let name = short(&package);
        emit(
            app,
            info,
            "copying",
            0,
            0,
            0,
            Some(format!("Converting {name} ({}/{})", i + 1, meshes.len())),
        );
        let out = ops::converted_dir(&state.data_dir, &pack.artifact, &m.build_version, &name);
        let opts = crate::unity::ExportOpts {
            project: project.clone(),
            pipeline: job.pipeline.clone().unwrap_or_else(|| "auto".into()),
            pack: pack.title.clone(),
            package: package.clone(),
            artifact: pack.artifact.clone(),
            build: ops::build_folder(&m.build_version),
            format: ops::mesh_format(&converter, job.format.as_deref().unwrap_or("glb"))?,
        };
        let (conv, staged, path) = (converter.clone(), folder.clone(), path.to_string());
        let backend = backends
            .get(&path)
            .copied()
            .unwrap_or(crate::convert::Backend::Cue4Parse);
        let done = tokio::task::spawn_blocking(move || {
            let mesh = ops::MeshSource {
                package: &package,
                path: &path,
                backend,
            };
            ops::convert_and_export(&conv, &staged, &mesh, &out, &opts)
        })
        .await
        .map_err(|e| e.to_string())?;
        // One mesh the converter can't read mustn't cost the others: keep the reason and go on.
        match done {
            Ok(done) => {
                notes.extend(done.report.notes);
                dirs.push(done.report.dir);
            }
            Err(e) => {
                let why = ops::mesh_error_reason(&name, &e).to_string();
                failed.push((name, why));
            }
        }
    }
    if dirs.is_empty() {
        return Err(format!(
            "Nothing was exported. {}",
            ops::summarize_failures(&failed)
        ));
    }
    // One mesh: its folder. Several: the pack folder that holds them.
    let dir = match dirs.as_slice() {
        [one] => one.clone(),
        _ => dirs[0]
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| dirs[0].clone()),
    };
    Ok((
        format!(
            "{} mesh(es) exported, {} downloaded{}{}",
            dirs.len(),
            mb(fetched),
            if notes.is_empty() {
                String::new()
            } else {
                format!(" · {}", notes.join(" "))
            },
            if failed.is_empty() {
                String::new()
            } else {
                format!(" · {}", ops::summarize_failures(&failed))
            }
        ),
        dir,
    ))
}

fn mb(b: u64) -> String {
    format!("{:.1} MB", b as f64 / 1e6)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CacheUsage {
    /// Downloaded chunks, reused by later selections.
    pub chunks: u64,
    /// Rebuilt pack files, converted meshes and thumbnails.
    pub files: u64,
    pub limit_mb: u64,
    pub dir: String,
}

fn tree_size(p: &Path) -> u64 {
    match std::fs::symlink_metadata(p) {
        Ok(md) if md.is_dir() => std::fs::read_dir(p)
            .map(|rd| rd.flatten().map(|e| tree_size(&e.path())).sum())
            .unwrap_or(0),
        Ok(md) if md.is_file() => md.len(),
        _ => 0,
    }
}

fn usage(state: &AppState) -> CacheUsage {
    let root = state.data_dir.join("packcache");
    let chunks = chunkstore::usage(&ops::chunk_dir(&state.data_dir));
    CacheUsage {
        chunks,
        files: tree_size(&root).saturating_sub(chunks),
        limit_mb: state.config.lock().unwrap().pack_cache_limit_mb,
        dir: root.display().to_string(),
    }
}

#[tauri::command]
pub fn pack_cache_usage(state: State<'_, AppState>) -> CacheUsage {
    usage(&state)
}

/// Sets the chunk cache cap and trims it to fit.
#[tauri::command]
pub fn pack_cache_set_limit(state: State<'_, AppState>, mb: u64) -> Result<CacheUsage, String> {
    let mb = mb.max(100);
    {
        let mut cfg = state.config.lock().unwrap();
        cfg.pack_cache_limit_mb = mb;
        cfg.save(&state.data_dir).map_err(|e| e.to_string())?;
    }
    chunkstore::evict_to(&ops::chunk_dir(&state.data_dir), mb * 1_000_000);
    Ok(usage(&state))
}

/// Empties the pack cache: `chunks` only, or `all` (chunks, rebuilt files, conversions,
/// thumbnails). Files already exported into projects are not touched.
#[tauri::command]
pub fn pack_cache_clear(
    state: State<'_, AppState>,
    what: String,
    busy: bool,
) -> Result<CacheUsage, String> {
    if busy {
        return Err("Wait for the pack jobs in the queue to finish first.".into());
    }
    let root = state.data_dir.join("packcache");
    match what.as_str() {
        "chunks" => {
            chunkstore::evict_to(&ops::chunk_dir(&state.data_dir), 0);
        }
        "all" => {
            if root.exists() {
                std::fs::remove_dir_all(&root).map_err(|e| e.to_string())?;
            }
        }
        _ => return Err(format!("Unknown cache part {what}")),
    }
    Ok(usage(&state))
}

/// Shows a finished pack job's files (the exported mesh folder, or the pack cache folder) in the
/// file manager.
#[tauri::command]
pub fn pack_reveal_job(state: State<'_, AppState>, key: String) -> Result<(), String> {
    let dir = state
        .packs
        .outputs
        .lock()
        .unwrap()
        .get(&key)
        .cloned()
        .ok_or("This job's files are no longer known. Open the pack cache folder instead.")?;
    reveal(&dir)
}

/// Shows a pack file already downloaded to the pack cache (`path` is its manifest path), the pack's
/// cache folder (`path` empty), or the whole pack cache (`artifact` empty).
#[tauri::command]
pub fn pack_reveal(
    state: State<'_, AppState>,
    artifact: String,
    path: String,
) -> Result<(), String> {
    let root = state.data_dir.join("packcache");
    if artifact.is_empty() {
        std::fs::create_dir_all(&root).map_err(|e| e.to_string())?;
        return reveal(&root);
    }
    let pack = opened(&state, &artifact)?;
    let stage = ops::stage_dir(&state.data_dir, &artifact, &pack.manifest.build_version);
    if path.is_empty() {
        std::fs::create_dir_all(&stage).map_err(|e| e.to_string())?;
        return reveal(&stage);
    }
    // Only files of this pack's manifest, so the UI can't point outside the cache.
    let f = pack
        .manifest
        .files
        .iter()
        .find(|f| f.path == path)
        .ok_or("That file isn't in this pack.")?;
    let file = crate::download::safe_join(&stage, &f.path).map_err(|e| e.to_string())?;
    if !file.is_file() {
        return Err("That file hasn't been downloaded yet.".into());
    }
    reveal(&file)
}

fn reveal(p: &Path) -> Result<(), String> {
    tauri_plugin_opener::reveal_item_in_dir(p).map_err(|e| e.to_string())
}

/// Shows a library asset's downloaded folder (one engine version) in the file manager.
#[tauri::command]
pub fn reveal_download(
    state: State<'_, AppState>,
    asset_id: String,
    title: String,
    engine_version: String,
) -> Result<(), String> {
    let dir = crate::library::target_folder(&state, &asset_id, &title, &engine_version)?;
    if !dir.is_dir() {
        return Err(format!("{} hasn't been downloaded.", dir.display()));
    }
    reveal(&dir)
}
