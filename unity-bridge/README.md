# Asset Atlas Bridge (com.assetatlas.bridge)

This is an editor-only Unity package. Asset Atlas copies it into a project's `Packages/` folder when
it exports a mesh. The export folder (`Assets/AssetAtlas/Fab/<Pack>/<Mesh>/`) contains:

- `Meshes/<Mesh>.glb` or `Meshes/<Mesh>.fbx` (the export's chosen format), plus `<Mesh>_LOD<n>` files
  when the mesh has extra LODs.
- `Textures/*.png`. Base color is sRGB. Normal maps are already OpenGL style (green up). Mask maps
  are linear: R metallic, G occlusion, B detail mask, A smoothness.
- `<Mesh>.atlas.json`, which names each material slot's maps and each texture's kind.
- `LICENSE.txt`, which explains where the asset came from and what license it is under.

When these files are imported, the bridge does three things:

1. It sets each texture's import type from the manifest (normal map, or linear for masks) and raises
   the texture size cap to 8192, so 4K source art isn't scaled down.
2. It creates `Materials/<slot>.mat`. The shader follows the active render pipeline, or the manifest's
   `pipeline` setting: `HDRP/Lit`, `Universal Render Pipeline/Lit`, or `Standard`.
3. It saves `<Mesh>.prefab`, with the built materials on each slot and a `LODGroup` when there are
   several LODs.

To run steps 2 and 3 again, right-click the `.atlas.json` file and choose **Asset Atlas → Rebuild
Materials and Prefab**.

FBX files are imported by Unity itself. GLB files are imported by Unity's [glTFast](https://docs.unity3d.com/Packages/com.unity.cloud.gltfast@6.22/manual/index.html)
(`com.unity.cloud.gltfast`, Apache-2.0). This package depends on it, so the Package Manager installs it.

MIT License, like Asset Atlas.
