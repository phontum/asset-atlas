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
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import { homedir, platform, arch } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

const ADAPTER = {
  repo: "ThreeNativeHQ/threenative-asset-mcp",
  commit: "62fc8461d2e86daa5e63358f7f13994d3686faa0",
  path: "src/unreal/cue4parse-adapter.ts",
  sha256: "f613fab50079f9fd0f2a530b6fc7b84243734baef78f246ded37f46e66657506",
};

const defaultWork =
  platform() === "win32"
    ? join(process.env.LOCALAPPDATA ?? homedir(), "AssetAtlas", "ue-convert")
    : join(homedir(), ".cache", "asset-atlas", "ue-convert");
const work = resolve(process.argv[2] ?? defaultWork);
const src = join(work, "src");
const bin = join(work, "bin");
const exe = join(bin, platform() === "win32" ? "ThreeNativeConverter.exe" : "ThreeNativeConverter");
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

if (existsSync(exe)) {
  const v = execFileSync(exe, ["--version"]).toString().trim();
  if (v.endsWith(m.CUE4PARSE_SOURCE.version)) {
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

const rid = `${platform() === "win32" ? "win" : platform() === "darwin" ? "osx" : "linux"}-${arch() === "arm64" ? "arm64" : "x64"}`;
rmSync(bin, { recursive: true, force: true });
run(
  "dotnet",
  ["publish", join(proj, "ThreeNativeConverter.csproj"), "-c", "Release", "-r", rid, "--self-contained", "true", "-o", bin, "-v", "quiet"],
  src,
);
console.log(exe);
