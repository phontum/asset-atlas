//! What each file in a pack's manifest is, and how manifest paths map to Unreal package paths.
use crate::manifest::{AssetManifest, ManifestFile};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Kind {
    StaticMesh,
    SkeletalMesh,
    Material,
    MaterialInstance,
    MaterialFunction,
    Texture,
    Level,
    Blueprint,
    Animation,
    Audio,
    Effect,
    OtherAsset,
    NonAsset,
}

/// Asset-name prefixes from the common Unreal naming conventions, longest first where they overlap.
const PREFIXES: [(&str, Kind); 22] = [
    ("SM_", Kind::StaticMesh),
    ("S_", Kind::StaticMesh),
    ("SK_", Kind::SkeletalMesh),
    ("SKM_", Kind::SkeletalMesh),
    ("MI_", Kind::MaterialInstance),
    ("MIC_", Kind::MaterialInstance),
    ("MF_", Kind::MaterialFunction),
    ("MM_", Kind::Material),
    ("M_", Kind::Material),
    ("T_", Kind::Texture),
    ("TX_", Kind::Texture),
    ("BP_", Kind::Blueprint),
    ("ABP_", Kind::Animation),
    ("A_", Kind::Animation),
    ("AS_", Kind::Animation),
    ("AM_", Kind::Animation),
    ("SC_", Kind::Audio),
    ("SW_", Kind::Audio),
    ("NS_", Kind::Effect),
    ("NE_", Kind::Effect),
    ("P_", Kind::Effect),
    ("PS_", Kind::Effect),
];

/// Folder names that hint at the kind when the file name has no known prefix.
const FOLDERS: [(&str, Kind); 7] = [
    ("meshes", Kind::StaticMesh),
    ("materials", Kind::Material),
    ("textures", Kind::Texture),
    ("blueprints", Kind::Blueprint),
    ("animations", Kind::Animation),
    ("audio", Kind::Audio),
    ("sounds", Kind::Audio),
];

/// Classifies a manifest path by extension, name prefix, then folder. A guess: the package's real
/// class is only known once its header is read (see [`crate::pack::header`]).
pub fn classify(path: &str) -> Kind {
    let p = path.replace('\\', "/");
    let lower = p.to_ascii_lowercase();
    if lower.ends_with(".umap") {
        return Kind::Level;
    }
    if !lower.ends_with(".uasset") {
        return Kind::NonAsset;
    }
    let stem = p.rsplit('/').next().unwrap_or(&p);
    let upper = stem.to_ascii_uppercase();
    // Longest matching prefix wins, so "SKM_" beats "S_" and "MIC_" beats "M_".
    if let Some((_, k)) = PREFIXES
        .iter()
        .filter(|(pre, _)| upper.starts_with(pre))
        .max_by_key(|(pre, _)| pre.len())
    {
        // "S_" is also used for sounds: trust an audio folder or a "_Cue" name over it.
        let audio = upper.trim_end_matches(".UASSET").ends_with("_CUE")
            || lower
                .split('/')
                .any(|seg| matches!(seg, "audio" | "sound" | "sounds" | "sfx"));
        if *k == Kind::StaticMesh && upper.starts_with("S_") && audio {
            return Kind::Audio;
        }
        return *k;
    }
    for seg in lower.split('/').rev().skip(1) {
        if let Some((_, k)) = FOLDERS.iter().find(|(f, _)| *f == seg) {
            return *k;
        }
    }
    Kind::OtherAsset
}

/// The Unreal package path for a manifest file, e.g. `Proj/Content/Props/SM_A.uasset` ->
/// `/Game/Props/SM_A`, and `Proj/Plugins/Foo/Content/X.uasset` -> `/Foo/X`.
pub fn package_path(path: &str) -> Option<String> {
    let p = path.replace('\\', "/");
    let (no_ext, _) = p.rsplit_once('.')?;
    let segs: Vec<&str> = no_ext.split('/').collect();
    let content = segs
        .iter()
        .position(|s| s.eq_ignore_ascii_case("Content"))?;
    let rest = segs.get(content + 1..).filter(|r| !r.is_empty())?.join("/");
    let mount = match content {
        c if c >= 2 && segs[c - 2].eq_ignore_ascii_case("Plugins") => segs[c - 1],
        _ => "Game",
    };
    Some(format!("/{mount}/{rest}"))
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PackFile {
    pub path: String,
    pub package: Option<String>,
    pub kind: Kind,
    pub size: u64,
}

/// Every file in a manifest, classified, plus a lookup from package path to manifest path.
#[derive(Debug, Clone, Default)]
pub struct PackIndex {
    pub files: Vec<PackFile>,
    by_package: HashMap<String, usize>,
}

impl PackIndex {
    pub fn new(m: &AssetManifest) -> Self {
        let mut idx = PackIndex::default();
        for f in &m.files {
            idx.push(f);
        }
        idx
    }

    fn push(&mut self, f: &ManifestFile) {
        let package = package_path(&f.path).filter(|_| {
            let l = f.path.to_ascii_lowercase();
            l.ends_with(".uasset") || l.ends_with(".umap")
        });
        if let Some(p) = &package {
            self.by_package
                .insert(p.to_ascii_lowercase(), self.files.len());
        }
        self.files.push(PackFile {
            path: f.path.clone(),
            package,
            kind: classify(&f.path),
            size: f.size,
        });
    }

    /// The manifest file holding `package` (case-insensitive, as Unreal treats package names).
    pub fn file_for_package(&self, package: &str) -> Option<&PackFile> {
        self.by_package
            .get(&package.to_ascii_lowercase())
            .map(|&i| &self.files[i])
    }

    /// Files whose path contains every word of `query` (case-insensitive), optionally of one kind.
    pub fn search(&self, query: &str, kind: Option<Kind>) -> Vec<&PackFile> {
        let words: Vec<String> = query
            .split_whitespace()
            .map(|w| w.to_ascii_lowercase())
            .collect();
        self.files
            .iter()
            .filter(|f| kind.is_none_or(|k| f.kind == k))
            .filter(|f| {
                let p = f.path.to_ascii_lowercase();
                words.iter().all(|w| p.contains(w.as_str()))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn s_prefix_sounds_are_audio() {
        assert_eq!(
            classify("P/Content/Audio/Car/S_Horn_01a_Cue.uasset"),
            Kind::Audio
        );
        assert_eq!(classify("P/Content/Props/S_Fence_Cue.uasset"), Kind::Audio);
        assert_eq!(classify("P/Content/Props/S_Fence.uasset"), Kind::StaticMesh);
        assert_eq!(
            classify("P/Content/Audio/SM_Speaker.uasset"),
            Kind::StaticMesh
        );
    }

    #[test]
    fn classifies_by_prefix_then_folder() {
        assert_eq!(
            classify("P/Content/Props/SM_Antenna.uasset"),
            Kind::StaticMesh
        );
        assert_eq!(classify("P/Content/X/SKM_Hero.uasset"), Kind::SkeletalMesh);
        assert_eq!(
            classify("P/Content/X/MIC_Wood.uasset"),
            Kind::MaterialInstance
        );
        assert_eq!(classify("P/Content/X/M_Master.uasset"), Kind::Material);
        assert_eq!(classify("P/Content/X/t_antenna_d.uasset"), Kind::Texture);
        assert_eq!(
            classify("P/Content/Textures/Antenna_N.uasset"),
            Kind::Texture
        );
        assert_eq!(classify("P/Content/Maps/Island.umap"), Kind::Level);
        assert_eq!(classify("P/Content/Misc/Thing.uasset"), Kind::OtherAsset);
        assert_eq!(classify("P/Config/DefaultEngine.ini"), Kind::NonAsset);
    }

    #[test]
    fn maps_manifest_paths_to_packages() {
        assert_eq!(
            package_path("CabinNorway/Content/Props/SM_A.uasset").as_deref(),
            Some("/Game/Props/SM_A")
        );
        assert_eq!(
            package_path("Content/T_X.uasset").as_deref(),
            Some("/Game/T_X")
        );
        assert_eq!(
            package_path("P/Plugins/Foo/Content/M/X.uasset").as_deref(),
            Some("/Foo/M/X")
        );
        assert_eq!(package_path("P/Config/Default.ini"), None);
        assert_eq!(package_path("P/Content/readme"), None);
    }

    #[test]
    fn index_lookup_and_search() {
        let m = AssetManifest {
            files: [
                "P/Content/Props/SM_Antenna.uasset",
                "P/Content/Tex/T_Antenna_D.uasset",
                "P/x.ini",
            ]
            .iter()
            .map(|p| ManifestFile {
                path: p.to_string(),
                sha1: String::new(),
                size: 1,
                parts: vec![],
            })
            .collect(),
            ..Default::default()
        };
        let idx = PackIndex::new(&m);
        assert_eq!(
            idx.file_for_package("/game/props/sm_antenna")
                .map(|f| f.path.as_str()),
            Some("P/Content/Props/SM_Antenna.uasset")
        );
        assert_eq!(idx.search("antenna", None).len(), 2);
        assert_eq!(idx.search("antenna", Some(Kind::Texture)).len(), 1);
        assert_eq!(idx.files[2].package, None);
    }
}
