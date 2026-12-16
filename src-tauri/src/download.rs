//! Parallel chunk download engine: chunk fetch + verify, file assembly, resume and cancel.
use crate::error::AppError;
use crate::manifest::{ChunkRef, ManifestFile};
use futures::future::{BoxFuture, FutureExt, Shared};
use std::collections::HashMap;
use std::future::Future;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

pub const CHUNK_CONCURRENCY: usize = 16;
const CHUNK_RETRIES: u32 = 5;
const CHUNK_BACKOFF: Duration = Duration::from_secs(1);
const FILE_CONCURRENCY: usize = 4;
const PART_PREFETCH: usize = 8;

pub trait ChunkSource: Send + Sync {
    fn fetch<'a>(&'a self, url: &'a str) -> BoxFuture<'a, Result<Vec<u8>, AppError>>;
}

/// Downloads one chunk, parses it and checks its SHA1; retries on failure.
pub async fn get_chunk(
    src: &dyn ChunkSource,
    r: &ChunkRef,
    expected_sha: Option<&str>,
) -> Result<Vec<u8>, AppError> {
    let mut attempt = 0;
    loop {
        let res = match src.fetch(&r.url).await {
            Ok(buf) => parse_chunk(buf, &r.guid, expected_sha),
            Err(e) => Err(e),
        };
        match res {
            Ok(data) => return Ok(data),
            Err(e) if attempt < CHUNK_RETRIES => {
                log::warn!("chunk {} attempt {} failed: {e}", r.guid, attempt + 1);
                tokio::time::sleep(CHUNK_BACKOFF * 2u32.pow(attempt)).await;
                attempt += 1;
            }
            Err(e) => return Err(e),
        }
    }
}

/// Whether `buf` is a well-formed chunk whose data matches the SHA1 in its own header.
pub fn chunk_intact(buf: &[u8]) -> bool {
    parse_chunk(buf.to_vec(), "", None).is_ok()
}

fn parse_chunk(buf: Vec<u8>, guid: &str, expected_sha: Option<&str>) -> Result<Vec<u8>, AppError> {
    use sha1::{Digest, Sha1};
    let chunk = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        egs_api::api::types::chunk::Chunk::from_vec(buf)
    }))
    .ok()
    .flatten()
    .ok_or_else(|| AppError::HashMismatch(format!("chunk {guid} is corrupt")))?;
    let header_sha = chunk.sha_hash.as_ref().map(hex::encode);
    if let Some(want) = expected_sha.map(str::to_string).or(header_sha)
        && !hex::encode(Sha1::digest(&chunk.data)).eq_ignore_ascii_case(&want)
    {
        return Err(AppError::HashMismatch(format!("chunk {guid}")));
    }
    Ok(chunk.data)
}

type ChunkFuture = Shared<BoxFuture<'static, Result<Arc<Vec<u8>>, AppError>>>;

/// Per-asset cache: each chunk is fetched once and dropped after its last use.
pub struct ChunkCache {
    src: Arc<dyn ChunkSource>,
    sem: Arc<Semaphore>,
    chunk_sha: HashMap<String, String>,
    entries: Mutex<HashMap<String, ChunkFuture>>,
    refs: Mutex<HashMap<String, usize>>,
}

impl ChunkCache {
    pub fn new(
        src: Arc<dyn ChunkSource>,
        sem: Arc<Semaphore>,
        chunk_sha: HashMap<String, String>,
        files: &[&ManifestFile],
    ) -> Self {
        let mut refs = HashMap::new();
        for p in files.iter().flat_map(|f| &f.parts) {
            *refs.entry(p.guid.clone()).or_insert(0) += 1;
        }
        ChunkCache {
            src,
            sem,
            chunk_sha,
            entries: Mutex::new(HashMap::new()),
            refs: Mutex::new(refs),
        }
    }

    fn get(&self, part: &ChunkRef) -> ChunkFuture {
        let mut entries = self.entries.lock().unwrap();
        entries
            .entry(part.guid.clone())
            .or_insert_with(|| {
                let (src, sem, r) = (self.src.clone(), self.sem.clone(), part.clone());
                let expected = self.chunk_sha.get(&part.guid).cloned();
                async move {
                    let _permit = sem.acquire_owned().await.map_err(|_| AppError::Cancelled)?;
                    get_chunk(&*src, &r, expected.as_deref())
                        .await
                        .map(Arc::new)
                }
                .boxed()
                .shared()
            })
            .clone()
    }

    fn release(&self, guid: &str) {
        let mut refs = self.refs.lock().unwrap();
        if let Some(n) = refs.get_mut(guid) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                refs.remove(guid);
                self.entries.lock().unwrap().remove(guid);
            }
        }
    }
}

/// Joins a manifest path onto `root`, refusing absolute paths and `..` components.
pub fn safe_join(root: &Path, rel: &str) -> Result<std::path::PathBuf, AppError> {
    use std::path::Component;
    // Manifests may use either slash; treat both as separators on every OS.
    let rel_slash = rel.replace('\\', "/");
    let p = Path::new(&rel_slash);
    if p.components().all(|c| matches!(c, Component::Normal(_))) && !rel.is_empty() {
        Ok(p.components()
            .fold(root.to_path_buf(), |acc, c| acc.join(c)))
    } else {
        Err(AppError::Other(format!("Unsafe path in manifest: {rel}")))
    }
}

pub async fn download_file(
    cache: &ChunkCache,
    root: &Path,
    f: &ManifestFile,
    cancel: &CancellationToken,
    on_bytes: &(dyn Fn(Advance) + Send + Sync),
) -> Result<(), AppError> {
    use futures::StreamExt;
    use sha1::{Digest, Sha1};
    use tokio::io::AsyncWriteExt;

    let dest = safe_join(root, &f.path)?;
    let (r, fc) = (root.to_path_buf(), f.clone());
    let status = tokio::task::spawn_blocking(move || crate::verify::check_file(&r, &fc))
        .await
        .map_err(|e| AppError::Other(e.to_string()))?;
    if status == crate::verify::FileStatus::Ok {
        f.parts.iter().for_each(|p| cache.release(&p.guid));
        on_bytes(Advance::Skipped(f.size));
        return Ok(());
    }
    if let Some(parent) = dest.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let part_path = dest.with_file_name(format!(
        "{}.part",
        dest.file_name().unwrap().to_string_lossy()
    ));
    let mut out = tokio::fs::File::create(&part_path).await?;
    let mut hasher = Sha1::new();
    let mut queue: std::collections::VecDeque<&ChunkRef> = std::collections::VecDeque::new();
    let mut pending = futures::stream::FuturesOrdered::new();
    let mut upcoming = f.parts.iter();
    for p in upcoming.by_ref().take(PART_PREFETCH) {
        queue.push_back(p);
        pending.push_back(cache.get(p));
    }
    while let Some(p) = queue.pop_front() {
        let data = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(AppError::Cancelled),
            d = pending.next() => d.expect("one pending future per queued part")?,
        };
        if let Some(n) = upcoming.next() {
            queue.push_back(n);
            pending.push_back(cache.get(n));
        }
        let (start, end) = (p.offset as usize, (p.offset + p.size) as usize);
        let slice = data.get(start..end).ok_or_else(|| {
            AppError::HashMismatch(format!("chunk {} too short for {}", p.guid, f.path))
        })?;
        out.write_all(slice).await?;
        hasher.update(slice);
        on_bytes(Advance::Transferred(p.size));
        cache.release(&p.guid);
    }
    out.flush().await?;
    drop(out);
    if !hex::encode(hasher.finalize()).eq_ignore_ascii_case(&f.sha1) {
        let _ = tokio::fs::remove_file(&part_path).await;
        return Err(AppError::HashMismatch(f.path.clone()));
    }
    tokio::fs::rename(&part_path, &dest).await?;
    Ok(())
}

/// Downloads `files` into `folder`, keeping an incomplete-marker there until every file verified.
pub async fn download_asset(
    cache: &ChunkCache,
    folder: &Path,
    files: &[&ManifestFile],
    cancel: &CancellationToken,
    on_bytes: &(dyn Fn(Advance) + Send + Sync),
) -> Result<(), AppError> {
    use futures::StreamExt;
    let marker = folder.join(crate::vault::INCOMPLETE_MARKER);
    tokio::fs::create_dir_all(folder).await?;
    tokio::fs::write(
        &marker,
        b"Download in progress or interrupted (Asset Atlas).\n",
    )
    .await?;

    let child = cancel.child_token();
    let mut results = futures::stream::FuturesUnordered::new();
    let mut upcoming = files.iter();
    for f in upcoming.by_ref().take(FILE_CONCURRENCY) {
        results.push(download_file(cache, folder, f, &child, on_bytes));
    }
    let mut first_err = None;
    while let Some(r) = results.next().await {
        if let Err(e) = r
            && first_err.is_none()
        {
            child.cancel();
            first_err = Some(e);
        }
        if first_err.is_none()
            && let Some(f) = upcoming.next()
        {
            results.push(download_file(cache, folder, f, &child, on_bytes));
        }
    }
    drop(results);
    if cancel.is_cancelled() {
        return Err(AppError::Cancelled);
    }
    if let Some(e) = first_err {
        return Err(e);
    }
    tokio::fs::remove_file(&marker).await?;
    Ok(())
}

/// Limits how many assets download at once; jobs can be cancelled while queued or running.
type PanicHook = Arc<dyn Fn(&str) + Send + Sync>;

pub struct DownloadManager {
    rt: tokio::runtime::Handle,
    on_panic: Arc<Mutex<Option<PanicHook>>>,
    sem: Arc<Semaphore>,
    max: Mutex<usize>,
    /// Slots still to remove after lowering the limit (taken back as running jobs finish).
    debt: Arc<std::sync::atomic::AtomicUsize>,
    jobs: Arc<Mutex<HashMap<String, CancellationToken>>>,
}

impl DownloadManager {
    /// `rt` is where jobs run, so callers don't need to be inside a runtime (sync Tauri commands aren't).
    pub fn new(max: usize, rt: tokio::runtime::Handle) -> Self {
        DownloadManager {
            rt,
            on_panic: Arc::new(Mutex::new(None)),
            sem: Arc::new(Semaphore::new(max)),
            max: Mutex::new(max),
            debt: Default::default(),
            jobs: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Returns false if a job for this asset is already queued/running.
    /// A job cancelled while queued still runs (without a slot) so it can report "cancelled".
    pub fn spawn<F, Fut>(&self, asset_id: &str, job: F) -> bool
    where
        F: FnOnce(CancellationToken) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let tok = CancellationToken::new();
        {
            let mut jobs = self.jobs.lock().unwrap();
            if jobs.contains_key(asset_id) {
                return false;
            }
            jobs.insert(asset_id.to_string(), tok.clone());
        }
        let (sem, jobs, id) = (self.sem.clone(), self.jobs.clone(), asset_id.to_string());
        let on_panic = self.on_panic.clone();
        let debt = self.debt.clone();
        self.rt.spawn(async move {
            let permit = tokio::select! {
                p = sem.acquire_owned() => p.ok(),
                _ = tok.cancelled() => None,
            };
            let panicked = std::panic::AssertUnwindSafe(job(tok))
                .catch_unwind()
                .await
                .is_err();
            jobs.lock().unwrap().remove(&id);
            if let Some(p) = permit {
                use std::sync::atomic::Ordering::SeqCst;
                if debt
                    .try_update(SeqCst, SeqCst, |d| d.checked_sub(1))
                    .is_ok()
                {
                    p.forget(); // limit was lowered: this slot goes away
                }
            }
            if panicked {
                log::error!("job {id} panicked");
                let hook = on_panic.lock().unwrap().clone();
                if let Some(h) = hook {
                    h(&id);
                }
            }
        });
        true
    }

    /// Called with the job id when a job panics (so the UI can show it as failed).
    pub fn set_on_panic(&self, f: impl Fn(&str) + Send + Sync + 'static) {
        *self.on_panic.lock().unwrap() = Some(Arc::new(f));
    }

    pub fn cancel(&self, asset_id: &str) {
        if let Some(t) = self.jobs.lock().unwrap().get(asset_id) {
            t.cancel();
        }
    }

    pub fn set_max(&self, n: usize) {
        let n = n.clamp(1, 8);
        let mut max = self.max.lock().unwrap();
        use std::sync::atomic::Ordering::SeqCst;
        if n > *max {
            // Cancel outstanding debt first, then add real slots.
            let mut add = n - *max;
            let _ = self.debt.try_update(SeqCst, SeqCst, |d| {
                let paid = d.min(n - *max);
                add = n - *max - paid;
                Some(d - paid)
            });
            self.sem.add_permits(add);
        } else if n < *max {
            // Free slots vanish now; busy ones are taken back as their jobs finish,
            // before any queued job can grab them.
            let k = *max - n;
            let removed = self.sem.forget_permits(k);
            self.debt.fetch_add(k - removed, SeqCst);
        }
        *max = n;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha1::{Digest, Sha1};
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn chunk_bytes(data: &[u8]) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&2986228386u32.to_le_bytes());
        b.extend_from_slice(&1u32.to_le_bytes());
        b.extend_from_slice(&41u32.to_le_bytes());
        b.extend_from_slice(&(data.len() as u32).to_le_bytes());
        for _ in 0..4 {
            b.extend_from_slice(&0u32.to_le_bytes());
        }
        b.extend_from_slice(&7u64.to_le_bytes());
        b.push(0);
        b.extend_from_slice(data);
        b
    }

    fn sha(d: &[u8]) -> String {
        hex::encode(Sha1::digest(d))
    }

    struct Fake {
        chunks: HashMap<String, Vec<u8>>,
        calls: AtomicUsize,
        cancel_on_call: Option<(usize, CancellationToken)>,
    }

    impl ChunkSource for Fake {
        fn fetch<'a>(&'a self, url: &'a str) -> BoxFuture<'a, Result<Vec<u8>, AppError>> {
            async move {
                let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
                if let Some((at, tok)) = &self.cancel_on_call
                    && n >= *at
                {
                    tok.cancel();
                    tokio::time::sleep(Duration::from_secs(3600)).await;
                }
                self.chunks
                    .get(url)
                    .cloned()
                    .ok_or(AppError::Network("404".into()))
            }
            .boxed()
        }
    }

    /// File "Content/x.bin" = c1[2..6] + c2[0..3]; c1 also used again by "Content/y.bin" = c1[0..2].
    fn fixture() -> (Fake, Vec<ManifestFile>, HashMap<String, String>, Vec<u8>) {
        let c1 = b"ABCDEFGH".to_vec();
        let c2 = b"xyz!".to_vec();
        let content = [&c1[2..6], &c2[0..3]].concat();
        let part = |g: &str, o, s| ChunkRef {
            guid: g.into(),
            url: format!("u/{g}"),
            offset: o,
            size: s,
        };
        let files = vec![
            ManifestFile {
                path: "Content/x.bin".into(),
                sha1: sha(&content),
                size: 7,
                parts: vec![part("G1", 2, 4), part("G2", 0, 3)],
            },
            ManifestFile {
                path: "Content/y.bin".into(),
                sha1: sha(b"AB"),
                size: 2,
                parts: vec![part("G1", 0, 2)],
            },
        ];
        let shas = HashMap::from([("G1".to_string(), sha(&c1)), ("G2".to_string(), sha(&c2))]);
        let fake = Fake {
            chunks: HashMap::from([
                ("u/G1".to_string(), chunk_bytes(&c1)),
                ("u/G2".to_string(), chunk_bytes(&c2)),
            ]),
            calls: AtomicUsize::new(0),
            cancel_on_call: None,
        };
        (fake, files, shas, content)
    }

    fn cache(
        fake: Fake,
        files: &[ManifestFile],
        shas: HashMap<String, String>,
    ) -> (ChunkCache, Arc<Fake>) {
        let fake = Arc::new(fake);
        let refs: Vec<&ManifestFile> = files.iter().collect();
        (
            ChunkCache::new(
                fake.clone(),
                Arc::new(Semaphore::new(CHUNK_CONCURRENCY)),
                shas,
                &refs,
            ),
            fake,
        )
    }

    #[tokio::test]
    async fn assembles_file_from_offsets() {
        let (fake, files, shas, content) = fixture();
        let (c, fake) = cache(fake, &files, shas);
        let d = tempfile::tempdir().unwrap();
        let bytes = AtomicUsize::new(0);
        let tok = CancellationToken::new();
        let on = |a: Advance| {
            let (Advance::Transferred(n) | Advance::Skipped(n)) = a;
            bytes.fetch_add(n as usize, Ordering::SeqCst);
        };
        download_file(&c, d.path(), &files[0], &tok, &on)
            .await
            .unwrap();
        download_file(&c, d.path(), &files[1], &tok, &on)
            .await
            .unwrap();
        assert_eq!(
            std::fs::read(d.path().join("Content/x.bin")).unwrap(),
            content
        );
        assert_eq!(
            std::fs::read(d.path().join("Content/y.bin")).unwrap(),
            b"AB"
        );
        assert!(!d.path().join("Content/x.bin.part").exists());
        assert_eq!(bytes.load(Ordering::SeqCst), 9);
        assert_eq!(
            fake.calls.load(Ordering::SeqCst),
            2,
            "shared chunk fetched once"
        );
        assert!(
            c.entries.lock().unwrap().is_empty(),
            "cache released after last use"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn bad_chunk_retried_then_fails() {
        let (mut fake, files, shas, _) = fixture();
        fake.chunks.insert("u/G1".into(), chunk_bytes(b"corrupt!"));
        let (c, fake) = cache(fake, &files, shas);
        let d = tempfile::tempdir().unwrap();
        let r = download_file(&c, d.path(), &files[1], &CancellationToken::new(), &|_| {}).await;
        assert!(matches!(r, Err(AppError::HashMismatch(_))), "{r:?}");
        assert_eq!(fake.calls.load(Ordering::SeqCst), 6);
        assert!(!d.path().join("Content/y.bin").exists());
    }

    #[tokio::test]
    async fn resume_skips_good_files() {
        let (fake, files, shas, content) = fixture();
        let (c, fake) = cache(fake, &files, shas);
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("Content")).unwrap();
        std::fs::write(d.path().join("Content/x.bin"), &content).unwrap();
        let bytes = AtomicUsize::new(0);
        let on = |a: Advance| {
            let (Advance::Transferred(n) | Advance::Skipped(n)) = a;
            bytes.fetch_add(n as usize, Ordering::SeqCst);
        };
        download_file(&c, d.path(), &files[0], &CancellationToken::new(), &on)
            .await
            .unwrap();
        assert_eq!(fake.calls.load(Ordering::SeqCst), 0);
        assert_eq!(bytes.load(Ordering::SeqCst), 7);
    }

    #[tokio::test]
    async fn cancel_leaves_only_part_files() {
        let (mut fake, files, shas, _) = fixture();
        let tok = CancellationToken::new();
        fake.cancel_on_call = Some((2, tok.clone()));
        let (c, _) = cache(fake, &files, shas);
        let d = tempfile::tempdir().unwrap();
        let r = download_file(&c, d.path(), &files[0], &tok, &|_| {}).await;
        assert_eq!(r, Err(AppError::Cancelled));
        assert!(!d.path().join("Content/x.bin").exists());
    }

    #[test]
    fn rejects_path_traversal() {
        let root = Path::new("C:/v/T UE_5.7");
        assert!(safe_join(root, "Content/a.uasset").is_ok());
        assert!(safe_join(root, "../evil.dll").is_err());
        assert!(safe_join(root, "Content/../../evil").is_err());
        let abs = if cfg!(windows) {
            "C:/Windows/evil"
        } else {
            "/etc/evil"
        };
        assert!(safe_join(root, abs).is_err());
    }

    #[test]
    fn safe_join_treats_backslash_as_separator() {
        let root = Path::new("v/T UE_5.7");
        assert_eq!(
            safe_join(root, "Content\\Sub\\a.uasset").unwrap(),
            root.join("Content").join("Sub").join("a.uasset")
        );
        assert!(safe_join(root, "..\\evil").is_err());
        assert!(safe_join(root, "Content\\..\\..\\evil").is_err());
    }

    #[tokio::test]
    async fn asset_marker_removed_only_on_success() {
        let (fake, files, shas, _) = fixture();
        let (c, _) = cache(fake, &files, shas);
        let d = tempfile::tempdir().unwrap();
        let folder = d.path().join("T UE_5.7");
        let refs: Vec<&ManifestFile> = files.iter().collect();
        download_asset(&c, &folder, &refs, &CancellationToken::new(), &|_| {})
            .await
            .unwrap();
        assert!(!folder.join(crate::vault::INCOMPLETE_MARKER).exists());
        assert!(folder.join("Content/x.bin").exists());
    }

    #[tokio::test(start_paused = true)]
    async fn asset_marker_kept_on_failure() {
        let (mut fake, files, shas, _) = fixture();
        fake.chunks.remove("u/G2");
        let (c, _) = cache(fake, &files, shas);
        let d = tempfile::tempdir().unwrap();
        let folder = d.path().join("T UE_5.7");
        let refs: Vec<&ManifestFile> = files.iter().collect();
        assert!(
            download_asset(&c, &folder, &refs, &CancellationToken::new(), &|_| {})
                .await
                .is_err()
        );
        assert!(folder.join(crate::vault::INCOMPLETE_MARKER).exists());
    }

    #[test]
    fn spawn_works_outside_runtime_context() {
        // Sync Tauri commands run on the UI thread with no Tokio context entered.
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let m = DownloadManager::new(1, rt.handle().clone());
        let (tx, rx) = std::sync::mpsc::channel();
        assert!(m.spawn("a", move |_t| async move {
            tx.send(()).unwrap();
        }));
        m.set_max(2);
        rx.recv_timeout(Duration::from_secs(5)).unwrap();
    }

    #[tokio::test]
    async fn lowering_max_applies_before_queued_jobs_start() {
        let m = DownloadManager::new(2, tokio::runtime::Handle::current());
        let started = Arc::new(Mutex::new(Vec::<&'static str>::new()));
        let mut gates = Vec::new();
        for id in ["a", "b", "c"] {
            let (tx, rx) = tokio::sync::oneshot::channel::<()>();
            gates.push(tx);
            let st = started.clone();
            assert!(m.spawn(id, move |_t| async move {
                st.lock().unwrap().push(id);
                let _ = rx.await;
            }));
        }
        let settle = || async {
            for _ in 0..20 {
                tokio::task::yield_now().await;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        settle().await;
        assert_eq!(*started.lock().unwrap(), vec!["a", "b"]);
        m.set_max(1);
        let mut gates = gates.into_iter();
        gates.next().unwrap().send(()).unwrap(); // a finishes, b still running
        settle().await;
        assert_eq!(
            started.lock().unwrap().len(),
            2,
            "c must wait: b already uses the single slot"
        );
        gates.next().unwrap().send(()).unwrap(); // b finishes
        settle().await;
        assert_eq!(*started.lock().unwrap(), vec!["a", "b", "c"]);
    }

    #[tokio::test(start_paused = true)]
    async fn respects_asset_concurrency() {
        let m = DownloadManager::new(2, tokio::runtime::Handle::current());
        let cur = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let done = Arc::new(AtomicUsize::new(0));
        for i in 0..4 {
            let (cur, peak, done) = (cur.clone(), peak.clone(), done.clone());
            assert!(m.spawn(&format!("a{i}"), move |_tok| async move {
                let now = cur.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(now, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_secs(1)).await;
                cur.fetch_sub(1, Ordering::SeqCst);
                done.fetch_add(1, Ordering::SeqCst);
            }));
        }
        assert!(!m.spawn("a0", |_t| async {}), "duplicate job rejected");
        tokio::time::sleep(Duration::from_secs(10)).await;
        assert_eq!(done.load(Ordering::SeqCst), 4);
        assert_eq!(peak.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn asset_locks_are_pruned_when_unused() {
        let l = AssetLocks::default();
        {
            let _a = l.lock("x").await;
            assert_eq!(l.len(), 1);
        }
        assert_eq!(l.len(), 0, "pruned after release");
        let a = l.lock("x").await;
        let waiter = l.lock("x");
        tokio::pin!(waiter);
        assert!(
            futures::poll!(waiter.as_mut()).is_pending(),
            "second job waits"
        );
        drop(a);
        let b = waiter.await;
        assert_eq!(l.len(), 1, "kept while held");
        drop(b);
        assert_eq!(l.len(), 0);
    }

    #[test]
    fn meter_speed_ignores_skipped_bytes() {
        let t0 = Instant::now();
        let mut m = Meter::new(t0);
        // resume: 1 GB already on disk, reported instantly but not as speed
        assert_eq!(m.advance(Advance::Skipped(1 << 30), t0), None);
        let r = m.advance(Advance::Transferred(1 << 20), t0 + Duration::from_secs(1));
        assert_eq!(r, Some(((1 << 30) + (1 << 20), 1 << 20)));
        // throttled: under 250 ms since last report
        assert_eq!(
            m.advance(Advance::Transferred(10), t0 + Duration::from_millis(1100)),
            None
        );
    }

    #[tokio::test]
    async fn panicking_job_is_removed_and_reported() {
        let m = DownloadManager::new(1, tokio::runtime::Handle::current());
        let reported = Arc::new(AtomicUsize::new(0));
        let r = reported.clone();
        m.set_on_panic(move |id: &str| {
            assert_eq!(id, "boom");
            r.fetch_add(1, Ordering::SeqCst);
        });
        assert!(m.spawn("boom", |_t| async { panic!("job blew up") }));
        for _ in 0..50 {
            if reported.load(Ordering::SeqCst) == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(reported.load(Ordering::SeqCst), 1);
        assert!(m.spawn("boom", |_t| async {}), "id freed after panic");
    }

    #[tokio::test(start_paused = true)]
    async fn cancel_queued_job_never_runs() {
        let m = DownloadManager::new(1, tokio::runtime::Handle::current());
        let ran = Arc::new(AtomicUsize::new(0));
        m.spawn("busy", |_t| async {
            tokio::time::sleep(Duration::from_secs(5)).await
        });
        let r = ran.clone();
        m.spawn("queued", move |tok| async move {
            if !tok.is_cancelled() {
                r.fetch_add(1, Ordering::SeqCst);
            }
        });
        tokio::task::yield_now().await;
        m.cancel("queued");
        tokio::time::sleep(Duration::from_secs(10)).await;
        assert_eq!(ran.load(Ordering::SeqCst), 0);
    }
}

// ───────────────────────── HTTP + Tauri integration ─────────────────────────

use crate::state::AppState;
use serde::{Deserialize, Serialize};
use std::time::Instant;
use tauri::{AppHandle, Emitter, Manager};

pub struct HttpChunkSource {
    client: reqwest::Client,
}

impl HttpChunkSource {
    pub fn new() -> Self {
        let client = reqwest::Client::builder()
            .user_agent(
                "UELauncher/17.0.1-37584233+++Portal+Release-Live Windows/10.0.19041.1.256.64bit",
            )
            .timeout(Duration::from_secs(120))
            .build()
            .expect("http client");
        HttpChunkSource { client }
    }
}

impl Default for HttpChunkSource {
    fn default() -> Self {
        Self::new()
    }
}

impl ChunkSource for HttpChunkSource {
    fn fetch<'a>(&'a self, url: &'a str) -> BoxFuture<'a, Result<Vec<u8>, AppError>> {
        async move {
            let resp = self
                .client
                .get(url)
                .send()
                .await
                .map_err(|e| AppError::Network(e.to_string()))?;
            if !resp.status().is_success() {
                return Err(AppError::Network(format!(
                    "HTTP {} for chunk",
                    resp.status()
                )));
            }
            Ok(resp
                .bytes()
                .await
                .map_err(|e| AppError::Network(e.to_string()))?
                .to_vec())
        }
        .boxed()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadJob {
    pub asset_id: String,
    pub namespace: String,
    pub title: String,
    pub artifact_id: String,
    pub engine_version: String,
    pub only_files: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Progress<'a> {
    key: &'a str,
    kind: &'a str,
    target: Option<&'a str>,
    asset_id: &'a str,
    title: &'a str,
    engine_version: &'a str,
    state: &'a str,
    done_bytes: u64,
    total_bytes: u64,
    bytes_per_sec: u64,
    message: Option<String>,
}

/// Throttled byte-progress reporter (one event per 250 ms).
/// One async lock per asset, created on demand and dropped once no job holds or waits on it.
#[derive(Default)]
pub struct AssetLocks(Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>);

impl AssetLocks {
    /// Waits for the asset's lock; it's released (and pruned when unused) when the guard drops.
    pub async fn lock(&self, asset_id: &str) -> AssetGuard<'_> {
        let m = self
            .0
            .lock()
            .unwrap()
            .entry(asset_id.to_string())
            .or_default()
            .clone();
        AssetGuard {
            guard: Some(m.lock_owned().await),
            locks: self,
            id: asset_id.to_string(),
        }
    }
    /// Number of assets with a live lock (for tests).
    #[cfg(test)]
    fn len(&self) -> usize {
        self.0.lock().unwrap().len()
    }
}

pub struct AssetGuard<'a> {
    guard: Option<tokio::sync::OwnedMutexGuard<()>>,
    locks: &'a AssetLocks,
    id: String,
}

impl Drop for AssetGuard<'_> {
    fn drop(&mut self) {
        self.guard.take();
        let mut map = self.locks.0.lock().unwrap();
        // Only the map's own reference left: nobody holds or waits on it.
        if map.get(&self.id).is_some_and(|m| Arc::strong_count(m) == 1) {
            map.remove(&self.id);
        }
    }
}

/// Bytes a job advanced by: fetched/written (counts toward speed) or already
/// present and skipped (counts toward progress only).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Advance {
    Transferred(u64),
    Skipped(u64),
}

/// Progress and speed bookkeeping, reporting at most every 250 ms.
pub struct Meter {
    done: u64,
    last_at: Instant,
    last_done: u64,
}

impl Meter {
    pub fn new(now: Instant) -> Self {
        Meter {
            done: 0,
            last_at: now,
            last_done: 0,
        }
    }
    /// Returns `(done, bytes_per_sec)` when it's time to report.
    pub fn advance(&mut self, a: Advance, now: Instant) -> Option<(u64, u64)> {
        match a {
            Advance::Transferred(n) => self.done += n,
            Advance::Skipped(n) => {
                self.done += n;
                self.last_done += n;
            }
        }
        let elapsed = now.saturating_duration_since(self.last_at);
        if elapsed < Duration::from_millis(250) {
            return None;
        }
        let speed = ((self.done - self.last_done) as f64 / elapsed.as_secs_f64()) as u64;
        self.last_at = now;
        self.last_done = self.done;
        Some((self.done, speed))
    }
}

pub struct Tracker {
    meter: Mutex<Meter>,
    total: u64,
}

impl Tracker {
    pub fn new(total: u64) -> Self {
        Tracker {
            meter: Mutex::new(Meter::new(Instant::now())),
            total,
        }
    }
    pub fn add(&self, app: &AppHandle, job: &JobInfo, state: &str, a: Advance) {
        let report = self.meter.lock().unwrap().advance(a, Instant::now());
        if let Some((done, speed)) = report {
            emit(app, job, state, done, self.total, speed, None);
        }
    }
}

/// Identifies a queue row: a plain download, or a copy into a project.
#[derive(Debug, Clone)]
pub struct JobInfo {
    pub key: String,
    pub kind: &'static str,
    pub target: Option<String>,
    pub asset_id: String,
    pub title: String,
    pub engine_version: String,
}

impl JobInfo {
    pub fn download(job: &DownloadJob) -> Self {
        JobInfo {
            key: job.asset_id.clone(),
            kind: "download",
            target: None,
            asset_id: job.asset_id.clone(),
            title: job.title.clone(),
            engine_version: job.engine_version.clone(),
        }
    }
    /// A free-library download; the queue key is `<library>:<id>:<size>`.
    pub fn free(key: &str, title: &str, size: &str) -> Self {
        JobInfo {
            key: key.to_string(),
            kind: "free",
            target: None,
            asset_id: key.to_string(),
            title: title.to_string(),
            engine_version: size.to_string(),
        }
    }
}

pub fn emit(
    app: &AppHandle,
    job: &JobInfo,
    state: &str,
    done: u64,
    total: u64,
    speed: u64,
    message: Option<String>,
) {
    let _ = app.emit(
        "download-progress",
        Progress {
            key: &job.key,
            kind: job.kind,
            target: job.target.as_deref(),
            asset_id: &job.asset_id,
            title: &job.title,
            engine_version: &job.engine_version,
            state,
            done_bytes: done,
            total_bytes: total,
            bytes_per_sec: speed,
            message,
        },
    );
}

async fn run_download(app: AppHandle, job: DownloadJob, tok: CancellationToken) {
    let info = JobInfo::download(&job);
    match ensure_downloaded(&app, &job, &info, &tok).await {
        Ok(_) => emit(&app, &info, "done", 0, 0, 0, None),
        Err(AppError::Cancelled) => emit(&app, &info, "cancelled", 0, 0, 0, None),
        Err(e) => emit(&app, &info, "failed", 0, 0, 0, Some(e.to_string())),
    }
}

/// Downloads (or resumes/repairs) `job` into the VaultCache and returns the asset folder.
/// Progress is reported on `info`'s queue row. Serialized per asset so two jobs never write
/// the same folder at once.
pub async fn ensure_downloaded(
    app: &AppHandle,
    job: &DownloadJob,
    info: &JobInfo,
    tok: &CancellationToken,
) -> Result<std::path::PathBuf, AppError> {
    if tok.is_cancelled() {
        return Err(AppError::Cancelled);
    }
    let state = app.state::<AppState>();
    let _asset_guard = tokio::select! {
        _ = tok.cancelled() => return Err(AppError::Cancelled),
        g = state.asset_locks.lock(&job.asset_id) => g,
    };
    let job_ref = info;
    emit(app, job_ref, "fetchingManifest", 0, 0, 0, None);
    let manifest = tokio::select! {
        _ = tok.cancelled() => return Err(AppError::Cancelled),
        m = async {
            {
                let mut egs = state.egs.lock().await;
                crate::auth::ensure_session(&state, &mut egs).await?;
            }
            crate::manifest::fetch_manifest(&state.egs, &job.artifact_id, &job.namespace, &job.asset_id).await
        } => m?,
    };
    let folder =
        crate::library::target_folder(&state, &job.asset_id, &job.title, &job.engine_version)
            .map_err(AppError::Other)?;
    let files: Vec<&ManifestFile> = manifest
        .files
        .iter()
        .filter(|f| {
            job.only_files
                .as_ref()
                .is_none_or(|only| only.contains(&f.path))
        })
        .collect();
    let total: u64 = files.iter().map(|f| f.size).sum();
    let cache = ChunkCache::new(
        state.chunk_src.clone(),
        state.chunk_sem.clone(),
        manifest.chunk_sha.clone(),
        &files,
    );
    let tracker = Tracker::new(total);
    let on_bytes = |a: Advance| tracker.add(app, job_ref, "downloading", a);
    emit(app, job_ref, "downloading", 0, total, 0, None);
    download_asset(&cache, &folder, &files, tok, &on_bytes).await?;
    {
        let _g = state.index_lock.lock().unwrap();
        let mut idx = crate::index::DownloadIndex::load(&state.data_dir);
        idx.insert(
            &job.asset_id,
            crate::index::IndexEntry {
                artifact_id: job.artifact_id.clone(),
                build_version: manifest.build_version.clone(),
                engine_version: job.engine_version.clone(),
                folder: folder
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default(),
            },
        );
        idx.save(&state.data_dir)?;
    }
    Ok(folder)
}

fn enqueue(app: &AppHandle, job: DownloadJob) -> bool {
    let state = app.state::<AppState>();
    let (h, j) = (app.clone(), job.clone());
    let accepted = state
        .downloads
        .spawn(&job.asset_id, move |tok| run_download(h, j, tok));
    if accepted {
        emit(app, &JobInfo::download(&job), "queued", 0, 0, 0, None);
    }
    accepted
}

#[tauri::command]
pub fn start_downloads(app: AppHandle, jobs: Vec<DownloadJob>) -> Vec<String> {
    jobs.into_iter()
        .filter(|j| !enqueue(&app, j.clone()))
        .map(|j| j.asset_id)
        .collect()
}

#[tauri::command]
/// Cancels a queue row by its key (asset id for downloads, `copy:…` for copies).
pub fn cancel_download(app: AppHandle, asset_id: String) {
    app.state::<AppState>().downloads.cancel(&asset_id);
}

#[tauri::command]
pub fn set_parallel(app: AppHandle, n: u8) -> Result<(), String> {
    let state = app.state::<AppState>();
    let n = n.clamp(1, 8);
    state.downloads.set_max(n as usize);
    let mut cfg = state.config.lock().unwrap();
    cfg.max_concurrent_assets = n;
    cfg.save(&state.data_dir).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn get_parallel(app: AppHandle) -> u8 {
    app.state::<AppState>()
        .config
        .lock()
        .unwrap()
        .max_concurrent_assets
}

#[tauri::command(async)]
pub fn repair_asset(
    app: AppHandle,
    asset_id: String,
    engine_version: String,
    files: Vec<String>,
) -> Result<(), String> {
    let state = app.state::<AppState>();
    let (item, artifact, _) = crate::verify::resolve_local(&state, &asset_id, &engine_version)?;
    let job = DownloadJob {
        asset_id,
        namespace: item.namespace,
        title: item.title,
        artifact_id: artifact,
        engine_version,
        only_files: Some(files),
    };
    if enqueue(&app, job) {
        Ok(())
    } else {
        Err("This asset is already downloading.".into())
    }
}
