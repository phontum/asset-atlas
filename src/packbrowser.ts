// Pack browser: the files inside one Fab pack, their dependencies and download cost, and
// selective download / Unity export. Opened from a library row's "Browse contents" button.
import { open } from "@tauri-apps/plugin-dialog";
import {
  api,
  type BlockedMesh,
  type CacheUsage,
  type DepView,
  type LibraryItem,
  type PackFile,
  type PackKind,
  type PackView,
  type Progress,
  type UeProject,
} from "./api";

export interface PackCtx {
  toast: (msg: string) => void;
  ask: (
    title: string,
    body: (Node | string)[],
    buttons: { label: string; value: string; primary?: boolean }[],
  ) => Promise<string | null>;
  pickProject: (engines: ["unity"]) => Promise<UeProject | null>;
  /** Whether any pack job is still running (cache clearing waits for them). */
  packJobsActive: () => boolean;
}

function el<K extends keyof HTMLElementTagNameMap>(
  tag: K,
  props: Partial<HTMLElementTagNameMap[K]> & { className?: string } = {},
  ...children: (Node | string | null | false)[]
): HTMLElementTagNameMap[K] {
  const e = document.createElement(tag);
  Object.assign(e, props);
  for (const c of children) if (c !== null && c !== false) e.append(c);
  return e;
}

function fmtBytes(n: number): string {
  const u = ["B", "KB", "MB", "GB", "TB"];
  let i = 0;
  while (n >= 1024 && i < u.length - 1) {
    n /= 1024;
    i++;
  }
  return `${n.toFixed(i === 0 ? 0 : 1)} ${u[i]}`;
}

const FILTERS: { id: string; label: string; kinds: PackKind[] | null }[] = [
  { id: "meshes", label: "Meshes", kinds: ["staticMesh", "skeletalMesh"] },
  { id: "materials", label: "Materials", kinds: ["material", "materialInstance"] },
  { id: "textures", label: "Textures", kinds: ["texture"] },
  { id: "all", label: "Everything", kinds: null },
];

const KIND_LABEL: Record<PackKind, string> = {
  staticMesh: "Mesh",
  skeletalMesh: "Skeletal mesh",
  material: "Material",
  materialInstance: "Material instance",
  materialFunction: "Material function",
  texture: "Texture",
  level: "Level",
  blueprint: "Blueprint",
  animation: "Animation",
  audio: "Audio",
  effect: "Effect",
  otherAsset: "Asset",
  nonAsset: "File",
};

const PAGE = 300;
const baseName = (p: string) => (p.split("/").pop() ?? p).replace(/\.(uasset|umap)$/i, "");
const folderOf = (p: string) => p.split("/").slice(0, -1).join("/");

let current: { artifact: string; refresh: () => void } | null = null;

/** Called for every queue update; a finished pack job refreshes the open browser. */
export function onPackProgress(p: Progress) {
  if (p.kind !== "pack" || !current) return;
  if (p.state === "done" || p.state === "failed" || p.state === "cancelled") current.refresh();
}

export async function openPackBrowser(item: LibraryItem, engine: string, artifactId: string, ctx: PackCtx) {
  const dlg = el("dialog", { className: "pack" });
  const status = el("p", { className: "muted", textContent: "Loading the pack's file list (no asset data yet)…" });
  dlg.append(
    el(
      "header",
      { className: "pack-head" },
      el("h2", { textContent: item.title }),
      el("span", { className: "muted", textContent: `UE ${engine}` }),
      el("button", { className: "pack-close", textContent: "Close", onclick: () => dlg.close() }),
    ),
    status,
  );
  dlg.addEventListener("close", () => {
    current = null;
    observer.disconnect();
    dlg.remove();
  });
  document.body.append(dlg);
  dlg.showModal();

  const observer = new IntersectionObserver(onVisible, { root: null, rootMargin: "200px" });
  let pack: PackView;
  try {
    pack = await api.packOpen(item.assetId, item.namespace, item.title, artifactId, engine);
  } catch (e) {
    status.textContent = `Could not open this pack: ${e}`;
    status.className = "error";
    return;
  }
  status.remove();

  // ───── state ─────
  const staged = new Set(pack.staged);
  const selected = new Set<string>();
  let filter = "meshes";
  let query = "";
  let shown = PAGE;
  let full = false;
  let deps: DepView | null = null;
  let depsError = "";
  let depsBusy = false;
  let depsSeq = 0;
  let depsTimer = 0;
  let thumbsOn = localStorage.getItem("packThumbs") !== "off";
  const thumbs = new Map<string, string | null>();

  // ───── layout ─────
  const search = el("input", {
    className: "search",
    placeholder: "Search names and folders",
    type: "search",
  });
  search.oninput = () => {
    query = search.value;
    shown = PAGE;
    drawList();
  };
  const chips = el("span", { className: "chips" });
  const thumbBox = el("input", { type: "checkbox", checked: thumbsOn });
  thumbBox.onchange = () => {
    thumbsOn = thumbBox.checked;
    localStorage.setItem("packThumbs", thumbsOn ? "on" : "off");
    drawList();
  };
  const count = el("span", { className: "count" });
  const list = el("div", { className: "pack-list" });
  const side = el("aside", { className: "pack-side" });
  const foot = el("footer", { className: "pack-foot" });
  dlg.append(
    el(
      "div",
      { className: "toolbar wrap" },
      search,
      chips,
      el(
        "label",
        { className: "muted small", title: "Thumbnails are read from package headers: a few hundred KB each, once." },
        thumbBox,
        " Thumbnails",
      ),
      count,
    ),
    el("div", { className: "pack-body" }, list, side),
    foot,
  );

  function visibleFiles(): PackFile[] {
    const kinds = FILTERS.find((f) => f.id === filter)?.kinds ?? null;
    const words = query.toLowerCase().split(/\s+/).filter(Boolean);
    return pack.files.filter(
      (f) =>
        (kinds === null || kinds.includes(f.kind)) &&
        words.every((w) => f.path.toLowerCase().includes(w)),
    );
  }

  function drawChips() {
    chips.replaceChildren(
      ...FILTERS.map((f) => {
        const n = f.kinds ? pack.files.filter((x) => f.kinds!.includes(x.kind)).length : pack.files.length;
        return el("button", {
          className: f.id === filter ? "chip on" : "chip",
          textContent: `${f.label} (${n})`,
          onclick: () => {
            filter = f.id;
            shown = PAGE;
            drawChips();
            drawList();
          },
        });
      }),
    );
  }

  function drawList() {
    observer.disconnect();
    const files = visibleFiles();
    count.textContent = `${files.length} of ${pack.files.length} files · pack ${fmtBytes(pack.packDownloadBytes)} to download`;
    const rows = files.slice(0, shown).map(fileRow);
    list.replaceChildren(
      ...([
      ...rows,
      files.length > shown
        ? el("button", {
            className: "more",
            textContent: `Show ${Math.min(PAGE, files.length - shown)} more`,
            onclick: () => {
              shown += PAGE;
              drawList();
            },
          })
        : files.length
          ? null
          : el("p", { className: "empty", textContent: "Nothing matches." }),
      ].filter((n): n is HTMLElement => n !== null)),
    );
  }

  function fileRow(f: PackFile): HTMLElement {
    const box = el("input", { type: "checkbox", checked: selected.has(f.path), disabled: !f.package });
    box.onchange = () => {
      box.checked ? selected.add(f.path) : selected.delete(f.path);
      selectionChanged();
    };
    const thumb = el("div", { className: "thumb" });
    if (thumbsOn && f.package) {
      thumb.dataset.path = f.path;
      const known = thumbs.get(f.path);
      if (known) thumb.append(el("img", { src: known, alt: "" }));
      else if (known === undefined) observer.observe(thumb);
    }
    return el(
      "label",
      { className: selected.has(f.path) ? "pack-row on" : "pack-row", title: f.path },
      box,
      thumb,
      el(
        "span",
        { className: "pack-name" },
        el("span", { textContent: baseName(f.path) }),
        el("span", { className: "muted small", textContent: folderOf(f.path) }),
      ),
      el("span", { className: "muted small", textContent: KIND_LABEL[f.kind] }),
      el("span", { className: "num small", textContent: fmtBytes(f.size) }),
      staged.has(f.path)
        ? el("button", {
            className: "link small",
            textContent: "Open",
            title: "Downloaded. Show this file in the file manager",
            onclick: (e: MouseEvent) => {
              // The row is a label: don't toggle its checkbox.
              e.preventDefault();
              api.packReveal(pack.artifact, f.path).catch((err) => ctx.toast(String(err)));
            },
          })
        : el("span"),
    );
  }

  // Thumbnails: read lazily for rows on screen, a few at a time.
  const thumbQueue: HTMLElement[] = [];
  let thumbRunning = 0;
  function onVisible(entries: IntersectionObserverEntry[]) {
    for (const e of entries)
      if (e.isIntersecting) {
        observer.unobserve(e.target);
        thumbQueue.push(e.target as HTMLElement);
      }
    pumpThumbs();
  }
  function pumpThumbs() {
    while (thumbRunning < 4 && thumbQueue.length) {
      const host = thumbQueue.shift()!;
      const path = host.dataset.path!;
      if (!host.isConnected || thumbs.has(path)) continue;
      thumbRunning++;
      api
        .packThumbnail(pack.artifact, path)
        .then((url) => {
          thumbs.set(path, url);
          if (url && host.isConnected) host.replaceChildren(el("img", { src: url, alt: "" }));
          if (!url) host.classList.add("none");
        })
        .catch(() => thumbs.set(path, null))
        .finally(() => {
          thumbRunning--;
          pumpThumbs();
        });
    }
  }

  // ───── selection, dependencies and size ─────
  function selectionChanged() {
    drawList();
    clearTimeout(depsTimer);
    if (!selected.size) {
      deps = null;
      depsError = "";
      depsBusy = false;
      drawSide();
      return;
    }
    depsBusy = true;
    drawSide();
    depsTimer = window.setTimeout(resolveDeps, 400);
  }

  async function resolveDeps() {
    const seq = ++depsSeq;
    depsBusy = true;
    drawSide();
    try {
      const d = await api.packDeps(pack.artifact, [...selected], full);
      if (seq !== depsSeq) return;
      deps = d;
      depsError = "";
    } catch (e) {
      if (seq !== depsSeq) return;
      deps = null;
      depsError = String(e);
    }
    depsBusy = false;
    drawSide();
  }

  const fullBox = el("input", { type: "checkbox" });
  fullBox.onchange = () => {
    full = fullBox.checked;
    if (selected.size) {
      depsBusy = true;
      drawSide();
      void resolveDeps();
    }
  };

  function drawSide() {
    const sel = [...selected];
    const meshes = sel.filter((p) => pack.files.find((f) => f.path === p)?.kind === "staticMesh");
    const parts: (Node | null)[] = [
      el("h3", { textContent: sel.length ? `Selected (${sel.length})` : "Nothing selected" }),
    ];
    if (!sel.length) {
      parts.push(
        el("p", {
          className: "muted small",
          textContent:
            "Tick meshes (or any assets) on the left. Their materials and textures are found automatically, and you see the download size before anything is downloaded.",
        }),
      );
      side.replaceChildren(...parts.filter((n): n is Node => n !== null));
      return;
    }
    parts.push(
      el(
        "div",
        { className: "pack-picked" },
        ...sel.map((p) =>
          el(
            "span",
            { className: "tag" },
            baseName(p),
            el("button", {
              className: "x",
              textContent: "×",
              title: "Remove",
              onclick: () => {
                selected.delete(p);
                selectionChanged();
              },
            }),
          ),
        ),
      ),
      el(
        "label",
        {
          className: "muted small",
          title: "Material functions, parameter collections and virtual textures aren't needed to export meshes.",
        },
        fullBox,
        " Include material graph internals",
      ),
    );
    if (depsBusy) parts.push(el("p", { className: "muted", textContent: "Resolving dependencies (reads package headers)…" }));
    else if (depsError) parts.push(el("p", { className: "error", textContent: depsError }));
    else if (deps) {
      const p = deps.plan;
      const blocked = new Set(deps.blocked.map((b) => b.path));
      const exportable = meshes.filter((m) => !blocked.has(m));
      const share = (100 * (p.downloadBytes + p.cachedBytes)) / Math.max(1, p.packDownloadBytes);
      parts.push(
        el(
          "div",
          { className: "pack-plan" },
          el("div", { className: "big", textContent: p.downloadBytes ? `${fmtBytes(p.downloadBytes)} to download` : "Nothing to download" }),
          el("div", {
            className: "muted small",
            textContent: `${deps.rows.length} packages, ${p.files.length} files (${fmtBytes(p.fileBytes)} on disk) · ${p.chunks} chunks${p.cachedBytes ? `, ${fmtBytes(p.cachedBytes)} already cached` : ""}`,
          }),
          el("div", {
            className: "muted small",
            textContent: `${share < 0.01 ? "<0.01" : share.toFixed(2)}% of the whole pack (${fmtBytes(p.packDownloadBytes)})`,
          }),
        ),
        el(
          "div",
          { className: "row" },
          el("button", { textContent: "Download", onclick: () => void start(null) }),
          el("button", {
            className: "primary",
            textContent: "Export to Unity…",
            disabled: !exportable.length,
            title: !meshes.length
              ? "Select at least one static mesh to export"
              : !exportable.length
                ? "None of the selected meshes can be exported (see below)"
                : "",
            onclick: () => void exportUnity(),
          }),
        ),
      );
      if (deps.blocked.length) parts.push(blockedNote(deps.blocked, exportable.length));
      parts.push(depList());
      if (deps.skipped.length) parts.push(detailsList(`Left out: material graph internals (${deps.skipped.length})`, deps.skipped));
      if (deps.external.length) parts.push(detailsList(`Engine content, not in the pack (${deps.external.length})`, deps.external));
      if (deps.failed.length) parts.push(detailsList(`Could not read (${deps.failed.length})`, deps.failed, "error"));
    }
    side.replaceChildren(...parts.filter((n): n is Node => n !== null));
  }

  /** Why some selected meshes can't go to Unity, so it isn't a surprise after the download. */
  function blockedNote(blocked: BlockedMesh[], exportable: number): HTMLElement {
    const reasons = [...new Set(blocked.map((b) => b.reason))];
    return el(
      "div",
      { className: "pack-warn" },
      el("p", {
        className: "small",
        textContent: exportable
          ? `${blocked.length} selected mesh${blocked.length === 1 ? "" : "es"} can't be exported to Unity and will be skipped; the other ${exportable} can. Downloading still works for all of them.`
          : `${blocked.length === 1 ? "This mesh" : "These meshes"} can't be exported to Unity. Downloading the files still works.`,
      }),
      ...reasons.map((r) =>
        el(
          "p",
          { className: "muted small" },
          `${blocked
            .filter((b) => b.reason === r)
            .map((b) => b.name)
            .slice(0, 4)
            .join(", ")}${blocked.filter((b) => b.reason === r).length > 4 ? ` and ${blocked.filter((b) => b.reason === r).length - 4} more` : ""}: ${r}`,
        ),
      ),
    );
  }

  function depList(): HTMLElement {
    const order: PackKind[] = ["staticMesh", "skeletalMesh", "materialInstance", "material", "texture"];
    const rows = [...deps!.rows].sort(
      (a, b) =>
        (order.indexOf(a.kind) + 1 || 99) - (order.indexOf(b.kind) + 1 || 99) || a.package.localeCompare(b.package),
    );
    return el(
      "details",
      { className: "pack-deps", open: rows.length <= 30 },
      el("summary", { textContent: `Packages needed (${rows.length})` }),
      ...rows.map((r) =>
        el(
          "div",
          { className: "dep", title: r.package + (r.usedBy.length ? `\nUsed by ${r.usedBy.join(", ")}` : "") },
          el("span", { className: r.root ? "dep-name root" : "dep-name", textContent: baseName(r.package) }),
          el("span", { className: "muted small", textContent: r.class || KIND_LABEL[r.kind] }),
          el("span", { className: "num small", textContent: fmtBytes(r.size) }),
        ),
      ),
    );
  }

  function detailsList(title: string, items: string[], cls = "muted"): HTMLElement {
    return el(
      "details",
      { className: "pack-deps" },
      el("summary", { textContent: title }),
      ...items.map((t) => el("div", { className: `${cls} small mono`, textContent: t })),
    );
  }

  // ───── jobs ─────
  async function start(project: UeProject | null, pipeline?: string, format?: "glb" | "fbx") {
    try {
      await api.packStart({
        artifact: pack.artifact,
        roots: [...selected],
        full,
        unityProject: project?.dir ?? null,
        unityName: project?.name ?? null,
        pipeline: (pipeline as "auto") ?? null,
        format: format ?? null,
      });
      ctx.toast(project ? `Export to ${project.name} added to the queue.` : "Download added to the queue.");
    } catch (e) {
      ctx.toast(String(e));
    }
  }

  async function exportUnity() {
    if (!(await ensureConverter())) return;
    const project = await ctx.pickProject(["unity"]);
    if (!project) return;
    const status = await api.converterStatus();
    const saved = localStorage.getItem("packFormat") === "fbx" && status.fbx ? "fbx" : "glb";
    const radio = (value: "glb" | "fbx", label: string, hint: string, disabled = false) => {
      const input = el("input", { type: "radio", name: "packFormat", value, checked: value === saved, disabled });
      return el(
        "label",
        { className: disabled ? "fmt muted" : "fmt" },
        input,
        ` ${label} `,
        el("span", { className: "muted small", textContent: hint }),
      );
    };
    const formats = el(
      "div",
      { className: "formats" },
      radio("glb", "GLB", "smaller files; Unity imports it with glTFast, which the bridge installs"),
      radio(
        "fbx",
        "FBX",
        status.fbx ? "Unity imports it natively" : "needs FBX support: use \"Add FBX support\" in the pack browser's footer",
        !status.fbx,
      ),
    );
    const pipeline = await ctx.ask(
      `Export to ${project.name}`,
      [
        el("p", {
          textContent: `Meshes go to Assets/AssetAtlas/Fab/<pack>/<mesh>/ with PNG textures. A small editor package (com.assetatlas.bridge) builds the materials and a prefab when Unity imports them.`,
        }),
        el("p", { textContent: "Mesh format:" }),
        formats,
        el("p", {
          className: "muted small",
          textContent:
            "Fab content is licensed for your own projects under the license shown on its listing; a LICENSE.txt is written next to each export as a reminder. Check the listing if it is marked Unreal Engine only.",
        }),
        el("p", { textContent: "Render pipeline for the materials:" }),
      ],
      [
        { label: "Cancel", value: "" },
        { label: "Built-in", value: "builtin" },
        { label: "URP", value: "urp" },
        { label: "HDRP", value: "hdrp" },
        { label: "Detect", value: "auto", primary: true },
      ],
    );
    if (!pipeline) return;
    const format = (formats.querySelector<HTMLInputElement>("input:checked")?.value ?? "glb") as "glb" | "fbx";
    localStorage.setItem("packFormat", format);
    await start(project, pipeline, format);
  }

  async function ensureConverter(): Promise<boolean> {
    if ((await api.converterStatus()).path) return true;
    const a = await ctx.ask(
      "Install the Unreal converter",
      [
        el("p", {
          textContent:
            "Exporting needs a converter that reads Unreal packages without Unreal Engine (CUE4Parse via ThreeNative, both open source). It's built once on this computer, which takes a few minutes and needs Node.js, git and the .NET 10 SDK.",
        }),
        el("p", {
          className: "muted small",
          textContent: "Already built it with tools/ue-convert/build.mjs? Locate ThreeNativeConverter.exe instead.",
        }),
      ],
      [
        { label: "Cancel", value: "" },
        { label: "Locate…", value: "locate" },
        { label: "Install", value: "install", primary: true },
      ],
    );
    if (a === "install") {
      await api.installConverter();
      ctx.toast("Building the converter; it shows in the queue. Export again when it's done.");
    } else if (a === "locate") {
      const file = await open({ filters: [{ name: "Converter", extensions: ["exe", ""] }] });
      if (typeof file === "string") {
        try {
          await api.setConverter(file);
          drawFoot();
          return true;
        } catch (e) {
          ctx.toast(String(e));
        }
      }
    }
    return false;
  }

  // ───── footer: cache and converter ─────
  async function drawFoot() {
    let usage: CacheUsage;
    let conv: string | null;
    let fbx: boolean;
    let ue4: boolean;
    try {
      const [u, st] = await Promise.all([api.packCacheUsage(), api.converterStatus()]);
      usage = u;
      conv = st.path;
      fbx = st.fbx;
      ue4 = st.ue4;
    } catch {
      return;
    }
    const limit = el("input", { type: "number", min: "100", step: "500", value: String(usage.limitMb), className: "limit" });
    limit.onchange = async () => {
      try {
        await api.packCacheSetLimit(Number(limit.value) || usage.limitMb);
        void drawFoot();
      } catch (e) {
        ctx.toast(String(e));
      }
    };
    const clear = (what: "chunks" | "all") => async () => {
      const ok = await ctx.ask(
        what === "all" ? "Clear the whole pack cache?" : "Clear downloaded chunks?",
        [
          el("p", {
            textContent:
              what === "all"
                ? "Deletes downloaded chunks, rebuilt pack files, converted meshes and thumbnails for every pack. Files already exported into Unity projects stay."
                : "Deletes the downloaded chunks. Rebuilt files and conversions stay; new selections download their chunks again.",
          }),
        ],
        [
          { label: "Cancel", value: "" },
          { label: "Clear", value: "yes", primary: true },
        ],
      );
      if (ok !== "yes") return;
      try {
        await api.packCacheClear(what, ctx.packJobsActive());
        if (what === "all") {
          staged.clear();
          thumbs.clear();
          drawList();
        }
        if (selected.size) void resolveDeps();
        void drawFoot();
      } catch (e) {
        ctx.toast(String(e));
      }
    };
    foot.replaceChildren(
      el(
        "span",
        { className: "muted small", title: usage.dir },
        `Pack cache: ${fmtBytes(usage.chunks)} chunks + ${fmtBytes(usage.files)} files · chunk limit `,
      ),
      limit,
      el("span", { className: "muted small", textContent: " MB" }),
      el("button", {
        textContent: "Open folder",
        title: "Show this pack's downloaded files in the file manager",
        onclick: () => api.packReveal(pack.artifact, "").catch((e) => ctx.toast(String(e))),
      }),
      el("button", { textContent: "Clear chunks", onclick: clear("chunks") }),
      el("button", { textContent: "Clear all", onclick: clear("all") }),
      el("span", { className: "spacer" }),
      el("span", {
        className: conv ? "muted small" : "warn small",
        textContent: conv ? "Converter ready" : "Converter not installed",
        title: conv ?? "Needed to export to Unity",
      }),
      conv ? "" : el("button", { textContent: "Install…", onclick: () => void ensureConverter() }),
      conv && !fbx
        ? el("button", {
            textContent: "Add FBX support",
            title: "Builds glb2fbx next to the converter (needs Node.js and the .NET 10 SDK)",
            onclick: async () => {
              await api.installConverter();
              ctx.toast("Building FBX support; it shows in the queue.");
            },
          })
        : "",
      conv && !ue4
        ? el("button", {
            textContent: "Add Unreal 4 support",
            title:
              "Installs a reader for meshes saved by Unreal 4.26/4.27 (uasset2blend, MIT) next to the converter. Needs Python 3.10 or newer.",
            onclick: async () => {
              await api.installConverter();
              ctx.toast("Adding Unreal 4 support; it shows in the queue. If Python 3.10+ isn't installed, install it first.");
            },
          })
        : "",
    );
  }

  current = {
    artifact: pack.artifact,
    refresh: () => {
      // A finished job may have staged files and filled the chunk cache.
      void api
        .packOpen(item.assetId, item.namespace, item.title, artifactId, engine)
        .then((v) => {
          pack = v;
          staged.clear();
          for (const s of v.staged) staged.add(s);
          drawList();
        })
        .catch(() => {});
      if (selected.size) void resolveDeps();
      void drawFoot();
    },
  };

  drawChips();
  drawList();
  drawSide();
  void drawFoot();
}
