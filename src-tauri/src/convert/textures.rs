//! Texture post-processing for engines other than Unreal: which role a texture plays in an Unreal
//! material, and repacking Unreal's ORM maps into the HDRP/URP mask-map layout.
use image::{ImageBuffer, Rgba};
use std::path::Path;

/// What a texture does in a material.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    BaseColor,
    /// Tangent-space normal map, DirectX convention (Unreal's).
    Normal,
    /// Occlusion (R), roughness (G), metallic (B), Unreal's usual packing.
    Orm,
    /// Anything else (tint masks, detail, emissive…): exported but not wired up.
    Other,
}

/// Classifies by the texture's name suffix first (`T_Rock_N`, `TX_Wall_ORM`), which packs follow
/// far more consistently than parameter names, then by the material parameter's name.
pub fn role(texture: &str, parameter: &str) -> Role {
    let suffix = texture
        .rsplit('_')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    match suffix.as_str() {
        "D" | "DIF" | "DIFF" | "DIFFUSE" | "ALB" | "ALBEDO" | "BC" | "BASECOLOR" | "BASECOLOUR"
        | "COL" | "COLOR" | "COLOUR" => return Role::BaseColor,
        "N" | "NRM" | "NOR" | "NM" | "NORMAL" => return Role::Normal,
        "ORM" | "OCCROUGHMETAL" => return Role::Orm,
        "MASK" | "MASKS" | "M" | "E" | "EMISSIVE" | "H" | "HEIGHT" => return Role::Other,
        _ => {}
    }
    let p = parameter.to_ascii_lowercase();
    if p.contains("normal") {
        Role::Normal
    } else if p.contains("diffuse")
        || p.contains("albedo")
        || p.contains("base colo")
        || p.contains("basecolo")
    {
        Role::BaseColor
    } else if p.contains("orm") || (p.contains("rough") && p.contains("metal")) {
        Role::Orm
    } else {
        Role::Other
    }
}

/// Repacks an ORM map as an HDRP mask map: R metallic, G occlusion, B detail mask (1), A smoothness
/// (1 - roughness). URP/Lit reads the same file as its metallic map (R, A) and occlusion map (G).
pub fn orm_to_mask_map(src: &Path, dst: &Path) -> Result<(), String> {
    let orm = image::open(src)
        .map_err(|e| format!("{}: {e}", src.display()))?
        .to_rgba8();
    let mask = repack(&orm);
    write_png(&mask, dst)
}

fn repack(orm: &ImageBuffer<Rgba<u8>, Vec<u8>>) -> ImageBuffer<Rgba<u8>, Vec<u8>> {
    ImageBuffer::from_fn(orm.width(), orm.height(), |x, y| {
        let [ao, rough, metal, _] = orm.get_pixel(x, y).0;
        Rgba([metal, ao, 255, 255 - rough])
    })
}

fn write_png(img: &ImageBuffer<Rgba<u8>, Vec<u8>>, dst: &Path) -> Result<(), String> {
    let mut part = dst.as_os_str().to_owned();
    part.push(".part");
    let part = std::path::PathBuf::from(part);
    let res = img
        .save_with_format(&part, image::ImageFormat::Png)
        .map_err(|e| e.to_string())
        .and_then(|_| std::fs::rename(&part, dst).map_err(|e| e.to_string()));
    if res.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roles_from_suffix_then_parameter() {
        assert_eq!(
            role("TX_DrumAntennae_01a_DIF", "02 - Diffuse Texture"),
            Role::BaseColor
        );
        assert_eq!(
            role("TX_DrumAntennae_01a_NRM", "02 - Normal Texture"),
            Role::Normal
        );
        // The parameter name says nothing useful here; the suffix does.
        assert_eq!(
            role("TX_DrumAntennae_01a_ORM", "01 - RGB Texture"),
            Role::Orm
        );
        assert_eq!(role("TX_BoatBuoy_MASK", "03b - Colour Mask"), Role::Other);
        assert_eq!(role("T_Rock_N", "x"), Role::Normal);
        assert_eq!(role("RockSurface", "Normal Map"), Role::Normal);
        assert_eq!(role("RockSurface", "Base Color"), Role::BaseColor);
        assert_eq!(role("RockSurface", "Detail"), Role::Other);
    }

    #[test]
    fn orm_repacks_to_hdrp_mask_layout() {
        let orm = ImageBuffer::from_pixel(2, 1, Rgba([200u8, 60, 255, 255]));
        let mask = repack(&orm);
        assert_eq!(mask.get_pixel(1, 0).0, [255, 200, 255, 195]);
    }

    #[test]
    fn mask_map_round_trips_through_png() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("orm.png");
        ImageBuffer::from_pixel(4, 4, Rgba([10u8, 20, 30, 255]))
            .save(&src)
            .unwrap();
        let dst = dir.path().join("mask.png");
        orm_to_mask_map(&src, &dst).unwrap();
        let out = image::open(&dst).unwrap().to_rgba8();
        assert_eq!(out.get_pixel(0, 0).0, [30, 10, 255, 235]);
        assert!(!dir.path().join("mask.png.part").exists());
    }
}
