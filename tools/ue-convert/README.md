# ue-convert

Converts staged Unreal packages (`.uasset`) to GLB meshes and PNG textures, with no Unreal Engine
or Epic Games Launcher.

It's [ThreeNative](https://github.com/ThreeNativeHQ/threenative-asset-mcp)'s CUE4Parse adapter (MIT),
built against a pinned and patched [CUE4Parse](https://github.com/FabianFG/CUE4Parse) (Apache-2.0).
Neither project's source is kept in this repository. `build.mjs` fetches both at fixed commits,
checks the adapter's SHA-256, and builds a self-contained executable outside the repo.

```sh
node tools/ue-convert/build.mjs            # prints the executable path
ThreeNativeConverter <staged pack root> --export-dir <out>
```

The staged root is what `atlas-cli fetch` writes: `<Project>.uproject`, `Config/`, `Content/…`.

The output has these parts:

- `Meshes/<SM>.glb`: metres, Y-up, one primitive per material slot, with materials named after the
  slot's material instance. Extra LODs go in `<SM>_LOD<n>.glb` when the mesh has them.
- `Meshes/<SM>.materials.json`: each slot's material name mapped to its package path.
- `Meshes/<SM>.metadata.json`: build scale and LOD status.
- `Textures/<T>.png`: decoded from editor source art at full resolution.
- `Materials/<MI>.mat` and `Materials/<MI>.props.txt`: the instance's parent, blend mode, and its
  texture, scalar and vector parameters.
- Failures go to stdout as `threenative-texture-failure …` lines; nothing is dropped silently.

## Unreal 4 meshes

Uncooked packs keep each mesh's source geometry in the `.uasset`. The CUE4Parse converter decodes
only the Unreal 5 layout of it; meshes last saved by Unreal 4.26/4.27 store it as zlib-compressed
`FMeshDescription` bulk data in the older layout, and the converter reports
`threenative-mesh-failure <mesh> legacy LOD0 requires a positive cached triangle count` for each.
Vendors re-label such packs for newer engines, so the Fab version picker doesn't help. One pack can
also mix both: an Unreal 4 mesh whose material was re-saved by Unreal 5.

So the app picks a reader per mesh from `saved_by` in its package header
(`convert::backend_for`):

- 5.x, or unknown: the CUE4Parse converter, as above.
- 4.26 and 4.27: the Unreal 4 reader, [uasset2blend](https://github.com/haroun-k/uasset2blend)
  (MIT, pure Python, no packages). `build.mjs` fetches its library files (not its Blender add-on)
  at a fixed commit, checks each against a SHA-256, and puts them in `<work dir>/ue4src/` with the
  path of the Python 3.10+ it found. The app runs it through `ue4src.py` (this folder, embedded in
  the app), which writes `Meshes/<SM>.glb` in the converter's axes and units (glTF = Unreal X, Z, Y
  × 0.01), with each polygon group mapped to its slot through the mesh's `SectionInfoMap`.
  Material properties still come from the converter (`--filter <package path>`), which reads them
  from Unreal 4 and 5 packages alike. Textures are decoded by whichever reader matches the engine
  that saved them; Unreal 4 ones are decoded once per build into `converted/<build>/.ue4-textures/`.
- Before 4.26: refused, with the reason, before anything is downloaded.

Without Python 3.10+, `build.mjs` still builds the converter and warns; the app then refuses Unreal
4 meshes before downloading (`convert::unsupported_source`) and offers "Add Unreal 4 support".

The Unreal 4 reader doesn't read source geometry with gaps (sparse element arrays, left by edits in
Unreal; 1 mesh of 42 in the packs tested). Such a mesh fails alone, with that reason, and the rest
of the export goes on.

Oodle data is decoded by CUE4Parse's managed OodleSharp port (MIT). No native Oodle library is
downloaded or needed.
