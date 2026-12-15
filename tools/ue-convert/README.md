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

Oodle data is decoded by CUE4Parse's managed OodleSharp port (MIT). No native Oodle library is
downloaded or needed.
