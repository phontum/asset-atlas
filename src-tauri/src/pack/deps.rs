//! Everything a selected package needs: follows imports (and optionally soft references) from
//! package headers, staying inside the pack and reporting references to content it doesn't have.
use crate::error::AppError;
use crate::manifest::AssetManifest;
use crate::pack::header::{HeaderInfo, HeaderSource};
use crate::pack::index::PackIndex;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DepNode {
    pub package: String,
    pub path: String,
    pub header: HeaderInfo,
    /// Packages this one references that are in the pack.
    pub deps: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DepClosure {
    /// Every package reached, keyed by package path, roots included.
    pub nodes: BTreeMap<String, DepNode>,
    /// References to packages outside the pack (e.g. `/Engine/...`), with who references them.
    pub external: BTreeMap<String, Vec<String>>,
    /// Packages whose header could not be read, with the reason.
    pub failed: BTreeMap<String, String>,
    /// In-pack packages left out because of their class (see [`ResolveOpts::skip_classes`]),
    /// with who references them.
    pub skipped: BTreeMap<String, Vec<String>>,
}

/// What to follow while resolving.
#[derive(Debug, Clone, Default)]
pub struct ResolveOpts {
    /// Also follow soft references; they often point at levels and optional content.
    pub follow_soft: bool,
    /// Asset classes to leave out, along with everything only they reference.
    pub skip_classes: Vec<String>,
}

impl ResolveOpts {
    /// For exporting outside Unreal: material graph internals (functions, parameter collections,
    /// virtual textures) can't be used by another engine's shaders, and they pull in textures
    /// that only those graphs sample (snow layers, landscape blends). Materials themselves are
    /// kept because their parameter defaults decide what an instance's unset slots fall back to.
    pub fn for_export() -> Self {
        Self {
            follow_soft: false,
            skip_classes: [
                "MaterialFunction",
                "MaterialFunctionMaterialLayer",
                "MaterialFunctionMaterialLayerBlend",
                "MaterialParameterCollection",
                "RuntimeVirtualTexture",
            ]
            .map(String::from)
            .to_vec(),
        }
    }

    /// Everything Unreal would load, graph internals included.
    pub fn full(follow_soft: bool) -> Self {
        Self {
            follow_soft,
            skip_classes: vec![],
        }
    }
}

impl DepClosure {
    /// Manifest paths of every package in the closure, in a stable order.
    pub fn files(&self) -> Vec<String> {
        self.nodes.values().map(|n| n.path.clone()).collect()
    }
    /// Total bytes of header reads done to resolve the closure.
    pub fn header_bytes(&self) -> u64 {
        self.nodes.values().map(|n| n.header.bytes_read).sum()
    }
}

/// Resolves the closure of `roots` (package paths or manifest paths). Roots are always kept, even
/// when their class is skipped.
pub async fn resolve(
    m: &AssetManifest,
    idx: &PackIndex,
    headers: &dyn HeaderSource,
    roots: &[String],
    opts: &ResolveOpts,
) -> Result<DepClosure, AppError> {
    let mut out = DepClosure::default();
    let mut queue: VecDeque<String> = VecDeque::new();
    let mut seen = BTreeSet::new();
    let mut root_set = BTreeSet::new();
    let mut referrers: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for r in roots {
        let pkg = if r.starts_with('/') {
            r.clone()
        } else {
            crate::pack::index::package_path(r)
                .ok_or_else(|| AppError::Other(format!("Not an Unreal package: {r}")))?
        };
        if idx.file_for_package(&pkg).is_none() {
            return Err(AppError::Other(format!("{r} is not in this pack.")));
        }
        root_set.insert(pkg.to_ascii_lowercase());
        if seen.insert(pkg.to_ascii_lowercase()) {
            queue.push_back(pkg);
        }
    }
    while let Some(pkg) = queue.pop_front() {
        let pf = idx
            .file_for_package(&pkg)
            .expect("only in-pack packages are queued");
        let mf = m
            .files
            .iter()
            .find(|f| f.path == pf.path)
            .expect("index built from this manifest");
        let header = match headers.header(mf).await {
            Ok(h) => h,
            Err(AppError::Cancelled) => return Err(AppError::Cancelled),
            Err(e) => {
                out.failed.insert(pkg.clone(), e.to_string());
                continue;
            }
        };
        let skip = !root_set.contains(&pkg.to_ascii_lowercase())
            && header
                .asset_classes
                .iter()
                .any(|c| opts.skip_classes.iter().any(|s| s == c));
        if skip {
            out.skipped
                .insert(pkg.clone(), referrers.remove(&pkg).unwrap_or_default());
            continue;
        }
        let refs = header
            .imports
            .iter()
            .chain(header.soft_refs.iter().filter(|_| opts.follow_soft));
        let mut deps = Vec::new();
        for r in refs {
            match idx.file_for_package(r) {
                Some(f) => {
                    let canonical = f.package.clone().unwrap_or_else(|| r.clone());
                    if !deps.contains(&canonical) {
                        deps.push(canonical.clone());
                    }
                    match out.skipped.get_mut(&canonical) {
                        Some(by) => by.push(pkg.clone()),
                        None => referrers
                            .entry(canonical.clone())
                            .or_default()
                            .push(pkg.clone()),
                    }
                    if seen.insert(canonical.to_ascii_lowercase()) {
                        queue.push_back(canonical);
                    }
                }
                None => out.external.entry(r.clone()).or_default().push(pkg.clone()),
            }
        }
        out.nodes.insert(
            pkg.clone(),
            DepNode {
                package: pkg,
                path: pf.path.clone(),
                header,
                deps,
            },
        );
    }
    // Skipped packages are not part of the closure: drop them from their referrers' deps.
    for n in out.nodes.values_mut() {
        n.deps.retain(|d| !out.skipped.contains_key(d));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::ManifestFile;
    use futures::future::{BoxFuture, FutureExt};
    use std::collections::HashMap;

    struct Fake(HashMap<&'static str, (Vec<&'static str>, Vec<&'static str>)>);

    impl HeaderSource for Fake {
        fn header<'a>(
            &'a self,
            f: &'a ManifestFile,
        ) -> BoxFuture<'a, Result<HeaderInfo, AppError>> {
            let pkg = crate::pack::index::package_path(&f.path).unwrap();
            let r = match self.0.get(pkg.as_str()) {
                Some((imports, soft)) => Ok(HeaderInfo {
                    package_name: pkg.clone(),
                    imports: imports.iter().map(|s| s.to_string()).collect(),
                    soft_refs: soft.iter().map(|s| s.to_string()).collect(),
                    bytes_read: 100,
                    ..Default::default()
                }),
                None => Err(AppError::Other("unreadable".into())),
            };
            async move { r }.boxed()
        }
    }

    fn manifest(paths: &[&str]) -> AssetManifest {
        AssetManifest {
            files: paths
                .iter()
                .map(|p| ManifestFile {
                    path: p.to_string(),
                    sha1: String::new(),
                    size: 1,
                    parts: vec![],
                })
                .collect(),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn follows_mesh_to_material_to_textures() {
        let m = manifest(&[
            "P/Content/Props/SM_Antenna.uasset",
            "P/Content/Mat/MI_Antenna.uasset",
            "P/Content/Mat/M_Master.uasset",
            "P/Content/Tex/T_Antenna_D.uasset",
            "P/Content/Tex/T_Antenna_N.uasset",
            "P/Content/Maps/Island.umap",
            "P/Content/Broken/T_Bad.uasset",
        ]);
        let idx = PackIndex::new(&m);
        let fake = Fake(HashMap::from([
            (
                "/Game/Props/SM_Antenna",
                (
                    vec!["/Game/Mat/MI_Antenna", "/Script/Engine"],
                    vec!["/Game/Maps/Island"],
                ),
            ),
            (
                "/Game/Mat/MI_Antenna",
                (
                    vec![
                        "/Game/Mat/M_Master",
                        "/Game/Tex/T_Antenna_D",
                        "/Game/Tex/T_Antenna_N",
                    ],
                    vec![],
                ),
            ),
            (
                "/Game/Mat/M_Master",
                (
                    vec![
                        "/Engine/EngineMaterials/DefaultNormal",
                        "/Game/Broken/T_Bad",
                    ],
                    vec![],
                ),
            ),
            ("/Game/Tex/T_Antenna_D", (vec![], vec![])),
            ("/Game/Tex/T_Antenna_N", (vec![], vec![])),
            ("/Game/Maps/Island", (vec![], vec![])),
        ]));
        let c = resolve(
            &m,
            &idx,
            &fake,
            &["P/Content/Props/SM_Antenna.uasset".into()],
            &ResolveOpts::full(false),
        )
        .await
        .unwrap();
        let pkgs: Vec<&str> = c.nodes.keys().map(String::as_str).collect();
        assert_eq!(
            pkgs,
            vec![
                "/Game/Mat/MI_Antenna",
                "/Game/Mat/M_Master",
                "/Game/Props/SM_Antenna",
                "/Game/Tex/T_Antenna_D",
                "/Game/Tex/T_Antenna_N",
            ]
        );
        assert!(
            c.external
                .contains_key("/Engine/EngineMaterials/DefaultNormal")
        );
        assert!(c.external.contains_key("/Script/Engine"));
        assert_eq!(c.failed.len(), 1, "unreadable header reported, not fatal");
        assert_eq!(c.header_bytes(), 500);

        let with_soft = resolve(
            &m,
            &idx,
            &fake,
            &["/Game/Props/SM_Antenna".into()],
            &ResolveOpts::full(true),
        )
        .await
        .unwrap();
        assert!(with_soft.nodes.contains_key("/Game/Maps/Island"));
    }

    /// Like `Fake`, but every header also names its asset class.
    struct Classed(HashMap<&'static str, (&'static str, Vec<&'static str>)>);

    impl HeaderSource for Classed {
        fn header<'a>(
            &'a self,
            f: &'a ManifestFile,
        ) -> BoxFuture<'a, Result<HeaderInfo, AppError>> {
            let pkg = crate::pack::index::package_path(&f.path).unwrap();
            let (class, imports) = self.0.get(pkg.as_str()).cloned().unwrap();
            let r = Ok(HeaderInfo {
                package_name: pkg,
                asset_classes: vec![class.to_string()],
                imports: imports.iter().map(|s| s.to_string()).collect(),
                ..Default::default()
            });
            async move { r }.boxed()
        }
    }

    #[tokio::test]
    async fn export_skips_material_graph_internals() {
        let m = manifest(&[
            "P/Content/SM_A.uasset",
            "P/Content/MI_A.uasset",
            "P/Content/M_Master.uasset",
            "P/Content/MF_Snow.uasset",
            "P/Content/T_A_D.uasset",
            "P/Content/T_Default.uasset",
            "P/Content/T_Snow.uasset",
        ]);
        let idx = PackIndex::new(&m);
        let src = Classed(HashMap::from([
            ("/Game/SM_A", ("StaticMesh", vec!["/Game/MI_A"])),
            (
                "/Game/MI_A",
                (
                    "MaterialInstanceConstant",
                    vec!["/Game/M_Master", "/Game/T_A_D"],
                ),
            ),
            (
                "/Game/M_Master",
                ("Material", vec!["/Game/MF_Snow", "/Game/T_Default"]),
            ),
            ("/Game/MF_Snow", ("MaterialFunction", vec!["/Game/T_Snow"])),
            ("/Game/T_A_D", ("Texture2D", vec![])),
            ("/Game/T_Default", ("Texture2D", vec![])),
            ("/Game/T_Snow", ("Texture2D", vec![])),
        ]));
        let roots = ["/Game/SM_A".to_string()];
        let lean = resolve(&m, &idx, &src, &roots, &ResolveOpts::for_export())
            .await
            .unwrap();
        let pkgs: Vec<&str> = lean.nodes.keys().map(String::as_str).collect();
        assert_eq!(
            pkgs,
            vec![
                "/Game/MI_A",
                "/Game/M_Master",
                "/Game/SM_A",
                "/Game/T_A_D",
                "/Game/T_Default"
            ]
        );
        assert_eq!(lean.skipped["/Game/MF_Snow"], vec!["/Game/M_Master"]);
        assert!(lean.nodes["/Game/M_Master"].deps == vec!["/Game/T_Default"]);

        let full = resolve(&m, &idx, &src, &roots, &ResolveOpts::full(false))
            .await
            .unwrap();
        assert_eq!(full.nodes.len(), 7);
        assert!(full.skipped.is_empty());

        // A skipped class is still kept when it is what the user picked.
        let root_mf = resolve(
            &m,
            &idx,
            &src,
            &["/Game/MF_Snow".into()],
            &ResolveOpts::for_export(),
        )
        .await
        .unwrap();
        assert!(root_mf.nodes.contains_key("/Game/T_Snow"));
    }

    #[tokio::test]
    async fn rejects_roots_outside_the_pack() {
        let m = manifest(&["P/Content/A.uasset"]);
        let idx = PackIndex::new(&m);
        let fake = Fake(HashMap::new());
        assert!(
            resolve(
                &m,
                &idx,
                &fake,
                &["/Game/Nope".into()],
                &ResolveOpts::default()
            )
            .await
            .is_err()
        );
    }
}
