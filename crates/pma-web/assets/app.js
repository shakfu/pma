// pma web. Draws the screens the server sends: tables with typed columns,
// the selected row's actions in the toolbar, a run or a job in place of the
// tables when opened, toasts for outcomes and for what changed. What a
// row is, what a key does to it and what a state means come from the server
// (pma_core::screen and ::keys), as they do for the TUI. Text from the store
// is only ever set as textContent, never parsed as HTML.
"use strict";

const TABS = {
  inbox: { label: "Inbox", about: "What waits on you, what is under way, and your notes." },
  projects: { label: "Projects", about: "Every project, worst first, and failing CI." },
  activity: { label: "Activity", about: "Jobs, running agents and workflow instances, newest first." },
  history: { label: "History", about: "What dispatching produced, and what the scans found." },
  setup: { label: "Setup", about: "Agents, settings, roots, presets, routes, workflows and campaigns." },
  matrix: { label: "Matrix", about: "Every open task, by urgency and importance." },
  project: { label: "Project", about: "" },
};

const S = {
  keys: null,
  tab: "inbox",
  by: 1,
  finished: 0, // the place in keys.finished the activity tab filters to
  screens: {},
  shown: {}, // per tab: the screen last drawn, as text, so an equal one is not redrawn
  tfilter: {}, // per tab: the fuzzy filter its tables are narrowed by
  pane: {},
  sel: {},
  detail: null, // an open run or job: { screen, pick, acts }, over the tab
  project: "", // the project the project view shows
  scope: "", // the tag every view is narrowed to and portfolio acts act within
  previous: "inbox", // the view it was opened from
  projects: [], // every project, worst first: { name, tier, state, tone }
  filter: "",
  restoring: false, // the view is being set from the address
  marks: [], // task picks marked on this view, which dispatch takes together
};

const $ = (id) => document.getElementById(id);

function el(tag, attrs, ...children) {
  const e = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs || {})) {
    if (v === null || v === undefined || v === false) continue;
    if (k === "class") e.className = v;
    else if (k.startsWith("on")) e.addEventListener(k.slice(2), v);
    else e.setAttribute(k, v === true ? "" : v);
  }
  for (const c of children.flat()) {
    if (c === null || c === undefined) continue;
    e.append(c instanceof Node ? c : document.createTextNode(String(c)));
  }
  return e;
}

// Inline markdown an agent writes: **bold**, which may hold `code`, and
// `code`. Built as nodes.
function codeSpans(text) {
  const out = [];
  let last = 0;
  for (const m of text.matchAll(/`([^`]+)`/g)) {
    if (m.index > last) out.push(text.slice(last, m.index));
    out.push(el("code", {}, m[1]));
    last = m.index + m[0].length;
  }
  if (last < text.length) out.push(text.slice(last));
  return out;
}

function inline(text) {
  const out = [];
  let last = 0;
  for (const m of text.matchAll(/\*\*(.+?)\*\*/g)) {
    if (m.index > last) out.push(...codeSpans(text.slice(last, m.index)));
    out.push(el("strong", {}, ...codeSpans(m[1])));
    last = m.index + m[0].length;
  }
  if (last < text.length) out.push(...codeSpans(text.slice(last)));
  return out;
}

async function api(path, body) {
  const opt = body === undefined
    ? {}
    : { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) };
  const r = await fetch(path, opt);
  let data = null;
  try { data = await r.json(); } catch (_) { /* a status with no JSON */ }
  if (!r.ok) throw new Error((data && data.error) || `${r.status} ${r.statusText}`);
  return data;
}

// A usage event, for `pma usage` (docs/dev/usage-log.md). Fire and forget:
// a lost event must not fail a key. Acts are recorded by /api/act.
function note(ev) {
  api("/api/usage", ev).catch(() => {});
}

// The focused pane's title, which usage events name.
function paneTitle() {
  const p = panes()[S.pane[S.tab] || 0];
  return p ? p.title : "";
}

// The binding `key` has on the current tab for the row in hand: one for
// that tab alone wins over one for every tab; among those, an act that fits
// the row, then a command that is not an act, then the first. As
// pma_core::keys::lookup.
function lookup(key) {
  const fit = S.keys.bindings.filter((b) => b.key === key);
  const onTab = fit.filter((b) => b.tabs.includes(S.tab));
  const cands = onTab.length ? onTab : fit.filter((b) => b.tabs.length === 0);
  const marks = S.marks.length && !S.detail;
  const fits = marks ? currentActs().concat(runsMarked() ? ["ForgetRun"] : MARK_ACTS) : currentActs();
  return cands.find((b) => b.command.kind === "act" && fits.includes(b.command.act))
    || cands.find((b) => b.command.kind !== "act")
    || cands[0];
}

function onTab() {
  return S.keys.bindings.filter((b) => b.tabs.length === 0 || b.tabs.includes(S.tab));
}

// ---------------------------------------------------------------- fuzzy

// pma_core::fuzzy, kept in step: the needle's characters appear in order,
// and a match scores higher when they sit together or start words. `null`
// when they do not appear; 0 for an empty needle.
function fuzzyScore(needle, hay) {
  needle = needle.toLowerCase();
  hay = hay.toLowerCase();
  if (!needle) return 0;
  let score = 0;
  let at = 0;
  let last = -1;
  for (const c of needle) {
    const found = hay.indexOf(c, at);
    if (found < 0) return null;
    score += 2;
    if (last >= 0 && found === last + 1) score += 3;
    else if (last >= 0) score -= Math.min(found - last - 1, 10);
    else score -= Math.min(found, 10);
    if (found === 0 || !/[\p{L}\p{N}]/u.test(hay[found - 1])) score += 2;
    last = found;
    at = found + 1;
  }
  return Math.max(score, 0);
}

// The indices of `rows` the needle matches, best first; every index, in
// order, for an empty needle. A row matches when one of its cells does.
function fuzzyRank(needle, rows, cells) {
  const best = (r) => cells(r).map((c) => fuzzyScore(needle, c)).filter((s) => s !== null)
    .reduce((a, s) => (a === null || s > a ? s : a), null);
  const scored = rows.map((r, i) => [best(r), i]).filter(([s]) => s !== null);
  if (needle) scored.sort((a, b) => b[0] - a[0] || a[1] - b[1]);
  return scored.map(([, i]) => i);
}

function acts(row) {
  const seen = new Set();
  return onTab().filter((b) => {
    if (b.command.kind !== "act" || b.command.row !== row || seen.has(b.command.act)) return false;
    seen.add(b.command.act);
    return true;
  });
}

// A row's acts: the one that moves it on (`next`, from the server), the
// primary and danger ones, then the rest under More, so a run's dozen acts
// do not wrap the toolbar.
function rowButtons(toolbar, own, next) {
  const shown = (b) => b.command.act === next || ["primary", "danger"].includes(b.command.weight);
  // The next act is drawn primary unless it is a danger one, such as push.
  const lift = (b) => (b.command.act === next && b.command.weight === "default" ? "primary" : "");
  for (const b of own.filter(shown)) toolbar.append(button(b, lift(b)));
  const rest = own.filter((b) => !shown(b));
  if (!rest.length) return;
  toolbar.append(el("details", { class: "more" },
    el("summary", { class: "button" }, "More"),
    el("div", { class: "more-menu", role: "group", "aria-label": "More actions" }, rest.map((b) => button(b)))));
}

// The tab's tables as the server sent them.
function rawPanes() {
  const s = S.screens[S.tab];
  return s && s.body && s.body.panes ? s.body.panes : [];
}

// The tab's tables through its filter: each keeps the rows the filter
// matches, best first.
function panes() {
  const f = S.tfilter[S.tab];
  const ps = rawPanes();
  if (!f) return ps;
  return ps.map((p) => ({
    ...p,
    items: fuzzyRank(f, p.items, (it) => it.cells.map((c) => c.text)).map((i) => p.items[i]),
  }));
}

// Rows a page moves by: what the content area shows, less one.
function pageRows() {
  const tr = document.querySelector("tbody tr");
  const row = tr ? tr.offsetHeight : 36;
  return Math.max(1, Math.floor($("content").clientHeight / row) - 1);
}

// Each cursor to its first row, the best match once filtered. A refresh
// keeps the cursor; a new filter does not.
function toBest(t) {
  S.sel[t] = (S.sel[t] || []).map(() => 0);
}

function selected() {
  const p = S.pane[S.tab] || 0;
  const pane = panes()[p];
  const i = (S.sel[S.tab] || [])[p];
  return pane && pane.items[i] ? { pane, item: pane.items[i] } : null;
}

// What an act is about: the open detail, else the selected row.
function currentPick() {
  if (S.detail) return S.detail.pick;
  const s = selected();
  return s ? s.item.pick : { kind: "nothing" };
}

// ---------------------------------------------------------------- marks

const sameTask = (a, b) => (a.kind === "task" && b.kind === "task" && a.target === b.target)
  || (a.kind === "manual" && b.kind === "manual" && a.project === b.project)
  || (a.kind === "project" && b.kind === "project" && a.project === b.project && a.target === b.target)
  || (a.kind === "run" && b.kind === "run" && a.id === b.id);
// The states `screen::run_allows` lets `ForgetRun` close.
const CLOSABLE = ["ready", "failed", "approved", "staged", "committed"];
const runsMarked = () => S.marks.some((m) => m.kind === "run");
const MARK_ACTS = ["Dispatch", "DispatchPush", "DispatchInteractive"];
const markable = (pick) => pick.kind === "task"
  || ((pick.kind === "manual" || pick.kind === "project") && S.tab === "projects")
  || (pick.kind === "run" && CLOSABLE.includes(pick.state));
const isMarked = (pick) => S.marks.some((m) => sameTask(m, pick));

// Marks `pick`, or unmarks it; `quiet` leaves the drawing to the caller.
function toggleMark(pick, quiet) {
  if (!markable(pick)) {
    toast("Only a task, a project or an open run can be marked.", "warn");
    return false;
  }
  // An act takes one kind of row, and a mark is not lost to another.
  if (S.marks.some((m) => (m.kind === "run") !== (pick.kind === "run"))) {
    toast("Another kind of row is marked; clear it first.", "warn");
    return false;
  }
  S.marks = isMarked(pick) ? S.marks.filter((m) => !sameTask(m, pick)) : S.marks.concat(pick);
  if (!quiet) draw();
  return true;
}

// Marks every row the focused table shows, or unmarks them all.
function toggleAllMarks() {
  const pane = panes()[S.pane[S.tab] || 0];
  const picks = pane ? pane.items.map((it) => it.pick).filter(markable) : [];
  if (!picks.length) {
    toast("Nothing shown that can be marked.", "warn");
    return;
  }
  const all = picks.every(isMarked);
  for (const pick of picks) {
    if (isMarked(pick) === all && !toggleMark(pick, true)) break;
  }
  draw();
}

// The marked tasks as one pick, as `screen::marked` builds it.
function markedPick() {
  if (runsMarked()) return { kind: "runs", ids: S.marks.map((m) => m.id) };
  if (!S.marks.some((m) => m.kind === "task")) {
    const names = [...new Set(S.marks.map((m) => m.project))];
    return { kind: "projects", names, targets: S.marks.map((m) => m.target).filter(Boolean) };
  }
  const tasks = S.marks.filter((m) => m.kind === "task");
  return { kind: "tasks", targets: tasks.map((m) => m.target), retry: tasks.some((m) => m.retry) };
}

function currentActs() {
  if (S.detail) return S.detail.acts;
  const s = selected();
  return s ? s.item.acts : [];
}

// ---------------------------------------------------------------- address

// The view lives in the address, so a reload or Back returns to it:
// `?tab=project&project=x&open=run:52`. Not in the fragment, which carries
// the launch token.
function address() {
  const q = new URLSearchParams({ tab: S.tab });
  if (S.scope) q.set("scope", S.scope);
  if (S.tab === "project") q.set("project", S.project);
  if (S.tab === "history" && S.by) q.set("by", S.keys.by[S.by]);
  if (S.tab === "activity" && S.finished) q.set("finished", S.keys.finished[S.finished]);
  const p = S.detail && S.detail.pick;
  const open = p && { run: p.id, job: p.id, scan: p.id, route: p.revision, campaign: p.name, task: p.target }[p.kind];
  if (open !== undefined && open !== null) q.set("open", `${p.kind}:${open}`);
  return `/?${q}`;
}

// Each new view is a history entry. Not while the address is being read:
// that would add entries on a reload and drop the forward ones on Back.
function remember() {
  if (S.restoring) return;
  const url = address();
  if (url !== location.pathname + location.search) history.pushState(null, "", url);
}

// The pick `open=kind:value` names, with only what /api/open reads; the
// detail it returns carries the full pick.
function pickNamed(open) {
  const i = open.indexOf(":");
  const kind = open.slice(0, i);
  const v = open.slice(i + 1);
  const n = Number(v);
  if (i < 0 || !v) return null;
  if (["run", "job", "scan"].includes(kind) && !Number.isInteger(n)) return null;
  return {
    run: { kind, id: n, clean: false, fixing: false, clone: false, empty: false, state: "", project: "" },
    job: { kind, id: n, awaiting: false },
    scan: { kind, id: n },
    route: { kind, revision: n, active: false },
    campaign: { kind, name: v },
    task: { kind, project: v.split(":")[0], target: v, retry: false },
  }[kind] || null;
}

// Sets the view from the address; unknown values fall back to the inbox.
async function restore() {
  const q = new URLSearchParams(location.search);
  const tab = q.get("tab");
  const tabs = S.keys.tabs;
  S.tab = tab && tabs.includes(tab) && TABS[tab] ? tab : "inbox";
  S.project = q.get("project") || "";
  S.scope = q.get("scope") || "";
  if (S.tab === "project" && !S.project) S.tab = "inbox";
  const by = S.keys.by.indexOf(q.get("by"));
  S.by = by >= 0 ? by : 1;
  S.finished = Math.max(S.keys.finished.indexOf(q.get("finished")), 0);
  S.detail = null;
  const open = q.get("open") && pickNamed(q.get("open"));
  S.restoring = true;
  try {
    await Promise.all([load(), loadProjects()]);
    if (open) await openDetail(open);
  } finally {
    S.restoring = false;
  }
  // What could not be shown, such as a run since removed, leaves the address.
  history.replaceState(null, "", address());
}

// ---------------------------------------------------------------- loading

// Loads the tab. From a refresh (`ifChanged`), a screen equal to the one
// shown is not drawn again, so a tick moves nothing on a page being read.
async function load(ifChanged) {
  const by = S.keys.by[S.by];
  const project = encodeURIComponent(S.project);
  const finished = S.keys.finished[S.finished];
  let screen;
  try {
    const tag = encodeURIComponent(S.scope);
    screen = await api(`/api/screen?tab=${S.tab}&by=${by}&project=${project}&finished=${finished}&tag=${tag}`);
  } catch (e) {
    screen = { error: e.message };
  }
  const text = JSON.stringify(screen);
  if (ifChanged && S.shown[S.tab] === text) return;
  S.shown[S.tab] = text;
  S.screens[S.tab] = screen;
  const ps = panes();
  const sel = S.sel[S.tab] || [];
  S.sel[S.tab] = ps.map((p, i) => Math.min(sel[i] || 0, Math.max(p.items.length - 1, 0)));
  let p = S.pane[S.tab] || 0;
  if (p >= ps.length || !ps[p].items.length) {
    const first = ps.findIndex((x) => x.items.length);
    p = first >= 0 ? first : 0;
  }
  S.pane[S.tab] = p;
  // A mark on a row no longer shown would be dispatched unseen.
  const shown = ps.flatMap((x) => x.items.map((i) => i.pick));
  S.marks = S.marks.filter((m) => shown.some((x) => sameTask(m, x)));
  draw();
}

// ---------------------------------------------------------------- drawing

function drawNav() {
  const nav = $("nav");
  nav.replaceChildren();
  const tabKeys = Object.fromEntries(
    S.keys.bindings.filter((b) => b.command.kind === "tab").map((b) => [b.command.tab, b]),
  );
  const views = el("div", { class: "nav-group" });
  for (const [tab, meta] of Object.entries(TABS)) {
    const b = tabKeys[tab];
    if (!b) continue;
    views.append(el("button", {
      class: "nav-item",
      type: "button",
      "data-tab": tab,
      "aria-keyshortcuts": b.key,
      onclick: () => run(b, "click"),
    }, el("span", {}, meta.label), el("kbd", {}, b.key === " " ? "Space" : b.key)));
  }
  nav.append(views);
  // Acts that apply on every view live here rather than on each toolbar.
  $("anywhere").replaceChildren(...S.keys.bindings
    .filter((b) => b.command.kind === "act" && !b.command.row && b.tabs.length === 0)
    .map((b) => button(b, "small")));
  const projects = el("div", { class: "nav-group projects" },
    el("h2", { id: "projects-heading" }, "Projects"),
    el("input", {
      id: "project-filter",
      class: "filter",
      type: "search",
      placeholder: "Filter projects",
      "aria-label": "Filter projects",
      oninput: (e) => { S.filter = e.target.value.toLowerCase(); drawProjects(); },
    }),
    el("div", { id: "project-list", role: "list", "aria-labelledby": "projects-heading" }));
  nav.append(projects);
}

function drawProjects() {
  const list = $("project-list");
  if (!list) return;
  list.replaceChildren();
  const shown = S.projects.filter((p) => p.name.toLowerCase().includes(S.filter));
  for (const p of shown) {
    const current = S.tab === "project" && S.project === p.name;
    list.append(el("button", {
      class: "nav-item project-item",
      type: "button",
      role: "listitem",
      title: `${p.name}: ${p.state}`,
      "aria-current": current ? "page" : "false",
      onclick: () => openProject(p.name, "sidebar"),
    }, el("span", { class: "project-name" }, el("span", { class: `dot tone-${p.tone}`, "aria-hidden": "true" }), p.name),
       el("span", { class: "tier" }, p.tier === "-" ? "" : `T${p.tier}`)));
  }
  if (!shown.length) list.append(el("p", { class: "empty small" }, S.projects.length ? "No match." : "No projects scanned."));
}

// Every project for the sidebar, from the status view: worst first.
async function loadProjects() {
  try {
    const s = await api("/api/screen?tab=projects");
    const items = (s.body.panes && s.body.panes[0] ? s.body.panes[0].items : []);
    const text = JSON.stringify(items);
    if (S.shownProjects === text) return;
    S.shownProjects = text;
    S.projects = items.map((it) => ({
      name: it.cells[0].text,
      tier: it.cells[1].text,
      tags: it.cells[2].text,
      state: it.cells[3].text,
      tone: it.cells[3].tone,
    }));
  } catch (_) {
    S.projects = [];
  }
  drawProjects();
}

function openProject(name, via) {
  note({ ev: "project", name: via });
  S.marks = [];
  delete S.tfilter.project;
  if (S.tab !== "project") S.previous = S.tab;
  S.tab = "project";
  S.project = name;
  S.detail = null;
  load();
}

// Opens the run or job `pick` names over the tab, from a row, a toast or a
// key.
// Row kinds a detail opens for: a task's description is what the agent is
// given, so it opens wherever it is listed.
const OPENABLE = ["run", "job", "scan", "route", "campaign", "task", "instance"];

function opens(pick) {
  return OPENABLE.includes(pick.kind);
}

// `asked`: opened by a person, so a usage event; not on restore or the
// next review.
async function openDetail(pick, asked) {
  if (!OPENABLE.includes(pick.kind)) return;
  if (asked) note({ ev: "open", name: pick.kind });
  try {
    const screen = await api("/api/open", { pick });
    const d = screen.body.detail;
    S.detail = { screen, pick: d.pick, acts: d.acts };
    $("content").scrollTop = 0;
  } catch (e) {
    toast(e.message, "bad");
  }
  draw();
}

// Takes the step a detail of something waiting names: opens what it waits
// for, or does the act that frees it, asked as that act's key asks.
function takeStep(step) {
  note({ ev: "open", name: "step" });
  if (!step.act) return openDetail(step.pick, true);
  const b = S.keys.bindings.find((k) => k.command.kind === "act" && k.command.act === step.act);
  if (!b) return toast(`No key does ${step.act}.`, "bad");
  return act(b, "", step.pick);
}

// `pma help <words>` in the detail, as the CLI prints it.
async function openHelp(words) {
  note({ ev: "open", name: "help" });
  try {
    const project = S.tab === "project" ? S.project : "";
    const screen = await api("/api/open", { help: words, project, pick: currentPick() });
    const d = screen.body.detail;
    S.detail = { screen, pick: d.pick, acts: d.acts };
    $("content").scrollTop = 0;
  } catch (e) {
    toast(e.message, "bad");
  }
  draw();
}

function button(b, extraClass) {
  const weight = b.command.weight && b.command.weight !== "default" ? b.command.weight : "";
  return el("button", {
    class: `button ${weight} ${extraClass || ""}`.trim(),
    type: "button",
    "aria-keyshortcuts": b.key,
    onclick: () => run(b),
  }, label(b.label), el("kbd", {}, b.key === " " ? "Space" : b.key));
}

function label(text) {
  return text.charAt(0).toUpperCase() + text.slice(1);
}

function draw() {
  for (const b of document.querySelectorAll(".nav-item")) {
    b.setAttribute("aria-current", b.dataset.tab === S.tab ? "page" : "false");
  }
  const meta = TABS[S.tab];
  const s = S.screens[S.tab];
  const title = S.tab === "project" ? S.project : meta.label;
  $("title").textContent = title;
  const subtitle = s && s.header
    ? (S.tab === "project" ? s.header.replace(`${S.project}  `, "") : s.header)
    : meta.about;
  $("subtitle").textContent = S.scope ? `scope #${S.scope}  ${subtitle}` : subtitle;
  document.title = `${title} - pma`;
  remember();
  drawProjects();

  const toolbar = $("toolbar");
  toolbar.replaceChildren();
  const content = $("content");
  // Kept across a redraw of the same detail, so a refresh does not send a
  // diff being read back to its top.
  const top = content.scrollTop;
  content.replaceChildren();
  content.className = "content";
  if (S.detail) {
    drawDetail(toolbar, content);
    content.scrollTop = top;
    return;
  }
  drawToolbar(toolbar);
  drawContent(content);
}

// The view's own acts, the filter, the marks' acts and the selected row's.
function drawToolbar(toolbar) {
  if (S.tab === "history") {
    S.keys.by.forEach((name, i) => {
      toolbar.append(el("button", {
        class: `button ${i === S.by ? "primary" : ""}`,
        type: "button",
        "aria-pressed": String(i === S.by),
        onclick: () => { S.by = i; load(); },
      }, `By ${name}`));
    });
  }
  if (S.tab === "activity") {
    S.keys.finished.forEach((name, i) => {
      toolbar.append(el("button", {
        class: `button ${i === S.finished ? "primary" : ""}`,
        type: "button",
        "aria-pressed": String(i === S.finished),
        onclick: () => { S.finished = i; load(); },
      }, label(name)));
    });
  }
  for (const b of acts(false).filter((b) => b.tabs.length)) toolbar.append(button(b));
  // A kept filter: typed in the bar at the bottom, shown here.
  const kept = S.tfilter[S.tab];
  if (kept) {
    toolbar.append(el("span", { class: "filter-chip" },
      el("button", { class: "link", type: "button", "aria-label": `Filter rows: ${kept}; edit`, onclick: () => openLine("/") }, `/${kept}`),
      el("button", { class: "link", type: "button", "aria-label": "Clear filter", onclick: () => { delete S.tfilter[S.tab]; draw(); } }, "clear")));
  }
  if (S.marks.length) {
    const dispatch = acts(true).find((b) => b.command.act === "Dispatch");
    const back = onTab().find((b) => b.command.kind === "Back");
    toolbar.append(el("span", { class: "sep", "aria-hidden": "true" }));
    const closes = acts(true).concat(acts(false)).find((b) => b.command.act === "ForgetRun");
    if (runsMarked() && closes) {
      toolbar.append(el("button", { class: "button danger", type: "button", onclick: () => act(closes) },
        `Close ${S.marks.length} marked`, el("kbd", {}, closes.key)));
    }
    if (dispatch && !runsMarked()) {
      toolbar.append(el("button", { class: "button primary", type: "button", onclick: () => act(dispatch) },
        `Dispatch ${S.marks.length} marked`, el("kbd", {}, dispatch.key)));
    }
    const run = acts(false).find((b) => b.command.act === "Run");
    if (run && S.tab === "projects") {
      toolbar.append(el("button", { class: "button primary", type: "button", onclick: () => act(run) },
        `Run on ${S.marks.length} marked`, el("kbd", {}, run.key)));
    }
    toolbar.append(el("button", { class: "button", type: "button", onclick: () => { S.marks = []; draw(); } },
      "Clear marks", back ? el("kbd", {}, back.key) : null));
  }
  // The selected row's acts, after the view's: what the key would do to it.
  // With tasks marked, dispatch is theirs, above.
  const sel = selected();
  if (sel) {
    const fit = sel.item.acts.filter((a) => !(S.marks.length
      && (runsMarked() ? a === "ForgetRun" : MARK_ACTS.includes(a))));
    const own = acts(true).filter((b) => fit.includes(b.command.act));
    const proj = onTab().find((b) => b.command.kind === "OpenProject");
    const open = onTab().find((b) => b.command.kind === "Open");
    const named = sel.item.pick.project;
    const openable = opens(sel.item.pick);
    if (own.length || (proj && named && S.tab !== "project") || (open && openable)) {
      toolbar.append(el("span", { class: "sep", "aria-hidden": "true" }));
    }
    if (open && openable) {
      const what = { run: "Open run", job: "Open log", task: "Open task" }[sel.item.pick.kind] || "Open";
      toolbar.append(el("button", { class: "button primary", type: "button", onclick: () => run(open) },
        what, el("kbd", {}, "Enter")));
    }
    rowButtons(toolbar, own, sel.item.next);
    if (proj && named && S.tab !== "project") {
      // Enter opens it too, when the row is a task.
      toolbar.append(el("button", { class: `button ${openable ? "" : "primary"}`, type: "button", onclick: () => run(proj) },
        `Open ${named}`, el("kbd", {}, openable ? proj.key : "Enter")));
    }
  }
}

// The tab's tables, or its summary and tables.
function drawContent(content) {
  const s = S.screens[S.tab];
  if (!s) {
    content.append(el("p", { class: "empty" }, "Loading..."));
  } else if (s.error) {
    content.append(el("div", { class: "error-box", role: "alert" }, s.error));
  } else {
    if (s.summary && s.summary.length) {
      content.append(el("dl", { class: "stats" }, s.summary.map(([k, c]) =>
        el("div", { class: "stat" }, el("dt", {}, label(k)), el("dd", { class: `tone-${c.tone}` }, ...inline(c.text))))));
    }
    const ps = panes();
    if (S.tab === "projects" && ps.length > 1) {
      // One table a page: four side by side each scroll both ways.
      const at = S.pane[S.tab] || 0;
      content.className = "content paged";
      content.append(el("div", { class: "pages", role: "tablist", "aria-label": "Tables" }, ps.map((p, pi) =>
        el("button", {
          class: "page-tab",
          type: "button",
          role: "tab",
          id: `page-${pi}`,
          "aria-selected": String(pi === at),
          "aria-controls": `card-${pi}`,
          onclick: () => { S.pane[S.tab] = pi; note({ ev: "pane", tab: S.tab, pane: p.title }); draw(); },
        }, p.title, el("span", { class: "count" }, p.items.length)))));
      content.append(card(ps[at], at));
    } else {
      if (S.tab === "matrix" && ps.length === 4) content.className = "content grid";
      ps.forEach((p, pi) => content.append(card(p, pi)));
    }
  }
}

// A run or a job in place of the tables: its facts, then its sections, with
// the acts that fit it in the toolbar beside Back.
function drawDetail(toolbar, content) {
  const s = S.detail.screen;
  const dt = s.body.detail;
  const back = onTab().find((b) => b.command.kind === "Back");
  toolbar.append(el("button", { class: "button", type: "button", onclick: () => run(back) }, "Back", el("kbd", {}, "Esc")));
  // A waiting job's stop is offered below as its cancel, not twice.
  const own = acts(true).filter((b) => S.detail.acts.includes(b.command.act)
    && !(dt.cancel && b.command.act === dt.cancel.act));
  if (own.length) toolbar.append(el("span", { class: "sep", "aria-hidden": "true" }));
  rowButtons(toolbar, own, dt.next);
  const head = el("header", { class: "detail-head" },
    el("p", { class: "kicker" },
      dt.badge ? el("span", { class: `pill tone-${dt.badge.tone}` }, dt.badge.text) : null,
      s.header || null),
    el("h2", {}, ...inline(dt.title)));
  const box = el("article", { class: "detail" }, head);
  if (dt.notice) box.append(el("div", { class: "notice", role: "alert" }, dt.notice));
  if (dt.step) {
    box.append(el("p", { class: "step" },
      el("button", { class: "button primary", type: "button", onclick: () => takeStep(dt.step) },
        label(dt.step.label), el("kbd", {}, "Enter")),
      dt.cancel ? el("button", { class: "button", type: "button", onclick: () => takeStep(dt.cancel) },
        label(dt.cancel.label), el("kbd", {}, "s")) : null));
  }
  if (dt.fields.length) box.append(fieldList(dt.fields));
  for (const sec of dt.sections) {
    const body = sec.kind === "diff" ? diffNode(sec.text)
      : sec.kind === "log" ? el("pre", { class: "log" }, sec.text)
      : el("div", { class: "prose" }, sec.text.split("\n").flatMap((l, i) => (i ? ["\n", ...inline(l)] : inline(l))));
    box.append(el("section", { class: "section" }, el("h3", {}, sec.title), body));
  }
  content.className = "content detail-view";
  content.append(box);
}

function cellNode(c, col) {
  const node = shownNode(c, col);
  // A link opens GitHub in a new tab; the click does not also select the row.
  if (!c.link) return node;
  return el("a", { class: "out", href: c.link, target: "_blank", rel: "noopener noreferrer", onclick: (e) => e.stopPropagation() }, node);
}

function shownNode(c, col) {
  if (col.kind === "badge" && c.text) return el("span", { class: `pill tone-${c.tone}` }, c.text);
  const span = el("span", { class: `tone-${c.tone}` }, ...inline(c.text));
  if (col.kind === "wide") {
    span.classList.add("clamp");
    span.title = c.text;
  }
  return span;
}

function card(p, pi) {
  const focused = pi === (S.pane[S.tab] || 0);
  const id = `pane-${pi}`;
  const raw = rawPanes()[pi];
  const total = raw ? raw.items.length : p.items.length;
  const count = S.tfilter[S.tab] ? `${p.items.length} of ${total}` : String(p.items.length);
  const box = el("section", { class: `card ${focused ? "focused" : ""}`, id: `card-${pi}`, "aria-labelledby": id },
    el("header", { class: "card-head" }, el("h2", { id }, p.title), el("span", { class: "count" }, count)));
  if (!p.items.length) {
    // One line, so an empty list takes no room from a full one.
    box.append(el("p", { class: "empty small" }, p.empty));
    return box;
  }
  // A column no row fills says nothing; it is left out.
  const shown = p.columns.map((_, i) => i).filter((i) => p.items.some((it) => it.cells[i] && it.cells[i].text));
  // A checkbox per task, where the view binds marking.
  const marks = onTab().some((b) => b.command.kind === "Mark") && p.items.some((it) => markable(it.pick));
  const head = el("tr", {},
    marks ? el("th", { scope: "col", class: "mark" }, el("span", { class: "visually-hidden" }, "Marked")) : null,
    shown.map((i) => el("th", { scope: "col", class: p.columns[i].kind }, p.columns[i].title)));
  const body = el("tbody");
  const foot = el("tfoot");
  p.items.forEach((item, ii) => {
    const sel = focused && ii === S.sel[S.tab][pi];
    const total = item.cells.every((c) => c.tone === "strong");
    // A row with a detail opens on one click; any other row is selected.
    const box = marks && markable(item.pick)
      ? el("input", {
        type: "checkbox",
        "aria-label": `Mark ${item.pick.target || item.pick.project}`,
        onclick: (e) => { e.stopPropagation(); toggleMark(item.pick); },
      })
      : null;
    if (box) box.checked = isMarked(item.pick);
    const tr = el("tr", {
      class: box && box.checked ? "marked" : "",
      "aria-selected": String(sel),
      onclick: () => { select(pi, ii); if (opens(item.pick)) run(lookup("Enter")); },
    },
    markable ? el("td", { class: "mark" }, box) : null,
    shown.map((i) => el("td", { class: p.columns[i].kind }, cellNode(item.cells[i], p.columns[i]))));
    tr.dataset.i = ii;
    (total ? foot : body).append(tr);
  });
  box.append(el("div", { class: "table-wrap" }, el("table", {}, el("thead", {}, head), body, foot)));
  return box;
}

// Moves the selection. Within the focused table only two rows change and
// the toolbar follows; the tables are not rebuilt, so a `j` on 1,200 rows
// costs what two rows cost. `scroll` brings the row into view: from a key,
// never from a refresh.
function select(pi, ii, scroll) {
  const was = S.pane[S.tab] || 0;
  S.pane[S.tab] = pi;
  S.sel[S.tab][pi] = ii;
  if (was !== pi) note({ ev: "pane", tab: S.tab, pane: paneTitle() });
  const card = $(`card-${pi}`);
  if (was !== pi || !card || S.tab === "projects") {
    draw();
    if (scroll) revealSelection();
    return;
  }
  for (const tr of card.querySelectorAll("tr[data-i]")) {
    tr.setAttribute("aria-selected", String(Number(tr.dataset.i) === ii));
  }
  if (scroll) revealSelection();
  const toolbar = $("toolbar");
  toolbar.replaceChildren();
  drawToolbar(toolbar);
}

// Scrolls the selected row into view.
function revealSelection() {
  const pi = S.pane[S.tab] || 0;
  const tr = document.querySelector(`#card-${pi} tr[data-i="${(S.sel[S.tab] || [])[pi] || 0}"]`);
  if (tr) tr.scrollIntoView({ block: "nearest" });
}

function fieldList(pairs) {
  return el("dl", { class: "fields" }, pairs.flatMap(([k, v]) => [el("dt", {}, k), el("dd", {}, v)]));
}

function diffNode(text) {
  return el("div", { class: "diff", role: "region", "aria-label": "Diff" }, text.split("\n").map((l) => {
    const cls = l.startsWith("+++") || l.startsWith("---") || l.startsWith("diff ") ? "meta"
      : l.startsWith("+") ? "add"
      : l.startsWith("-") ? "del"
      : l.startsWith("@@") ? "hunk" : "";
    return el("div", { class: cls }, l || " ");
  }));
}

// ---------------------------------------------------------------- feedback

// `open` is a pick: the toast gets a button that opens it, and stays longer.
function toast(text, tone, open) {
  const t = el("div", { class: `toast ${tone}`, role: tone === "bad" ? "alert" : "status" },
    el("p", {}, text),
    open ? el("button", { class: "button act", type: "button", onclick: () => { t.remove(); openDetail(open, true); } },
      open.kind === "run" ? "Open run" : "Open log") : null,
    el("button", { type: "button", "aria-label": "Dismiss", onclick: () => t.remove() }, "Dismiss"));
  $("toasts").append(t);
  setTimeout(() => t.remove(), tone === "bad" || open ? 15000 : 6000);
  return t;
}

// The list an act offers: one radio per option, a checkbox per flag. Its
// `read` gives the input line the chosen option and flags make.
function chooser(asked, name) {
  const box = el("div", { class: "chooser" });
  const list = el("div", { class: "options", role: "radiogroup", "aria-label": name });
  asked.options.forEach((o, i) => list.append(el("label", { class: "option", "data-name": o.name, "data-about": o.about },
    el("input", { type: "radio", name: "choice", value: o.name, checked: i === 0 }),
    el("span", { class: "option-name" }, o.name),
    el("span", { class: "option-about" }, ...inline(o.about)))));
  const rows = [...list.children];
  const shown = () => [...list.children].filter((r) => !r.hidden);
  const choose = (r) => {
    if (!r) return;
    r.querySelector("input").checked = true;
    r.scrollIntoView({ block: "nearest" });
  };
  // Typing filters by name and description, best match first; the arrows
  // move among what is shown.
  const filter = el("input", {
    type: "search",
    class: "filter",
    placeholder: "Filter",
    "aria-label": "Filter",
    oninput: () => {
      const kept = fuzzyRank(filter.value, rows, (r) => [r.dataset.name, r.dataset.about]);
      for (const r of rows) r.hidden = true;
      for (const i of kept) { rows[i].hidden = false; list.append(rows[i]); }
      // The best match, as the TUI's chooser takes it on each key.
      choose(shown()[0]);
    },
    onkeydown: (e) => {
      if (e.key !== "ArrowDown" && e.key !== "ArrowUp") return;
      e.preventDefault();
      const v = shown();
      const at = v.findIndex((r) => r.querySelector("input").checked);
      choose(v[Math.max(0, Math.min(v.length - 1, at + (e.key === "ArrowDown" ? 1 : -1)))]);
    },
  });
  const flags = el("div", { class: "flags" }, asked.flags.map((f) => el("label", { class: "flag" },
    el("input", { type: "checkbox", value: f.arg }), f.label)));
  box.append(filter, list, flags);
  box.read = () => {
    const chosen = box.querySelector("input[name=choice]:checked");
    if (!chosen || chosen.closest(".option").hidden) return null;
    const on = [...box.querySelectorAll(".flags input:checked")].map((i) => i.value);
    return [chosen.value, ...on].join(" ");
  };
  return box;
}

// Rows to check, numbered from 1; `read` gives the numbers left unchecked,
// as `keys::Ask::Check` takes them.
function checklist(items, name) {
  const box = el("fieldset", { class: "options checklist" },
    el("legend", { class: "visually-hidden" }, name),
    items.map((it, i) => el("label", { class: "option" },
      el("input", { type: "checkbox", value: String(i + 1), checked: it.on }),
      el("span", {}, `${i + 1}. `, ...inline(it.text)))));
  box.read = () => [...box.querySelectorAll("input:not(:checked)")].map((i) => i.value).join(",");
  return box;
}

// One dialog serves a question and a list; text is typed on the bottom line
// (`askLine`). Resolves to what `read` gives, true for OK, or null when
// cancelled.
function dialog({ title, text, ok, okClass, cancel, read }) {
  const d = $("dialog");
  $("dialog-title").textContent = title;
  const t = $("dialog-text");
  t.replaceChildren();
  if (text instanceof Node) t.append(text);
  else if (text) t.textContent = text;
  $("dialog-cancel").classList.toggle("hidden", !cancel);
  const okb = $("dialog-ok");
  okb.textContent = ok || "OK";
  okb.className = `button ${okClass || "primary"}`;
  d.returnValue = "";
  d.showModal();
  const search = t.querySelector("input[type=search]");
  if (search) search.focus();
  else okb.focus();
  return new Promise((resolve) => {
    d.addEventListener("close", () => {
      if (d.returnValue !== "ok") return resolve(null);
      if (read) return resolve(read());
      resolve(true);
    }, { once: true });
  });
}

function shortcuts() {
  const grid = el("div", { class: "shortcuts" });
  const group = (title, filter) => {
    const seen = new Map();
    for (const b of onTab().filter(filter)) {
      const k = `${b.command.kind}:${b.command.act || b.command.tab || ""}:${b.label}`;
      if (seen.has(k)) seen.get(k).keys.push(b.key);
      else seen.set(k, { label: b.label, keys: [b.key] });
    }
    if (!seen.size) return;
    grid.append(el("h3", {}, title));
    for (const { label: raw, keys } of seen.values()) {
      const tab = Object.entries(TABS).find(([t]) => t === raw);
      const l = tab ? tab[1].label : raw;
      grid.append(el("div", {}, el("span", {}, label(l)), el("span", {}, keys.map((k) => el("kbd", {}, k)))));
    }
  };
  group("Views", (b) => b.command.kind === "tab");
  group("Move", (b) => !["tab", "act", "Quit"].includes(b.command.kind));
  group(`On ${S.tab === "project" ? S.project : TABS[S.tab].label}`, (b) => b.command.kind === "act" && b.tabs.length > 0);
  group("Anywhere", (b) => b.command.kind === "act" && b.tabs.length === 0);
  return grid;
}

// ---------------------------------------------------------------- acting

// `typed`: the input given on a `:` line, in place of the prompt or list.
// `over`: the row to act on in place of the detail or selection, as a
// detail's step names it.
async function act(b, typed = "", over = null) {
  const name = b.command.act;
  if (typed && !["text", "choose"].includes(b.ask.kind)) {
    toast(`\`${b.name}\` takes no argument.`, "warn");
    return;
  }
  const overMarks = runsMarked() ? name === "ForgetRun"
    : MARK_ACTS.includes(name) || ((name === "Run" || name === "Configure") && S.tab === "projects");
  const marked = overMarks && S.marks.length > 0 && !S.detail && !over;
  // A decision from a run's detail: the next ready run follows it.
  let decided = S.detail && !over && b.command.decides ? S.detail.pick.id : null;
  const pick = over || (marked ? markedPick() : currentPick());
  let input = typed;
  try {
    if (name === "Cli") {
      // Typed or from `!`, a `pma` command is confirmed with its plan.
      if (!input) input = await askLine(`${label(b.label)}: ${label(b.ask.label)}`, "");
      if (!input) return;
      const asked = await api("/api/ask", { tab: S.tab, act: name, pick, input, project: S.project, tag: S.scope });
      const [head, ...plan] = asked.question.split("\n");
      const text = plan.join("\n").trim();
      const yes = await dialog({
        title: label(head),
        text: text ? el("pre", { class: "log" }, text) : undefined,
        ok: label(b.label),
        okClass: "danger",
        cancel: true,
      });
      if (!yes) return;
    } else if (typed) {
      // A danger act is still confirmed.
      if (b.command.weight === "danger") {
        const asked = await api("/api/ask", { tab: S.tab, act: name, pick, project: S.project, tag: S.scope });
        const yes = await dialog({ title: label(asked.question), ok: label(b.label), okClass: "danger", cancel: true });
        if (!yes) return;
      }
    } else if (b.ask.kind !== "nothing") {
      const asked = await api("/api/ask", { tab: S.tab, act: name, pick, project: S.project, tag: S.scope });
      if (b.ask.kind === "confirm" || (b.ask.confirm && !asked.items.length)) {
        const yes = await dialog({
          title: label(asked.question),
          ok: label(b.label),
          okClass: b.command.weight === "danger" ? "danger" : "primary",
          cancel: true,
        });
        if (!yes) return;
      } else if (b.ask.kind === "check") {
        // No rows, as for a run that is not a bundle: nothing to ask.
        if (asked.items.length) {
          const node = checklist(asked.items, label(b.ask.label));
          const left = await dialog({ title: label(b.label), text: node, ok: label(b.label), cancel: true, read: node.read });
          if (left === null) return;
          input = left;
        }
      } else if (b.ask.kind === "choose") {
        const node = chooser(asked, label(b.ask.label));
        const chosen = await dialog({ title: label(b.label), text: node, ok: label(b.label), cancel: true, read: node.read });
        if (chosen === null) return;
        input = chosen;
      } else {
        const got = await askLine(`${label(b.label)}: ${label(b.ask.label)}`, asked.input);
        if (got === null) return;
        input = got;
      }
    }
    // A run over a tagged set is queued with --yes: its plan is shown first.
    if (name === "Run" && input) {
      const planned = await api("/api/ask", { tab: S.tab, act: name, pick, input, project: S.project, tag: S.scope });
      if (planned.plan) {
        const [head, ...plan] = planned.plan.split("\n");
        const text = plan.join("\n").trim();
        const yes = await dialog({
          title: label(head),
          text: text ? el("pre", { class: "log" }, text) : undefined,
          ok: label(b.label),
          okClass: "danger",
          cancel: true,
        });
        if (!yes) return;
      }
    }
    const pending = toast(`${label(b.label)}...`, "accent");
    const out = await api("/api/act", { tab: S.tab, pane: paneTitle(), act: name, pick, input, project: S.project, tag: S.scope })
      .finally(() => pending.remove());
    if (marked) S.marks = [];
    // The integration setting, set here or by `pma integrate`, changes `H`'s label.
    if (["EditSetting", "ResetSetting", "Cli"].includes(name)) S.keys = await api("/api/keys");
    const lines = out.said.concat(out.warnings.map((w) => `Warning: ${w}`));
    toast(lines.length ? lines.join("\n") : `${label(b.label)}: done.`, out.warnings.length ? "warn" : "good");
  } catch (e) {
    toast(e.message, "bad");
    decided = null;
  }
  // The detail's run or job has moved on; the tab shows where it went.
  S.detail = null;
  await Promise.all([load(), loadProjects()]);
  // Not over a detail opened meanwhile, as from a notice.
  if (decided !== null && !S.detail) {
    const next = panes().flatMap((p) => p.items).map((i) => i.pick)
      .find((p) => p.kind === "run" && p.state === "ready" && p.id !== decided);
    if (next) await openDetail(next);
  }
}

// `via`: how the binding was reached, `key`, `click` or `:`, for the usage
// log. `arg`: what followed the command's name on a `:` line.
async function run(b, via = "key", arg = "") {
  if (!b) return;
  if (arg && !["Filter", "Scope", "Jump", "Help", "act"].includes(b.command.kind)) {
    toast(`\`${b.name}\` takes no argument.`, "warn");
    return;
  }
  const find = (key) => (via === ":" ? ":" : key);
  const t = S.tab;
  const p = S.pane[t] || 0;
  const sel = S.sel[t] || [];
  const len = (panes()[p] || { items: [] }).items.length;
  const move = (i) => { if (len) select(p, i, true); };
  switch (b.command.kind) {
    case "tab":
      note({ ev: "tab", tab: b.command.tab, name: via });
      S.tab = b.command.tab;
      S.detail = null;
      S.marks = [];
      await load();
      return revealSelection();
    case "Down": return move(Math.min((sel[p] || 0) + 1, len - 1));
    case "Up": return move(Math.max((sel[p] || 0) - 1, 0));
    case "PageDown": return move(Math.min((sel[p] || 0) + pageRows(), len - 1));
    case "PageUp": return move(Math.max((sel[p] || 0) - pageRows(), 0));
    case "First": return move(0);
    case "Last": return move(len - 1);
    case "Filter":
      note({ ev: "find", name: find("/") });
      if (arg) { S.tfilter[t] = arg; toBest(t); break; }
      return openLine("/");
    case "Jump": {
      note({ ev: "find", name: find("O") });
      if (arg) {
        if (S.projects.some((pr) => pr.name === arg)) return openProject(arg, ":");
        toast(`No project \`${arg}\`.`, "warn");
        return;
      }
      // Every project by name and tags, as the sidebar knows them.
      const asked = {
        options: S.projects.map((pr) => ({ name: pr.name, about: [pr.tags, pr.state].filter(Boolean).join("  ") })),
        flags: [],
      };
      const node = chooser(asked, "Project");
      const chosen = await dialog({ title: "Go to project", text: node, ok: "Open", cancel: true, read: node.read });
      if (chosen) openProject(chosen, "O");
      return;
    }
    case "MarkAll": return toggleAllMarks();
    case "Scope": {
      note({ ev: "find", name: find("#") });
      if (arg) {
        S.scope = arg === "*" ? "" : arg;
        S.marks = [];
        return load();
      }
      // The tags in use, and no scope at all; the choice narrows every view.
      let asked;
      try { asked = await api("/api/tags"); } catch (e) { toast(e.message, "bad"); break; }
      asked.options.unshift({ name: "*", about: "every project" });
      const node = chooser(asked, "Tag");
      const chosen = await dialog({ title: "Scope to a tag", text: node, ok: "Scope", cancel: true, read: node.read });
      if (chosen === null) break;
      S.scope = chosen === "*" ? "" : chosen;
      S.marks = [];
      return load();
    }
    case "ViewDiff": {
      // The detail, scrolled to its diff; the browser's find does the rest.
      const pick = currentPick();
      if (pick.kind !== "run") { toast("Select a run first.", "warn"); break; }
      if (!S.detail) await openDetail(pick, true);
      const diff = document.querySelector(".diff");
      if (diff) diff.scrollIntoView({ block: "start" });
      return;
    }
    case "Edit":
      toast("An editor needs a terminal: press E in `pma tui`.", "warn");
      return;
    case "NextPane":
    case "PrevPane": {
      const n = Math.max(panes().length, 1);
      S.pane[t] = b.command.kind === "NextPane" ? (p + 1) % n : (p + n - 1) % n;
      note({ ev: "pane", tab: t, pane: paneTitle() });
      break;
    }
    case "Back":
      if (S.detail) {
        S.detail = null;
      } else if (S.marks.length) {
        S.marks = [];
      } else if (S.tfilter[t] !== undefined) {
        delete S.tfilter[t];
      } else if (S.tab === "project") {
        S.tab = S.previous;
        note({ ev: "tab", tab: S.tab, name: "back" });
        return load();
      }
      break;
    case "OpenProject": {
      const named = currentPick().project;
      if (named) return openProject(named, "o");
      toast("Select a row that names a project.", "warn");
      break;
    }
    case "ReportBy":
      S.by = (S.by + 1) % S.keys.by.length;
      return load();
    case "Finished":
      S.finished = (S.finished + 1) % S.keys.finished.length;
      return load();
    case "Help": {
      if (arg) return openHelp(arg);
      const project = S.tab === "project" ? S.project : "";
      let here = { rows: [] };
      try { here = await api("/api/here", { project, pick: currentPick() }); } catch (e) { toast(e.message, "warn"); }
      const node = el("div", {}, shortcuts());
      if (here.rows.length) {
        const grid = el("div", { class: "shortcuts" });
        for (const r of here.rows) {
          grid.append(el("div", { title: r.about }, el("span", {}, r.on), el("span", {}, el("kbd", {}, r.typed))));
        }
        node.append(el("h3", {}, project ? `Commands here (${project})` : "Commands here"), grid);
      }
      await dialog({ title: "Keyboard shortcuts", text: node, ok: "Close" });
      break;
    }
    case "Quit": toast("Close the browser tab to leave. pma web runs until Ctrl-C in its terminal.", "accent"); break;
    case "Open": {
      const pick = currentPick();
      if (OPENABLE.includes(pick.kind)) return openDetail(pick, true);
      if (pick.project) return openProject(pick.project, "enter");
      break;
    }
    case "Mark": return toggleMark(currentPick());
    case "Line": return openLine();
    case "act": return act(b, arg);
  }
  draw();
}

function onKey(e) {
  if ($("dialog").open) return;
  if (e.ctrlKey || e.metaKey || e.altKey) return;
  if (e.target instanceof HTMLInputElement || e.target instanceof HTMLTextAreaElement) return;
  // Tab moves between panes only where the table binds it and nothing has
  // focus; from a button or a link it moves the browser's focus as usual.
  if (e.key === "Tab" && e.target !== document.body) return;
  // Over a waiting job, `s` cancels it, on any tab.
  const cancel = S.detail && S.detail.screen.body.detail.cancel;
  if (cancel && e.key === "s") {
    e.preventDefault();
    takeStep(cancel);
    return;
  }
  const b = lookup(e.key === "Tab" && e.shiftKey ? "BackTab" : e.key);
  if (!b) return;
  if (e.key === "Enter" && e.target instanceof HTMLButtonElement) return;
  // Space on a focused button or checkbox presses it, as the browser does.
  if (e.key === " " && (e.target instanceof HTMLButtonElement || e.target instanceof HTMLInputElement)) return;
  // Over a detail of something waiting, Enter takes the step that frees it.
  const step = S.detail && S.detail.screen.body.detail.step;
  if (step && e.key === "Enter") {
    e.preventDefault();
    takeStep(step);
    return;
  }
  // Over a detail, only its own acts and Back apply; the tables beneath
  // are not what the eye is on.
  if (S.detail && !(b.command.kind === "Back" || b.command.kind === "Help"
    || (b.command.kind === "act" && S.detail.acts.includes(b.command.act)))) return;
  e.preventDefault();
  run(b);
}

// ---------------------------------------------------------------- command line

// `lead`: `:` for a command, `/` for the tab's filter, `>` for an act's
// text. `answer` settles the text's promise: the line, or null.
// `recall`: the history entry Up put in the line, and the text typed before.
// `groups`: the palette for the text `typed`; `at` the entry Up or Down
// chose, -1 for the server's `best`.
const C = { groups: [], typed: "", best: 0, at: -1, seq: 0, lead: ":", answer: null, recall: null };
// `:` lines run this page, oldest first, each once; as the TUI's.
const HISTORY = [];

// The binding a typed line names here, and its argument:
// pma_core::keys::resolve, asked of the server.
async function resolveLine(line) {
  const got = await api("/api/resolve", { line, tab: S.tab, pick: currentPick() });
  if (got.error) throw new Error(got.error);
  return { b: S.keys.bindings[got.binding], arg: got.arg };
}

// The palette's entries, in the order Up and Down walk them.
function entries() {
  return C.groups.flatMap((g) => g.entries);
}

function chosen() {
  return C.at >= 0 ? C.at : C.best;
}

// keys::palette for what the line holds, asked of the server. A reply to
// an older line is dropped.
async function loadPalette() {
  const typed = $("cmd-input").value;
  const seq = ++C.seq;
  let got = { groups: [], best: 0 };
  try {
    got = await api("/api/palette", { typed, tab: S.tab, pick: currentPick() });
  } catch (_) { /* no palette; the line still runs */ }
  if (seq !== C.seq || C.lead !== ":") return;
  C.groups = got.groups;
  C.best = got.best;
  C.typed = typed;
  C.at = -1;
  drawPalette();
}

// Headings, then each entry's name, label and key; the chosen one marked.
// A click runs an entry.
function drawPalette() {
  const at = chosen();
  let i = 0;
  const rows = [];
  for (const g of C.groups) {
    rows.push(el("div", { class: "pal-head", role: "presentation" }, g.title));
    for (const e of g.entries) {
      const here = i === at;
      const n = i;
      rows.push(el("div", {
        class: here ? "pal-row current" : "pal-row",
        role: "option",
        id: `pal-${n}`,
        "aria-selected": String(here),
        onmousedown: (ev) => { ev.preventDefault(); C.at = n; runLine(); },
      },
      el("span", { class: "pal-name" }, e.name),
      el("span", { class: "pal-label" }, e.label),
      e.next ? el("span", { class: "pill tone-good" }, "next") : null,
      e.key ? el("kbd", {}, e.key) : el("span")));
      i++;
    }
  }
  const box = $("cmd-names");
  box.replaceChildren(...rows);
  const input = $("cmd-input");
  input.setAttribute("aria-expanded", String(rows.length > 0));
  if (rows.length) input.setAttribute("aria-activedescendant", `pal-${at}`);
  else input.removeAttribute("aria-activedescendant");
  const cur = box.querySelector(".current");
  if (cur) cur.scrollIntoView({ block: "nearest" });
}

const LINES = {
  ":": { hint: "", aria: "Command; Up and Down choose, Tab adds arguments, Control+P recalls" },
  "/": { hint: "", aria: "Filter rows; Up and Down move, Enter keeps, Esc clears" },
  ">": { hint: "Enter submits, Esc cancels" },
};

// Typed text goes in one bar at the bottom, as in vim. The filter narrows
// the rows as it is typed, from the one already kept; an act's text starts
// from `input`, under its `label`.
function openLine(lead = ":", label = "", input = "") {
  C.groups = [];
  C.at = -1;
  C.lead = lead;
  C.recall = null;
  drawPalette();
  $("cmd-label").textContent = label;
  $("cmd-lead").textContent = lead;
  $("cmd-hint").textContent = LINES[lead].hint;
  $("cmd-input").setAttribute("aria-label", LINES[lead].aria || label);
  $("cmd-input").value = lead === "/" ? S.tfilter[S.tab] || "" : input;
  // Only a prompt's text wraps; a command or a filter scrolls on one line.
  $("cmd-input").setAttribute("wrap", lead === ">" ? "soft" : "off");
  $("cmdline").classList.remove("hidden");
  fitLine();
  $("cmd-input").focus();
  if (lead === ":") loadPalette();
}

// The bar as tall as its text: one line, or a prompt's wrapped lines.
function fitLine() {
  const t = $("cmd-input");
  t.style.height = "auto";
  t.style.height = `${t.scrollHeight}px`;
}

// An act's text from the bottom bar: the line, or null when cancelled.
function askLine(label, input) {
  if (C.answer) C.answer(null);
  return new Promise((resolve) => {
    C.answer = resolve;
    openLine(">", label, input);
  });
}

// `answer`: the text an act asked for; anything but Enter cancels it.
function closeLine(answer = null) {
  if ($("cmdline").classList.contains("hidden")) return;
  $("cmdline").classList.add("hidden");
  const settle = C.answer;
  C.answer = null;
  if (document.activeElement === $("cmd-input")) $("cmd-input").blur();
  if (settle) settle(answer);
  // Leaving a filter keeps it, unless it is empty.
  if (C.lead === "/" && !S.tfilter[S.tab]) delete S.tfilter[S.tab];
  if (C.lead === "/") draw();
}

function filterKey(e) {
  if (e.key === "Escape" || (e.key === "Backspace" && !e.target.value)) {
    e.preventDefault();
    delete S.tfilter[S.tab];
    closeLine();
  } else if (e.key === "Enter") {
    e.preventDefault();
    // On Projects, `/name` Enter opens the best match; the filter goes.
    const named = S.tab === "projects" && S.tfilter[S.tab] && selected()?.item.pick.project;
    if (named) delete S.tfilter[S.tab];
    closeLine();
    if (named) openProject(named, "/");
  } else if (e.key === "ArrowDown" || e.key === "ArrowUp") {
    e.preventDefault();
    run(lookup(e.key));
  } else if (e.key === "Tab") {
    e.preventDefault();
  }
}

// Tab puts the chosen name in the line, for an argument to follow.
function fillLine() {
  const input = $("cmd-input");
  if (/\s/.test(input.value)) return;
  const e = C.typed === input.value ? entries()[chosen()] : null;
  if (!e) return toast(`No command matches \`${input.value}\` here.`, "warn");
  input.value = `${e.name} `;
  loadPalette();
}

function textKey(e) {
  if (e.key === "Escape") {
    e.preventDefault();
    closeLine();
  } else if (e.key === "Enter") {
    e.preventDefault();
    closeLine(e.target.value);
  } else if (e.key === "Tab") {
    e.preventDefault();
  }
}

// As vim's: Up and Down put the older or newer `:` lines that begin with
// what was typed; Down past the newest gives it back.
function recallLine(up) {
  const input = $("cmd-input");
  const [from, stem] = C.recall || [HISTORY.length, input.value];
  const hit = (i) => HISTORY[i].startsWith(stem);
  let i = from;
  do i += up ? -1 : 1; while (i >= 0 && i < HISTORY.length && !hit(i));
  if (i >= 0 && i < HISTORY.length) {
    input.value = HISTORY[i];
    C.recall = [i, stem];
  } else if (!up) {
    input.value = stem;
    C.recall = null;
  }
  loadPalette();
  input.setSelectionRange(input.value.length, input.value.length);
}

async function lineKey(e) {
  // Readline's keys, on every platform, as the TUI's: start and end of line,
  // and kills with no kill ring. Words move natively with Alt or Ctrl and
  // the arrows.
  if (e.ctrlKey && !e.altKey && !e.metaKey && "aeuwk".includes(e.key) && e.key.length === 1) {
    e.preventDefault();
    const t = e.target;
    const at = t.selectionStart;
    if (e.key === "a" || e.key === "e") {
      const to = e.key === "a" ? 0 : t.value.length;
      return t.setSelectionRange(to, to);
    }
    // C-w: back to a space, past the spaces before the cursor.
    const from = { u: 0, k: at, w: t.value.slice(0, at).search(/\S*\s*$/) }[e.key];
    t.setRangeText("", from, e.key === "k" ? t.value.length : at, "end");
    // As typing would: the filter narrows again, recall starts afresh.
    t.dispatchEvent(new Event("input"));
    return;
  }
  // Readline's history keys; Up and Down too, once the palette is gone.
  if (C.lead === ":" && e.ctrlKey && !e.altKey && !e.metaKey && (e.key === "p" || e.key === "n")) {
    e.preventDefault();
    return recallLine(e.key === "p");
  }
  if (C.lead === "/") return filterKey(e);
  if (C.lead === ">") return textKey(e);
  const input = $("cmd-input");
  if (e.key === "Escape" || (e.key === "Backspace" && !input.value)) {
    e.preventDefault();
    closeLine();
  } else if (e.key === "Tab") {
    e.preventDefault();
    fillLine();
  } else if (e.key === "ArrowUp" || e.key === "ArrowDown") {
    e.preventDefault();
    const n = entries().length;
    if (n && !C.recall && C.typed === input.value) {
      C.at = (chosen() + (e.key === "ArrowUp" ? n - 1 : 1)) % n;
      drawPalette();
    } else recallLine(e.key === "ArrowUp");
  } else if (e.key === "Enter") {
    e.preventDefault();
    runLine();
  }
}

// Runs the chosen entry, or the line as typed when nothing was typed or
// chosen, or the palette is not for this text: a bare Enter runs nothing.
async function runLine() {
  const input = $("cmd-input");
  const e = C.typed === input.value && (input.value.trim() || C.at >= 0) ? entries()[chosen()] : null;
  const line = e ? e.name : input.value;
  closeLine();
  if (!line.trim()) return;
  const was = HISTORY.indexOf(line);
  if (was >= 0) HISTORY.splice(was, 1);
  HISTORY.push(line);
  if (HISTORY.length > 50) HISTORY.shift();
  let got;
  try { got = await resolveLine(line); } catch (err) { toast(err.message, "warn"); return; }
  run(got.b, ":", got.arg);
}

function setBusy(text, cls) {
  const b = $("busy");
  b.textContent = text;
  b.className = `busy ${cls}`;
}

async function start() {
  const token = location.hash.slice(1);
  if (token) {
    await fetch("/session", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ token }),
    });
    history.replaceState(null, "", location.pathname + location.search);
  }
  try {
    S.keys = await api("/api/keys");
  } catch (_) {
    $("content").replaceChildren(el("div", { class: "error-box", role: "alert" },
      "Not signed in. Open the address `pma web` printed in its terminal; it carries a one-time token."));
    setBusy("Not signed in", "lost");
    return;
  }
  drawNav();
  $("help-button").addEventListener("click", () => run(lookup("?")));
  document.addEventListener("keydown", onKey);
  $("cmd-input").addEventListener("keydown", lineKey);
  $("cmd-input").addEventListener("input", (e) => {
    // A line holds no newline, pasted or not.
    if (/[\r\n]/.test(e.target.value)) e.target.value = e.target.value.replace(/[\r\n]+/g, " ");
    fitLine();
    if (C.lead === "/") {
      S.tfilter[S.tab] = e.target.value;
      toBest(S.tab);
      return draw();
    }
    if (C.lead !== ":") return;
    C.recall = null;
    loadPalette();
  });
  $("cmd-input").addEventListener("blur", closeLine);
  $("cmdline").addEventListener("submit", (e) => e.preventDefault());
  // Enter in a field submits with OK. Left to the browser, the form's
  // default button is the first one, Cancel.
  $("dialog-form").addEventListener("keydown", (e) => {
    if (e.key !== "Enter" || !(e.target instanceof HTMLInputElement)) return;
    e.preventDefault();
    $("dialog-form").requestSubmit($("dialog-ok"));
  });
  window.addEventListener("popstate", () => { if (!$("dialog").open) restore(); });
  await restore();
  const events = new EventSource("/api/events");
  // The first tick comes at once and says only whether agents are working;
  // the view was loaded from the address a moment ago.
  let first = true;
  const heard = (e) => {
    let d = {};
    try { d = JSON.parse(e.data); } catch (_) { /* keep the defaults */ }
    setBusy(d.busy ? "Agents working" : "Idle", d.busy ? "working" : "");
    for (const t of d.transitions || []) toast(t.line, transitionTone(t), t.pick);
    if (first) {
      first = false;
      return;
    }
    refresh();
  };
  events.addEventListener("tick", heard);
  events.addEventListener("change", heard);
  events.addEventListener("error", () => setBusy("Disconnected", "lost"));
}

// Reloads what is on screen: the tab, the project list, and an open run or
// job, whose state may have moved. Not under a dialog, which holds a
// question the reload would pull from under the user.
async function refresh() {
  if ($("dialog").open) return;
  const open = S.detail ? S.detail.pick : null;
  await Promise.all([load(true), loadProjects()]);
  if (open && S.detail) {
    try {
      const screen = await api("/api/open", { pick: open });
      // The same detail is not drawn again: that would move its scroll.
      if (JSON.stringify(screen) === JSON.stringify(S.detail.screen)) return;
      const d = screen.body.detail;
      S.detail = { screen, pick: d.pick, acts: d.acts };
      draw();
    } catch (_) { /* the row may be gone; the page keeps what it showed */ }
  }
}

function transitionTone(t) {
  if (t.state === "failed" || t.state === "stopped" || t.state === "blocked") return "bad";
  if (t.state === "pushed" || t.state === "merged" || t.state === "applied" || t.state === "done") return "good";
  return "accent";
}

start();
