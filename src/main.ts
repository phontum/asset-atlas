import { open } from "@tauri-apps/plugin-dialog";
import { startUpdateCheck } from "./update";
import { showFreePicks } from "./fabstore";
import { onPackProgress, openPackBrowser } from "./packbrowser";
import { chooseFreeFolder, hideFreeTab, onFreeJobEnded, renderFreeTab, setFreeAddHandler } from "./free";
import { hideAllTab, markOwned, redrawAllTab, renderAllTab, storeChanged, type AllCtx } from "./all";
import {
  api,
  events,
  type CatalogItem,
  type ConflictPolicy,
  type DownloadJob,
  type Engine,
  type LibraryKey,
  type LibraryItem,
  type Progress,
  type SizeInfo,
  type UeProject,
  type VerifyReport,
} from "./api";

type Filter = "all" | "downloaded" | "incomplete" | "missing";
const PAGE = 200;

const state = {
  /** Fab's limited-time free picks not yet owned (or seen): the "Free this period" badge. */
  picksBadge: 0,
  user: null as string | null,
  items: [] as LibraryItem[],
  search: "",
  filter: "all" as Filter,
  selected: new Set<string>(),
  versionChoice: new Map<string, string>(),
  jobs: new Map<string, Progress>(),
  verifying: new Map<string, string>(),
  limit: PAGE,
  vault: null as string | null,
  loading: false,
  error: null as string | null,
  sizes: new Map<string, SizeInfo | "loading" | "error">(),
};

// ───────────── lazy size lookups (visible rows only, 2 at a time) ─────────────

const sizeQueue: { item: LibraryItem; artifactId: string }[] = [];
let sizeInFlight = 0;
let sizePausedUntil = 0;

function requestSize(item: LibraryItem, artifactId: string) {
  if (state.sizes.has(artifactId)) return;
  state.sizes.set(artifactId, "loading");
  sizeQueue.push({ item, artifactId });
  pumpSizes();
}

function pumpSizes() {
  const wait = sizePausedUntil - Date.now();
  if (wait > 0) {
    setTimeout(pumpSizes, wait);
    return;
  }
  while (sizeInFlight < 2 && sizeQueue.length) {
    const { item, artifactId } = sizeQueue.shift()!;
    sizeInFlight++;
    api
      .getAssetSize(item.assetId, item.namespace, artifactId)
      .then((s) => state.sizes.set(artifactId, s))
      .catch((e) => {
        if (String(e).includes("403")) {
          // Fab is rate-limiting: put it back and pause background lookups for a minute.
          state.sizes.set(artifactId, "loading");
          sizeQueue.unshift({ item, artifactId });
          sizePausedUntil = Date.now() + 60_000;
        } else {
          state.sizes.set(artifactId, "error");
        }
      })
      .finally(() => {
        sizeInFlight--;
        updateSizeCells();
        pumpSizes();
      });
  }
}

const sizeObserver = new IntersectionObserver((entries) => {
  for (const e of entries) {
    if (!e.isIntersecting) continue;
    const cell = e.target as HTMLElement;
    sizeObserver.unobserve(cell);
    const item = state.items.find((i) => i.assetId === cell.dataset.asset);
    if (item && cell.dataset.artifact) requestSize(item, cell.dataset.artifact);
  }
});

function sizeText(artifactId: string | null): { text: string; title: string } {
  const s = artifactId ? state.sizes.get(artifactId) : undefined;
  if (!s || s === "loading") return { text: "…", title: "" };
  if (s === "error") return { text: "?", title: "Size unavailable" };
  return { text: fmtBytes(s.install), title: `Download: ${fmtBytes(s.download)}` };
}

function updateSizeCells() {
  document.querySelectorAll<HTMLElement>("td.size").forEach((td) => {
    const { text, title } = sizeText(td.dataset.artifact ?? null);
    td.textContent = text;
    td.title = title;
  });
}

const app = document.getElementById("app")!;

// ───────────── shell: tab bar, the active tab's view, and the queue (always visible) ─────────────

type Tab = "all" | "fab" | LibraryKey;
const TABS: { id: Tab; label: string }[] = [
  { id: "all", label: "All" },
  { id: "fab", label: "Fab" },
  { id: "polyhaven", label: "Poly Haven" },
  { id: "ambientcg", label: "ambientCG" },
];
let currentTab: Tab = "fab";
const tabBar = document.createElement("nav");
tabBar.className = "tabs";
const view = document.createElement("div");
view.className = "view";
const queueHost = document.createElement("div");
queueHost.className = "queue";

function renderTabs() {
  tabBar.replaceChildren(
    ...TABS.map((t) =>
      el("button", {
        className: `tab ${currentTab === t.id ? "on" : ""}`,
        textContent: t.label,
        onclick: () => showTab(t.id),
      }),
    ),
  );
}

function showTab(t: Tab) {
  const changed = currentTab !== t;
  currentTab = t;
  if (changed) void api.setLastTab(t).catch(() => {});
  renderTabs();
  showView();
}

/** Draws the current tab's view, telling the others they're hidden. */
function showView() {
  const t = currentTab;
  if (t !== "all") hideAllTab();
  if (t === "fab" || t === "all") hideFreeTab();
  if (t === "fab") render();
  else if (t === "all") renderAllTab(view, allCtx);
  else renderFreeTab(t, view, toast);
}

const allCtx: AllCtx = {
  // An empty list means "not loaded yet": the All tab then reads the cached library itself.
  fabItems: () => (state.items.length ? state.items : null),
  setFabItems: (items) => {
    if (!state.items.length) state.items = items;
  },
  fabRow: (item) => row(item, { inAll: true }),
  // Rows from the last draw are gone: stop watching their size cells.
  clearFabRows: () => sizeObserver.disconnect(),
  signedIn: () => state.user !== null,
  toast: (m) => toast(m),
  jobActive: (key) => {
    const p = state.jobs.get(key);
    return !!p && isActive(p);
  },
};

// ───────────── helpers ─────────────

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

const normalize = (s: string) => s.toLowerCase().replace(/[^\p{L}\p{N}]/gu, "");

function fmtBytes(n: number): string {
  const u = ["B", "KB", "MB", "GB", "TB"];
  let i = 0;
  while (n >= 1024 && i < u.length - 1) {
    n /= 1024;
    i++;
  }
  return `${n.toFixed(i === 0 ? 0 : 1)} ${u[i]}`;
}

const verKey = (v: string) => v.split(".").map((p) => parseInt(p, 10) || 0);
const cmpVer = (a: string, b: string) => {
  const [x, y] = [verKey(a), verKey(b)];
  return (x[0] - y[0]) || ((x[1] ?? 0) - (y[1] ?? 0));
};

function allVersions(item: LibraryItem): string[] {
  const s = new Set(item.versions.flatMap((v) => v.engineVersions));
  return [...s].sort(cmpVer).reverse();
}

function chosenVersion(item: LibraryItem): string | null {
  const c = state.versionChoice.get(item.assetId);
  if (c) return c;
  if (item.downloaded.length) return item.downloaded[item.downloaded.length - 1];
  if (item.incomplete.length) return item.incomplete[item.incomplete.length - 1];
  return allVersions(item)[0] ?? null;
}

function jobFor(item: LibraryItem): DownloadJob | null {
  const ver = chosenVersion(item);
  if (!ver) return null;
  const v = item.versions.find((x) => x.engineVersions.includes(ver));
  if (!v) return null;
  return {
    assetId: item.assetId,
    namespace: item.namespace,
    title: item.title,
    artifactId: v.artifactId,
    engineVersion: ver,
    onlyFiles: null,
  };
}

function visibleItems(): LibraryItem[] {
  const q = normalize(state.search);
  return state.items.filter((i) => {
    if (q && !normalize(i.title).includes(q)) return false;
    if (state.filter === "downloaded") return i.downloaded.length > 0;
    if (state.filter === "incomplete") return i.incomplete.length > 0;
    if (state.filter === "missing") return i.downloaded.length === 0;
    return true;
  });
}

const isActive = (p?: Progress) =>
  !!p &&
  (p.state === "queued" ||
    p.state === "fetchingManifest" ||
    p.state === "downloading" ||
    p.state === "copying" ||
    p.state === "checking" ||
    p.state === "claiming");

// ───────────── actions ─────────────

/** Returns true when the list came from Epic (not just the local cache). */
async function loadLibrary(refresh: boolean): Promise<boolean> {
  state.loading = true;
  state.error = null;
  render();
  let fresh = refresh;
  try {
    state.items = await api.getLibrary(refresh);
    if (!refresh && state.items.length === 0) {
      state.items = await api.getLibrary(true);
      fresh = true;
    }
  } catch (e) {
    state.error = String(e);
    if (String(e).includes("Not logged in")) {
      state.user = null;
    }
  } finally {
    state.loading = false;
    render();
  }
  return fresh;
}

/** Re-reads the free picks badge (quiet: a failed check keeps the last count). */
async function updatePicksBadge() {
  const n = await api.picksBadge().catch(() => state.picksBadge);
  if (n !== state.picksBadge) {
    state.picksBadge = n;
    if (currentTab === "fab" && state.user) render();
  }
}

/** Updates the list from Epic in the background (new purchases), keeping the cached list on error. */
async function refreshLibraryQuietly() {
  try {
    state.items = await api.getLibrary(true);
    renderTable();
  } catch {
    // offline or rate-limited: the cached list stays; "Refresh library" reports errors.
  }
}

const OUTCOME_TEXT: Record<string, string> = {
  claimed: "Claimed",
  alreadyOwned: "Already owned",
  needsCheckout: "Not free to claim: open it on fab.com",
  notUnreal: "No Unreal Engine version",
};

/** The per-listing results of a finished claim run. */
async function showClaimReport(p: Progress) {
  const r = await api.claimReport(p.key).catch(() => null);
  if (!r) return toast("No details for this run.");
  const rows = r.items.map((i) =>
    el(
      "tr",
      {},
      el("td", { textContent: i.title }),
      el("td", {
        className: i.outcome.kind === "claimed" ? "good" : i.outcome.kind === "failed" ? "error" : "muted",
        textContent: i.outcome.kind === "failed" ? `Failed: ${i.outcome.message}` : OUTCOME_TEXT[i.outcome.kind],
      }),
    ),
  );
  await ask(
    `Claim: ${p.title}`,
    [
      el("p", { textContent: p.message ?? "" }),
      r.stopped ? el("p", { className: "error", textContent: `Stopped early: ${r.stopped}` }) : "",
      el("div", { className: "report-list" }, el("table", {}, el("tbody", {}, ...rows))),
    ],
    [{ label: "Close", value: "close", primary: true }],
  );
}

/** Re-reads the cached library merged with the current VaultCache scan, without a loading flash. */
async function refreshLocalState() {
  try {
    state.items = await api.getLibrary(false);
    renderTable();
  } catch (e) {
    toast(`Could not refresh: ${e}`);
  }
}

async function download(items: LibraryItem[]) {
  const jobs = items.map(jobFor).filter((j): j is DownloadJob => j !== null);
  if (!jobs.length) return;
  const rejected = await api.startDownloads(jobs);
  if (rejected.length) toast(`${rejected.length} already in the queue.`);
  state.selected.clear();
  // Only the rows change: redrawing the whole view would scroll the list back to the top.
  renderTable();
}

async function verify(item: LibraryItem) {
  const ver = chosenVersion(item);
  if (!ver) return;
  state.verifying.set(item.assetId, "starting…");
  renderTable();
  try {
    const report = await api.verifyAsset(item.assetId, ver);
    // A clean verify clears the ◐ marker on disk; reflect that in the list.
    if (report.bad.length === 0) await refreshLocalState();
    showReport(item, ver, report);
  } catch (e) {
    toast(`Verify failed: ${e}`);
  } finally {
    state.verifying.delete(item.assetId);
    renderTable();
  }
}

async function chooseVault() {
  const dir = await open({ directory: true, title: "Choose your VaultCache folder" });
  if (typeof dir === "string") {
    await api.setVault(dir);
    state.vault = dir;
    await loadLibrary(false);
  }
}

function toast(msg: string) {
  const t = el("div", { className: "toast", textContent: msg });
  document.body.append(t);
  setTimeout(() => t.remove(), 5000);
}

// ───────────── dialogs ─────────────

/** Modal dialog; resolves with the clicked button's value, or null when dismissed. */
function ask(title: string, body: (Node | string)[], buttons: { label: string; value: string; primary?: boolean }[]) {
  return new Promise<string | null>((resolve) => {
    const dlg = el("dialog", { className: "report" });
    let result: string | null = null;
    dlg.append(
      el("h2", { textContent: title }),
      ...body,
      el(
        "div",
        { className: "row end" },
        ...buttons.map((b) =>
          el("button", {
            className: b.primary ? "primary" : "",
            textContent: b.label,
            onclick: () => {
              result = b.value;
              dlg.close();
            },
          }),
        ),
      ),
    );
    dlg.addEventListener("close", () => {
      dlg.remove();
      resolve(result);
    });
    document.body.append(dlg);
    dlg.showModal();
  });
}

const ENGINE_NAME: Record<Engine, string> = { unreal: "UE", unity: "Unity", godot: "Godot" };

function engineLabel(p: UeProject): string {
  return p.engineVersion ? `${ENGINE_NAME[p.engine]} ${p.engineVersion}` : p.engine === "unreal" ? "UE ?" : ENGINE_NAME[p.engine];
}

async function pickProject(engines: Engine[]): Promise<UeProject | null> {
  const projects = (await api.listProjects()).filter((p) => engines.includes(p.engine));
  const onlyUnreal = engines.length === 1 && engines[0] === "unreal";
  return new Promise((resolve) => {
    const dlg = el("dialog", { className: "report picker" });
    let chosen: UeProject | null = null;
    const pick = (p: UeProject) => {
      chosen = p;
      dlg.close();
    };
    const list = el(
      "div",
      { className: "project-list" },
      ...(projects.length
        ? projects.map((p) =>
            el(
              "button",
              { className: "project", onclick: () => pick(p) },
              el("strong", { textContent: p.name }),
              el("span", { className: "ver-badge", textContent: engineLabel(p) }),
              el("span", { className: "muted path", textContent: p.dir }),
            ),
          )
        : [
            el("p", {
              className: "muted",
              textContent: onlyUnreal ? "No Unreal projects found. Browse for one below." : "No projects found. Browse for one below.",
            }),
          ]),
    );
    dlg.append(
      el("h2", { textContent: "Add to which project?" }),
      list,
      el(
        "div",
        { className: "row end" },
        el("button", {
          textContent: "Browse for .uproject…",
          onclick: async () => {
            const file = await open({ title: "Choose an Unreal project", filters: [{ name: "Unreal project", extensions: ["uproject"] }] });
            if (typeof file !== "string") return;
            try {
              pick(await api.addProject(file));
            } catch (e) {
              toast(String(e));
            }
          },
        }),
        onlyUnreal
          ? ""
          : el("button", {
              textContent: "Browse for a project folder…",
              onclick: async () => {
                const dir = await open({ directory: true, title: "Choose a Unity or Godot project folder" });
                if (typeof dir !== "string") return;
                try {
                  pick(await api.addProject(dir));
                } catch (e) {
                  toast(String(e));
                }
              },
            }),
        el("button", { textContent: "Cancel", onclick: () => dlg.close() }),
      ),
    );
    dlg.addEventListener("close", () => {
      dlg.remove();
      resolve(chosen);
    });
    document.body.append(dlg);
    dlg.showModal();
  });
}

async function addToProject(items: LibraryItem[]) {
  items = items.filter((i) => chosenVersion(i) !== null);
  if (!items.length) return;
  const project = await pickProject(["unreal"]);
  if (!project) return;
  const preferred: Record<string, string> = {};
  for (const i of items) preferred[i.assetId] = chosenVersion(i)!;
  const ids = items.map((i) => i.assetId);
  let checks;
  try {
    checks = await api.checkAddToProject(ids, project.path, preferred);
  } catch (e) {
    toast(String(e));
    return;
  }
  const warned = checks.filter((c) => c.message);
  if (warned.length) {
    const ok = await ask(
      "Engine version mismatch",
      [
        el("p", { textContent: `Project ${project.name} is UE ${project.engineVersion ?? "?"}.` }),
        el(
          "ul",
          { className: "bad-list" },
          ...warned.map((c) => el("li", { textContent: `${c.title} (UE ${c.useVersion}): ${c.message}` })),
        ),
      ],
      [
        { label: "Copy anyway", value: "go", primary: true },
        { label: "Cancel", value: "cancel" },
      ],
    );
    if (ok !== "go") return;
  }
  const policy = await askPolicy(checks.reduce((n, c) => n + c.conflicts, 0), project);
  if (!policy) return;
  try {
    const rejected = await api.startAddToProject(ids, project.path, preferred, policy);
    if (rejected.length) toast(`${rejected.length} already being added to ${project.name}.`);
  } catch (e) {
    toast(String(e));
  }
}

/** Overwrite or Skip when files differ; "skip" without asking when none do; null on Cancel. */
async function askPolicy(conflicts: number, project: UeProject): Promise<ConflictPolicy | null> {
  if (conflicts <= 0) return "skip";
  const choice = await ask(
    "Files already in the project",
    [
      el("p", {
        textContent: `${conflicts} file(s) in ${project.name} differ from the cached copy. Identical files are always skipped.`,
      }),
    ],
    [
      { label: "Overwrite all", value: "overwrite" },
      { label: "Skip existing", value: "skip", primary: true },
      { label: "Cancel", value: "cancel" },
    ],
  );
  return choice === "overwrite" || choice === "skip" ? choice : null;
}

async function addFreeToProject(lib: LibraryKey, item: CatalogItem) {
  const project = await pickProject(["unreal", "unity", "godot"]);
  if (!project) return;
  let check;
  try {
    check = await api.checkFreeAdd(lib, item.id, project.path);
  } catch (e) {
    if (String(e) !== "noFolder" || !(await chooseFreeFolder())) {
      if (String(e) !== "noFolder") toast(String(e));
      return;
    }
    try {
      check = await api.checkFreeAdd(lib, item.id, project.path);
    } catch (e2) {
      toast(String(e2));
      return;
    }
  }
  const policy = await askPolicy(check.conflicts, project);
  if (!policy) return;
  try {
    if (!(await api.startFreeAdd(lib, item.id, project.path, policy))) toast("Already in the queue.");
  } catch (e) {
    toast(String(e));
  }
}

// ───────────── views ─────────────

function renderLogin() {
  if (currentTab !== "fab") return;
  const codeInput = el("input", { placeholder: "Paste authorization code or the JSON page", className: "code-input" });
  const err = el("p", { className: "error", textContent: state.error ?? "" });
  const submit = el("button", {
    textContent: "Use code",
    onclick: async () => {
      try {
        state.user = await api.submitAuthCode(codeInput.value);
        state.error = null;
        await startMain();
      } catch (e) {
        err.textContent = String(e);
      }
    },
  });
  view.replaceChildren(
    el(
      "div",
      { className: "login" },
      el("h1", { textContent: "Asset Atlas" }),
      el("p", { textContent: "Sign in with your Epic Games account to see your Fab library." }),
      el("button", { className: "primary big", textContent: "Sign in with Epic", onclick: () => api.openLoginWindow() }),
      el(
        "details",
        {},
        el("summary", { textContent: "Login window not working? Paste a code instead" }),
        el(
          "p",
          { className: "hint" },
          "Open ",
          el("code", { textContent: "epicgames.com/id/api/redirect?clientId=34a02cf8f4414e29b15921876da36f9a&responseType=code" }),
          " in your browser while signed in, and paste the authorizationCode value here.",
        ),
        el("div", { className: "row" }, codeInput, submit),
      ),
      err,
    ),
  );
}

let tableHost: HTMLElement;
let countLabel: HTMLElement;
let selButton: HTMLButtonElement;
let addSelButton: HTMLButtonElement;

function render() {
  if (currentTab !== "fab") {
    if (currentTab === "all") redrawAllTab();
    return;
  }
  if (!state.user) return renderLogin();
  const search = el("input", {
    type: "search",
    placeholder: "Search your library by title…",
    value: state.search,
    className: "search",
  });
  let t: number | undefined;
  search.oninput = () => {
    clearTimeout(t);
    t = window.setTimeout(() => {
      state.search = search.value;
      state.limit = PAGE;
      renderTable();
    }, 100);
  };
  const chips = (["all", "downloaded", "incomplete", "missing"] as Filter[]).map((f) =>
    el("button", {
      className: `chip ${state.filter === f ? "on" : ""}`,
      textContent: f[0].toUpperCase() + f.slice(1),
      onclick: () => {
        state.filter = f;
        state.limit = PAGE;
        render();
      },
    }),
  );
  countLabel = el("span", { className: "count" });
  const parallel = el("select", { className: "parallel" });
  for (let i = 1; i <= 8; i++) parallel.append(el("option", { value: String(i), textContent: String(i) }));
  api.getParallel().then((n) => (parallel.value = String(n)));
  parallel.onchange = () => api.setParallel(Number(parallel.value));
  selButton = el("button", {
    className: "primary",
    onclick: () => download(state.items.filter((i) => state.selected.has(i.assetId))),
  });
  addSelButton = el("button", {
    onclick: () => addToProject(state.items.filter((i) => state.selected.has(i.assetId))),
  });

  tableHost = el("div", { className: "table-host" });

  view.replaceChildren(
    el(
      "header",
      {},
      el(
        "div",
        { className: "vault" },
        el("span", { className: "label", textContent: "VaultCache" }),
        el("span", { className: "path", textContent: state.vault ?? "not found — choose a folder" }),
        el("button", { textContent: "Change", onclick: chooseVault }),
      ),
      el(
        "div",
        { className: "user" },
        el(
          "button",
          {
            title: "Fab's limited-time free listings",
            onclick: async () => {
              await showFreePicks(toast);
              void updatePicksBadge();
            },
          },
          "Free this period",
          state.picksBadge > 0 && el("span", { className: "badge", textContent: String(state.picksBadge) }),
        ),
        el("button", { textContent: state.loading ? "Loading…" : "Refresh library", disabled: state.loading, onclick: () => loadLibrary(true) }),
        el("span", { textContent: state.user }),
        el("button", {
          textContent: "Log out",
          onclick: async () => {
            await api.logout();
            state.user = null;
            render();
          },
        }),
      ),
    ),
    el("div", { className: "toolbar" }, search, ...chips, countLabel),
    state.error ? el("div", { className: "banner error", textContent: state.error }) : "",
    tableHost,
    el(
      "footer",
      {},
      selButton,
      addSelButton,
      el("label", { className: "parallel-label" }, "Parallel jobs ", parallel),
    ),
  );
  renderTable();
  search.focus();
}

function renderTable() {
  if (currentTab === "all") return redrawAllTab();
  if (!tableHost || currentTab !== "fab") return;
  sizeObserver.disconnect();
  const items = visibleItems();
  countLabel.textContent = `${items.length} of ${state.items.length} titles`;
  selButton.textContent = `Download selected (${state.selected.size})`;
  selButton.disabled = state.selected.size === 0;
  addSelButton.textContent = `Add selected to project (${state.selected.size})`;
  addSelButton.disabled = state.selected.size === 0;

  if (state.loading && !state.items.length) {
    tableHost.replaceChildren(el("p", { className: "empty", textContent: "Loading your Fab library…" }));
    return;
  }
  if (!items.length) {
    tableHost.replaceChildren(el("p", { className: "empty", textContent: "No titles match." }));
    return;
  }

  const allBox = el("input", { type: "checkbox", title: "Select all visible missing titles" });
  allBox.onchange = () => {
    for (const i of items) {
      if (allBox.checked && i.downloaded.length === 0) state.selected.add(i.assetId);
      else if (!allBox.checked) state.selected.delete(i.assetId);
    }
    renderTable();
  };
  const head = el(
    "tr",
    {},
    el("th", {}, allBox),
    el("th", { textContent: "✔", title: "Downloaded" }),
    el("th", {}),
    el("th", { textContent: "Title" }),
    el("th", { textContent: "Size", className: "num" }),
    el("th", { textContent: "UE" }),
    el("th", { textContent: "" }),
  );
  const body = el("tbody");
  for (const item of items.slice(0, state.limit)) body.append(row(item));
  const table = el("table", {}, el("thead", {}, head), body);
  const more =
    items.length > state.limit
      ? el("button", {
          className: "more",
          textContent: `Show more (${items.length - state.limit} remaining)`,
          onclick: () => {
            state.limit += PAGE;
            renderTable();
          },
        })
      : null;
  const keepScroll = tableHost.scrollTop;
  tableHost.replaceChildren(table, ...(more ? [more] : []));
  tableHost.scrollTop = keepScroll;
}

/** A Fab row. `inAll`: for the All tab (no checkbox, categories shown, sign-in needed to act). */
function row(item: LibraryItem, opts: { inAll?: boolean } = {}): HTMLTableRowElement {
  const inAll = opts.inAll ?? false;
  const box = el("input", { type: "checkbox", checked: state.selected.has(item.assetId) });
  box.onchange = () => {
    box.checked ? state.selected.add(item.assetId) : state.selected.delete(item.assetId);
    renderTable();
  };
  const ver = chosenVersion(item);
  const select = el("select", { className: "ver" });
  for (const v of allVersions(item)) {
    const mark = item.downloaded.includes(v) ? " ✔" : item.incomplete.includes(v) ? " ◐" : "";
    select.append(el("option", { value: v, textContent: v + mark, selected: v === ver }));
  }
  select.onchange = () => {
    state.versionChoice.set(item.assetId, select.value);
    renderTable();
  };
  const isDownloaded = ver !== null && item.downloaded.includes(ver);
  const isIncomplete = ver !== null && !isDownloaded && item.incomplete.includes(ver);
  const artifactId = ver ? (item.versions.find((v) => v.engineVersions.includes(ver))?.artifactId ?? null) : null;
  const size = sizeText(artifactId);
  const sizeCell = el("td", { className: "size num", textContent: size.text, title: size.title });
  sizeCell.dataset.asset = item.assetId;
  if (artifactId) {
    sizeCell.dataset.artifact = artifactId;
    // Signed out (All tab), a lookup would fail and stick as "?": wait until the row is drawn signed in.
    if (state.user && !state.sizes.has(artifactId)) sizeObserver.observe(sizeCell);
  }
  // Any active job on this asset (its download, or a copy that may be downloading it) locks the row.
  const job = [...state.jobs.values()].find((j) => j.assetId === item.assetId && j.kind !== "pack" && isActive(j));
  const verifying = state.verifying.get(item.assetId);
  let actions: Node;
  if (inAll && !state.user) {
    actions = el("span", { className: "muted", textContent: "Sign in to download" });
  } else if (isActive(job)) {
    actions = el("span", {
      className: "muted",
      textContent: job!.kind === "copy" ? `Adding to ${job!.target}` : "In queue",
    });
  } else if (verifying) {
    actions = el("span", { className: "muted", textContent: `Verifying ${verifying}` });
  } else {
    actions = el(
      "div",
      { className: "actions" },
      isDownloaded || isIncomplete ? el("button", { textContent: "Verify", onclick: () => verify(item) }) : null,
      isDownloaded || isIncomplete
        ? el("button", {
            textContent: "Open",
            title: `Show the UE ${ver} download in the file manager`,
            onclick: () => api.revealDownload(item.assetId, item.title, ver!).catch((e) => toast(String(e))),
          })
        : null,
      el("button", {
        className: isDownloaded ? "" : "primary",
        textContent: isDownloaded ? "Re-download" : isIncomplete ? "Resume" : "Download",
        disabled: ver === null,
        onclick: () => download([item]),
      }),
      el("button", {
        textContent: "Add to project",
        disabled: ver === null,
        onclick: () => addToProject([item]),
      }),
      el("button", {
        textContent: "Browse contents",
        title: "See the meshes, materials and textures inside, and download or export only what you pick",
        disabled: ver === null || artifactId === null,
        onclick: () => void browsePack(item, ver!, artifactId!),
      }),
    );
  }
  const thumb = item.thumbnail
    ? el("img", { src: item.thumbnail, loading: "lazy", className: "thumb", alt: "" })
    : el("div", { className: "thumb" });
  return el(
    "tr",
    { className: item.downloaded.length ? "have" : "" },
    inAll ? null : el("td", {}, box),
    el("td", {
      className: item.downloaded.length ? "check" : "check partial",
      textContent: item.downloaded.length ? "✔" : item.incomplete.length ? "◐" : "",
      title: [
        item.downloaded.length ? `Downloaded: UE ${item.downloaded.join(", ")}` : "",
        item.incomplete.length ? `Incomplete: UE ${item.incomplete.join(", ")}` : "",
      ]
        .filter(Boolean)
        .join("\n"),
    }),
    el("td", {}, thumb),
    inAll
      ? el(
          "td",
          { className: "title" },
          item.title,
          item.categories.length
            ? el("div", { className: "muted small", textContent: ["Fab", ...item.categories.slice(0, 3)].join(" · ") })
            : el("div", { className: "muted small", textContent: "Fab" }),
        )
      : el("td", { className: "title", textContent: item.title }),
    sizeCell,
    el("td", {}, select),
    el("td", {}, actions),
  );
}

function browsePack(item: LibraryItem, engine: string, artifactId: string) {
  void openPackBrowser(item, engine, artifactId, {
    toast,
    ask,
    pickProject: (e) => pickProject(e),
    packJobsActive: () => [...state.jobs.values()].some((j) => j.kind === "pack" && isActive(j)),
  });
}

const STATE_TEXT: Record<string, string> = {
  queued: "Queued",
  fetchingManifest: "Fetching manifest…",
  copying: "Copying",
  checking: "Checking fab.com account…",
  claiming: "Claiming",
  downloading: "Downloading",
  done: "Done",
  failed: "Failed",
  cancelled: "Cancelled",
};

// The download panel is built once and its rows are updated in place: with many parallel jobs,
// progress events arrive many times a second, and rebuilding it each time swallowed clicks and
// broke scrollbar drags. Redraws are batched to one per frame.
const ROW_H = 41;
const QUEUE_H_KEY = "queueHeight";
type QueueRow = {
  row: HTMLElement;
  title: HTMLElement;
  bar: HTMLProgressElement;
  info: HTMLElement;
  btnHost: HTMLElement;
  btnKind: string;
};
const queueRows = new Map<string, QueueRow>();
let queueList: HTMLElement | null = null;
let queueCount: HTMLElement | null = null;
let queueFrame = 0;

function renderQueue() {
  if (queueFrame) return;
  queueFrame = requestAnimationFrame(() => {
    queueFrame = 0;
    drawQueue();
  });
}

/** Largest panel height: half the window, less the panel's header. */
const maxQueueHeight = () => Math.max(ROW_H, Math.floor(window.innerHeight / 2) - 40);

function setQueueHeight(px: number) {
  const h = Math.min(Math.max(px, ROW_H), maxQueueHeight());
  queueHost.style.setProperty("--queue-h", `${h}px`);
  return h;
}

function buildQueue() {
  const saved = Number(localStorage.getItem(QUEUE_H_KEY));
  if (saved) setQueueHeight(saved);
  const grip = el("div", { className: "queue-grip", title: "Drag to resize" });
  grip.onpointerdown = (e: PointerEvent) => {
    e.preventDefault();
    grip.setPointerCapture(e.pointerId);
    const startY = e.clientY;
    const startH = queueList?.getBoundingClientRect().height ?? 3 * ROW_H;
    let h = startH;
    grip.onpointermove = (m: PointerEvent) => (h = setQueueHeight(startH + (startY - m.clientY)));
    grip.onpointerup = () => {
      grip.onpointermove = null;
      grip.onpointerup = null;
      localStorage.setItem(QUEUE_H_KEY, String(h));
    };
  };
  queueCount = el("strong");
  const clear = el("button", {
    textContent: "Clear finished",
    onclick: () => {
      for (const [k, v] of state.jobs) if (!isActive(v)) state.jobs.delete(k);
      drawQueue();
    },
  });
  queueList = el("div", { className: "queue-list" });
  queueRows.clear();
  queueHost.replaceChildren(grip, el("div", { className: "queue-head" }, queueCount, clear), queueList);
}

function jobButton(p: Progress): { kind: string; node: HTMLElement | null } {
  const ended = p.state === "failed" || p.state === "cancelled";
  if (isActive(p))
    return { kind: "cancel", node: el("button", { textContent: "Cancel", onclick: () => api.cancelDownload(p.key) }) };
  if (p.kind === "download" && ended)
    return {
      kind: "retry",
      node: el("button", {
        textContent: "Retry",
        onclick: () => {
          const item = state.items.find((i) => i.assetId === p.assetId);
          if (item) void download([item]);
        },
      }),
    };
  if (p.kind === "free" && ended)
    return { kind: "retry", node: el("button", { textContent: "Retry", onclick: () => retryFree(p.key) }) };
  if (p.kind === "pack" && p.state === "done" && p.key !== "pack:converter")
    return {
      kind: "open",
      node: el("button", {
        textContent: "Open",
        title: "Show the downloaded or exported files in the file manager",
        onclick: () => api.packRevealJob(p.key).catch((e) => toast(String(e))),
      }),
    };
  if (p.kind === "download" && p.state === "done")
    return {
      kind: "open",
      node: el("button", {
        textContent: "Open",
        title: "Show the downloaded files in the file manager",
        onclick: () => api.revealDownload(p.assetId, p.title, p.engineVersion).catch((e) => toast(String(e))),
      }),
    };
  if (p.kind === "claim" && (p.state === "done" || p.state === "cancelled"))
    return { kind: "details", node: el("button", { textContent: "Details", onclick: () => void showClaimReport(p) }) };
  return { kind: "none", node: null };
}

function drawQueue() {
  const jobs = [...state.jobs.values()];
  if (!jobs.length) {
    queueHost.replaceChildren();
    queueList = null;
    queueRows.clear();
    return;
  }
  if (!queueList || !queueHost.contains(queueList)) buildQueue();
  const active = jobs.filter(isActive).length;
  queueCount!.textContent = `Downloads (${active} active, ${jobs.length - active} finished)`;
  for (const [k, r] of queueRows)
    if (!state.jobs.has(k)) {
      r.row.remove();
      queueRows.delete(k);
    }
  for (const p of jobs) {
    let r = queueRows.get(p.key);
    if (!r) {
      const title = el("span", { className: "job-title" });
      const bar = el("progress", { max: 100 });
      const info = el("span", { className: "job-info" });
      const btnHost = el("span");
      const row = el("div", {}, title, bar, info, btnHost);
      r = { row, title, bar, info, btnHost, btnKind: "" };
      queueRows.set(p.key, r);
      queueList!.append(row);
    }
    const pct = p.totalBytes ? Math.floor((p.doneBytes / p.totalBytes) * 100) : 0;
    r.row.className = `job ${p.state}`;
    r.title.textContent =
      p.kind === "claim"
        ? `Claim: ${p.title}`
        : p.kind === "pack"
        ? `${p.title}${p.target ? ` → ${p.target}` : ""}`
        : p.kind === "free"
        ? `${p.title} (${p.engineVersion})`
        : p.kind === "freeCopy"
          ? `${p.title} (${p.engineVersion}) → ${p.target}`
          : `${p.title} (UE ${p.engineVersion})${p.kind === "copy" ? ` → ${p.target}` : ""}`;
    r.bar.value = p.state === "done" ? 100 : pct;
    r.info.textContent =
      p.kind === "pack" && p.message && p.state !== "downloading"
        ? (p.state === "failed" ? "Failed: " : "") + p.message
        : p.state === "claiming" && p.totalBytes
        ? `Claiming ${p.doneBytes}/${p.totalBytes}`
        : (p.state === "downloading" || p.state === "copying") && p.totalBytes
        ? `${p.state === "copying" ? "Copying " : ""}${pct}% · ${fmtBytes(p.doneBytes)} / ${fmtBytes(p.totalBytes)} · ${fmtBytes(p.bytesPerSec)}/s`
        : (STATE_TEXT[p.state] ?? p.state) + (p.message ? `: ${p.message}` : "");
    const b = jobButton(p);
    if (b.kind !== r.btnKind) {
      r.btnKind = b.kind;
      r.btnHost.replaceChildren(...(b.node ? [b.node] : []));
    }
  }
}

/** Retries a free-library row; its key is `<library>:<id>:<size>`. */
async function retryFree(key: string) {
  const [lib, id, size] = key.split(":");
  try {
    const r = await api.startFreeDownload(lib as LibraryKey, id, size);
    if (r === "alreadyComplete") toast(`Already downloaded at ${size}.`);
    else if (r === "noFolder") toast("Choose a library folder in the tab first.");
  } catch (e) {
    toast(`Could not retry: ${e}`);
  }
}

function showReport(item: LibraryItem, ver: string, r: VerifyReport) {
  const dlg = el("dialog", { className: "report" });
  const describe = (s: VerifyReport["bad"][number][1]) =>
    s.kind === "missing"
      ? "missing"
      : s.kind === "sizeMismatch"
        ? `wrong size (${fmtBytes(s.actual)} of ${fmtBytes(s.expected)})`
        : s.kind === "hashMismatch"
          ? "corrupt (hash mismatch)"
          : "ok";
  const ok = r.bad.length === 0;
  dlg.append(
    el("h2", { textContent: `${item.title} — UE ${ver}` }),
    el("p", { className: "muted", textContent: r.folder }),
    el("p", {
      className: ok ? "good" : "error",
      textContent: ok ? `All ${r.total} files OK.` : `${r.bad.length} of ${r.total} files have problems.`,
    }),
    ok
      ? ""
      : el(
          "ul",
          { className: "bad-list" },
          ...r.bad.slice(0, 500).map(([path, s]) => el("li", { textContent: `${path} — ${describe(s)}` })),
        ),
    el(
      "div",
      { className: "row end" },
      ok
        ? ""
        : el("button", {
            className: "primary",
            textContent: `Repair ${r.bad.length} file(s)`,
            onclick: async () => {
              try {
                await api.repairAsset(item.assetId, ver, r.bad.map(([p]) => p));
              } catch (e) {
                toast(String(e));
              }
              dlg.close();
            },
          }),
      el("button", { textContent: "Close", onclick: () => dlg.close() }),
    ),
  );
  dlg.addEventListener("close", () => dlg.remove());
  document.body.append(dlg);
  dlg.showModal();
}

// ───────────── boot ─────────────

let mainStarted = false;

/** Loads the main view once per sign-in (login can report success twice: command + event). */
async function startMain() {
  if (mainStarted) return;
  mainStarted = true;
  state.vault = await api.getVault();
  for (const [k, v] of Object.entries(await api.getCachedSizes())) state.sizes.set(k, v);
  render();
  const fresh = await loadLibrary(false);
  if (!fresh && !state.error) refreshLibraryQuietly();
}

async function boot() {
  await events.onAuthChanged(async (name) => {
    state.user = name;
    if (name) await startMain();
    else {
      mainStarted = false;
      render();
    }
  });
  await events.onAuthWarning((msg) => toast(msg));
  void startUpdateCheck({ busy: () => [...state.jobs.values()].some(isActive), toast });
  // Free picks: checked a little after start, then hourly (fab.com is asked at most every 6 hours).
  window.setTimeout(() => void updatePicksBadge(), 15_000);
  window.setInterval(() => void updatePicksBadge(), 3_600_000);
  await events.onAuthError((msg) => {
    state.error = msg;
    render();
  });
  setFreeAddHandler((lib, item) => void addFreeToProject(lib, item));
  await events.onProgress((p) => {
    // Partial updates (e.g. a crash report with only key/state/message) merge into the row.
    p = { ...state.jobs.get(p.key), ...p } as Progress;
    state.jobs.set(p.key, p);
    renderQueue();
    const ended = p.state === "done" || p.state === "failed" || p.state === "cancelled";
    if (p.kind === "claim") {
      if (p.state === "queued") redrawAllTab();
      if (ended) {
        if (p.message) toast(p.message);
        // A single claim's key is claim:<listing uid>.
        if (p.state === "done" && /^Claimed 1\b/.test(p.message ?? "")) markOwned(p.key.slice("claim:".length));
        storeChanged();
        if (p.state !== "failed" && !/^Claimed 0\b/.test(p.message ?? "")) void refreshLibraryQuietly();
      }
      return;
    }
    if (p.kind === "pack") {
      onPackProgress(p);
      if (ended && p.message) toast(`${p.title}: ${p.message}`);
      return;
    }
    if (p.kind === "free" || p.kind === "freeCopy") {
      if (ended) onFreeJobEnded();
      if (p.kind === "freeCopy" && p.state === "done" && p.message) toast(p.message);
      return;
    }
    if (p.state === "queued") renderTable();
    // Any end state changes what's on disk (✔, ◐ or nothing), so re-read local state.
    if (ended && state.user) refreshLocalState();
  });
  await events.onVerifyProgress((p) => {
    state.verifying.set(p.assetId, `${p.done}/${p.total}`);
    renderTable();
  });
  const last = await api.getLastTab().catch(() => "fab");
  currentTab = TABS.some((t) => t.id === last) ? (last as Tab) : "fab";
  app.replaceChildren(tabBar, view, queueHost);
  renderTabs();
  if (currentTab !== "fab") showView();
  else view.replaceChildren(el("p", { className: "empty", textContent: "Checking your Epic session…" }));
  try {
    state.user = await api.authStatus();
  } catch (e) {
    state.error = String(e);
  }
  if (state.user) await startMain();
  else render();
}

boot();
