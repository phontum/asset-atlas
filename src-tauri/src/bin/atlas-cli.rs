//! Headless driver for selective Fab downloads, used to prove the pipeline before the GUI uses it.
//! It shares the app's Epic session (system keychain) and data folder.
//!
//! ```text
//! atlas-cli login <authorizationCode | redirect JSON>
//! atlas-cli library [--refresh] [<search words>]
//! atlas-cli files <asset> [<search words>] [--kind texture|staticMesh|…]
//! atlas-cli deps  <asset> <package-or-path>… [--full [--soft]] [--thumbs]
//! atlas-cli fetch <asset> <package-or-path>… [--full [--soft]] [--out <folder>]
//! atlas-cli export-unity <asset> <mesh>… --project <Unity project> [--pipeline auto|hdrp|urp|builtin]
//! atlas-cli cache [--limit-mb <n>]
//! ```
//! `<asset>` is an asset id or words from the title that match exactly one library entry.
//! By default material graph internals are skipped (see `ResolveOpts::for_export`); `--full`
//! keeps everything Unreal would load.
use egs_api::api::types::fab_library::FabLibrary;
use fab_multi_downloader_lib::auth::{
    KeyringStore, SessionStore, extract_auth_code, persist_session, restore_session, slim_session,
};
use fab_multi_downloader_lib::chunkstore::{self, DiskChunkSource};
use fab_multi_downloader_lib::download::{
    ChunkCache, ChunkSource, HttpChunkSource, download_asset,
};
use fab_multi_downloader_lib::index::DownloadIndex;
use fab_multi_downloader_lib::library::{LibraryItem, newest_engine, to_library_items};
use fab_multi_downloader_lib::manifest::{AssetManifest, ManifestFile, fetch_manifest};
use fab_multi_downloader_lib::pack::{deps, header::ManifestHeaders, index::PackIndex, plan};
use fab_multi_downloader_lib::{convert, unity};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::Mutex;

type Res<T> = Result<T, String>;

struct Ctx {
    egs: Mutex<egs_api::EpicGames>,
    data: PathBuf,
}

fn mb(b: u64) -> String {
    format!("{:.2} MB", b as f64 / 1_000_000.0)
}

impl Ctx {
    fn new() -> Self {
        Ctx {
            egs: Mutex::new(egs_api::EpicGames::new()),
            data: fab_multi_downloader_lib::config::app_data_dir(),
        }
    }

    fn chunk_dir(&self) -> PathBuf {
        self.data.join("packcache").join("chunks")
    }

    /// Restores the saved Epic session, refreshing the access token.
    async fn session(&self) -> Res<String> {
        let mut egs = self.egs.lock().await;
        if !egs.is_logged_in() {
            let saved = KeyringStore
                .load()
                .and_then(|s| restore_session(&s))
                .ok_or("Not signed in. Sign in in the app, or run `atlas-cli login <code>`.")?;
            egs.set_user_details(saved);
            if !egs.login().await {
                return Err("The saved Epic session expired. Sign in again.".into());
            }
            persist_session(&KeyringStore, &slim_session(&egs.user_details()));
        }
        egs.user_details()
            .account_id
            .ok_or_else(|| "Epic session has no account id.".into())
    }

    async fn library(&self, refresh: bool) -> Res<Vec<LibraryItem>> {
        let cache = self.data.join("library.json");
        let cached: Option<FabLibrary> = std::fs::read_to_string(&cache)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok());
        let lib = match cached {
            Some(l) if !refresh => l,
            _ => {
                let account = self.session().await?;
                let lib = self
                    .egs
                    .lock()
                    .await
                    .try_fab_library_items(account)
                    .await
                    .map_err(|e| format!("Could not load the Fab library: {e}"))?;
                let _ =
                    fab_multi_downloader_lib::config::write_json(&self.data, "library.json", &lib);
                lib
            }
        };
        Ok(to_library_items(&lib, &[], &DownloadIndex::default()))
    }

    async fn find(&self, query: &str) -> Res<LibraryItem> {
        let items = self.library(false).await?;
        if let Some(i) = items.iter().find(|i| i.asset_id == query) {
            return Ok(i.clone());
        }
        let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
        let hits: Vec<&LibraryItem> = items
            .iter()
            .filter(|i| {
                let t = i.title.to_lowercase();
                words.iter().all(|w| t.contains(w))
            })
            .collect();
        match hits.as_slice() {
            [one] => Ok((*one).clone()),
            [] => Err(format!(
                "No library entry matches \"{query}\" (try `library --refresh`)."
            )),
            many => Err(format!(
                "\"{query}\" matches {} entries: {}",
                many.len(),
                many.iter()
                    .map(|i| i.title.as_str())
                    .collect::<Vec<_>>()
                    .join(" | ")
            )),
        }
    }

    async fn manifest(&self, item: &LibraryItem) -> Res<(String, AssetManifest)> {
        let (artifact, engine) = newest_engine(item).ok_or("This asset has no Unreal build.")?;
        self.session().await?;
        eprintln!(
            "{}: artifact {artifact} (UE {engine}), fetching manifest…",
            item.title
        );
        let m = fetch_manifest(&self.egs, &artifact, &item.namespace, &item.asset_id)
            .await
            .map_err(|e| e.to_string())?;
        Ok((artifact, m))
    }

    fn chunks(&self) -> Arc<DiskChunkSource> {
        Arc::new(DiskChunkSource::new(
            Arc::new(HttpChunkSource::new()),
            self.chunk_dir(),
        ))
    }
}

fn take_flag(args: &mut Vec<String>, flag: &str) -> bool {
    let before = args.len();
    args.retain(|a| a != flag);
    args.len() != before
}

fn take_opt(args: &mut Vec<String>, flag: &str) -> Option<String> {
    let i = args.iter().position(|a| a == flag)?;
    args.remove(i);
    (i < args.len()).then(|| args.remove(i))
}

fn resolve_opts(args: &mut Vec<String>) -> deps::ResolveOpts {
    let soft = take_flag(args, "--soft");
    if take_flag(args, "--full") {
        deps::ResolveOpts::full(soft)
    } else {
        deps::ResolveOpts {
            follow_soft: soft,
            ..deps::ResolveOpts::for_export()
        }
    }
}

async fn resolve(
    ctx: &Ctx,
    asset: &str,
    roots: &[String],
    opts: &deps::ResolveOpts,
) -> Res<(
    LibraryItem,
    String,
    AssetManifest,
    PackIndex,
    deps::DepClosure,
    Arc<DiskChunkSource>,
)> {
    let item = ctx.find(asset).await?;
    let (artifact, m) = ctx.manifest(&item).await?;
    let idx = PackIndex::new(&m);
    // Accept bare names ("SM_Antenna") as well as package and manifest paths.
    let mut full_roots = Vec::new();
    for r in roots {
        if r.starts_with('/') || r.contains('/') {
            full_roots.push(r.clone());
            continue;
        }
        let want = format!("/{}.uasset", r.to_lowercase());
        let hits: Vec<_> = idx
            .files
            .iter()
            .filter(|f| f.path.to_lowercase().ends_with(&want))
            .collect();
        match hits.as_slice() {
            [one] => full_roots.push(one.path.clone()),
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
    let src = ctx.chunks();
    let headers = ManifestHeaders::new(src.clone(), &m);
    let closure = deps::resolve(&m, &idx, &headers, &full_roots, opts)
        .await
        .map_err(|e| e.to_string())?;
    Ok((item, artifact, m, idx, closure, src))
}

fn print_closure(c: &deps::DepClosure, idx: &PackIndex) {
    println!("Packages needed ({}):", c.nodes.len());
    for n in c.nodes.values() {
        let size = idx
            .files
            .iter()
            .find(|f| f.path == n.path)
            .map(|f| f.size)
            .unwrap_or(0);
        let by: Vec<&str> = c
            .nodes
            .values()
            .filter(|o| o.deps.iter().any(|d| d == &n.package))
            .map(|o| o.package.rsplit('/').next().unwrap_or(&o.package))
            .collect();
        println!(
            "  {:>10}  {:<16} {}{}",
            mb(size),
            n.header
                .asset_classes
                .first()
                .map(String::as_str)
                .unwrap_or("?"),
            n.package,
            if by.is_empty() {
                String::new()
            } else {
                format!("  <- {}", by.join(", "))
            }
        );
    }
    if !c.external.is_empty() {
        println!("Referenced but not in the pack ({}):", c.external.len());
        for (p, by) in &c.external {
            if !p.starts_with("/Script/") {
                println!("  {p}  (from {})", by.join(", "));
            }
        }
    }
    if !c.skipped.is_empty() {
        println!(
            "Skipped material graph internals ({}; use --full to include):",
            c.skipped.len()
        );
        for (p, by) in &c.skipped {
            println!("  {p}  (from {})", by.join(", "));
        }
    }
    for (p, e) in &c.failed {
        println!("  ! could not read {p}: {e}");
    }
}

/// Adds the pack's `.uproject` and `Config/*.ini` (a few KB) so converters can read the engine
/// version and project settings instead of guessing them.
fn with_project_files(m: &AssetManifest, mut files: Vec<String>) -> Vec<String> {
    for f in &m.files {
        let lower = f.path.to_ascii_lowercase();
        let in_root = !lower.contains('/');
        let config = lower.starts_with("config/") || lower.contains("/config/");
        if (in_root && lower.ends_with(".uproject")) || (config && lower.ends_with(".ini")) {
            files.push(f.path.clone());
        }
    }
    files
}

fn print_plan(p: &plan::DownloadPlan, header_bytes: u64) {
    println!(
        "Selection: {} files, {} on disk; {} chunks, {} to download ({} already cached).",
        p.files.len(),
        mb(p.file_bytes),
        p.chunks,
        mb(p.download_bytes),
        mb(p.cached_bytes)
    );
    println!(
        "Whole pack: {} to download; selection is {:.3}% of it. Header reads used {}.",
        mb(p.pack_download_bytes),
        100.0 * (p.download_bytes + p.cached_bytes) as f64 / p.pack_download_bytes.max(1) as f64,
        mb(header_bytes)
    );
}

/// What a fetch staged: where, and from which pack and build.
struct Staged {
    item: LibraryItem,
    artifact: String,
    build: String,
    folder: PathBuf,
    closure: deps::DepClosure,
}

async fn fetch(
    ctx: &Ctx,
    asset: &str,
    roots: &[String],
    opts: &deps::ResolveOpts,
    out: Option<PathBuf>,
) -> Res<Staged> {
    let (item, artifact, m, idx, c, src) = resolve(ctx, asset, roots, opts).await?;
    print_closure(&c, &idx);
    let p = plan::plan(&m, &with_project_files(&m, c.files()), |g| src.contains(g));
    print_plan(&p, c.header_bytes());
    let build = m.build_version.replace(
        |ch: char| !ch.is_ascii_alphanumeric() && ch != '.' && ch != '-',
        "_",
    );
    let folder = out.unwrap_or_else(|| ctx.data.join("packcache").join(&artifact).join(&build));
    let files: Vec<&ManifestFile> = m
        .files
        .iter()
        .filter(|f| p.files.contains(&f.path))
        .collect();
    let sem = Arc::new(tokio::sync::Semaphore::new(
        fab_multi_downloader_lib::download::CHUNK_CONCURRENCY,
    ));
    let src_dyn: Arc<dyn ChunkSource> = src.clone();
    let cache = ChunkCache::new(src_dyn, sem, m.chunk_sha.clone(), &files);
    let before = chunkstore::usage(&ctx.chunk_dir());
    let started = std::time::Instant::now();
    let tok = tokio_util::sync::CancellationToken::new();
    download_asset(&cache, &folder, &files, &tok, &|_| {})
        .await
        .map_err(|e| e.to_string())?;
    let fetched = chunkstore::usage(&ctx.chunk_dir()).saturating_sub(before);
    println!(
        "Done in {:.1}s: {} files verified (SHA1) in {}; {} newly downloaded.",
        started.elapsed().as_secs_f64(),
        files.len(),
        folder.display(),
        mb(fetched)
    );
    Ok(Staged {
        item,
        artifact,
        build,
        folder,
        closure: c,
    })
}

/// Fetch (only what's missing), convert each root mesh, and export it into a Unity project.
async fn export_unity(
    ctx: &Ctx,
    asset: &str,
    roots: &[String],
    opts: &deps::ResolveOpts,
    project: PathBuf,
    pipeline: String,
) -> Res<()> {
    let converter = convert::converter_path().ok_or(
        "No converter found. Build it with `node tools/ue-convert/build.mjs` or set ATLAS_UE_CONVERT.",
    )?;
    let staged = fetch(ctx, asset, roots, opts, None).await?;
    let bridge = unity::install_bridge(&project)?;
    println!("Bridge package: {}", bridge.display());
    for r in roots {
        let name = r
            .rsplit('/')
            .next()
            .unwrap_or(r)
            .trim_end_matches(".uasset")
            .to_string();
        let package = staged
            .closure
            .nodes
            .keys()
            .find(|k| k.rsplit('/').next() == Some(name.as_str()))
            .cloned()
            .ok_or(format!("{name} is not in the fetched closure"))?;
        let out = ctx
            .data
            .join("packcache")
            .join(&staged.artifact)
            .join("converted")
            .join(&staged.build)
            .join(&name);
        let started = std::time::Instant::now();
        let failures = convert::run(&converter, &staged.folder, &package, &out)?;
        let mesh = convert::read_mesh(&out, &name)?;
        println!(
            "Converted {name} in {:.1}s: {} LOD(s), {} material slot(s).",
            started.elapsed().as_secs_f64(),
            mesh.lods.len(),
            mesh.slots.len()
        );
        for f in &failures {
            let short: String = f.chars().take(160).collect();
            println!("  converter: {short}");
        }
        let rep = unity::export(
            &mesh,
            &unity::ExportOpts {
                project: project.clone(),
                pipeline: pipeline.clone(),
                pack: staged.item.title.clone(),
                package,
                artifact: staged.artifact.clone(),
                build: staged.build.clone(),
            },
        )?;
        println!(
            "Exported {} files to {}",
            rep.files.len(),
            rep.dir.display()
        );
        for n in &rep.notes {
            println!("  note: {n}");
        }
    }
    println!(
        "Switch to the Unity Editor to import. The bridge builds the materials and prefab; \
         GLB import uses glTFast (com.unity.cloud.gltfast), which the bridge package depends on."
    );
    Ok(())
}

async fn run(mut args: Vec<String>) -> Res<()> {
    let ctx = Ctx::new();
    let cmd = if args.is_empty() {
        String::new()
    } else {
        args.remove(0)
    };
    match cmd.as_str() {
        "login" => {
            let raw = args.join(" ");
            let code =
                extract_auth_code(&raw).ok_or("That doesn't look like an authorization code.")?;
            let mut egs = ctx.egs.lock().await;
            match egs.try_auth_code(None, Some(code)).await {
                Ok(true) => {
                    let u = egs.user_details();
                    if let Some(w) = persist_session(&KeyringStore, &slim_session(&u)) {
                        eprintln!("{w}");
                    }
                    println!("Signed in as {}.", u.display_name.unwrap_or_default());
                    Ok(())
                }
                Ok(false) => {
                    Err("Epic rejected the code; codes expire quickly, get a new one.".into())
                }
                Err(e) => Err(format!("Login failed: {e}")),
            }
        }
        "library" => {
            let refresh = take_flag(&mut args, "--refresh");
            let words: Vec<String> = args.iter().map(|a| a.to_lowercase()).collect();
            for i in ctx.library(refresh).await? {
                let t = i.title.to_lowercase();
                if words.iter().all(|w| t.contains(w)) {
                    let vers: Vec<String> = i
                        .versions
                        .iter()
                        .map(|v| format!("{} [{}]", v.artifact_id, v.engine_versions.join(",")))
                        .collect();
                    println!(
                        "{}  {}  ns={}  {}",
                        i.asset_id,
                        i.title,
                        i.namespace,
                        vers.join("; ")
                    );
                }
            }
            Ok(())
        }
        "files" => {
            let kind = take_opt(&mut args, "--kind");
            let asset = args.first().ok_or("files <asset> [<words>]")?.clone();
            let item = ctx.find(&asset).await?;
            let (_, m) = ctx.manifest(&item).await?;
            let idx = PackIndex::new(&m);
            let kind = kind
                .map(|k| {
                    serde_json::from_value(serde_json::Value::String(k.clone()))
                        .map_err(|_| format!("Unknown kind {k}"))
                })
                .transpose()?;
            let hits = idx.search(&args[1..].join(" "), kind);
            for f in &hits {
                println!("{:>10}  {:<16?} {}", mb(f.size), f.kind, f.path);
            }
            println!(
                "{} of {} files; pack is {} on disk, {} to download.",
                hits.len(),
                idx.files.len(),
                mb(m.total_size()),
                mb(m.chunk_size.values().sum())
            );
            Ok(())
        }
        "deps" => {
            let opts = resolve_opts(&mut args);
            let thumbs = take_flag(&mut args, "--thumbs");
            let (asset, roots) = args.split_first().ok_or("deps <asset> <package>…")?;
            let (_, artifact, m, idx, c, src) = resolve(&ctx, asset, roots, &opts).await?;
            print_closure(&c, &idx);
            print_plan(
                &plan::plan(&m, &with_project_files(&m, c.files()), |g| src.contains(g)),
                c.header_bytes(),
            );
            if thumbs {
                let dir = ctx.data.join("packcache").join(&artifact).join("thumbs");
                std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
                for n in c.nodes.values() {
                    if let Some(t) = &n.header.thumbnail {
                        let name = n.package.trim_start_matches('/').replace('/', "_");
                        let p = dir.join(format!("{name}.{}", t.format));
                        std::fs::write(&p, &t.bytes).map_err(|e| e.to_string())?;
                        println!("thumbnail: {}", p.display());
                    }
                }
            }
            Ok(())
        }
        "fetch" => {
            let opts = resolve_opts(&mut args);
            let out = take_opt(&mut args, "--out");
            let (asset, roots) = args.split_first().ok_or("fetch <asset> <package>…")?;
            fetch(&ctx, asset, roots, &opts, out.map(PathBuf::from)).await?;
            Ok(())
        }
        "export-unity" => {
            let opts = resolve_opts(&mut args);
            let project = take_opt(&mut args, "--project").ok_or("export-unity needs --project <Unity project folder>")?;
            let pipeline = take_opt(&mut args, "--pipeline").unwrap_or_else(|| "auto".into());
            if !["auto", "hdrp", "urp", "builtin"].contains(&pipeline.as_str()) {
                return Err("--pipeline is auto, hdrp, urp or builtin".into());
            }
            let (asset, roots) = args
                .split_first()
                .ok_or("export-unity <asset> <mesh>… --project <folder>")?;
            export_unity(&ctx, asset, roots, &opts, PathBuf::from(project), pipeline).await
        }
        "cache" => {
            let dir = ctx.chunk_dir();
            if let Some(limit) = take_opt(&mut args, "--limit-mb") {
                let limit: u64 = limit.parse().map_err(|_| "--limit-mb takes a number")?;
                println!(
                    "Freed {}.",
                    mb(chunkstore::evict_to(&dir, limit * 1_000_000))
                );
            }
            println!(
                "Chunk cache: {} in {}",
                mb(chunkstore::usage(&dir)),
                dir.display()
            );
            Ok(())
        }
        _ => Err(
            "usage: atlas-cli login|library|files|deps|fetch|export-unity|cache … (see the source header)"
                .into(),
        ),
    }
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(e) = run(args).await {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}
