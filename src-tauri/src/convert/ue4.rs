//! The Unreal 4 source reader: meshes last saved by Unreal 4.26/4.27, which the CUE4Parse converter
//! can't decode. A small Python driver (`tools/ue-convert/ue4src.py`, embedded here) runs the
//! pinned uasset2blend that `tools/ue-convert/build.mjs` installs next to the converter, and writes
//! the same files the CUE4Parse converter does, so [`super::read_mesh`] and the Unity export are
//! shared by both readers:
//!
//! - the mesh: `Meshes/<SM>.glb` (and `_LOD<n>`) from the driver, in the CUE4Parse axes and units;
//! - material properties: from the CUE4Parse converter, which reads Unreal 4 and 5 material
//!   packages alike (a "Unreal 4" pack can hold materials re-saved by Unreal 5);
//! - textures: each by the reader for the engine that saved it.
use super::{MaterialProps, parse_props, textures};
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::Command;

/// The driver, written next to the reader's library when it is missing or out of date.
const DRIVER: &str = include_str!("../../../tools/ue-convert/ue4src.py");

/// Where `build.mjs` installs the reader, relative to the converter's `bin` folder.
const DIR: &str = "ue4src";

/// What the app needs to run the Unreal 4 reader.
#[derive(Debug, Clone)]
pub struct Reader {
    pub python: PathBuf,
    /// `<work>/ue4src`: `lib/uasset2blend`, `python.txt`, the driver.
    pub dir: PathBuf,
}

/// The reader installed next to `converter` (`<work>/bin/<exe>` -> `<work>/ue4src`), if complete.
pub fn reader(converter: &Path) -> Option<Reader> {
    let dir = converter.parent()?.parent()?.join(DIR);
    let python = PathBuf::from(std::fs::read_to_string(dir.join("python.txt")).ok()?.trim());
    (python.is_file() && dir.join("lib/uasset2blend/__init__.py").is_file())
        .then_some(Reader { python, dir })
}

/// Why a UE4 mesh can't be exported when the reader is missing.
pub const MISSING: &str = "it was saved by Unreal 4, and reading it needs the Unreal 4 reader, \
     which needs Python 3.10 or newer: install Python, then use \"Add Unreal 4 support\" in the \
     pack browser";

#[derive(Debug, Deserialize)]
struct MeshReport {
    /// Every material slot's material, with its `/Game/...` object path.
    materials: Vec<MaterialRef>,
}

#[derive(Debug, Deserialize)]
struct MaterialRef {
    name: String,
    path: String,
}

#[derive(Debug, Deserialize)]
struct TextureReport {
    ue5: Vec<PathBuf>,
    failed: BTreeMap<String, String>,
}

impl Reader {
    /// Runs one driver command; its stdout is one JSON object, a failure's reason is on stderr.
    fn call<T: for<'de> Deserialize<'de>>(&self, args: &[&std::ffi::OsStr]) -> Result<T, String> {
        let driver = self.dir.join("ue4src.py");
        if std::fs::read_to_string(&driver).ok().as_deref() != Some(DRIVER) {
            std::fs::write(&driver, DRIVER).map_err(|e| format!("{}: {e}", driver.display()))?;
        }
        let mut cmd = Command::new(&self.python);
        // -I: neither the working directory nor PYTHON* variables reach the import path.
        cmd.arg("-I")
            .arg(&driver)
            .arg(self.dir.join("lib"))
            .args(args);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let o = cmd
            .output()
            .map_err(|e| format!("Couldn't start Python ({}): {e}", self.python.display()))?;
        if !o.status.success() {
            let err = String::from_utf8_lossy(&o.stderr);
            let last = err
                .lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("");
            return Err(reader_failure(last.trim()));
        }
        serde_json::from_slice(&o.stdout).map_err(|e| format!("Unreal 4 reader: bad output: {e}"))
    }
}

/// The reason to show for the reader's last error line.
fn reader_failure(err: &str) -> String {
    if err.contains("sparse element array") {
        // Geometry edited in Unreal after import can leave gaps in the source arrays.
        format!(
            "its source geometry has gaps left by edits in Unreal, which the Unreal 4 reader \
             can't read yet ({})",
            err.trim_start_matches("ReadError: ")
        )
    } else {
        format!("the Unreal 4 reader couldn't read it ({err})")
    }
}

/// `/Game/A/B/MI_X.MI_X` -> `A/B/MI_X`, the converter's `--filter` form that names one package even
/// when another folder has one of the same name. Other mount points fall back to the bare name.
pub fn package_filter(object_path: &str) -> String {
    let package = object_path.split('.').next().unwrap_or(object_path);
    match package.strip_prefix("/Game/") {
        Some(rest) if !rest.is_empty() => rest.to_string(),
        _ => package.rsplit('/').next().unwrap_or(package).to_string(),
    }
}

/// Textures the materials written to `out/Materials` use in a standard lit material (base color,
/// normal, packed ORM) that have no image yet. Others aren't decoded: nothing would use them.
pub fn missing_textures(out: &Path) -> Vec<String> {
    let has_png = |t: &str| {
        ["Textures", "Materials"]
            .iter()
            .any(|d| out.join(d).join(format!("{t}.png")).exists())
    };
    let mut wanted: Vec<String> = Vec::new();
    let Ok(dir) = std::fs::read_dir(out.join("Materials")) else {
        return wanted;
    };
    let mut files: Vec<PathBuf> = dir
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.to_string_lossy().ends_with(".props.txt"))
        .collect();
    files.sort();
    for f in files {
        let props: MaterialProps = std::fs::read_to_string(&f)
            .map(|t| parse_props(&t))
            .unwrap_or_default();
        for t in props.textures {
            let used = textures::role(&t.texture, &t.parameter) != textures::Role::Other;
            if used && !has_png(&t.texture) && !wanted.contains(&t.texture) {
                wanted.push(t.texture);
            }
        }
    }
    wanted
}

/// `.uasset` files under `root` by lower-case package name.
fn staged_packages(root: &Path) -> HashMap<String, Vec<PathBuf>> {
    let mut out: HashMap<String, Vec<PathBuf>> = HashMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p
                .extension()
                .is_some_and(|x| x.eq_ignore_ascii_case("uasset"))
                && let Some(stem) = p.file_stem()
            {
                out.entry(stem.to_string_lossy().to_lowercase())
                    .or_default()
                    .push(p);
            }
        }
    }
    out
}

/// Of several packages with one name, the one in the folder closest to `near` (the mesh).
fn closest<'a>(candidates: &'a [PathBuf], near: &Path) -> Option<&'a PathBuf> {
    let shared = |p: &Path| {
        p.components()
            .zip(near.components())
            .take_while(|(a, b)| a == b)
            .count()
    };
    candidates
        .iter()
        .max_by_key(|p| (shared(p), std::cmp::Reverse(p.as_os_str().len())))
}

/// Runs the CUE4Parse converter on the one package `filter` names, into `out`. Returns its failure
/// lines; a run that fails outright is one failure line, not an error, because a material or a
/// texture it can't read costs that material, not the mesh.
fn cue4parse(converter: &Path, staged: &Path, filter: &str, out: &Path) -> Vec<String> {
    match super::run_filter(converter, staged, filter, out) {
        Ok(lines) => lines,
        Err(e) => vec![format!("threenative-package-failure\t{filter}\t{e}")],
    }
}

/// Converts the Unreal 4 mesh at `mesh_path` (a manifest path in the staged tree `staged`) into
/// `out`. Returns failure lines for what was left out (materials, textures), in the converter's
/// `threenative-…-failure<TAB>name<TAB>reason` form; `Err` when the mesh itself can't be read.
pub fn run(
    reader: &Reader,
    converter: &Path,
    staged: &Path,
    mesh_path: &str,
    out: &Path,
) -> Result<Vec<String>, String> {
    let mesh_file = crate::download::safe_join(staged, mesh_path).map_err(|e| e.to_string())?;
    // A previous run (maybe by the other reader) must not leave files this one didn't write.
    let _ = std::fs::remove_dir_all(out);
    std::fs::create_dir_all(out).map_err(|e| e.to_string())?;
    let report: MeshReport =
        reader.call(&["mesh".as_ref(), mesh_file.as_os_str(), out.as_os_str()])?;

    let mut failures = Vec::new();
    for m in &report.materials {
        failures.extend(cue4parse(converter, staged, &package_filter(&m.path), out));
        if !out
            .join("Materials")
            .join(format!("{}.props.txt", m.name))
            .exists()
        {
            failures.push(format!(
                "threenative-material-failure\t{}\tno material properties were written",
                m.name
            ));
        }
    }

    let wanted = missing_textures(out);
    if wanted.is_empty() {
        return Ok(failures);
    }
    let index = staged_packages(staged);
    let mut files: Vec<PathBuf> = Vec::new();
    for t in &wanted {
        match index
            .get(&t.to_lowercase())
            .and_then(|c| closest(c, &mesh_file))
        {
            Some(p) => files.push(p.clone()),
            None => failures.push(format!(
                "threenative-texture-failure\t{t}\tthe texture isn't in the downloaded files"
            )),
        }
    }
    failures.extend(place_textures(reader, converter, staged, &files, out));
    Ok(failures)
}

/// The folder decoded Unreal 4 textures are kept in, shared by every mesh converted from one build
/// (`converted/<build>/<mesh>` -> `converted/<build>/.ue4-textures`): the meshes of a pack mostly
/// share their textures, and decoding one in Python takes seconds.
fn texture_cache(out: &Path) -> PathBuf {
    out.parent().unwrap_or(out).join(".ue4-textures")
}

/// `file`'s place in [`texture_cache`]: its path in the staged tree, so same-named textures in
/// different folders are kept apart.
fn cached_png(cache: &Path, staged: &Path, file: &Path) -> PathBuf {
    let rel = file.strip_prefix(staged).unwrap_or(file);
    cache.join(rel).with_extension("png")
}

/// The converter's `--filter` for a staged package: its path under `Content` without the extension,
/// which names that one package even when another folder has one of the same name.
fn staged_filter(staged: &Path, file: &Path) -> String {
    let rel = file.strip_prefix(staged).unwrap_or(file).with_extension("");
    let parts: Vec<String> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    let from = parts
        .iter()
        .position(|p| p == "Content")
        .map_or(0, |i| i + 1);
    parts[from..].join("/")
}

/// Puts an image of each texture package in `files` into `out/Textures`: Unreal 4 ones decoded by
/// the reader (once per build, see [`texture_cache`]), Unreal 5 ones by the CUE4Parse converter.
/// Returns failure lines for those that couldn't be.
fn place_textures(
    reader: &Reader,
    converter: &Path,
    staged: &Path,
    files: &[PathBuf],
    out: &Path,
) -> Vec<String> {
    let cache = texture_cache(out);
    let dest = out.join("Textures");
    let mut failures = Vec::new();
    // Decode what isn't cached, one reader run per folder (the reader names images by package).
    let mut todo: BTreeMap<PathBuf, Vec<&PathBuf>> = BTreeMap::new();
    for f in files {
        let png = cached_png(&cache, staged, f);
        if !png.is_file()
            && let Some(dir) = png.parent()
        {
            todo.entry(dir.to_path_buf()).or_default().push(f);
        }
    }
    let mut ue5: Vec<PathBuf> = Vec::new();
    for (dir, batch) in &todo {
        let mut args: Vec<&std::ffi::OsStr> = vec!["textures".as_ref(), dir.as_os_str()];
        args.extend(batch.iter().map(|p| p.as_os_str()));
        match reader.call::<TextureReport>(&args) {
            Ok(t) => {
                ue5.extend(t.ue5);
                for (p, e) in t.failed {
                    failures.push(format!(
                        "threenative-texture-failure\t{}\t{e}",
                        stem(Path::new(&p))
                    ));
                }
            }
            Err(e) => {
                for f in batch {
                    failures.push(format!("threenative-texture-failure\t{}\t{e}", stem(f)));
                }
            }
        }
    }
    for f in files {
        let png = cached_png(&cache, staged, f);
        if !png.is_file() {
            continue;
        }
        let target = dest.join(format!("{}.png", stem(f)));
        // A hard link where the volume allows it: the images are large and shared by many meshes.
        let _ = std::fs::remove_file(&target);
        let placed = std::fs::create_dir_all(&dest).and_then(|_| {
            std::fs::hard_link(&png, &target).or_else(|_| std::fs::copy(&png, &target).map(|_| ()))
        });
        if let Err(e) = placed {
            failures.push(format!("threenative-texture-failure\t{}\t{e}", stem(f)));
        }
    }
    for p in &ue5 {
        failures.extend(cue4parse(converter, staged, &staged_filter(staged, p), out));
    }
    failures
}

fn stem(p: &Path) -> String {
    p.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reader_errors_read_plainly() {
        let why = reader_failure(
            "ReadError: sparse element array (109183/110047 allocated) is not supported",
        );
        assert!(why.starts_with("its source geometry has gaps"), "{why}");
        assert!(
            why.contains("(sparse element array (109183/110047"),
            "{why}"
        );
        assert_eq!(
            reader_failure("OSError: boom"),
            "the Unreal 4 reader couldn't read it (OSError: boom)"
        );
    }

    #[test]
    fn filters_name_one_package() {
        assert_eq!(
            package_filter("/Game/MilitaryAirport/Materials/Tileable/MI_Metal_1.MI_Metal_1"),
            "MilitaryAirport/Materials/Tileable/MI_Metal_1"
        );
        assert_eq!(package_filter("/Game/MI_A"), "MI_A");
        assert_eq!(package_filter("/SomePlugin/Materials/MI_B.MI_B"), "MI_B");
        assert_eq!(package_filter("MI_C"), "MI_C");
    }

    #[test]
    fn cached_images_and_filters_follow_the_staged_path() {
        let staged = Path::new("C:/cache/build");
        let tex = staged.join("Content/Pack/Textures/T_A_N.uasset");
        let cache = texture_cache(Path::new("C:/cache/converted/build/SM_A"));
        assert_eq!(cache, Path::new("C:/cache/converted/build/.ue4-textures"));
        assert_eq!(
            cached_png(&cache, staged, &tex),
            cache.join("Content/Pack/Textures/T_A_N.png")
        );
        assert_eq!(staged_filter(staged, &tex), "Pack/Textures/T_A_N");
        assert_eq!(
            staged_filter(staged, &staged.join("Other/T_B.uasset")),
            "Other/T_B"
        );
    }

    #[test]
    fn missing_textures_are_the_used_ones_without_an_image() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path();
        std::fs::create_dir_all(out.join("Materials")).unwrap();
        std::fs::create_dir_all(out.join("Textures")).unwrap();
        std::fs::write(
            out.join("Materials/MI_A.props.txt"),
            "Parent = Material'/Game/M/M_Base.M_Base'\n\
             Texture = Texture2D'T_A_BC.T_A_BC'\nName = BaseColor\n\
             Texture = Texture2D'T_A_N.T_A_N'\nName = Normal\n\
             Texture = Texture2D'T_Mask.T_Mask'\nName = Colour Mask\n",
        )
        .unwrap();
        std::fs::write(
            out.join("Materials/M_Base.props.txt"),
            "Texture = Texture2D'T_A_N.T_A_N'\nName = Normal\nTexture = Texture2D'T_Flat_ORM.T_Flat_ORM'\nName = ORM\n",
        )
        .unwrap();
        std::fs::write(out.join("Textures/T_A_BC.png"), b"png").unwrap();
        assert_eq!(missing_textures(out), vec!["T_A_N", "T_Flat_ORM"]);
        assert!(missing_textures(&out.join("nothing")).is_empty());
    }

    #[test]
    fn same_named_packages_resolve_to_the_nearest_folder() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for p in [
            "Content/A/Meshes/SM.uasset",
            "Content/A/Tex/T_X.uasset",
            "Content/B/Tex/T_X.uasset",
            "Content/B/Tex/t_y.UASSET",
        ] {
            let f = root.join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, b"").unwrap();
        }
        let idx = staged_packages(root);
        assert_eq!(idx["t_x"].len(), 2);
        assert!(idx.contains_key("t_y"));
        let near = root.join("Content/A/Meshes/SM.uasset");
        assert!(
            closest(&idx["t_x"], &near)
                .unwrap()
                .ends_with("Content/A/Tex/T_X.uasset")
        );
    }

    #[test]
    fn the_reader_is_found_next_to_the_converter_only_when_complete() {
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path();
        let conv = work.join("bin/ThreeNativeConverter.exe");
        std::fs::create_dir_all(conv.parent().unwrap()).unwrap();
        assert!(reader(&conv).is_none());
        let lib = work.join("ue4src/lib/uasset2blend");
        std::fs::create_dir_all(&lib).unwrap();
        std::fs::write(lib.join("__init__.py"), b"").unwrap();
        let python = work.join("python.exe");
        std::fs::write(&python, b"").unwrap();
        std::fs::write(
            work.join("ue4src/python.txt"),
            format!("{}\n", python.display()),
        )
        .unwrap();
        let r = reader(&conv).unwrap();
        assert_eq!(r.python, python);
        std::fs::remove_file(&python).unwrap();
        assert!(
            reader(&conv).is_none(),
            "a Python that has gone away is no reader"
        );
    }
}
