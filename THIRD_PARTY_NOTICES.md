# Third-party notices

Asset Atlas is MIT-licensed (see [LICENSE](LICENSE)). This fork adds selective Fab downloads and
Unreal-free conversion for Unity. It builds on, or is designed after, the projects below. Each keeps its
own license.

## Upstream

- **Asset Atlas** by Renato Lopes, https://github.com/renatofrlopes/asset-atlas. MIT License. This
  repository is a fork; the original LICENSE file is kept unchanged.

## Code reused or adapted

- **threenative-asset-mcp** by ThreeNative, https://github.com/ThreeNativeHQ/threenative-asset-mcp.
  MIT License. The Unreal converter (`tools/ue-convert`) is its CUE4Parse adapter. `build.mjs` fetches
  it at a pinned commit and checks its SHA-256. None of its source is committed here. If files are ever
  copied in, each will name the upstream commit it came from.
- **CUE4Parse** by FabianFG and contributors, https://github.com/FabianFG/CUE4Parse. Apache License 2.0.
  The converter builds it at a pinned commit, with ThreeNative's patch set applied at build time. That
  patch is the list of changes that section 4(b) of the license requires. Its own dependencies include
  **OodleSharp** (MIT, a managed Oodle decoder, so no native Oodle library is used), **SharpGLTF**
  (MIT) and **SkiaSharp** (MIT).
- **egs-api** by AchetaGames, https://github.com/AchetaGames/egs-api-rs. MIT License. Used via crates.io
  (already a dependency upstream).

## Unity packages

- **glTFast** (`com.unity.cloud.gltfast`) by Unity Technologies, https://github.com/Unity-Technologies/com.unity.cloud.gltfast.
  Apache License 2.0. The bridge package (`unity-bridge/`) declares it as a dependency, so Unity's
  Package Manager installs it from the Unity registry to import the exported GLB files. It is not
  redistributed here.

## Tools invoked as separate programs

- **Open Asset Import Library (Assimp)**, https://github.com/assimp/assimp. BSD 3-Clause License. Used
  only to convert GLB to FBX, as a separate executable.

## Projects consulted, with no code copied

- **fab-ue-catalog** (https://github.com/loOong-Cheng/fab-ue-catalog) has no license, so nothing from it
  is copied. It showed that file-level selective chunk downloads work.
- **fab-downloader** (https://github.com/Fobal/fab-downloader) and **FabCLI**
  (https://github.com/zirklerite/FabCLI) are GPL-3.0, so nothing from them is copied.
- **FabAssetsManager** (https://github.com/LaurentOngaro/FabAssetsManager), MIT. UI ideas only.

## Assets

Assets downloaded from Fab stay under the license you acquired them with (Fab EULA, Standard or
Personal/Professional license). This tool only downloads artifacts your Epic account owns. It does not
grant any extra rights to them.
