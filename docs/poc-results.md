# Phase 1 proof of concept: results

The test pack is the Norwegian Winter Island Village Megapack: artifact `Norwegiac2707d424ccbV1`,
build `5.3.0-24707201`, saved with UE 5.1. It has 1,510 files and takes 10,499 MB to download in full.
The selection is `SM_DrumAntennae_01a`. Runs were made on 2026-12-15.

## Selective download

| Step | Result |
|---|---|
| Manifest | 3 s. No chunk data downloaded. |
| Dependency headers | 5.17 MB of chunks read, to get the headers of 14 packages. |
| Closure, export mode | 14 packages: the mesh, 2 material instances, the master material and 10 textures. |
| Closure, `--full` | 22 packages and 113 MB. The extra 72 MB is snow textures and landscape virtual textures, reached only through material functions. |
| Planned vs. fetched | 51 chunks and 51.4 MB, which is 0.49% of the pack. 42.14 MB was newly downloaded and matched the plan exactly. |
| Integrity | All files SHA1-verified. Running it again downloads 0 MB. |

The default closure leaves out `MaterialFunction*`, `MaterialParameterCollection` and
`RuntimeVirtualTexture` (`ResolveOpts::for_export`). Their textures are only sampled by Unreal shader
graphs, which another engine can't run. Master materials are still kept, because their defaults fill
any slot an instance leaves unset.

## Conversion (no Unreal)

This used `tools/ue-convert`, ThreeNative's adapter on CUE4Parse `b4e95441`, run against the staged
tree. It took 25 s.

- **Mesh:** `SM_DrumAntennae_01a.glb`, 2.3 MB. It has 2 primitives (one per material slot) and
  about 67k triangles. It is in metres and Y-up, with bounds of 1.07 × 2.14 × 1.29 m. Attributes are
  normal, UV0, UV1 and vertex color.
- **LODs:** LOD0 only. The mesh relies on Nanite.
- **Textures:** 6 PNGs decoded from editor source art at full resolution (4096×2048 and 2048²).
  Oodle was decoded by the managed OodleSharp port, so no native DLL was needed.
- **Materials:** the parent and texture parameters of each instance came through. Parameter names are
  pack-specific (`02 - Diffuse Texture`, `01 - RGB Texture` for ORM, `02 - Normal Texture`,
  `03b - Colour Mask`), so mapping them to HDRP has to use texture-name suffixes (`_DIF`, `_NRM`,
  `_ORM`, `_MASK`) as well as parameter names.
- **Reported failures:** the four `TX_Default_*` textures (1–2 KB each) have no pixel payload in the
  pack. They are master-material fallbacks; use constant colors instead.
- **Visual check:** rendered with three.js using base color, a DirectX normal map (green flipped) and
  ORM (AO = R, roughness = G, metal = B). UVs, normals and slots look right.

The converter is 107 MB as a self-contained .NET publish, built on demand and not bundled with the
app. Trimming or NativeAOT in step 6b should shrink it.

## Answers to the plan's risks

1. **Header cost:** 5.17 MB for 14 headers. Those chunks are cached and reused by the full fetch.
2. **UE 5.1 editor meshes:** decoded. Nanite-only meshes give a single LOD.
3. **Oodle:** handled in managed code (OodleSharp, MIT), so no `oozextract` shim is needed for the
   sidecar.
4. **Engine content:** six `/Engine/Functions/...` references, all inside the master material graph.
   Meshes and textures don't need them.
5. **Assimp FBX fidelity:** not tested yet (step 7).

## Unity HDRP export (step 7)

`atlas-cli export-unity <asset> SM_DrumAntennae_01a --project <Unity project> --pipeline hdrp` does
the following:

- Fetches only what's missing (0 MB on a rerun).
- Converts just this mesh (`--filter`, 13 s).
- Writes `Assets/AssetAtlas/Fab/NorwegianWinterIslandVillageMegapack/SM_DrumAntennae_01a/`. That
  holds the GLB, base color PNGs, the normal map flipped to OpenGL, the ORM maps repacked as HDRP mask
  maps (R metallic, G AO, B 1, A 1−roughness), `SM_DrumAntennae_01a.atlas.json` and `LICENSE.txt`.
- Installs `com.assetatlas.bridge` as an embedded package in `Packages/`, so no `manifest.json`
  edit is needed.

Tested in a new HDRP project (Unity 6000.5.8f1, HDRP 17.5), imported headless:

- glTFast 6.22.0 was pulled in by the bridge's dependency and imported the GLB as a model.
- **Textures:** the normal map imported as NormalMap, the mask maps as linear, and base color as
  sRGB. All stayed at source resolution (4096×2048 and 2048²) because the bridge raises the cap to
  8192.
- **Materials:** two `HDRP/Lit` materials with base color, normal and mask maps.
  `HDMaterial.ValidateMaterial` set `_NORMALMAP` and `_MASKMAP`. Slot 01b has no normal map because
  its only normal texture is an undecodable default.
- **Prefab:** one renderer with 2 submeshes and the built materials assigned by slot name. It has
  44,767 vertices, the same as the GLB, and is 2.14 m tall. There's no LODGroup because the source
  has only LOD0 (it relies on Nanite).
- **Render:** the antenna renders upright, textured and shaded in the template's outdoor scene.

FBX output is not done. Assimp isn't installed here, and GLB with glTFast covers Unity 6.0 and later.
The colour-mask texture (`TX_BoatBuoy_MASK`) is reported as unused, because tinting by it is
specific to this pack's master material.

**Milestone met.** One antenna mesh with its textures is in Unity HDRP after downloading 51 MB of a
10.5 GB pack, with no Unreal Engine or Epic Games Launcher involved.
