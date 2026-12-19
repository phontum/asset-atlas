import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

export interface AssetVersion {
  artifactId: string;
  engineVersions: string[];
}

/** One combined-search result; `tier` 1 matched title/categories/tags, 2 only a Fab description. */
export interface Hit {
  source: "fab" | LibraryKey;
  id: string;
  tier: number;
}

export interface LibraryItem {
  assetId: string;
  namespace: string;
  title: string;
  thumbnail: string | null;
  /** Category names, e.g. "Medieval". */
  categories: string[];
  versions: AssetVersion[];
  downloaded: string[];
  incomplete: string[];
}

export interface DownloadJob {
  assetId: string;
  namespace: string;
  title: string;
  artifactId: string;
  engineVersion: string;
  onlyFiles: string[] | null;
}

export type JobState =
  | "checking"
  | "claiming"
  | "queued"
  | "fetchingManifest"
  | "downloading"
  | "copying"
  | "done"
  | "failed"
  | "cancelled";

export interface Progress {
  /** Queue row id: asset id for downloads, `copy:{assetId}:{project}` for copies. */
  key: string;
  kind: "download" | "copy" | "free" | "freeCopy" | "claim" | "pack";
  /** Project name for copies. */
  target: string | null;
  assetId: string;
  title: string;
  engineVersion: string;
  state: JobState;
  doneBytes: number;
  totalBytes: number;
  bytesPerSec: number;
  message: string | null;
}

export type FileStatus =
  | { kind: "ok" }
  | { kind: "missing" }
  | { kind: "sizeMismatch"; expected: number; actual: number }
  | { kind: "hashMismatch" };

export interface VerifyReport {
  folder: string;
  total: number;
  ok: number;
  bad: [string, FileStatus][];
}

export interface SizeInfo {
  install: number;
  download: number;
}

export type Engine = "unreal" | "unity" | "godot";

export interface UeProject {
  name: string;
  engine: Engine;
  /** Unreal: the .uproject file. Unity and Godot: the project folder. */
  path: string;
  dir: string;
  engineVersion: string | null;
  lastOpened: string | null;
}

export type PackKind =
  | "staticMesh"
  | "skeletalMesh"
  | "material"
  | "materialInstance"
  | "materialFunction"
  | "texture"
  | "level"
  | "blueprint"
  | "animation"
  | "audio"
  | "effect"
  | "otherAsset"
  | "nonAsset";

/** One file inside a Fab pack's manifest. */
export interface PackFile {
  path: string;
  /** Unreal package path (`/Game/...`) for .uasset/.umap files. */
  package: string | null;
  kind: PackKind;
  size: number;
}

export interface PackView {
  artifact: string;
  build: string;
  engine: string;
  files: PackFile[];
  /** Files already rebuilt in the pack cache. */
  staged: string[];
  packBytes: number;
  packDownloadBytes: number;
}

export interface DownloadPlan {
  files: string[];
  missing: string[];
  fileBytes: number;
  chunks: number;
  downloadBytes: number;
  cachedBytes: number;
  packDownloadBytes: number;
}

export interface DepRow {
  package: string;
  path: string;
  kind: PackKind;
  class: string;
  size: number;
  usedBy: string[];
  root: boolean;
}

/** A selected static mesh the converter can't read (so it can't be exported to Unity), and why. */
export interface BlockedMesh {
  path: string;
  name: string;
  reason: string;
}

export interface DepView {
  rows: DepRow[];
  external: string[];
  skipped: string[];
  failed: string[];
  blocked: BlockedMesh[];
  plan: DownloadPlan;
  headerBytes: number;
}

export interface PackJob {
  artifact: string;
  roots: string[];
  full: boolean;
  unityProject?: string | null;
  unityName?: string | null;
  pipeline?: "auto" | "hdrp" | "urp" | "builtin" | null;
  /** Mesh file format; GLB when left out. */
  format?: "glb" | "fbx" | null;
}

export interface ConverterStatus {
  path: string | null;
  /** Whether glb2fbx is installed next to the converter (FBX export). */
  fbx: boolean;
  /** Whether the Unreal 4 reader is installed next to the converter (meshes saved by Unreal 4.26/4.27). */
  ue4: boolean;
}

export interface CacheUsage {
  chunks: number;
  files: number;
  limitMb: number;
  dir: string;
}

/** A Fab store listing (Unreal Engine listings only). */
export interface StoreListing {
  uid: string;
  title: string;
  seller: string;
  thumbnail: string | null;
  listingType: string;
  /** Has a free license now. */
  free: boolean;
  /** Starting price (USD) for paid listings. */
  price: string | null;
  url: string;
  unreal: boolean;
}

export interface StorePage {
  /** Listings not already in the user's Fab library. */
  listings: StoreListing[];
  next: string | null;
  /** Free listings here the fab.com account already owns. */
  owned: string[];
  /** fab.com answered as signed in (asked for free results only). */
  signedIn: boolean;
}

export type ClaimOutcome =
  | { kind: "claimed" | "alreadyOwned" | "needsCheckout" | "notUnreal" }
  | { kind: "failed"; message: string };

export interface ClaimReport {
  items: { uid: string; title: string; outcome: ClaimOutcome }[];
  stopped: string | null;
}

export interface PicksView {
  picks: StoreListing[];
  /** Picks the fab.com account owns; null when fab.com is signed out. */
  owned: string[] | null;
  /** When the free period ends (UTC, ISO). */
  ends: string | null;
  checkedAt: number | null;
}

export interface FreeAddCheck {
  size: string;
  needsDownload: boolean;
  conflicts: number;
}

export type VersionCheck = "same" | "assetOlder" | "assetNewer" | "unknown";
export type ConflictPolicy = "overwrite" | "skip";

export interface AddCheck {
  assetId: string;
  title: string;
  useVersion: string;
  needsDownload: boolean;
  versionCheck: VersionCheck;
  message: string | null;
  conflicts: number;
}

export type LibraryKey = "polyhaven" | "ambientcg";
export type AssetKind = "material" | "hdri" | "model" | "decal" | "other";

export interface License {
  slug: string;
  label: string;
  url: string;
  /** May be used in something sold or published commercially. */
  commercial: boolean;
  /** The author must be credited. */
  attribution: boolean;
}

export interface CatalogItem {
  source: "polyHaven" | "ambientCg";
  id: string;
  title: string;
  kind: AssetKind;
  categories: string[];
  tags: string[];
  thumbnail: string | null;
  pageUrl: string;
  author: string | null;
  license: License;
  sizes: string[];
}

export interface CatalogView {
  items: CatalogItem[];
  /** Unix seconds. */
  fetchedAt: number;
  /** Set when the refresh failed and the saved list is shown. */
  note: string | null;
  /** The saved list is over a day old: refresh it in the background. */
  stale: boolean;
}

/** Sizes of one asset in the free-library folder. */
export interface AssetState {
  complete: string[];
  incomplete: string[];
}

export type FreeStart = "queued" | "alreadyComplete" | "alreadyQueued" | "noFolder";

export const api = {
  authStatus: () => invoke<string | null>("auth_status"),
  openLoginWindow: () => invoke<void>("open_login_window"),
  submitAuthCode: (code: string) => invoke<string>("submit_auth_code", { code }),
  logout: () => invoke<void>("logout"),
  getLibrary: (refresh: boolean) => invoke<LibraryItem[]>("get_library", { refresh }),
  /** The cached library, without touching the Epic session (null when there's no cache). */
  getCachedLibrary: () => invoke<LibraryItem[] | null>("get_cached_library"),
  /** Ordered hits for the All tab: Fab first, then the free libraries. */
  searchAll: (query: string, sources: string[]) => invoke<Hit[]>("search_all", { query, sources }),
  getVault: () => invoke<string | null>("get_vault"),
  setVault: (path: string) => invoke<void>("set_vault", { path }),
  verifyAsset: (assetId: string, engineVersion: string) =>
    invoke<VerifyReport>("verify_asset", { assetId, engineVersion }),
  startDownloads: (jobs: DownloadJob[]) => invoke<string[]>("start_downloads", { jobs }),
  cancelDownload: (assetId: string) => invoke<void>("cancel_download", { assetId }),
  setParallel: (n: number) => invoke<void>("set_parallel", { n }),
  getParallel: () => invoke<number>("get_parallel"),
  getCachedSizes: () => invoke<Record<string, SizeInfo>>("get_cached_sizes"),
  getAssetSize: (assetId: string, namespace: string, artifactId: string) =>
    invoke<SizeInfo>("get_asset_size", { assetId, namespace, artifactId }),
  listProjects: () => invoke<UeProject[]>("list_projects"),
  packOpen: (assetId: string, namespace: string, title: string, artifactId: string, engineVersion: string) =>
    invoke<PackView>("pack_open", { assetId, namespace, title, artifactId, engineVersion }),
  packDeps: (artifact: string, roots: string[], full: boolean) =>
    invoke<DepView>("pack_deps", { artifact, roots, full }),
  packThumbnail: (artifact: string, path: string) => invoke<string | null>("pack_thumbnail", { artifact, path }),
  packStart: (job: PackJob) => invoke<string>("pack_start", { job }),
  packCacheUsage: () => invoke<CacheUsage>("pack_cache_usage"),
  packCacheSetLimit: (mb: number) => invoke<CacheUsage>("pack_cache_set_limit", { mb }),
  packCacheClear: (what: "chunks" | "all", busy: boolean) => invoke<CacheUsage>("pack_cache_clear", { what, busy }),
  converterStatus: () => invoke<ConverterStatus>("converter_status"),
  setConverter: (path: string) => invoke<ConverterStatus>("set_converter", { path }),
  /** Shows a downloaded pack file, the pack's cache folder (`path` ""), or the whole cache (`artifact` ""). */
  packReveal: (artifact: string, path: string) => invoke<void>("pack_reveal", { artifact, path }),
  packRevealJob: (key: string) => invoke<void>("pack_reveal_job", { key }),
  revealDownload: (assetId: string, title: string, engineVersion: string) =>
    invoke<void>("reveal_download", { assetId, title, engineVersion }),
  installConverter: () => invoke<boolean>("install_converter"),
  addProject: (path: string) => invoke<UeProject>("add_project", { path }),
  checkAddToProject: (assetIds: string[], projectPath: string, preferred: Record<string, string>) =>
    invoke<AddCheck[]>("check_add_to_project", { assetIds, projectPath, preferred }),
  startAddToProject: (
    assetIds: string[],
    projectPath: string,
    preferred: Record<string, string>,
    policy: ConflictPolicy,
  ) => invoke<string[]>("start_add_to_project", { assetIds, projectPath, preferred, policy }),
  repairAsset: (assetId: string, engineVersion: string, files: string[]) =>
    invoke<void>("repair_asset", { assetId, engineVersion, files }),
  getCatalog: (lib: LibraryKey, refresh: boolean) => invoke<CatalogView>("get_catalog", { lib, refresh }),
  getFreeStates: (lib: LibraryKey) => invoke<Record<string, AssetState>>("get_free_states", { lib }),
  getFreeLibrary: () => invoke<string | null>("get_free_library"),
  setFreeLibrary: (path: string) => invoke<void>("set_free_library", { path }),
  getFreeSize: () => invoke<string>("get_free_size"),
  setFreeSize: (size: string) => invoke<void>("set_free_size", { size }),
  getLastTab: () => invoke<string>("get_last_tab"),
  setLastTab: (tab: string) => invoke<void>("set_last_tab", { tab }),
  startFreeDownload: (lib: LibraryKey, id: string, size: string) =>
    invoke<FreeStart>("start_free_download", { lib, id, size }),
  storeSearch: (query: string, free: boolean, cursor: string | null) =>
    invoke<StorePage>("store_search", { query, free, cursor }),
  getFabStore: () => invoke<string | null>("get_fab_store"),
  /** Claims the given listings, or every free result of `query`. False if already queued. */
  startClaim: (items: { uid: string; title: string }[] | null, query: string | null) =>
    invoke<boolean>("start_claim", { items, query }),
  claimReport: (key: string) => invoke<ClaimReport | null>("claim_report", { key }),
  /** Shows the fab.com window, to sign in. */
  fabShow: () => invoke<void>("fab_show"),
  /** Free picks badge count; checks fab.com at most every 6 hours. */
  picksBadge: () => invoke<number>("picks_badge"),
  /** The current free picks for the dialog (marks them seen). */
  freePicks: (refresh: boolean) => invoke<PicksView>("free_picks", { refresh }),
  setFabStore: (accepted: boolean) => invoke<void>("set_fab_store", { accepted }),
  checkFreeAdd: (lib: LibraryKey, id: string, projectPath: string) =>
    invoke<FreeAddCheck>("check_free_add", { lib, id, projectPath }),
  /** False when the same add is already queued. */
  startFreeAdd: (lib: LibraryKey, id: string, projectPath: string, policy: ConflictPolicy) =>
    invoke<boolean>("start_free_add", { lib, id, projectPath, policy }),
};

export const events = {
  onAuthChanged: (cb: (name: string | null) => void): Promise<UnlistenFn> =>
    listen<string | null>("auth-changed", (e) => cb(e.payload)),
  onAuthError: (cb: (msg: string) => void): Promise<UnlistenFn> =>
    listen<string>("auth-error", (e) => cb(e.payload)),
  /** Signed in, but the sign-in couldn't be stored in the system keychain. */
  onAuthWarning: (cb: (msg: string) => void): Promise<UnlistenFn> =>
    listen<string>("auth-warning", (e) => cb(e.payload)),
  onProgress: (cb: (p: Progress) => void): Promise<UnlistenFn> =>
    listen<Progress>("download-progress", (e) => cb(e.payload)),
  onVerifyProgress: (cb: (p: { assetId: string; done: number; total: number }) => void): Promise<UnlistenFn> =>
    listen("verify-progress", (e) => cb(e.payload as { assetId: string; done: number; total: number })),
};
