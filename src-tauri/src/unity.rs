//! Exports a converted mesh into a Unity project: meshes, post-processed textures, a manifest the
//! bridge package reads (`<Mesh>.atlas.json`), a license note, and the bridge package itself.
//! Unity builds the materials and prefab on import (see `unity-bridge/`).
use crate::convert::{ConvertedMesh, textures};
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The bridge package's files, embedded so the export needs nothing besides the app.
const BRIDGE: &[(&str, &str)] = &[
    (
        "package.json",
        include_str!("../../unity-bridge/package.json"),
    ),
    ("README.md", include_str!("../../unity-bridge/README.md")),
    (
        "Editor/AssetAtlas.Bridge.Editor.asmdef",
        include_str!("../../unity-bridge/Editor/AssetAtlas.Bridge.Editor.asmdef"),
    ),
    (
        "Editor/AtlasManifest.cs",
        include_str!("../../unity-bridge/Editor/AtlasManifest.cs"),
    ),
    (
        "Editor/AtlasPostprocessor.cs",
        include_str!("../../unity-bridge/Editor/AtlasPostprocessor.cs"),
    ),
    (
        "Editor/AtlasBuilder.cs",
        include_str!("../../unity-bridge/Editor/AtlasBuilder.cs"),
    ),
];
pub const BRIDGE_PACKAGE: &str = "com.assetatlas.bridge";

#[derive(Debug, Clone, Default)]
pub struct ExportOpts {
    /// The Unity project's root folder (holds `Assets` and `ProjectSettings`).
    pub project: PathBuf,
    /// `hdrp`, `urp`, `builtin` or `auto`.
    pub pipeline: String,
    pub pack: String,
    pub package: String,
    pub artifact: String,
    pub build: String,
    /// File format for the meshes.
    pub format: MeshFormat,
}

/// How meshes are written into the project.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum MeshFormat {
    /// As converted; Unity imports it with glTFast.
    #[default]
    Glb,
    /// Converted with the given glb2fbx tool; Unity imports it natively.
    Fbx { tool: PathBuf },
}

impl MeshFormat {
    pub fn ext(&self) -> &'static str {
        match self {
            MeshFormat::Glb => "glb",
            MeshFormat::Fbx { .. } => "fbx",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ExportReport {
    /// The export's folder inside the project.
    pub dir: PathBuf,
    pub files: Vec<PathBuf>,
    /// Things the user should know: textures left out, missing maps.
    pub notes: Vec<String>,
}

#[derive(Serialize)]
struct Manifest<'a> {
    format: &'static str,
    version: u32,
    name: &'a str,
    pipeline: &'a str,
    lods: Vec<String>,
    materials: Vec<ManifestMaterial>,
    textures: Vec<ManifestTexture>,
    source: Source<'a>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ManifestMaterial {
    name: String,
    base_color_map: String,
    normal_map: String,
    mask_map: String,
}

#[derive(Serialize)]
struct ManifestTexture {
    file: String,
    kind: &'static str,
}

#[derive(Serialize)]
struct Source<'a> {
    pack: &'a str,
    package: &'a str,
    artifact: &'a str,
    build: &'a str,
}

/// Folder-safe form of a pack title: `Norwegian Winter Island…` -> `NorwegianWinterIsland…`.
pub fn folder_name(s: &str) -> String {
    let out: String = s
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut c = w.chars();
            c.next()
                .map(|f| f.to_ascii_uppercase().to_string() + c.as_str())
                .unwrap_or_default()
        })
        .collect();
    if out.is_empty() { "Pack".into() } else { out }
}

fn is_unity_project(p: &Path) -> bool {
    p.join("Assets").is_dir() && p.join("ProjectSettings").is_dir()
}

/// Writes the bridge package into `Packages/` as an embedded package. Unity picks it up without a
/// `manifest.json` edit; its own dependency on glTFast is resolved by the Package Manager.
pub fn install_bridge(project: &Path) -> Result<PathBuf, String> {
    let dir = project.join("Packages").join(BRIDGE_PACKAGE);
    for (rel, text) in BRIDGE {
        let p = dir.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).map_err(|e| e.to_string())?;
        if std::fs::read_to_string(&p).ok().as_deref() != Some(*text) {
            std::fs::write(&p, text).map_err(|e| format!("{}: {e}", p.display()))?;
        }
    }
    Ok(dir)
}

pub fn export(mesh: &ConvertedMesh, o: &ExportOpts) -> Result<ExportReport, String> {
    if !is_unity_project(&o.project) {
        return Err(format!(
            "{} is not a Unity project (no Assets or ProjectSettings folder).",
            o.project.display()
        ));
    }
    let dir = o
        .project
        .join("Assets/AssetAtlas/Fab")
        .join(folder_name(&o.pack))
        .join(&mesh.name);
    let mut rep = ExportReport {
        dir: dir.clone(),
        ..Default::default()
    };
    for sub in ["Meshes", "Textures"] {
        std::fs::create_dir_all(dir.join(sub)).map_err(|e| e.to_string())?;
    }
    let copy = |src: &Path, rel: &str, rep: &mut ExportReport| -> Result<(), String> {
        let dst = dir.join(rel);
        std::fs::copy(src, &dst).map_err(|e| format!("{}: {e}", src.display()))?;
        rep.files.push(dst);
        Ok(())
    };

    let ext = o.format.ext();
    let mut lods = Vec::new();
    for (i, src) in mesh.lods.iter().enumerate() {
        let stem = if i == 0 {
            format!("Meshes/{}", mesh.name)
        } else {
            format!("Meshes/{}_LOD{i}", mesh.name)
        };
        // A re-export in the other format replaces the old mesh rather than importing both.
        for other in ["glb", "fbx"].into_iter().filter(|e| *e != ext) {
            let old = dir.join(format!("{stem}.{other}"));
            if old.exists() {
                std::fs::remove_file(&old).map_err(|e| e.to_string())?;
                let _ = std::fs::remove_file(dir.join(format!("{stem}.{other}.meta")));
            }
        }
        let rel = format!("{stem}.{ext}");
        match &o.format {
            MeshFormat::Glb => copy(src, &rel, &mut rep)?,
            MeshFormat::Fbx { tool } => {
                let dst = dir.join(&rel);
                crate::convert::glb_to_fbx(tool, src, &dst)?;
                rep.files.push(dst);
            }
        }
        lods.push(rel);
    }

    // Each source texture is processed once, however many slots use it.
    let mut done: BTreeMap<(PathBuf, &'static str), String> = BTreeMap::new();
    let mut texture_list = Vec::new();
    let mut process = |src: &Option<PathBuf>,
                       kind: &'static str,
                       rep: &mut ExportReport|
     -> Result<String, String> {
        let Some(src) = src else {
            return Ok(String::new());
        };
        if let Some(rel) = done.get(&(src.clone(), kind)) {
            return Ok(rel.clone());
        }
        let stem = src.file_stem().unwrap().to_string_lossy().into_owned();
        let rel = match kind {
            "mask" => format!("Textures/{stem}_MaskMap.png"),
            _ => format!("Textures/{stem}.png"),
        };
        let dst = dir.join(&rel);
        match kind {
            // Unreal normal maps are DirectX style; Unity expects OpenGL style (green up).
            "normal" => crate::normals::flip_green(src, &dst).map_err(|e| e.to_string())?,
            "mask" => textures::orm_to_mask_map(src, &dst)?,
            _ => {
                std::fs::copy(src, &dst).map_err(|e| e.to_string())?;
            }
        }
        rep.files.push(dst);
        texture_list.push(ManifestTexture {
            file: rel.clone(),
            kind,
        });
        done.insert((src.clone(), kind), rel.clone());
        Ok(rel)
    };

    let mut materials = Vec::new();
    for s in &mesh.slots {
        let m = ManifestMaterial {
            name: s.name.clone(),
            base_color_map: process(&s.base_color, "color", &mut rep)?,
            normal_map: process(&s.normal, "normal", &mut rep)?,
            mask_map: process(&s.orm, "mask", &mut rep)?,
        };
        for (what, v) in [
            ("base color", &m.base_color_map),
            ("normal map", &m.normal_map),
            ("ORM map", &m.mask_map),
        ] {
            if v.is_empty() {
                rep.notes
                    .push(format!("{}: no {what}; using a constant.", s.name));
            }
        }
        if !s.unused.is_empty() {
            rep.notes.push(format!(
                "{}: not used by a standard lit material: {}.",
                s.name,
                s.unused.join(", ")
            ));
        }
        materials.push(m);
    }

    let manifest = Manifest {
        format: "asset-atlas-unity",
        version: 1,
        name: &mesh.name,
        pipeline: &o.pipeline,
        lods,
        materials,
        textures: texture_list,
        source: Source {
            pack: &o.pack,
            package: &o.package,
            artifact: &o.artifact,
            build: &o.build,
        },
    };
    let mpath = dir.join(format!("{}.atlas.json", mesh.name));
    std::fs::write(
        &mpath,
        serde_json::to_string_pretty(&manifest).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    rep.files.push(mpath);

    let license = dir.join("LICENSE.txt");
    std::fs::write(
        &license,
        format!(
            "{name} comes from the Fab listing \"{pack}\" ({package}).\n\n\
             It was downloaded from your own Epic account library by Asset Atlas and converted\n\
             for Unity. It remains under the license you acquired it with on Fab (the Fab EULA\n\
             and the listing's license). Converting it grants no additional rights. Check that\n\
             license before shipping or redistributing it.\n",
            name = mesh.name,
            pack = o.pack,
            package = o.package
        ),
    )
    .map_err(|e| e.to_string())?;
    rep.files.push(license);
    Ok(rep)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::convert::Slot;
    use image::{ImageBuffer, Rgba};

    #[test]
    fn folder_names() {
        assert_eq!(
            folder_name("Norwegian Winter Island Village Megapack"),
            "NorwegianWinterIslandVillageMegapack"
        );
        assert_eq!(folder_name("a/b: c"), "ABC");
        assert_eq!(folder_name("!!"), "Pack");
    }

    #[test]
    fn exports_files_manifest_and_bridge() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("conv");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("SM_A.glb"), b"glb").unwrap();
        let px = |p: &Path, c: [u8; 4]| ImageBuffer::from_pixel(2, 2, Rgba(c)).save(p).unwrap();
        px(&src.join("T_D.png"), [10, 20, 30, 255]);
        px(&src.join("T_N.png"), [128, 100, 255, 255]);
        px(&src.join("T_ORM.png"), [200, 60, 255, 255]);
        let proj = tmp.path().join("Proj");
        for d in ["Assets", "ProjectSettings", "Packages"] {
            std::fs::create_dir_all(proj.join(d)).unwrap();
        }
        let mesh = ConvertedMesh {
            name: "SM_A".into(),
            lods: vec![src.join("SM_A.glb")],
            slots: vec![
                Slot {
                    name: "MI_A".into(),
                    base_color: Some(src.join("T_D.png")),
                    normal: Some(src.join("T_N.png")),
                    orm: Some(src.join("T_ORM.png")),
                    unused: vec!["T_Mask".into()],
                },
                Slot {
                    name: "MI_B".into(),
                    base_color: Some(src.join("T_D.png")),
                    ..Default::default()
                },
            ],
        };
        let o = ExportOpts {
            project: proj.clone(),
            pipeline: "hdrp".into(),
            pack: "My Pack".into(),
            package: "/Game/SM_A".into(),
            artifact: "Art".into(),
            build: "1".into(),
            ..Default::default()
        };
        let rep = export(&mesh, &o).unwrap();
        let dir = proj.join("Assets/AssetAtlas/Fab/MyPack/SM_A");
        assert_eq!(rep.dir, dir);
        assert!(dir.join("Meshes/SM_A.glb").exists());
        assert!(dir.join("LICENSE.txt").exists());
        // Shared base color is written once.
        assert_eq!(
            rep.files.iter().filter(|f| f.ends_with("T_D.png")).count(),
            1
        );
        let n = image::open(dir.join("Textures/T_N.png"))
            .unwrap()
            .to_rgba8();
        assert_eq!(n.get_pixel(0, 0).0, [128, 155, 255, 255], "green flipped");
        let mm = image::open(dir.join("Textures/T_ORM_MaskMap.png"))
            .unwrap()
            .to_rgba8();
        assert_eq!(mm.get_pixel(0, 0).0, [255, 200, 255, 195]);
        let j: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("SM_A.atlas.json")).unwrap())
                .unwrap();
        assert_eq!(j["format"], "asset-atlas-unity");
        assert_eq!(j["lods"][0], "Meshes/SM_A.glb");
        assert_eq!(j["materials"][0]["maskMap"], "Textures/T_ORM_MaskMap.png");
        assert_eq!(j["materials"][1]["normalMap"], "");
        assert_eq!(j["textures"].as_array().unwrap().len(), 3);
        assert!(rep.notes.iter().any(|n| n.contains("MI_B: no normal map")));
        assert!(rep.notes.iter().any(|n| n.contains("T_Mask")));

        let bridge = install_bridge(&proj).unwrap();
        assert!(bridge.join("Editor/AtlasBuilder.cs").exists());
        assert!(bridge.join("package.json").exists());

        assert!(
            export(
                &mesh,
                &ExportOpts {
                    project: tmp.path().into(),
                    ..o
                }
            )
            .is_err()
        );
    }
}
