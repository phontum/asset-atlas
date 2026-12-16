//! A size-capped disk cache of downloaded chunks, so chunks fetched to read package headers are not
//! downloaded again for the full files, and browsing a pack twice is free.
use crate::download::ChunkSource;
use crate::error::AppError;
use futures::future::{BoxFuture, FutureExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub struct DiskChunkSource {
    inner: Arc<dyn ChunkSource>,
    dir: PathBuf,
    /// Checks a copy on disk before it's served (its own header SHA1); a bad copy is replaced.
    intact: fn(&[u8]) -> bool,
}

/// The chunk GUID in a chunk URL (`…/ChunksV4/03/000000000000ABCD_<GUID>.chunk?token`).
pub fn guid_of(url: &str) -> Option<&str> {
    let name = url.split('?').next()?.rsplit('/').next()?;
    let stem = name.strip_suffix(".chunk")?;
    let guid = stem.rsplit('_').next()?;
    (!guid.is_empty() && guid.chars().all(|c| c.is_ascii_hexdigit())).then_some(guid)
}

impl DiskChunkSource {
    pub fn new(inner: Arc<dyn ChunkSource>, dir: PathBuf) -> Self {
        Self::with_check(inner, dir, crate::download::chunk_intact)
    }

    /// Like `new`, with another integrity check (tests use plain bytes, not real chunks).
    pub fn with_check(
        inner: Arc<dyn ChunkSource>,
        dir: PathBuf,
        intact: fn(&[u8]) -> bool,
    ) -> Self {
        DiskChunkSource { inner, dir, intact }
    }

    fn path(&self, guid: &str) -> PathBuf {
        self.dir
            .join(format!("{}.chunk", guid.to_ascii_uppercase()))
    }

    pub fn contains(&self, guid: &str) -> bool {
        self.path(guid).is_file()
    }
}

impl ChunkSource for DiskChunkSource {
    fn fetch<'a>(&'a self, url: &'a str) -> BoxFuture<'a, Result<Vec<u8>, AppError>> {
        async move {
            let Some(guid) = guid_of(url) else {
                return self.inner.fetch(url).await;
            };
            let path = self.path(guid);
            if let Ok(buf) = tokio::fs::read(&path).await
                && (self.intact)(&buf)
            {
                // Touch, so eviction keeps recently used chunks.
                let _ = std::fs::File::options()
                    .append(true)
                    .open(&path)
                    .and_then(|f| f.set_modified(std::time::SystemTime::now()));
                return Ok(buf);
            }
            let buf = self.inner.fetch(url).await?;
            tokio::fs::create_dir_all(&self.dir).await?;
            let tmp = path.with_extension("tmp");
            tokio::fs::write(&tmp, &buf).await?;
            tokio::fs::rename(&tmp, &path).await?;
            Ok(buf)
        }
        .boxed()
    }
}

/// Total bytes of the files directly inside `dir`.
pub fn usage(dir: &Path) -> u64 {
    std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(Result::ok)
                .filter_map(|e| e.metadata().ok())
                .filter(|m| m.is_file())
                .map(|m| m.len())
                .sum()
        })
        .unwrap_or(0)
}

/// Deletes least recently used chunks until the store is at most `limit` bytes. Returns bytes freed.
pub fn evict_to(dir: &Path, limit: u64) -> u64 {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut files: Vec<(std::time::SystemTime, u64, PathBuf)> = rd
        .filter_map(Result::ok)
        .filter_map(|e| {
            let m = e.metadata().ok()?;
            m.is_file().then(|| {
                (
                    m.modified().unwrap_or(std::time::UNIX_EPOCH),
                    m.len(),
                    e.path(),
                )
            })
        })
        .collect();
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    files.sort_by_key(|f| f.0);
    let mut freed = 0;
    for (_, len, path) in files {
        if total <= limit {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total -= len;
            freed += len;
        }
    }
    freed
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Counting(AtomicUsize);
    impl ChunkSource for Counting {
        fn fetch<'a>(&'a self, url: &'a str) -> BoxFuture<'a, Result<Vec<u8>, AppError>> {
            self.0.fetch_add(1, Ordering::SeqCst);
            let body = url.as_bytes().to_vec();
            async move { Ok(body) }.boxed()
        }
    }

    const URL: &str = "https://cdn/ChunksV4/03/000000000000ABCD_0A1B2C3D.chunk?sig=x";

    #[test]
    fn extracts_guid() {
        assert_eq!(guid_of(URL), Some("0A1B2C3D"));
        assert_eq!(guid_of("https://cdn/x.png"), None);
    }

    /// In tests a "chunk" is intact unless it's the word "bad".
    fn intact(b: &[u8]) -> bool {
        b != b"bad"
    }

    #[tokio::test]
    async fn reuses_intact_copies_and_replaces_bad_ones() {
        let dir = tempfile::tempdir().unwrap();
        let net = Arc::new(Counting(AtomicUsize::new(0)));
        let a = DiskChunkSource::with_check(net.clone(), dir.path().into(), intact);
        a.fetch(URL).await.unwrap();
        assert!(a.contains("0a1b2c3d"));
        // Read again in the same session (header read, then the full download): from disk.
        assert_eq!(a.fetch(URL).await.unwrap(), URL.as_bytes());
        assert_eq!(a.fetch(URL).await.unwrap(), URL.as_bytes());
        assert_eq!(net.0.load(Ordering::SeqCst), 1, "served from disk");
        // A corrupt copy on disk is fetched again and replaced.
        std::fs::write(dir.path().join("0A1B2C3D.chunk"), b"bad").unwrap();
        assert_eq!(a.fetch(URL).await.unwrap(), URL.as_bytes());
        assert_eq!(net.0.load(Ordering::SeqCst), 2);
        assert_eq!(
            std::fs::read(dir.path().join("0A1B2C3D.chunk")).unwrap(),
            URL.as_bytes()
        );
    }

    #[test]
    fn real_check_rejects_garbage() {
        assert!(!crate::download::chunk_intact(b"not a chunk"));
    }

    #[test]
    fn evicts_oldest_first() {
        let dir = tempfile::tempdir().unwrap();
        for (i, name) in ["old", "mid", "new"].iter().enumerate() {
            let p = dir.path().join(format!("{name}.chunk"));
            std::fs::write(&p, vec![0u8; 10]).unwrap();
            let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1000 + i as u64);
            std::fs::File::options()
                .append(true)
                .open(&p)
                .unwrap()
                .set_modified(t)
                .unwrap();
        }
        assert_eq!(usage(dir.path()), 30);
        assert_eq!(evict_to(dir.path(), 15), 20);
        assert!(dir.path().join("new.chunk").exists());
        assert!(!dir.path().join("old.chunk").exists());
    }
}
