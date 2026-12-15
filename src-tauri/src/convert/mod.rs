//! Unreal-free conversion: runs the `ue-convert` sidecar (see `tools/ue-convert`) on a staged pack
//! tree and reads what it wrote back into plain data.
pub mod textures;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The converter executable: `ATLAS_UE_CONVERT`, else where `tools/ue-convert/build.mjs` puts it.
pub fn converter_path() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("ATLAS_UE_CONVERT") {
        return Some(PathBuf::from(p));
    }
    let exe = if cfg!(windows) {
        "ThreeNativeConverter.exe"
    } else {
        "ThreeNativeConverter"
    };
    let base = if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("AssetAtlas"))
    } else {
        dirs_home().map(|h| h.join(".cache").join("asset-atlas"))
    }?;
    let p = base.join("ue-convert").join("bin").join(exe);
    p.exists().then_some(p)
}

fn dirs_home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

/// Converts one package (a mesh, with its materials and textures) from the staged tree `root`
/// into `out`. Returns the converter's reported failures, one per line.
pub fn run(
    converter: &Path,
    root: &Path,
    package: &str,
    out: &Path,
) -> Result<Vec<String>, String> {
    std::fs::create_dir_all(out).map_err(|e| e.to_string())?;
    let name = package.rsplit('/').next().unwrap_or(package);
    // The converter writes some files relative to its working directory, so give it `out`.
    let o = Command::new(converter)
        .arg(root)
        .arg("--export-dir")
        .arg(out)
        .arg("--filter")
        .arg(name)
        .current_dir(out)
        .output()
        .map_err(|e| {
            format!(
                "Couldn't start the converter ({}): {e}",
                converter.display()
            )
        })?;
    let text =
        String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr);
    if !o.status.success() {
        let tail: Vec<&str> = text.lines().rev().take(8).collect();
        return Err(format!(
            "The converter failed ({}): {}",
            o.status,
            tail.into_iter().rev().collect::<Vec<_>>().join("\n")
        ));
    }
    Ok(text
        .lines()
        .filter(|l| l.starts_with("threenative-") && l.contains("failure"))
        .map(str::to_string)
        .collect())
}

/// One texture parameter of an Unreal material: the texture's object name and the parameter's.
#[derive(Debug, Clone, PartialEq)]
pub struct TextureParam {
    pub texture: String,
    pub parameter: String,
}

/// What the converter wrote for a material (`Materials/<name>.props.txt`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MaterialProps {
    /// Parent material or instance name, if any.
    pub parent: Option<String>,
    pub textures: Vec<TextureParam>,
}

/// Parses the converter's property dump. Only the parts needed to rebuild a material elsewhere.
pub fn parse_props(text: &str) -> MaterialProps {
    let mut out = MaterialProps::default();
    let mut pending: Option<String> = None;
    for line in text.lines().map(str::trim) {
        if let Some(rest) = line.strip_prefix("Parent = ") {
            out.parent = object_name(rest);
        } else if let Some(rest) = line.strip_prefix("Texture = ") {
            pending = object_name(rest);
        } else if let Some(name) = line.strip_prefix("Name = ")
            && let Some(texture) = pending.take()
        {
            out.textures.push(TextureParam {
                texture,
                parameter: name.to_string(),
            });
        }
    }
    out
}

/// `Texture2D'TX_A.TX_A'` or `Material'/Game/M/M_Master.M_Master'` -> `TX_A` / `M_Master`.
fn object_name(s: &str) -> Option<String> {
    let inner = s.split('\'').nth(1)?;
    let obj = inner.rsplit('.').next()?;
    let obj = obj.rsplit('/').next()?;
    (!obj.is_empty() && obj != "None").then(|| obj.to_string())
}

/// Material slot names of a GLB, in material-index order.
pub fn glb_materials(glb: &Path) -> Result<Vec<String>, String> {
    let d = std::fs::read(glb).map_err(|e| format!("{}: {e}", glb.display()))?;
    if d.len() < 20 || &d[0..4] != b"glTF" {
        return Err(format!("{} is not a GLB file", glb.display()));
    }
    let len = u32::from_le_bytes(d[12..16].try_into().unwrap()) as usize;
    let json: serde_json::Value =
        serde_json::from_slice(d.get(20..20 + len).ok_or("truncated GLB")?)
            .map_err(|e| e.to_string())?;
    Ok(json["materials"]
        .as_array()
        .map(|a| {
            a.iter()
                .enumerate()
                .map(|(i, m)| {
                    m["name"]
                        .as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("Material_{i}"))
                })
                .collect()
        })
        .unwrap_or_default())
}

/// A converted mesh: its LOD files (LOD0 first) and, per material slot, the texture chosen for
/// each role, following parent materials for roles an instance leaves unset.
#[derive(Debug, Clone, Default)]
pub struct ConvertedMesh {
    pub name: String,
    pub lods: Vec<PathBuf>,
    pub slots: Vec<Slot>,
}

#[derive(Debug, Clone, Default)]
pub struct Slot {
    pub name: String,
    pub base_color: Option<PathBuf>,
    pub normal: Option<PathBuf>,
    pub orm: Option<PathBuf>,
    /// Textures the material uses that have no place in a standard lit material.
    pub unused: Vec<String>,
}

/// Reads the converter's output for `mesh` in `out`.
pub fn read_mesh(out: &Path, mesh: &str) -> Result<ConvertedMesh, String> {
    let meshes = out.join("Meshes");
    let lod0 = meshes.join(format!("{mesh}.glb"));
    if !lod0.exists() {
        return Err(format!("The converter produced no mesh for {mesh}."));
    }
    let mut lods = vec![lod0.clone()];
    for i in 1.. {
        let p = meshes.join(format!("{mesh}_LOD{i}.glb"));
        if !p.exists() {
            break;
        }
        lods.push(p);
    }
    let png = |t: &str| -> Option<PathBuf> {
        ["Textures", "Materials"]
            .iter()
            .map(|d| out.join(d).join(format!("{t}.png")))
            .find(|p| p.exists())
    };
    let props = |m: &str| -> Option<MaterialProps> {
        std::fs::read_to_string(out.join("Materials").join(format!("{m}.props.txt")))
            .ok()
            .map(|t| parse_props(&t))
    };
    let mut slots = Vec::new();
    for name in glb_materials(&lod0)? {
        let mut slot = Slot {
            name: name.clone(),
            ..Default::default()
        };
        let mut seen: BTreeMap<String, ()> = BTreeMap::new();
        let mut next = Some(name);
        // Walk the instance's parent chain: the nearest material that sets a role wins.
        while let Some(m) = next.take() {
            if seen.insert(m.clone(), ()).is_some() {
                break;
            }
            let Some(p) = props(&m) else { break };
            for t in &p.textures {
                let Some(file) = png(&t.texture) else {
                    continue; // not decodable (reported by the converter)
                };
                let target = match textures::role(&t.texture, &t.parameter) {
                    textures::Role::BaseColor => &mut slot.base_color,
                    textures::Role::Normal => &mut slot.normal,
                    textures::Role::Orm => &mut slot.orm,
                    textures::Role::Other => {
                        if !slot.unused.contains(&t.texture) {
                            slot.unused.push(t.texture.clone());
                        }
                        continue;
                    }
                };
                if target.is_none() {
                    *target = Some(file);
                }
            }
            next = p.parent;
        }
        slots.push(slot);
    }
    Ok(ConvertedMesh {
        name: mesh.to_string(),
        lods,
        slots,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROPS: &str = "Parent = Material'/Game/Norway/Materials/Master/M_Master.M_Master'
BlendMode = BLEND_Opaque
CollectedTextureParameters[2] =
{
    CollectedTextureParameters[0] =
    {
        Texture = Texture2D'TX_A_DIF.TX_A_DIF'
        Name = 02 - Diffuse Texture
        Group = None
    }
    CollectedTextureParameters[1] =
    {
        Texture = Texture2D'TX_A_ORM.TX_A_ORM'
        Name = 01 - RGB Texture
        Group = None
    }
}
ScalarParameterValues[0] =
{
    ParameterValue = 2
    ParameterInfo =
    {
        Name = Snow Bias
    }
}";

    #[test]
    fn parses_parent_and_texture_parameters() {
        let p = parse_props(PROPS);
        assert_eq!(p.parent.as_deref(), Some("M_Master"));
        assert_eq!(
            p.textures,
            vec![
                TextureParam {
                    texture: "TX_A_DIF".into(),
                    parameter: "02 - Diffuse Texture".into()
                },
                TextureParam {
                    texture: "TX_A_ORM".into(),
                    parameter: "01 - RGB Texture".into()
                },
            ]
        );
    }

    fn glb(materials: &[&str]) -> Vec<u8> {
        let mats: Vec<_> = materials
            .iter()
            .map(|m| serde_json::json!({ "name": m }))
            .collect();
        let mut json = serde_json::to_vec(&serde_json::json!({
            "asset": { "version": "2.0" }, "materials": mats
        }))
        .unwrap();
        while !json.len().is_multiple_of(4) {
            json.push(b' ');
        }
        let mut d = b"glTF".to_vec();
        d.extend(2u32.to_le_bytes());
        d.extend(((20 + json.len()) as u32).to_le_bytes());
        d.extend((json.len() as u32).to_le_bytes());
        d.extend(b"JSON");
        d.extend(json);
        d
    }

    #[test]
    fn reads_slots_and_inherits_roles_from_the_parent() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path();
        for d in ["Meshes", "Materials", "Textures"] {
            std::fs::create_dir_all(out.join(d)).unwrap();
        }
        std::fs::write(out.join("Meshes/SM_A.glb"), glb(&["MI_A"])).unwrap();
        std::fs::write(out.join("Meshes/SM_A_LOD1.glb"), glb(&["MI_A"])).unwrap();
        std::fs::write(out.join("Materials/MI_A.props.txt"), PROPS).unwrap();
        std::fs::write(
            out.join("Materials/M_Master.props.txt"),
            "Texture = Texture2D'T_Flat_N.T_Flat_N'\nName = Normal\nTexture = Texture2D'TX_Mask.TX_Mask'\nName = Colour Mask\n",
        )
        .unwrap();
        for t in ["TX_A_DIF", "TX_A_ORM", "T_Flat_N", "TX_Mask"] {
            std::fs::write(out.join(format!("Textures/{t}.png")), b"png").unwrap();
        }
        let m = read_mesh(out, "SM_A").unwrap();
        assert_eq!(m.lods.len(), 2);
        let s = &m.slots[0];
        assert_eq!(s.name, "MI_A");
        assert!(s.base_color.as_ref().unwrap().ends_with("TX_A_DIF.png"));
        assert!(s.orm.as_ref().unwrap().ends_with("TX_A_ORM.png"));
        assert!(s.normal.as_ref().unwrap().ends_with("T_Flat_N.png"));
        assert_eq!(s.unused, vec!["TX_Mask".to_string()]);
    }
}
