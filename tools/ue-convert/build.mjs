// Builds the Unreal → GLB/PNG converter used by Asset Atlas, without Unreal Engine.
//
// The converter is ThreeNative's CUE4Parse adapter (MIT) on a pinned, patched CUE4Parse
// (Apache-2.0). Both are fetched at fixed commits; the adapter file is checked against a SHA-256
// before anything is built from it. Nothing from either project is committed to this repository.
//
//   node tools/ue-convert/build.mjs [<work dir>]
//
// Needs git and the .NET 10 SDK. Prints the path of the built executable. Takes a few minutes the
// first time. Oodle is decoded by CUE4Parse's managed OodleSharp port (MIT); the converter never
// downloads a native Oodle library.
//
// Also installs the Unreal 4 reader into <work dir>/ue4src: uasset2blend (MIT, pure Python, no
// packages to install) at a fixed commit, each file checked against a SHA-256. The app runs it
// through tools/ue-convert/ue4src.py for meshes last saved by Unreal 4.26/4.27, whose source
// geometry CUE4Parse can't decode. It needs Python 3.10 or newer; without one, everything else is
// still built and only meshes saved by Unreal 4 are refused (the app says so before downloading).
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { homedir, platform, arch } from "node:os";
import { dirname, join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

const ADAPTER = {
  repo: "ThreeNativeHQ/threenative-asset-mcp",
  commit: "62fc8461d2e86daa5e63358f7f13994d3686faa0",
  path: "src/unreal/cue4parse-adapter.ts",
  sha256: "f613fab50079f9fd0f2a530b6fc7b84243734baef78f246ded37f46e66657506",
};

// glb2fbx: converts the converter's GLB output to FBX for Unity. Uses AssimpNet (MIT), which bundles
// Assimp (BSD-3-Clause). Assimp writes FBX in centimetres; the GLB is in metres, so the scene is
// scaled by 100 to keep real-world size in Unity and other tools. Assimp 5.0 doesn't write the
// root node as an FBX model (and leaves "Model" out of the definitions when it is the only node,
// which makes Autodesk's FBX SDK, used by Unity, skip every mesh), so the GLB's root is wrapped in
// a new root and carries the scale.
const GLB2FBX_VERSION = "glb2fbx 2";
const GLB2FBX_PROJECT = `<Project Sdk="Microsoft.NET.Sdk">
  <PropertyGroup>
    <OutputType>Exe</OutputType>
    <TargetFramework>net10.0</TargetFramework>
    <Nullable>enable</Nullable>
    <InvariantGlobalization>true</InvariantGlobalization>
  </PropertyGroup>
  <ItemGroup>
    <PackageReference Include="AssimpNet" Version="5.0.0-beta1" />
  </ItemGroup>
</Project>
`;
const GLB2FBX_PROGRAM = `using System;
using Assimp;

if (args.Length == 1 && args[0] == "--version")
{
    Console.WriteLine("${GLB2FBX_VERSION}");
    return 0;
}
if (args.Length != 2)
{
    Console.Error.WriteLine("usage: glb2fbx <in.glb> <out.fbx>");
    return 2;
}
try
{
    using var ctx = new AssimpContext();
    var scene = ctx.ImportFile(args[0], PostProcessSteps.None);
    var top = scene.RootNode;
    top.Transform = Matrix4x4.FromScaling(new Vector3D(100f)) * top.Transform;
    var root = new Node("RootNode");
    root.Children.Add(top);
    scene.RootNode = root;
    if (!ctx.ExportFile(scene, args[1], "fbx"))
    {
        Console.Error.WriteLine("glb2fbx: export failed");
        return 1;
    }
    return 0;
}
catch (Exception e)
{
    Console.Error.WriteLine("glb2fbx: " + e.Message);
    return 1;
}
`;

// The Unreal 4 reader: these files of uasset2blend and nothing else (no Blender add-on, no CLI).
const UASSET2BLEND = {
  repo: "haroun-k/uasset2blend",
  commit: "f04cd31ace791e3477374b378258c95515fb1020",
  files: {
    "uasset2blend/__init__.py": "017a12918be403970cfb18c58461c35c6f1918678897dd0428cce0c3479e35cb",
    "uasset2blend/bulkdata.py": "12cfd7fcd444672fe2e2dda2ba8fd0a38b67e8fa26752ed9e51bbaf901a4b14b",
    "uasset2blend/gltf.py": "04ae37b112c235ab64f2cf8cd1ee23a7a97736bee3d825b11f39e4f42407b403",
    "uasset2blend/material.py": "58dc093be1b7d6e27ae087a9e7681d6acb612ff265f95109d8b6e9142a004048",
    "uasset2blend/meshdescription.py": "dee929d72b53fe9c452a6c72567afb09f35c93d3f97caa4be0ac7ed3bd8ce42f",
    "uasset2blend/package.py": "1344f0f2dc8117ca1162d5404d7597b98113da1b07d31aab533801370598abbc",
    "uasset2blend/properties.py": "e1764966dbd905e26b85dcc6c863225dba4afbfaffd02494d3025b3ed1a0471d",
    "uasset2blend/reader.py": "ec679a9c52234bdb39d1ba9e0103176bed28fd375b8cee7d1c03f99b084ed8d3",
    "uasset2blend/staticmesh.py": "797a062ceb2acc23f7c466a8ce2830ff4157ff9e86bb5f6c96ddb43b34ba1559",
    "uasset2blend/texture.py": "80f859e7de3ec6ccad78b2019cc2640550d0aae8acb59f6c058ddd188d0d5d34",
    LICENSE: "d83b1d2b894973100d538675820c1824c87f9bbe577ae09aa602d1fc4a5228a3",
  },
};
const UE4SRC_VERSION = `uasset2blend ${UASSET2BLEND.commit}`;

const defaultWork =
  platform() === "win32"
    ? join(process.env.LOCALAPPDATA ?? homedir(), "AssetAtlas", "ue-convert")
    : join(homedir(), ".cache", "asset-atlas", "ue-convert");
const work = resolve(process.argv[2] ?? defaultWork);
const src = join(work, "src");
const bin = join(work, "bin");
const exe = join(bin, platform() === "win32" ? "ThreeNativeConverter.exe" : "ThreeNativeConverter");
const fbxExe = join(bin, platform() === "win32" ? "glb2fbx.exe" : "glb2fbx");
const ue4dir = join(work, "ue4src");
const rid = `${platform() === "win32" ? "win" : platform() === "darwin" ? "osx" : "linux"}-${arch() === "arm64" ? "arm64" : "x64"}`;
const run = (cmd, args, cwd) => execFileSync(cmd, args, { cwd, stdio: ["ignore", "inherit", "inherit"] });

const url = `https://raw.githubusercontent.com/${ADAPTER.repo}/${ADAPTER.commit}/${ADAPTER.path}`;
const res = await fetch(url);
if (!res.ok) throw new Error(`Could not fetch the converter adapter (${res.status}).`);
const text = await res.text();
const got = createHash("sha256").update(text).digest("hex");
if (got !== ADAPTER.sha256) throw new Error(`Adapter checksum mismatch: ${got}`);

mkdirSync(work, { recursive: true });
const adapterFile = join(work, "cue4parse-adapter.mjs");
// The module only exports string constants, so stripping it to plain JS is enough to import it.
writeFileSync(adapterFile, text);
const m = await import(pathToFileURL(adapterFile).href);

function glb2fbxCurrent() {
  if (!existsSync(fbxExe)) return false;
  try {
    return execFileSync(fbxExe, ["--version"]).toString().trim() === GLB2FBX_VERSION;
  } catch {
    return false;
  }
}

/** Builds glb2fbx (GLB to FBX for Unity) into bin, next to the converter. */
function buildGlb2Fbx() {
  const dir = join(work, "glb2fbx");
  rmSync(dir, { recursive: true, force: true });
  mkdirSync(dir, { recursive: true });
  writeFileSync(join(dir, "glb2fbx.csproj"), GLB2FBX_PROJECT);
  writeFileSync(join(dir, "Program.cs"), GLB2FBX_PROGRAM);
  run("dotnet", ["publish", "glb2fbx.csproj", "-c", "Release", "-r", rid, "--self-contained", "true", "-o", bin, "-v", "quiet"], dir);
}

/** A Python 3.10+ interpreter's absolute path, or null. Windows' "python" Store alias exits with an
 * error instead of running, so it is passed over like any interpreter that doesn't answer. */
function findPython() {
  const candidates =
    platform() === "win32"
      ? [["py", ["-3"]], ["python", []], ["python3", []]]
      : [["python3", []], ["python", []]];
  const probe = "import sys; print(sys.version_info >= (3, 10)); print(sys.executable)";
  for (const [cmd, pre] of candidates) {
    try {
      const out = execFileSync(cmd, [...pre, "-I", "-c", probe], { timeout: 30_000, stdio: ["ignore", "pipe", "ignore"] })
        .toString()
        .trim()
        .split(/\r?\n/);
      if (out[0] === "True" && out[1] && existsSync(out[1])) return out[1];
    } catch {
      // not installed, or not runnable
    }
  }
  return null;
}

function ue4srcCurrent() {
  try {
    const python = readFileSync(join(ue4dir, "python.txt"), "utf8").trim();
    return readFileSync(join(ue4dir, "VERSION"), "utf8").trim() === UE4SRC_VERSION && existsSync(python);
  } catch {
    return false;
  }
}

/** Installs the Unreal 4 reader into <work>/ue4src (outside bin, which a converter rebuild clears).
 * The app writes the driver script itself, so a new app version needs no rebuild here. */
async function installUe4Src() {
  const python = findPython();
  if (!python) {
    console.error(
      "warning: Python 3.10 or newer was not found, so meshes saved by Unreal 4 can't be exported. Install Python and build again to add them.",
    );
    return;
  }
  const staging = join(work, "ue4src.new");
  rmSync(staging, { recursive: true, force: true });
  for (const [file, sha256] of Object.entries(UASSET2BLEND.files)) {
    const res = await fetch(`https://raw.githubusercontent.com/${UASSET2BLEND.repo}/${UASSET2BLEND.commit}/${file}`);
    if (!res.ok) throw new Error(`Could not fetch uasset2blend ${file} (${res.status}).`);
    const bytes = Buffer.from(await res.arrayBuffer());
    const got = createHash("sha256").update(bytes).digest("hex");
    if (got !== sha256) throw new Error(`uasset2blend ${file} checksum mismatch: ${got}`);
    const target = join(staging, "lib", file === "LICENSE" ? "uasset2blend/LICENSE" : file);
    mkdirSync(dirname(target), { recursive: true });
    writeFileSync(target, bytes);
  }
  writeFileSync(join(staging, "python.txt"), python + "\n");
  writeFileSync(join(staging, "VERSION"), UE4SRC_VERSION + "\n");
  rmSync(ue4dir, { recursive: true, force: true });
  renameSync(staging, ue4dir);
}

if (!ue4srcCurrent()) await installUe4Src();

if (existsSync(exe)) {
  const v = execFileSync(exe, ["--version"]).toString().trim();
  if (v.endsWith(m.CUE4PARSE_SOURCE.version)) {
    if (!glb2fbxCurrent()) buildGlb2Fbx();
    console.log(exe);
    process.exit(0);
  }
}

rmSync(src, { recursive: true, force: true });
mkdirSync(src, { recursive: true });
run("git", ["init", "-q"], src);
run("git", ["remote", "add", "origin", m.CUE4PARSE_SOURCE.repository], src);
run("git", ["fetch", "-q", "--depth", "1", "origin", m.CUE4PARSE_SOURCE.commit], src);
run("git", ["checkout", "-q", "--detach", "FETCH_HEAD"], src);
writeFileSync(join(src, "threenative.patch"), m.CUE4PARSE_PATCH);
run("git", ["apply", "threenative.patch"], src);
const proj = join(src, "ThreeNativeConverter");
mkdirSync(proj, { recursive: true });
writeFileSync(join(proj, "ThreeNativeConverter.csproj"), m.CUE4PARSE_PROJECT);
writeFileSync(join(proj, "Program.cs"), m.CUE4PARSE_PROGRAM);
writeFileSync(join(proj, "EngineContent.cs"), m.CUE4PARSE_ENGINE_CONTENT);

rmSync(bin, { recursive: true, force: true });
run(
  "dotnet",
  ["publish", join(proj, "ThreeNativeConverter.csproj"), "-c", "Release", "-r", rid, "--self-contained", "true", "-o", bin, "-v", "quiet"],
  src,
);
buildGlb2Fbx();
console.log(exe);

