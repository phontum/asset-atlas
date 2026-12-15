//! Reading an Unreal package's header (names, imports, exports, thumbnails) by downloading only the
//! chunks that hold the start of the file.
use crate::download::{ChunkSource, get_chunk};
use crate::error::AppError;
use crate::manifest::{AssetManifest, ManifestFile};
use futures::future::{BoxFuture, FutureExt};
use serde::Serialize;
use std::collections::{BTreeSet, HashMap};
use std::io::{Cursor, Read, Seek};
use std::sync::Arc;

/// First guess at how much of a package holds its header; grows when parsing needs more.
const FIRST_READ: u64 = 64 * 1024;

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Thumbnail {
    pub width: i32,
    pub height: i32,
    /// "png" or "jpg", from the image bytes' signature.
    pub format: String,
    #[serde(skip)]
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HeaderInfo {
    pub package_name: String,
    pub total_header_size: u64,
    /// Engine version that saved the package, e.g. "5.1.1".
    pub saved_by: String,
    /// Classes of the package's asset exports, e.g. ["StaticMesh"].
    pub asset_classes: Vec<String>,
    /// Packages imported (hard references), e.g. "/Game/Materials/MI_Antenna".
    pub imports: Vec<String>,
    /// Packages referenced softly (soft object paths, soft package references).
    pub soft_refs: Vec<String>,
    pub thumbnail: Option<Thumbnail>,
    /// Bytes of the file that had to be read to parse the header.
    pub bytes_read: u64,
}

/// Parses a package header from the start of a file. `Ok(None)` means more bytes are needed.
pub fn parse(bytes: &[u8], file_size: u64) -> Result<Option<HeaderInfo>, AppError> {
    let complete = bytes.len() as u64 >= file_size;
    let mut h = match uasset::AssetHeader::new(Cursor::new(bytes)) {
        Ok(h) => h,
        Err(_) if !complete => return Ok(None),
        Err(e) => {
            return Err(AppError::Other(format!(
                "Not a readable Unreal package: {e}"
            )));
        }
    };
    let total = u64::try_from(h.total_header_size).unwrap_or(0);
    if total > bytes.len() as u64 && !complete {
        return Ok(None);
    }
    let name =
        |r: &uasset::NameReference| h.resolve_name(r).map(|c| c.to_string()).unwrap_or_default();
    let imports: Vec<String> = h.package_import_iter().collect();
    let asset_classes = h
        .exports
        .iter()
        .filter(|e| e.is_asset)
        .filter_map(|e| match e.class() {
            uasset::ObjectReference::Import { import_index } => {
                h.imports.get(import_index).map(|i| name(&i.object_name))
            }
            _ => None,
        })
        .collect();
    let mut soft = BTreeSet::new();
    soft.extend(soft_package_refs(bytes, &h));
    // Soft object paths and string-valued references also live in the name table as "/Game/…".
    for n in &h.names {
        if let Some(p) = as_package_path(n) {
            soft.insert(p);
        }
    }
    for i in &imports {
        soft.remove(i);
    }
    soft.remove(&h.package_name);
    let saved_by = format!(
        "{}.{}.{}",
        h.engine_version.major, h.engine_version.minor, h.engine_version.patch
    );
    let thumbnail = read_thumbnail(&mut h, bytes);
    Ok(Some(HeaderInfo {
        package_name: h.package_name.clone(),
        total_header_size: total,
        saved_by,
        asset_classes,
        imports,
        soft_refs: soft.into_iter().collect(),
        thumbnail,
        bytes_read: bytes.len() as u64,
    }))
}

/// `"/Game/A/B.B"` or `"/Game/A/B"` -> `"/Game/A/B"`; `None` for script/engine-internal names.
fn as_package_path(name: &str) -> Option<String> {
    if !name.starts_with('/') || name.starts_with("/Script/") || name.contains(' ') {
        return None;
    }
    let pkg = name.split(['.', ':']).next()?;
    (pkg.matches('/').count() >= 2).then(|| pkg.to_string())
}

/// The `SoftPackageReferences` table: an array of FNames (name index, number).
fn soft_package_refs<R>(bytes: &[u8], h: &uasset::AssetHeader<R>) -> Vec<String> {
    let (count, offset) = (
        h.soft_package_references_count,
        h.soft_package_references_offset,
    );
    let (Ok(count), Ok(offset)) = (usize::try_from(count), usize::try_from(offset)) else {
        return vec![];
    };
    (0..count)
        .filter_map(|i| {
            let at = offset.checked_add(i * 8)?;
            let idx = u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?);
            h.names.get(idx as usize).and_then(|n| as_package_path(n))
        })
        .collect()
}

/// The first embedded editor thumbnail (FObjectThumbnail: width, height, size, image bytes).
fn read_thumbnail<R: Read + Seek>(
    h: &mut uasset::AssetHeader<R>,
    bytes: &[u8],
) -> Option<Thumbnail> {
    if h.thumbnail_table_offset <= 0 {
        return None;
    }
    let offset = h.thumbnail_iter().ok()?.next()?.ok()?.file_offset;
    let at = usize::try_from(offset).ok()?;
    let int = |o: usize| Some(i32::from_le_bytes(bytes.get(o..o + 4)?.try_into().ok()?));
    let (width, height, size) = (int(at)?, int(at + 4)?, int(at + 8)?);
    let data = bytes.get(at + 12..at + 12 + usize::try_from(size).ok()?)?;
    let format = match data {
        [0x89, b'P', b'N', b'G', ..] => "png",
        [0xFF, 0xD8, 0xFF, ..] => "jpg",
        _ => return None,
    };
    Some(Thumbnail {
        width,
        height: height.abs(),
        format: format.into(),
        bytes: data.to_vec(),
    })
}

/// Reads at least `want` bytes from the start of `f` (whole chunk parts, so possibly more).
pub async fn read_prefix(
    src: &dyn ChunkSource,
    chunk_sha: &HashMap<String, String>,
    f: &ManifestFile,
    want: u64,
) -> Result<Vec<u8>, AppError> {
    let mut out = Vec::new();
    for p in &f.parts {
        if out.len() as u64 >= want {
            break;
        }
        let data = get_chunk(src, p, chunk_sha.get(&p.guid).map(String::as_str)).await?;
        let (start, end) = (p.offset as usize, (p.offset + p.size) as usize);
        out.extend_from_slice(data.get(start..end).ok_or_else(|| {
            AppError::HashMismatch(format!("chunk {} too short for {}", p.guid, f.path))
        })?);
    }
    Ok(out)
}

/// Downloads as much of `f` as its header needs and parses it.
pub async fn fetch_header(
    src: &dyn ChunkSource,
    chunk_sha: &HashMap<String, String>,
    f: &ManifestFile,
) -> Result<HeaderInfo, AppError> {
    let mut want = FIRST_READ.min(f.size);
    loop {
        let bytes = read_prefix(src, chunk_sha, f, want).await?;
        if let Some(h) = parse(&bytes, f.size)? {
            return Ok(h);
        }
        // The header says how big it is once the summary parses; otherwise keep doubling.
        let needed = uasset::AssetHeader::new(Cursor::new(&bytes[..]))
            .ok()
            .and_then(|h| u64::try_from(h.total_header_size).ok())
            .unwrap_or(0);
        want = needed.max(want * 2).max(bytes.len() as u64 + 1).min(f.size);
    }
}

/// Where headers come from; a trait so dependency resolution can be tested without a network.
pub trait HeaderSource: Send + Sync {
    fn header<'a>(&'a self, f: &'a ManifestFile) -> BoxFuture<'a, Result<HeaderInfo, AppError>>;
}

/// Headers read from Fab's CDN through the manifest's chunk links.
pub struct ManifestHeaders {
    pub src: Arc<dyn ChunkSource>,
    pub chunk_sha: HashMap<String, String>,
}

impl ManifestHeaders {
    pub fn new(src: Arc<dyn ChunkSource>, m: &AssetManifest) -> Self {
        ManifestHeaders {
            src,
            chunk_sha: m.chunk_sha.clone(),
        }
    }
}

impl HeaderSource for ManifestHeaders {
    fn header<'a>(&'a self, f: &'a ManifestFile) -> BoxFuture<'a, Result<HeaderInfo, AppError>> {
        fetch_header(&*self.src, &self.chunk_sha, f).boxed()
    }
}

/// Parses the header of a file that is already fully on disk or in memory.
pub fn parse_file(bytes: &[u8]) -> Result<HeaderInfo, AppError> {
    parse(bytes, bytes.len() as u64)?
        .ok_or_else(|| AppError::Other("Package header is truncated.".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_paths_from_names() {
        assert_eq!(
            as_package_path("/Game/Props/MI_A.MI_A").as_deref(),
            Some("/Game/Props/MI_A")
        );
        assert_eq!(
            as_package_path("/Engine/BasicShapes/Cube").as_deref(),
            Some("/Engine/BasicShapes/Cube")
        );
        assert_eq!(as_package_path("/Script/Engine"), None);
        assert_eq!(as_package_path("/Game"), None);
        assert_eq!(as_package_path("StaticMesh"), None);
    }

    #[test]
    fn garbage_is_an_error_once_complete_and_needs_more_before() {
        let junk = vec![0u8; 16];
        assert_eq!(parse(&junk, 1000).unwrap(), None);
        assert!(parse(&junk, 16).is_err());
    }
}
