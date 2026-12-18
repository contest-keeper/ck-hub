// Every judge submission of one contest across all sticks, opened from a stick's submissions.
const contestViews = new Map();
const openContests = new Set();
// What the admin filtered and opened in one contest's submissions, kept because the page is drawn again every few seconds.
// Accounts are drawn ACCOUNT_STEP at a time: a public round has thousands of submissions, which freezes the page.
const contestFilters = new Map();
const ACCOUNT_STEP = 20;
const SUBMISSION_STATES = [["", "All"], ["suspect", "Suspect"], ["matched", "Matched"], ["unreported", "Not reported"]];
const STATE_PILL = { suspect: ["suspect", "off"], matched: ["matched", "on"], unreported: ["not reported", "new"] };
const SUBMISSION_SINCE = [["0", "Any time"], ["15", "Last 15 min"], ["60", "Last hour"], ["180", "Last 3 hours"]];
const submissionState = (s) => (s.suspect ? "suspect" : s.matched_by ? "matched" : "unreported");
const contestRequests = new Map();

// A contest of one organization: the maps above must not mix organizations.
function contestKey(contest, kind, organizerContest = null) {
  return JSON.stringify([org, kind, contest, organizerContest]);
}

async function fetchContest(contest, kind = "codeforces", organizerContest = null) {
  const key = contestKey(contest, kind, organizerContest);
  const token = (contestRequests.get(key) || 0) + 1;
  contestRequests.set(key, token);
  const before = contestViews.get(key);
  contestViews.set(key, { at: Date.now(), data: before ? before.data : null, failed: false });
  let data = before ? before.data : null;
  let failed = false;
  try {
    const params = new URLSearchParams();
    if (kind === "vjudge") params.set("judge", kind);
    if (organizerContest !== null) params.set("organizer_contest", organizerContest);
    const query = params.toString();
    const response = await fetch("/api/v1/orgs/" + encodeURIComponent(org) + "/contests/" + encodeURIComponent(contest) + "/submissions" + (query ? "?" + query : ""), { cache: "no-store" });
    if (!response.ok) throw new Error("HTTP " + response.status);
    data = await response.json();
  } catch (error) {
    failed = true;
  }
  // An older request that finishes after a newer one must not overwrite it.
  if (contestRequests.get(key) !== token) return;
  contestViews.set(key, { at: Date.now(), data, failed });
  render();
}

// `embedded`: the Submissions tab of the contest page, which is always open and has no toggle.
function contestPanel(contest, kind = "codeforces", organizerContest = null, embedded = false) {
  const box = el("div", "net");
  const key = contestKey(contest, kind, organizerContest);
  const open = embedded || openContests.has(key);
  if (!embedded) {
    const toggle = el("button", "btn sm", (open ? "Hide" : "Show") + " submissions");
    toggle.type = "button";
    toggle.dataset.key = "contest-toggle:" + key;
    toggle.addEventListener("click", () => {
      if (openContests.has(key)) openContests.delete(key); else openContests.add(key);
      render();
    });
    box.appendChild(toggle);
  }
  if (!open) return box;
  const cached = contestViews.get(key);
  if (!cached || Date.now() - cached.at > 30000) void fetchContest(contest, kind, organizerContest);
  if (!cached || !cached.data) {
    box.appendChild(cached && cached.failed ? el("p", "muted", "The contest could not be loaded. Please try again.") : skeleton());
    return box;
  }
  const data = cached.data;
  if (cached.failed) box.appendChild(el("p", "hint", "The last refresh was unsuccessful. Older data is shown."));
  if (data.participants_refusal) box.appendChild(el("p", "bad", "Participants unknown. The judge refused the read. " + data.participants_refusal));
  if (data.roster_note) box.appendChild(el("p", "hint", data.roster_note));
  // Said before any list: a list from an unread judge must not look like "all clear".
  if (data.judge_stale) box.appendChild(el("p", "bad", "Judge not read" + (data.judge_read_at ? " since " + new Date(data.judge_read_at).toLocaleString() : " yet") + ". The list below may be missing submissions."));
  const stickName = (id) => {
    const stick = sticks.find((s) => s.stick_id === id);
    return stick ? teamName(stick) + (stick.machine_number ? " · Machine " + stick.machine_number : "") : id;
  };
  if (data.roster_flags?.length) {
    const list = el("ul", "warnlist");
    for (const entry of data.roster_flags) {
      for (const flag of entry.flags) list.appendChild(el("li", "bad", stickName(entry.stick_id) + " · " + flag.text));
    }
    box.appendChild(list);
  }
  const everything = [...data.submissions, ...(data.submissions_not_from_a_stick ?? [])];
  if (!everything.length) {
    box.appendChild(el("p", "ck-muted", "No submissions yet."));
    return box;
  }
  let view = contestFilters.get(key);
  if (!view) {
    view = { q: "", problem: "", status: "", since: "0", shown: ACCOUNT_STEP };
    contestFilters.set(key, view);
  }
  const problems = [...new Set(everything.map((s) => s.problem).filter(Boolean))].sort((a, b) => String(a).localeCompare(String(b)));
  if (!problems.includes(view.problem)) view.problem = "";
  const set = (field, value) => { view[field] = value; view.shown = ACCOUNT_STEP; render(); };
  const select = (field, label, options) => {
    const input = el("select", "input");
    for (const [value, text] of options) input.appendChild(Object.assign(el("option", "", text), { value }));
    input.value = view[field];
    input.dataset.key = "contest-" + field + ":" + key;
    input.setAttribute("aria-label", label);
    input.dataset.live = "true"; // else a redraw skips while the control has focus
    input.addEventListener("change", (event) => set(field, event.target.value));
    return input;
  };
  const q = view.q.trim().toLowerCase();
  const since = view.since === "0" ? 0 : Date.now() - Number(view.since) * 60000;
  const nameOf = (handle) => data.names?.find((n) => handle && n.handle.toLowerCase() === handle.toLowerCase());
  // Every filter but the status: each status button then says how many it would show.
  const pool = everything.filter((s) => {
    const handle = s.handles[0] || "";
    if (q && !(handle.toLowerCase().includes(q) || (nameOf(handle)?.name || "").toLowerCase().includes(q))) return false;
    if (view.problem && s.problem !== view.problem) return false;
    return !(since && new Date(s.submitted_at).getTime() < since);
  });
  const counts = { "": pool.length, suspect: 0, matched: 0, unreported: 0 };
  for (const s of pool) counts[submissionState(s)]++;

  const bar = el("div", "sx-bar");
  const search = el("input", "input sx-search");
  search.type = "search";
  search.placeholder = "Search handle or name";
  search.value = view.q;
  search.dataset.key = "contest-q:" + key;
  search.setAttribute("aria-label", "Search handle or name");
  search.dataset.live = "true";
  search.addEventListener("input", (event) => set("q", event.target.value));
  const seg = el("div", "ck-seg sx-seg");
  seg.setAttribute("role", "radiogroup");
  seg.setAttribute("aria-label", "Status");
  for (const [value, text] of SUBMISSION_STATES) {
    const b = el("button");
    b.type = "button";
    b.setAttribute("role", "radio");
    b.setAttribute("aria-checked", String(view.status === value));
    b.dataset.key = "contest-status:" + key + ":" + value;
    b.append(el("span", "", text), el("span", "sx-n", String(counts[value])));
    b.addEventListener("click", () => set("status", value));
    seg.appendChild(b);
  }
  bar.append(search, select("problem", "Problem", [["", "All problems"], ...problems.map((p) => [p, "Problem " + p])]), select("since", "Time", SUBMISSION_SINCE), seg);
  box.appendChild(bar);

  const groups = new Map();
  for (const s of pool) {
    if (view.status && submissionState(s) !== view.status) continue;
    const handle = s.handles[0] || "";
    if (!groups.has(handle)) groups.set(handle, []);
    groups.get(handle).push(s);
  }
  const accounts = [...groups.entries()].map(([handle, list]) => ({ handle, list, suspect: list.filter((s) => s.suspect).length }));
  // Suspect accounts first, then the busiest.
  accounts.sort((a, b) => b.suspect - a.suspect || b.list.length - a.list.length || a.handle.localeCompare(b.handle));
  const total = accounts.reduce((n, g) => n + g.list.length, 0);
  const filtered = view.q || view.problem || view.status || view.since !== "0";
  const clear = () => { Object.assign(view, { q: "", problem: "", status: "", since: "0", shown: ACCOUNT_STEP }); render(); };
  const summary = el("div", "sx-summary");
  summary.appendChild(el("span", "", plural(total, "submission", "submissions") + " · " + plural(accounts.length, "account", "accounts")));
  if (filtered) summary.appendChild(act("Clear filters", "contest-clear:" + key, clear, "btn sm ghost"));
  box.appendChild(summary);
  if (!accounts.length) {
    box.appendChild(el("p", "sx-empty", "Nothing matches these filters."));
    return box;
  }
  const list = el("div", "sx-list");
  for (const g of accounts.slice(0, view.shown)) list.appendChild(accountCard(g, key, kind, data, nameOf(g.handle), stickName));
  box.appendChild(list);
  if (accounts.length > view.shown) {
    box.appendChild(act("Show more · " + view.shown + " of " + accounts.length + " accounts", "contest-more:" + key, () => { view.shown += ACCOUNT_STEP; render(); }, "btn sm sx-more"));
  }
  return box;
}

// A <details> whose open state outlives the page's redraw every few seconds.
function keptOpen(tag, className, id) {
  const node = el(tag, className);
  node.open = subOpen.has(id);
  node.addEventListener("toggle", () => { if (node.open) subOpen.add(id); else subOpen.delete(id); });
  return node;
}

// One account: an initial, the handle and uploaded name, and its submissions counted per status.
function accountCard(g, key, kind, data, known, stickName) {
  const id = "account:" + key + ":" + g.handle;
  const card = keptOpen("details", "sx-acct" + (g.suspect ? " is-suspect" : ""), id);
  const head = el("summary", "sx-head");
  head.dataset.key = "sub:" + id;
  const avatar = el("span", "sx-avatar", (g.handle || "?").charAt(0).toUpperCase());
  avatar.setAttribute("aria-hidden", "true");
  const who = el("span", "sx-who");
  const name = known ? known.name + (known.team ? " · " + known.team : "") : "";
  who.append(el("b", "", g.handle || "No handle"), ...(name ? [el("span", "sx-name", name)] : []));
  who.title = g.handle + (name ? " · " + name : "");
  const tally = el("span", "sx-tally");
  for (const state of ["suspect", "unreported", "matched"]) {
    const n = g.list.filter((s) => submissionState(s) === state).length;
    if (n) tally.appendChild(statusMark(n + " " + STATE_PILL[state][0], state));
  }
  head.append(avatar, who, tally, useIcon("chevron-down"));
  const body = el("div", "sx-body");
  const profile = handleLink(g.handle, kind, data.site);
  if (profile.nodeName === "A") {
    profile.textContent = judgeName(kind) + " profile";
    profile.className = "sx-profile";
    body.appendChild(profile);
  }
  body.appendChild(paged("acct:" + key + ":" + g.handle, g.list, (part) => {
    const rows = el("div", "sx-rows");
    for (const s of part) rows.appendChild(submissionRow(s, kind, data, stickName));
    return rows;
  }));
  card.append(head, body);
  return card;
}

// Matched is the usual case, so it is quiet text; only what needs a look is a pill.
const statusMark = (text, state) => (state === "matched" ? el("span", "sx-quiet", text) : statePill(text, STATE_PILL[state][1]));

// One submission: time, problem, judge id and status on one line; the rest in a key-value grid.
function submissionRow(s, kind, data, stickName) {
  const state = submissionState(s);
  const judgeId = s.submission_id || s.stick_submission_id;
  const id = "sub:" + data.contest_id + ":" + (judgeId || s.submitted_at) + ":" + (s.handles[0] || "");
  const row = keptOpen("details", "sx-sub is-" + state, id);
  const head = el("summary", "sx-line");
  head.dataset.key = "sub:" + id;
  const at = new Date(s.submitted_at);
  head.append(
    el("span", "sx-time", at.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", second: "2-digit" })),
    el("span", "sx-prob", s.problem || "—"),
    Object.assign(el("span", "sx-id", judgeId ? "#" + judgeId : "No id"), { title: judgeId ? "#" + judgeId : "" }),
    statusMark(STATE_PILL[state][0], state),
    useIcon("chevron-down"),
  );
  const facts = el("dl", "sx-facts");
  const add = (label, value) => {
    const dd = el("dd", "", typeof value === "string" ? value : undefined);
    if (typeof value !== "string") dd.appendChild(value);
    facts.append(el("dt", "", label), dd);
  };
  add("Date", at.toLocaleDateString());
  if (judgeId) add("Judge", Object.assign(submissionLink(data.contest_id, judgeId, kind, data.site), { textContent: "Open on " + judgeName(kind) }));
  add("Stick", s.stick_id ? stickName(s.stick_id) : s.roster_flag ? "Handle never seen on a stick" : "No stick reported it");
  if (s.matched_by) add("Matched", s.matched_by === "id" ? "By submission id" : "By time, " + s.time_gap_s + " s apart");
  if (s.detail) add(s.suspect ? "Why suspect" : "Note", s.detail);
  row.append(head, facts);
  return row;
}

// Written in two parts: the page must hold no outside address as text; this is only a name the browser needs.
const SVG_NS = "http" + "://www.w3.org/2000/svg";
const REFRESH_MS = 5000;
let sticks = [];
// False until the first answer: before it, "no sticks" would be a claim the Hub has not made.
let sticksLoaded = false;
let filter = "all";
let query = "";
let org = null;
// The organizations the Hub listed for this account: the only slugs the picker may select.
let knownOrgs = [];
let selected = null;
let detailTab = "overview";
// The stick panel: expanded over the content, the "More" tab menu open, a tab change to fade in, what had the focus.
let detailFull = false;
let detailMore = false;
let detailFade = false;
let detailOpener = null;

function ago(seconds) {
  if (seconds < 5) return "just now";
  if (seconds < 90) return seconds + " s ago";
  if (seconds < 5400) return Math.round(seconds / 60) + " min ago";
  return Math.round(seconds / 3600) + " h ago";
}

function span(seconds) {
  if (seconds < 90) return seconds + " s";
  if (seconds < 5400) return Math.round(seconds / 60) + " min";
  return (seconds / 3600).toFixed(1) + " h";
}

// The names the script has always used, in the design's classes, so one stylesheet looks the same
// in both looks. A name with no match keeps its own style from app.css.
const CK_CLASS = {
  card: "ck-panel", well: "ck-panel--solid", stack: "ck-stack", btn: "ck-btn", pri: "ck-btn--primary",
  sm: "ck-btn--sm", danger: "ck-btn--danger", input: "ck-input", muted: "ck-muted", hint: "ck-hint",
  mono: "ck-mono", sr: "ck-sr", field: "ck-field", "menu-item": "ck-menu-item", "menu-head": "ck-menu-head",
  "menu-empty": "ck-hint", ghost: "ck-btn--ghost",
};
const CK_PILL = { on: "ck-pill--ok", off: "ck-pill--danger", warn: "ck-pill--warn", info: "ck-pill--info", new: "" };
function ck(className) {
  const names = className.split(" ");
  const pill = names.includes("pill");
  const out = [];
  for (const name of names) {
    if (pill && name === "pill") out.push("ck-pill");
    else if (pill && name in CK_PILL) { if (CK_PILL[name]) out.push(CK_PILL[name]); }
    else out.push(CK_CLASS[name] || name);
  }
  return out.join(" ");
}

function el(tag, className, text) {
  const node = document.createElement(tag);
  if (className) node.className = ck(className);
  if (text !== undefined) node.textContent = text;
  return node;
}

// A grey placeholder shaped like rows of content; the caller replaces it when the data comes or fails.
function skeleton(rows = 3) {
  const box = el("div", "skel");
  box.setAttribute("role", "status");
  box.setAttribute("aria-busy", "true");
  box.appendChild(el("span", "sr", "Loading"));
  for (let i = 0; i < rows; i++) {
    const line = el("div", "skel-line");
    line.setAttribute("aria-hidden", "true");
    box.appendChild(line);
  }
  return box;
}

function cell(row, text, className) {
  const td = el("td", className, text instanceof Node ? "" : text);
  if (text instanceof Node) td.appendChild(text);
  row.appendChild(td);
  return td;
}

const isArchived = (stick) => !!stick.archived_at;
// A retired key belongs to a stick that was written again: it is out of the way like an archived one.
const isRetired = (stick) => !!stick.retired_at;
const isInactive = (stick) => isArchived(stick) || isRetired(stick);
// Created in Forge, not booted online yet.
const neverSeen = (stick) => (!stick.activated || !stick.last) && !isInactive(stick);
const isOffline = (stick) => !stick.online && !!stick.last && !isInactive(stick);
// Only real warnings. A stick that is just offline has its own chip and pill.
const needsLook = (stick) => !isInactive(stick) && (stick.warnings.length > 0 || stick.self_test?.status === "red");

// What each warning means in plain words and what to do about it. The Hub's warnings are free text,
// so a warning it does not know gets a general pointer.
function fixFor(warning) {
  if (/different users/.test(warning)) return "Please ask the team who was signed in. If this was not planned, notify the contest organizer.";
  if (/two machines/.test(warning)) return "Please check that the stick was not copied to another disk. If it was, create a new stick in Keeper Forge.";
  if (/do not agree with the judge/.test(warning)) return "Open the details to see which submissions did not come from this stick or are missing from the judge.";
  if (/^Settings refused/.test(warning)) return "If the settings are incorrect, please create this stick again in Keeper Forge.";
  if (/^Settings changed/.test(warning)) return "The stick may have been edited. If no change was expected, please create it again in Keeper Forge.";
  if (/^Reports lost/.test(warning)) return "If Keeper Hub or the network was down, wait: reports still queued clear this warning when they arrive. If it stays, they are lost (a stick that cannot send drops new reports once its queue is full), so do not treat this stick's activity as complete. Check its recordings or ask the team.";
  if (/^Battery \d+%$/.test(warning)) return "Connect the laptop to power.";
  return "Open the details for more information.";
}

// The open `offline` alert: the stick went silent inside its contest window (the span has no end yet).
const openOffline = (stick) => (stick.offline_spans || []).find((s) => !s.to);
const silentFor = (alert) => span(Math.max(0, Math.round((Date.now() - new Date(alert.from)) / 1000)));

function issuesOf(stick) {
  if (isInactive(stick)) return [];
  const list = [];
  const alert = openOffline(stick);
  // An alert still open after the contest is over reads like any other offline stick: grey, no advice.
  if (alert && contestOver(stick) && !alert.hub_outage) list.push({ text: "Offline for " + silentFor(alert), muted: true });
  else if (alert) {
    list.push(alert.hub_outage
      ? { text: "Hub outage: no reports for " + silentFor(alert), bad: false,
        fix: "Keeper Hub could not be reached during this time, so it is not held against the team. It clears when the stick reports again." }
      : { text: "Offline " + silentFor(alert) + " during the contest", bad: true,
        fix: "Please check the power cable and the network at this machine now. The alert closes when the stick reports again." });
  } else if (isOffline(stick)) {
    const text = "Offline for " + span(stick.last.seconds_ago);
    list.push(outsideContest(stick)
      ? { text, muted: true }
      : { text, bad: true,
        fix: "Please check the power cable and the network at " + stick.last.hostname + ". The stick will reconnect automatically." });
  }
  for (const warning of stick.warnings) list.push({ text: warning, fix: fixFor(warning), bad: /do not agree with the judge/.test(warning) });
  return list;
}

// What the contestant typed on the stick wins over what Forge wrote when the stick was made, which is
// often only "default team".
// The team and, when the stick reported one, the person at it.
const withPerson = (stick) => teamName(stick) + (stick.reported_person ? " (" + stick.reported_person + ")" : "");
const teamName = (stick) => stick.reported_team || stick.team || "Stick " + stick.stick_id;

// Problems first, then offline sticks, then the rest by machine number.
function rank(stick) {
  if (needsLook(stick)) return 0;
  if (isOffline(stick)) return 1;
  if (neverSeen(stick)) return 2;
  return 3;
}

// ---- Created by: who made the enrolment code the stick came from. It is never a column: a detail in the stick panel and a filter
// on Sticks, Contests and History. A stick registered another way has no creator and reads "Unknown".
const UNKNOWN = "Unknown";
const makerOf = (stick) => stick.created_by || UNKNOWN;
const makers = { sticks: new Set(), contest: new Set(), history: new Set() };
// The menu that is open, by page. The click that opened it fades it in (160 ms); the redraw every few seconds does not.
let makerMenu = null;
let makerOpening = false;

const matchesMaker = (stick, chosen) => chosen.size === 0 || chosen.has(makerOf(stick));

function makerChoices(list) {
  const counts = new Map();
  for (const stick of list) if (!isInactive(stick)) counts.set(makerOf(stick), (counts.get(makerOf(stick)) || 0) + 1);
  return [...counts].sort((a, b) => (a[0] === UNKNOWN) - (b[0] === UNKNOWN) || a[0].localeCompare(b[0]));
}

const makerText = (chosen) => (chosen.size ? "Created by: " + [...chosen].join(", ") : "Created by");

function makerFilter(page, list, onChange) {
  const chosen = makers[page];
  const wrap = el("span", "ck-menu-wrap hub-maker");
  const button = el("button", "ck-input hub-maker-btn" + (chosen.size ? " is-on" : ""));
  button.type = "button";
  button.dataset.key = "maker:" + page;
  button.setAttribute("aria-haspopup", "true");
  button.setAttribute("aria-expanded", String(makerMenu === page));
  button.append(el("span", "", makerText(chosen)), useIcon("chevron-down"));
  button.addEventListener("click", () => {
    makerMenu = makerMenu === page ? null : page;
    makerOpening = makerMenu === page;
    onChange();
    makerOpening = false;
  });
  wrap.appendChild(button);
  if (makerMenu === page) {
    const menu = el("div", "ck-menu hub-maker-menu" + (makerOpening && slowMotion() ? " is-opening" : ""));
    menu.setAttribute("role", "group");
    menu.setAttribute("aria-label", "Created by");
    menu.appendChild(el("b", "hub-maker-title", "Created by"));
    for (const [name, count] of makerChoices(list)) {
      const row = el("label", "hub-maker-row");
      const box = el("input", "ck-checkbox");
      box.type = "checkbox";
      box.checked = chosen.has(name);
      box.dataset.key = "maker:" + page + ":" + name;
      box.addEventListener("change", () => { if (box.checked) chosen.add(name); else chosen.delete(name); onChange(); });
      row.append(box, el("span", name === UNKNOWN ? "ck-muted" : "", name), el("span", "ck-muted hub-maker-n", String(count)));
      menu.appendChild(row);
    }
    const foot = el("div", "hub-maker-foot");
    const clear = kitButton("Clear", "btn sm ghost", () => { chosen.clear(); onChange(); });
    clear.dataset.key = "maker:" + page + ":clear";
    foot.append(clear, el("span", "ck-hint", "Unknown = not stored"));
    menu.appendChild(foot);
    wrap.appendChild(menu);
  }
  return wrap;
}
// A click outside the open menu, or Escape, closes it.
document.addEventListener("click", (event) => { if (makerMenu && !event.target.closest(".hub-maker")) { makerMenu = null; render(); } });
document.addEventListener("keydown", (event) => { if (event.key === "Escape" && makerMenu) { makerMenu = null; render(); } });

// The active filters as removable chips, with "Clear all" and how many of the loaded rows they leave.
function chipRow(chips, count, clearAll) {
  const row = el("div", "hub-chips");
  row.hidden = chips.length === 0;
  for (const [label, remove] of chips) {
    const chip = el("span", "ck-pill hub-chip");
    chip.appendChild(el("span", "", label));
    const x = iconButton("Remove filter: " + label, "i-x");
    x.addEventListener("click", remove);
    chip.appendChild(x);
    row.appendChild(chip);
  }
  if (chips.length) {
    const all = kitButton("Clear all", "btn sm ghost", clearAll);
    all.dataset.key = "chips-clear";
    row.append(all, el("span", "ck-muted hub-chips-count", count));
  }
  return row;
}

function matches(stick) {
  // Archived and retired sticks have a place of their own; everywhere else they are out of the way.
  if (filter === "archived") return isInactive(stick) && matchesQuery(stick);
  if (isInactive(stick)) return false;
  return matchesFilter(stick) && matchesQuery(stick) && matchesMaker(stick, makers.sticks);
}

function matchesFilter(stick) {
  if (filter === "online" && !stick.online) return false;
  // The sidebar tiles leave out ended contests, so these two choices do too and list what the tile counts.
  if (filter === "attn" && (!needsLook(stick) || contestOver(stick))) return false;
  if (filter === "offline" && (!isOffline(stick) || contestOver(stick))) return false;
  if (filter === "new" && !neverSeen(stick)) return false;
  return true;
}

function matchesQuery(stick) {
  return !query || textHas(stickText(stick), query);
}

// Case and accents do not count, and every word must appear somewhere: "iasi echipa a" finds Echipa Ă in Iași.
const fold = (text) => String(text ?? "").normalize("NFD").replace(/\p{M}/gu, "").toLowerCase();
function textHas(haystack, words) {
  const text = fold(haystack);
  return fold(words).split(/\s+/).filter(Boolean).every((word) => text.includes(word));
}

// Everything a stick may be looked up by, in the Sticks list and in the search box.
function stickText(s) {
  return [s.team, s.reported_team, s.reported_person, s.stick_id, s.site, s.contest, s.machine_number, s.current_user,
    s.last?.hostname, s.readiness?.network, s.venue_network, ...(s.accounts || []).flatMap((a) => [a.judge, a.handle])].join(" ");
}

function bytesText(n) {
  if (n < 1024) return n + " B";
  if (n < 1048576) return (n / 1024).toFixed(1) + " KB";
  return (n / 1048576).toFixed(1) + " MB";
}

// What each stick's proxy carried and refused, fetched when its details are open and again when
// the stick reports more.
const histories = new Map();

async function fetchHistory(stick) {
  const before = histories.get(stick.stick_id);
  histories.set(stick.stick_id, { requests: stick.network_requests, data: before ? before.data : null, failed: false });
  let data = before ? before.data : null;
  let failed = false;
  try {
    const response = await fetch("/api/v1/orgs/" + encodeURIComponent(org) + "/sticks/" + encodeURIComponent(stick.stick_id) + "/network", { cache: "no-store" });
    if (!response.ok) throw new Error("HTTP " + response.status);
    data = await response.json();
  } catch (error) {
    failed = true;
  }
  histories.set(stick.stick_id, { requests: stick.network_requests, data, failed });
  render();
}

// Tables never scroll: a long one is cut into pages, and the page number is kept across redraws.
const TABLE_ROWS = 10;
const tablePages = new Map();
function paged(key, rows, build) {
  const pages = Math.max(1, Math.ceil(rows.length / TABLE_ROWS));
  const at = Math.min(tablePages.get(key) || 0, pages - 1);
  const box = el("div", "tablebox");
  box.appendChild(build(rows.slice(at * TABLE_ROWS, (at + 1) * TABLE_ROWS)));
  if (pages > 1) {
    const bar = el("div", "row");
    const go = (label, to, off) => {
      const b = el("button", "btn sm", label);
      b.type = "button";
      b.disabled = off;
      b.dataset.key = "tp:" + key + ":" + label;
      // A button that goes disabled cannot keep the focus: hand it to its partner.
      const stays = to > 0 && to < pages - 1;
      b.addEventListener("click", () => { tablePages.set(key, to); render("tp:" + key + ":" + (stays ? label : label === "Next" ? "Previous" : "Next")); });
      return b;
    };
    bar.append(go("Previous", at - 1, at === 0), el("span", "muted", "Page " + (at + 1) + " of " + pages + " (" + rows.length + " rows)"), go("Next", at + 1, at >= pages - 1));
    box.appendChild(bar);
  }
  return box;
}

function table(head, rows, id) {
  return paged(head.join("|") + ":" + selected + ":" + (id || ""), rows, (part) => plainTable(head, part));
}

function plainTable(head, rows) {
  const scroll = el("div", "ck-table-wrap");
  const grid = el("table", "ck-table");
  const top = el("tr");
  for (const name of head) top.appendChild(el("th", "", name));
  grid.appendChild(top);
  for (const [cells, className] of rows) {
    const row = el("tr", className);
    cells.forEach((text, at) => cell(row, text, at === 1 && head[1] === "Address" ? "where mono" : ""));
    grid.appendChild(row);
  }
  scroll.appendChild(grid);
  return scroll;
}

// What the stick said was submitted, next to what Codeforces says the same people submitted.
const proofs = new Map();

async function fetchProof(stick) {
  const before = proofs.get(stick.stick_id);
  proofs.set(stick.stick_id, { at: Date.now(), version: stick.submissions + ":" + stick.network_requests, data: before ? before.data : null, failed: false });
  let data = before ? before.data : null;
  let failed = false;
  try {
    const response = await fetch("/api/v1/orgs/" + encodeURIComponent(org) + "/sticks/" + encodeURIComponent(stick.stick_id) + "/submissions", { cache: "no-store" });
    if (!response.ok) throw new Error("HTTP " + response.status);
    data = await response.json();
  } catch (error) {
    failed = true;
  }
  proofs.set(stick.stick_id, { at: Date.now(), version: stick.submissions + ":" + stick.network_requests, data, failed });
  render();
}

function link(text, address) {
  const a = el("a", "", text);
  a.href = address;
  a.target = "_blank";
  a.rel = "noopener noreferrer";
  return a;
}

const judgeName = (kind) => (kind === "vjudge" ? "VJudge" : "Codeforces");

// A handle is shown as a link only when it is made of what a judge's handle is made of.
// `site` is where the judge's pages are; the Hub sends it with the data, so no address is written here.
function handleLink(handle, kind, site) {
  if (!handle) return document.createTextNode("—");
  if (!/^[A-Za-z0-9_.-]{1,24}$/.test(handle)) return document.createTextNode(handle);
  return link(handle, site + (kind === "vjudge" ? "/user/" : "/profile/") + handle);
}

function contestLink(contest, site) {
  if (!contest) return document.createTextNode("—");
  return link(String(contest), site + "/contest/" + contest);
}

function submissionLink(contest, id, kind, site) {
  return link("#" + id, site + (kind === "vjudge" ? "/solution/" + id : "/contest/" + contest + "/submission/" + id));
}

function proofTable(head, rows, id) {
  return paged(head.join("|") + ":" + selected + ":" + (id || ""), rows, (part) => plainProofTable(head, part));
}

function plainProofTable(head, rows) {
  const scroll = el("div", "scroll");
  const grid = el("table", "cards");
  const top = el("tr", "cards-head");
  for (const name of head) top.appendChild(el("th", "", name));
  grid.appendChild(top);
  for (const [cells, className] of rows) {
    const row = el("tr", className);
    for (const [at, content] of cells.entries()) {
      const td = el("td");
      // Names the column when the row is a card (app.css), where the header row is hidden.
      td.dataset.label = head[at];
      td.appendChild(typeof content === "string" ? document.createTextNode(content) : content);
      row.appendChild(td);
    }
    grid.appendChild(row);
  }
  scroll.appendChild(grid);
  return scroll;
}

// The id of a submit as the stick read it, or the judge's for a submit matched without one. A
// Codeforces submission has no page without its contest.
function stickSubmissionId(s, kind, site) {
  const id = s.submission_id || s.judge_id;
  if (!id) return "—";
  if (kind === "codeforces" && !s.contest_id) return "#" + id;
  return submissionLink(s.contest_id, id, kind, site);
}

// Codeforces' programTypeId for the usual contest languages; any other id is shown as it came.
const CODEFORCES_LANGUAGES = { 31: "Python 3", 36: "Java 8", 43: "GNU GCC C11", 54: "GNU G++17", 70: "PyPy 3", 73: "GNU G++20", 87: "Java 21", 89: "GNU G++20", 91: "GNU G++23" };
const languageName = (language, kind) => (kind === "codeforces" && CODEFORCES_LANGUAGES[language]) || language;

const ACTIVITY_WHAT = {
  problem_opened: "Opened a problem",
  message_opened: "Opened a message",
  profile_viewed: "Viewed a profile",
  submissions_viewed: "Viewed submissions",
  standings_viewed: "Viewed standings",
  contest_opened: "Opened a contest",
  contest_registration: "Registration for a contest",
};

// The judges whose "Earlier accounts" group is open; the page redraws every few seconds.
const earlierOpen = new Set();

// The rows the admin opened, kept because the page is drawn again every few seconds.
const subOpen = new Set();

// One submission or visit as a single line; with a detail it is a keyboard-focusable expander.
function subRow(key, cells, detail, className) {
  const fill = (host) => { for (const c of cells) host.appendChild(typeof c === "string" ? el("span", "", c) : c); };
  if (!detail) {
    const row = el("div", "subrow flat " + (className || ""));
    fill(row);
    return row;
  }
  const row = el("details", "subrow " + (className || ""));
  row.open = subOpen.has(key);
  row.addEventListener("toggle", () => { if (row.open) subOpen.add(key); else subOpen.delete(key); });
  const head = el("summary");
  head.dataset.key = "sub:" + key;
  fill(head);
  row.append(head, detail);
  return row;
}

function subList(key, rows) {
  return paged(key + ":" + selected, rows, (part) => {
    const list = el("div", "sublist");
    for (const r of part) list.appendChild(subRow(r.key, r.cells, r.detail, r.className));
    return list;
  });
}

function statePill(text, kind) {
  return el("span", "pill " + kind, text);
}

function stickRow(s, kind, name, site) {
  const state = !s.accepted ? ["refused by the site", "new"] : s.on_judge ? ["found", "on"] : s.not_on_judge ? ["not on " + name, "off"] : ["not found yet", "warn"];
  const detail = el("div", "subdetail");
  const facts = [
    s.source_sha256 ? "sha256 " + s.source_sha256 : "",
    s.source_bytes ? s.source_bytes + " B" + (s.source_cut ? " (cut)" : "") : "",
  ].filter(Boolean);
  detail.appendChild(el("span", "", facts.length ? facts.join(" · ") : "No source recorded."));
  return {
    key: "stick:" + name + ":" + (s.submission_id || s.judge_id || s.received_at) + ":" + s.handle,
    cells: [
      el("span", "when", new Date(s.received_at).toLocaleTimeString()),
      handleLink(s.handle, kind, site),
      (s.contest_id ? s.contest_id + " " : "") + (s.problem || "—"),
      stickSubmissionId(s, kind, site),
      languageName(s.language, kind) || "—",
      statePill(state[0], state[1]),
    ],
    detail,
    className: !s.accepted ? "" : s.on_judge ? "" : s.not_on_judge ? "refused" : "unconfirmed",
  };
}

function activityRow(a, i) {
  const what = (ACTIVITY_WHAT[a.kind] || String(a.kind).replace(/_/g, " ")) + (a.target ? " of " + a.target : "");
  // Said only when it matters: a visit to the contest, or to another one. "No contest named" is not news.
  const pill = a.contest_related === true ? statePill("this contest", "on") : a.contest_related === false ? statePill("other contest", "warn") : "";
  return {
    key: "act:" + a.at + ":" + i,
    cells: [el("span", "when", new Date(a.at).toLocaleTimeString()), judgeName(a.judge) + " · " + (a.handle || "—"), what, pill || ""],
    detail: a.path ? el("div", "subdetail", a.path) : null,
    className: "",
  };
}

function proofSection(box, data) {
  const kind = data.kind;
  const name = judgeName(kind);
  const who = data.handles.length ? " by " + data.handles.join(", ") : "";
  const problems = data.suspect + data.not_on_judge;
  const pending = data.submissions.filter((s) => s.accepted && !s.on_judge && !s.not_on_judge).length;
  const details = [
    data.suspect ? data.suspect + " suspect" : "",
    data.not_on_judge ? data.not_on_judge + " missing on " + name : "",
    pending ? pending + " waiting for " + name : "",
  ].filter(Boolean);
  const summary = el("p", problems ? "bad" : "", data.submissions.length + " from stick" + who + (details.length ? " · " + details.join(", ") : " · all matched."));
  box.appendChild(summary);
  if (data.judge_note) box.appendChild(el("p", "hint", data.judge_note));

  if (data.submissions.length) {
    box.appendChild(el("h4", "", "Reported by the stick (" + data.submissions.length + ")"));
    box.appendChild(subList("reported:" + name, data.submissions.map((s) => stickRow(s, kind, name, data.site))));
  }
  const judgeTable = (rows, tag) => proofTable(["Time", "User", "Contest", "Problem", "Submission", "From this stick"],
    rows.map((j) => [[
      new Date(j.submitted_at).toLocaleTimeString(),
      handleLink(j.handles[0], kind, data.site),
      contestLink(j.contest_id, data.site),
      j.problem,
      j.submission_id || j.stick_submission_id ? submissionLink(j.contest_id, j.submission_id || j.stick_submission_id, kind, data.site) : "—",
      j.from_other_stick ? j.detail
        : j.earlier ? "an earlier account on this stick"
        : j.from_stick
          ? j.suspect ? "SUSPECT: " + (j.detail || "time is " + Math.abs(j.time_gap_s) + " s off")
            : "Matched" + (j.detail ? " · Note: " + j.detail : "")
          : "SUSPECT: not reported by the stick" + (j.detail ? ". " + j.detail : ""),
    ], j.suspect ? "refused" : "ok"]), tag + ":" + name);
  // A match is already one "found" row above; only what the stick did not report, or has a note, is listed here.
  const reported = new Set(data.submissions.map((s) => s.submission_id).filter(Boolean));
  const isMatch = (j) => j.from_stick && reported.has(j.stick_submission_id) && !j.suspect && !j.detail && !j.from_other_stick;
  const current = data.judge.filter((j) => !j.earlier && !isMatch(j));
  const matched = data.judge.filter((j) => !j.earlier && isMatch(j)).length;
  const earlier = data.judge.filter((j) => j.earlier);
  if (current.length) {
    box.appendChild(el("h4", "", "Seen on " + name));
    box.appendChild(judgeTable(current, "seen"));
  }
  if (matched) box.appendChild(el("p", "muted", matched + " more on " + name + " match the stick's list above."));
  // An account stops belonging to the stick when another signs in; its later submissions are not
  // suspect here (the contest page still checks them against every stick).
  if (earlier.length) {
    const group = el("details", "hub-earlier");
    group.open = earlierOpen.has(name);
    group.addEventListener("toggle", () => { if (group.open) earlierOpen.add(name); else earlierOpen.delete(name); });
    group.appendChild(el("summary", "", "Earlier accounts on this stick (" + earlier.length + ")"));
    group.appendChild(judgeTable(earlier, "earlier"));
    box.appendChild(group);
  }
  // Said even when the list is empty: an empty list alone reads as "submitted nothing".
  if (data.history_note) box.appendChild(el("p", "bad", data.history_note));
  if (data.history && data.history.length) {
    box.appendChild(el("h4", "", "Last 10 submissions per account on " + name));
    box.appendChild(proofTable(["Time", "User", "Contest", "Problem", "Submission", "Note"],
      data.history.map((h) => [[
        new Date(h.submitted_at).toLocaleString(),
        handleLink(h.handle, kind, data.site),
        h.contest_id ? contestLink(h.contest_id, data.site) : "outside any contest",
        h.problem || "—",
        h.submission_id ? (h.contest_id || kind === "vjudge" ? submissionLink(h.contest_id, h.submission_id, kind, data.site) : "#" + h.submission_id) : "—",
        h.suspect ? "SUSPECT (" + (h.reason || "other").replace(/_/g, " ") + "): " + (h.detail || "does not match the stick")
          : h.detail ? (h.in_contest ? "this contest · Note: " + h.detail : "Note: " + h.detail)
          : h.in_contest ? "this contest" : "—",
      ], h.suspect ? "refused" : ""]), "history:" + name));
  }
  // One list for both judges (the API sends it on the first view only), so each row names its judge.
  if (data.activity && data.activity.length) {
    const group = el("details", "hub-earlier");
    group.open = earlierOpen.has("activity");
    group.addEventListener("toggle", () => { if (group.open) earlierOpen.add("activity"); else earlierOpen.delete("activity"); });
    const sum = el("summary", "", "Pages visited on the judges (" + data.activity.length + ")");
    sum.dataset.key = "activity-sum";
    group.appendChild(sum);
    group.appendChild(subList("activity", data.activity.map(activityRow)));
    box.appendChild(group);
  }
  for (const contest of data.contests) box.appendChild(contestPanel(contest, kind));
}

function proofPanel(stick) {
  const box = el("div", "net");
  const cached = proofs.get(stick.stick_id);
  const version = stick.submissions + ":" + stick.network_requests;
  if (!cached || cached.version !== version || Date.now() - cached.at > 30000) void fetchProof(stick);
  if (!cached || !cached.data) {
    box.appendChild(cached && cached.failed ? el("p", "muted", "The submissions could not be loaded. Please try again.") : skeleton());
    return box;
  }
  const data = cached.data;
  proofSection(box, data);
  if (data.vjudge) {
    box.appendChild(el("h3", "", "VJudge"));
    proofSection(box, data.vjudge);
  }
  return box;
}

// What the admin typed and chose in a stick's Network tab, kept because the tab is drawn again at every refresh.
const netViews = new Map();

function netViewOf(stick) {
  let view = netViews.get(stick.stick_id);
  if (!view) {
    view = { q: "", filter: "all", open: new Set() };
    netViews.set(stick.stick_id, view);
  }
  return view;
}

// shortcut: the site of a host is its last two labels, which is wrong for names like example.co.uk (they
// show as "co.uk"); upgrade with a public suffix list if that matters.
function siteOf(host) {
  const labels = (host || "").split(".");
  return labels.length > 2 ? labels.slice(-2).join(".") : host || "—";
}

// A badge in place of the site's icon: fetching icons would tell a third party which sites the contest uses,
// and the page may not load outside images.
function siteBadge(site) {
  let hash = 0;
  for (const ch of site) hash = (hash * 31 + ch.charCodeAt(0)) >>> 0;
  const badge = el("span", "badge", (site[0] || "?").toUpperCase());
  badge.style.background = "hsl(" + (hash % 360) + " 50% 40%)";
  badge.setAttribute("aria-hidden", "true");
  return badge;
}

function plural(n, one, many) {
  return n + " " + (n === 1 ? one : many);
}

function netTile(value, label, bad) {
  const tile = el("div", "tile" + (bad ? " bad" : ""));
  tile.appendChild(el("b", "", value));
  tile.appendChild(el("span", "muted", label));
  return tile;
}

function networkPanel(stick) {
  const box = el("div", "net");
  if (!stick.network_requests) {
    box.appendChild(el("p", "muted", "Nothing has been reported yet."));
    return box;
  }
  const cached = histories.get(stick.stick_id);
  if (!cached || cached.requests !== stick.network_requests) void fetchHistory(stick);
  if (!cached || !cached.data) {
    box.appendChild(cached && cached.failed ? el("p", "muted", "The history could not be loaded. Please try again.") : skeleton());
    return box;
  }
  const data = cached.data;
  const view = netViewOf(stick);

  const tiles = el("div", "tiles");
  tiles.appendChild(netTile(String(data.requests), "requests"));
  tiles.appendChild(netTile(String(data.blocked), "refused", data.blocked > 0));
  tiles.appendChild(netTile(bytesText(data.bytes), "carried"));
  box.appendChild(tiles);

  // Sites: every host under the site it belongs to, with the stick's requests to it.
  const sites = new Map();
  for (const h of data.hosts) {
    const name = siteOf(h.host);
    let site = sites.get(name);
    if (!site) { site = { name, requests: 0, blocked: 0, bytes: 0, hosts: [], entries: [], alerts: [] }; sites.set(name, site); }
    site.requests += h.requests; site.blocked += h.blocked; site.bytes += h.bytes; site.hosts.push(h);
  }
  // Firewall alerts go under their site, so the pictures show where the traffic is; `what` is host:port.
  for (const a of stick.network_alerts || []) {
    const host = a.what.replace(/:\d+$/, "");
    const name = siteOf(host);
    let site = sites.get(name);
    if (!site) { site = { name, requests: 0, blocked: 0, bytes: 0, hosts: [{ host }], entries: [], alerts: [] }; sites.set(name, site); }
    site.alerts.push(a);
  }
  for (const e of data.entries) {
    const site = sites.get(siteOf(e.host));
    if (site) site.entries.push(e);
  }

  const tools = el("div", "tools");
  const search = el("input", "input");
  search.type = "search";
  search.placeholder = "Search a site or an address";
  search.value = view.q;
  search.dataset.key = "net:q";
  search.setAttribute("aria-label", "Search sites and addresses");
  search.addEventListener("input", () => { view.q = search.value; render(); });
  tools.appendChild(search);
  for (const [id, label] of [["all", "All"], ["refused", "Refused (" + data.blocked + ")"]]) {
    const chip = el("button", "chip", label);
    chip.type = "button";
    chip.setAttribute("aria-pressed", String(view.filter === id));
    chip.dataset.key = "net:" + id;
    chip.addEventListener("click", () => { view.filter = id; render("net:" + id); });
    tools.appendChild(chip);
  }
  box.appendChild(tools);

  const q = view.q.trim().toLowerCase();
  const refusedOnly = view.filter === "refused";
  const shown = [...sites.values()]
    .map((site) => {
      const siteHit = !q || site.name.includes(q) || site.hosts.some((h) => (h.host || "").includes(q));
      const entries = site.entries.filter((e) =>
        (!refusedOnly || e.blocked) && (siteHit || (e.host + e.path).toLowerCase().includes(q)));
      return { site, entries, hit: (siteHit || entries.length > 0) && (!refusedOnly || site.blocked > 0 || site.alerts.length > 0) };
    })
    .filter((x) => x.hit)
    .sort((a, b) => b.site.alerts.length - a.site.alerts.length || b.site.blocked - a.site.blocked || b.site.requests - a.site.requests);

  // Requests a page made (a redirect, an advert, a file it loads) are not what the user opened: they go under
  // Advanced. Alerts and requests from no known origin stay in the main list, so nothing is dropped.
  const byPage = (e) => e.origin === "page" || e.origin === "probably page" || e.origin === "background";
  const pageOnly = (x) => x.site.alerts.length === 0 && x.site.entries.length > 0 && x.site.entries.every(byPage);
  const list = el("div", "sites");
  const loaded = el("div", "sites");
  const entryTable = (rows, name) => table(["Time", "Address", "Answer", "Data"],
    rows.map((e) => [[
      new Date(e.t * 1000).toLocaleTimeString(),
      e.host + e.path + (e.count > 1 ? "  x" + e.count : ""),
      (e.blocked ? "Refused" : "Allowed (" + e.status + ")") +
        ({ user: ", opened by the user", page: ", opened by a page", "probably page": ", probably loaded by a page" }[e.origin] || ""),
      bytesText(e.bytes),
    ], e.blocked ? "refused" : ""]), name);
  const advanced = (summary, key, body) => {
    const adv = el("details", "dev-group");
    adv.open = view.open.has(key) || q !== "";
    adv.addEventListener("toggle", () => { if (adv.open) view.open.add(key); else view.open.delete(key); });
    const sum = el("summary", "dev-group-summary", summary);
    sum.dataset.key = "adv-sum:" + key;
    adv.appendChild(sum);
    adv.appendChild(body);
    return adv;
  };
  for (const x of shown) {
    const { site } = x;
    const entries = pageOnly(x) ? [] : x.entries.filter((e) => !byPage(e));
    const pageEntries = pageOnly(x) ? x.entries : x.entries.filter(byPage);
    const open = view.open.has(site.name) || (q !== "" && entries.length > 0);
    const group = el("details", "site" + (site.blocked || site.alerts.length ? " refused" : ""));
    group.open = open;
    group.addEventListener("toggle", () => { if (group.open) view.open.add(site.name); else view.open.delete(site.name); });
    const head = el("summary", "site-head");
    head.appendChild(siteBadge(site.name));
    const title = el("span", "site-name");
    title.appendChild(el("b", "", site.name));
    title.appendChild(el("span", "muted", site.hosts.length > 1 ? plural(site.hosts.length, "address", "addresses") : (site.hosts[0].host || "")));
    head.appendChild(title);
    const bar = el("span", "bar");
    const ok = el("i", "ok");
    ok.style.width = Math.max(2, Math.round(100 * (site.requests - site.blocked) / Math.max(1, data.requests))) + "%";
    bar.appendChild(ok);
    if (site.blocked) {
      const no = el("i", "no");
      no.style.width = Math.max(2, Math.round(100 * site.blocked / Math.max(1, data.requests))) + "%";
      bar.appendChild(no);
    }
    head.appendChild(bar);
    head.appendChild(el("span", "site-num", plural(site.requests, "request", "requests") + (site.blocked ? ", " + site.blocked + " refused" : "") +
      (site.alerts.length ? ", " + plural(site.alerts.length, "alert", "alerts") : "") + " · " + bytesText(site.bytes)));
    group.appendChild(head);
    // The pictures are lazy, so a closed site does not load them.
    if (site.alerts.length) {
      const shots = el("div", "shots");
      for (const a of site.alerts) {
        const shot = el("figure", "shot");
        const picture = alertPicture(a);
        shot.appendChild(typeof picture === "string" ? el("span", "muted", picture) : picture);
        shot.appendChild(el("figcaption", "muted", [new Date(a.at).toLocaleTimeString(), a.what, pictureDelay(a)].filter(Boolean).join(" · ")));
        shots.appendChild(shot);
      }
      group.appendChild(shots);
    }
    if (entries.length) {
      group.appendChild(entryTable(entries, site.name));
    } else if (!pageEntries.length) {
      group.appendChild(el("p", "hint", refusedOnly ? "No requests were refused among the most recent ones." : "No recent requests are listed for this site."));
    }
    if (pageEntries.length && entries.length) {
      group.appendChild(advanced("Advanced: loaded by pages (" + pageEntries.reduce((n, e) => n + e.count, 0) + ")", "adv:" + site.name, entryTable(pageEntries, site.name + " (pages)")));
    } else if (pageEntries.length) {
      group.appendChild(entryTable(pageEntries, site.name));
    }
    (pageOnly(x) ? loaded : list).appendChild(group);
  }
  if (!shown.length) list.appendChild(el("p", "muted", "No matching sites were found."));
  box.appendChild(list);
  if (loaded.childElementCount) {
    const n = loaded.childElementCount;
    box.appendChild(advanced("Advanced: loaded by pages (" + plural(n, "site", "sites") + ")", "adv:*", loaded));
  }

  const notes = [];
  if (data.hidden) notes.push(plural(data.hidden, "background request", "background requests") + " (files a page loads, tunnels, browser traffic) are not listed.");
  const listed = data.entries.reduce((sum, e) => sum + e.count, 0);
  if (data.requests > listed) notes.push("Only the newest " + listed + " requests are listed; the totals count all of them.");
  if (notes.length) box.appendChild(el("p", "hint", notes.join(" ")));
  return box;
}

// Commands to a stick for admins and owners, and what became of each command sent. The text typed
// and the step the person is at are kept here, because the list is drawn again at every refresh.
const commandLists = new Map();
const commandDrafts = new Map();
const ACTION_NAMES = { set_allowed_sites: "Allowed sites", replace_allowed_sites: "Firewall", reset_allowed_sites: "Firewall reset", message: "Message", lock_screen: "Lock", unlock_screen: "Unlock", screenshot: "Screenshot", self_test: "Self-test", note: "Note", shutdown: "Shutdown", start_recording: "Start recording", stop_recording: "Stop recording" };

function commandPath(stick) {
  return "/api/v1/orgs/" + encodeURIComponent(org) + "/sticks/" + encodeURIComponent(stick.stick_id) + "/commands";
}

function draftOf(stick) {
  let draft = commandDrafts.get(stick.stick_id);
  if (!draft) {
    draft = { action: null, text: "", busy: false, note: "", bad: false, archiving: false, minutes: "10", reason: "" };
    commandDrafts.set(stick.stick_id, draft);
  }
  return draft;
}

async function fetchCommands(stick) {
  const before = commandLists.get(stick.stick_id);
  commandLists.set(stick.stick_id, { at: Date.now(), data: before ? before.data : null, failed: false });
  let data = before ? before.data : null;
  let failed = false;
  try {
    const response = await fetch(commandPath(stick), { cache: "no-store" });
    if (!response.ok) throw new Error("HTTP " + response.status);
    data = await response.json();
  } catch (error) {
    failed = true;
  }
  commandLists.set(stick.stick_id, { at: Date.now(), data, failed });
  render();
}

async function sendCommand(stick, draft, type = draft.action) {
  draft.busy = true;
  render();
  const action = type === "message" ? { type, text: draft.text.trim() } : { type };
  // A pause is approved by the Hub, so it has its own path and not the command one.
  const pausePath = "/api/v1/orgs/" + encodeURIComponent(org) + "/sticks/" + encodeURIComponent(stick.stick_id) + "/pause";
  const minutes = Number(draft.minutes);
  if (type === "pause" && !(Number.isInteger(minutes) && minutes >= 1 && minutes <= 120)) {
    draft.busy = false;
    draft.note = "Enter 1 to 120 minutes.";
    draft.bad = true;
    render();
    return;
  }
  const result = type === "pause" ? await call("POST", pausePath, { minutes, reason: draft.reason.trim() || null })
    : type === "end_pause" ? await call("DELETE", pausePath)
    : await call("POST", commandPath(stick), { action });
  draft.busy = false;
  if (result.ok) {
    if (type === draft.action) draft.action = null;
    if (type === "message") draft.text = "";
    draft.note = (type === "pause" || type === "end_pause")
      ? (result.data?.not_sent ? "Approved, but the stick was not told: " + result.data.not_sent : (type === "pause" ? "Paused. " : "Pause ended. ") + "The stick will receive it with its next heartbeat.")
      : "The command has been sent. The stick will receive it with its next heartbeat." +
      (action.type === "screenshot" ? " The picture is listed under Commands once it has arrived." : "");
    draft.bad = false;
    commandLists.delete(stick.stick_id);
  } else {
    draft.note = (result.data && result.data.error) || "The command could not be sent (HTTP " + result.status + ").";
    draft.bad = true;
  }
  // The panel is rebuilt on every draw, so the result is spoken from a region that stays in the page.
  const status = document.getElementById("cmd-status");
  status.textContent = "";
  status.textContent = teamName(stick) + " machine " + (stick.machine_number ?? "?") + ": " + draft.note;
  render();
}

function commandText(command) {
  const action = command.action || {};
  if (action.type === "message") return "Message: " + action.text;
  if (action.type === "set_allowed_sites") return action.sites.length ? "Allowed sites: " + action.sites.join(", ") : "Allowed sites: none";
  if (action.type === "replace_allowed_sites") return action.sites.length ? "Firewall: only " + action.sites.join(", ") : "Firewall: every site blocked";
  if (action.type === "reset_allowed_sites") return "Firewall: back to the profile list";
  return ACTION_NAMES[action.type] || String(action.type);
}

function commandState(command) {
  if (command.action?.type === "unlock_screen" && command.state === "expired") {
    return command.delivered_at ? "expired without acknowledgement" : "expired before delivery";
  }
  return command.refusal ? command.state + " (" + command.refusal.replaceAll("_", " ") + ")" : command.state;
}

// A button of the details panel. The key lets the refresh give the focus back to it.
function act(label, key, onClick, className) {
  const button = el("button", className || "btn sm", label);
  button.type = "button";
  button.dataset.key = "act:" + key;
  button.addEventListener("click", onClick);
  return button;
}

// Actions on one stick. Commands need the stick online; the reason is said, not only shown by a grey button.
// The recording action to leave out: Start while the recorder runs, Stop while its mode is off. "waiting" is
// both a stopped recorder and one waiting for its start time, so both actions show then.
const recordingToggleHidden = (stick) => ({ recording: "start_recording", "low disk": "start_recording", off: "stop_recording" })[stick.last?.recorder] || null;

function alertPicture(a) {
  if (!a.recording_id) return a.screenshot ? "Picture is still uploading" : "No picture";
  const img = el("img", "thumb");
  img.src = "/api/v1/orgs/" + encodeURIComponent(org) + "/recordings/" + encodeURIComponent(a.recording_id) + "/view";
  img.alt = "Screen when " + a.what + " was flagged";
  img.loading = "lazy";
  return img;
}

// How far the picture is from the moment of the alert, from sticks that say when it was taken.
function pictureDelay(a) {
  const s = Math.round((Date.parse(a.screenshot_at) - Date.parse(a.at)) / 1000);
  if (!a.recording_id || Number.isNaN(s)) return "";
  return s === 0 ? "picture at that moment" : "picture " + Math.abs(s) + " s " + (s < 0 ? "before" : "after");
}

// Something odd the firewall caught, with the picture the stick took then. Stop recording sits beside it.
function networkAlerts(stick) {
  const box = el("div", "stack");
  const alerts = stick.network_alerts || [];
  if (!alerts.length) return box;
  if (stick.network_requests) {
    // With traffic reported, the pictures sit inside each flagged site of the overview below.
    box.appendChild(el("p", "hint", plural(alerts.length, "network alert", "network alerts") + ": open a flagged site below to see the pictures."));
  } else {
    box.appendChild(el("h3", "", "Network alerts"));
    box.appendChild(proofTable(["Time", "Host", "Picture"],
      alerts.map((a) => [[[new Date(a.at).toLocaleString(), pictureDelay(a)].filter(Boolean).join(" · "), a.what, alertPicture(a)], "refused"])));
  }
  if (isAdmin() && stick.last?.recording_control === true && stick.last.recorder !== "off") {
    const draft = draftOf(stick);
    const stop = act("Stop recording", "alert-stop", () => void sendCommand(stick, draft, "stop_recording"));
    stop.disabled = draft.busy || !stick.online;
    box.appendChild(stop);
  }
  return box;
}

// Read only: the Hub shows what the stick reports about its networks and Bluetooth, and changes none of it.
const BT_SERVICES = {
  "1101": "Serial Port", "1105": "OBEX Object Push", "110b": "Audio Sink", "1115": "PAN (PANU)", "1116": "PAN (NAP)",
  "1124": "HID", "1812": "HID over GATT", "180f": "Battery",
};
const btService = (uuid) => {
  const short = /^0000([0-9a-f]{4})-0000-1000-8000-00805f9b34fb$/i.exec(uuid);
  const name = short && BT_SERVICES[short[1].toLowerCase()];
  return name ? name + " (" + uuid + ")" : uuid;
};
const openDevice = new Map();

function factList(pairs) {
  const list = el("dl", "facts");
  for (const [name, value] of pairs) {
    if (value === undefined || value === null || value === "" || (Array.isArray(value) && !value.length)) continue;
    const pair = el("div");
    pair.appendChild(el("dt", "", name));
    pair.appendChild(el("dd", "", Array.isArray(value) ? value.join(", ") : String(value)));
    list.appendChild(pair);
  }
  return list;
}

function networkSection(stick) {
  const box = el("div", "stack");
  box.appendChild(el("h3", "", "Network"));
  const c = stick.last?.connectivity;
  if (!c) {
    box.appendChild(el("p", "muted", "not reported"));
    return box;
  }
  if (!(c.networks || []).length) box.appendChild(el("p", "muted", "offline / no network"));
  for (const n of c.networks || []) {
    box.appendChild(factList([
      ["Kind", n.kind], ["Name", n.name], ["Signal", n.signal_percent === undefined ? "" : n.signal_percent + "%"],
      ["Security", n.security],
    ]));
    const more = factList([
      ["Interface", n.interface], ["BSSID", n.bssid], ["Frequency", n.frequency_mhz === undefined ? "" : n.frequency_mhz + " MHz"],
      ["Addresses", n.addresses], ["Gateway", n.gateway], ["DNS", n.dns],
    ]);
    if (more.childElementCount) {
      const adv = el("details", "dev-group");
      const sum = el("summary", "dev-group-summary", "Advanced");
      sum.dataset.key = "net-adv:" + (n.interface || n.name || "");
      adv.appendChild(sum);
      adv.appendChild(more);
      box.appendChild(adv);
    }
  }
  if (c.bluetooth_blocked !== undefined) box.appendChild(el("p", "", "Bluetooth is " + (c.bluetooth_blocked ? "switched off" : "on")));
  for (const name of c.local_overrides || []) box.appendChild(el("p", "hint", "Changed on the stick by the admin: " + name));
  return box;
}

function deviceDetails(stick, d) {
  const box = el("div", "stack");
  box.appendChild(el("h4", "", "Identity"));
  box.appendChild(factList([
    ["Address", d.address], ["Name", d.name], ["Kind", d.kind], ["Paired", d.paired ? "yes" : "no"],
    ["Connected", d.connected ? "yes" : "no"], ["Connected since", d.connected_since && new Date(d.connected_since).toLocaleString()],
  ]));
  box.appendChild(el("h4", "", "Traffic"));
  box.appendChild(factList([
    ["Channels", d.channels], ["Bytes sent", bytesText(d.bytes_sent || 0)], ["Bytes received", bytesText(d.bytes_received || 0)],
  ]));
  const mine = (stick.bluetooth_alerts || []).filter((a) => a.what.includes(d.address));
  if (mine.length) box.appendChild(bluetoothAlertTable(mine, "device:" + d.address));
  box.appendChild(el("h4", "", "Signal and services"));
  box.appendChild(factList([["rssi_dbm", d.rssi_dbm]]));
  if ((d.services || []).length) box.appendChild(factList(d.services.map((u) => ["Service", btService(u)])));
  return box;
}

// Each list needs its own key: paged() keeps the page number per key, so a shared key made one Next move both tables.
function bluetoothAlertTable(alerts, id) {
  return proofTable(["Time", "Alert", "Picture"], alerts.map((a) => [[new Date(a.at).toLocaleString(), a.what, alertPicture(a)]]), "bt:" + id);
}

function bluetoothSection(stick) {
  const box = el("div", "stack");
  const c = stick.last?.connectivity;
  const devices = c?.bluetooth || [];
  const alerts = stick.bluetooth_alerts || [];
  if (!devices.length && !alerts.length) return box;
  if (devices.length) {
    box.appendChild(el("h3", "", "Bluetooth devices"));
    box.appendChild(proofTable(["Device", "Kind", "State", "Signal", "Sent"], devices.map((d) => [[
      act(d.name || d.address, "bt:" + d.address, () => {
        openDevice.set(stick.stick_id, openDevice.get(stick.stick_id) === d.address ? null : d.address);
        render();
      }, "btn sm link"),
      d.kind || "—", d.connected ? "connected" : d.paired ? "paired" : "seen",
      d.rssi_dbm === undefined ? "—" : d.rssi_dbm + " dBm", bytesText(d.bytes_sent || 0),
    ]]), "btdev"));
    const open = devices.find((d) => d.address === openDevice.get(stick.stick_id));
    if (open) box.appendChild(deviceDetails(stick, open));
  }
  if (alerts.length) {
    box.appendChild(el("h4", "", "Bluetooth alerts"));
    box.appendChild(bluetoothAlertTable(alerts, "all"));
  }
  return box;
}

function commandPanel(stick) {
  const box = el("div", "stack");
  const name = teamName(stick) + " " + (stick.machine_number ?? "");
  const admin = myRole === "owner" || myRole === "admin";
  const draft = draftOf(stick);
  if (isArchived(stick)) {
    box.appendChild(el("p", "", "The stick has been archived. The Hub will delete it and all data stored about it on " +
      new Date(stick.delete_after).toLocaleDateString() + "."));
    if (!admin) return box;
    const bar = el("div", "cmd-bar");
    bar.appendChild(act("Restore", "restore", () => changeStick(stick, "POST", "/restore", null, "Stick restored.")));
    bar.appendChild(act("Delete now…", "delete", () => {
      confirmingDelete.add(stick.stick_id);
      render("act:delete-no");
    }, "btn sm danger"));
    box.appendChild(bar);
    if (confirmingDelete.has(stick.stick_id)) {
      const ask = el("div", "cmd-confirm");
      const question = el("p", "bad", "Delete " + name + " and all data stored about it? This cannot be undone from the Hub; copies in database backups and recording storage expire on their own within 14 days.");
      question.id = "delete-question";
      ask.appendChild(question);
      const buttons = el("div", "cmd-bar");
      buttons.appendChild(act("Delete everything", "delete-yes", () => changeStick(stick, "DELETE", "", null, "Stick deleted."), "btn sm danger"));
      buttons.appendChild(act("Cancel", "delete-no", () => { confirmingDelete.delete(stick.stick_id); render("act:delete"); }));
      for (const button of buttons.children) button.setAttribute("aria-describedby", "delete-question");
      ask.appendChild(buttons);
      box.appendChild(ask);
    }
    return box;
  }
  if (!admin) {
    box.appendChild(el("p", "muted", "Only an administrator or owner can perform this action."));
    return box;
  }
  const supportsUnlock = stick.last?.screen_unlock === true;
  if (!supportsUnlock && draft.action === "unlock_screen") draft.action = null;
  const bar = el("div", "cmd-bar");
  const supportsRecording = stick.last?.recording_control === true;
  for (const [action, label] of [["lock_screen", "Lock"], ["unlock_screen", "Unlock"], ["message", "Message"], ["start_recording", "Start recording"], ["stop_recording", "Stop recording"], ["shutdown", "Shut down"]]) {
    if (action === "unlock_screen" && !supportsUnlock) continue;
    if (action.endsWith("_recording") && !supportsRecording) continue;
    // One toggle: it offers the opposite of the state the stick reports.
    if (action === recordingToggleHidden(stick)) continue;
    const button = act(label, action, () => {
      draft.action = action;
      draft.archiving = false;
      draft.note = "";
      render(action === "message" ? "msg" : "act:cancel");
    });
    if (action === "shutdown") button.className += " " + ck("danger");
    button.disabled = draft.busy || !stick.online;
    if (!stick.online) button.setAttribute("aria-describedby", "cmd-off");
    bar.appendChild(button);
  }
  if (stick.last?.screenshot === true) {
    const shot = act("Screenshot", "screenshot", () => { draft.note = ""; void sendCommand(stick, draft, "screenshot"); });
    shot.disabled = draft.busy || !stick.online;
    if (!stick.online) shot.setAttribute("aria-describedby", "cmd-off");
    bar.appendChild(shot);
  }
  // Only a stick that lists the capability; an older agent would discard the whole reply.
  if (stick.last?.capabilities?.includes("self_test")) {
    const test = act("Run self-test", "self_test", () => { draft.note = ""; void sendCommand(stick, draft, "self_test"); });
    test.disabled = draft.busy || !stick.online;
    if (!stick.online) test.setAttribute("aria-describedby", "cmd-off");
    bar.appendChild(test);
  }
  // Only a stick that lists the capability; an older agent would discard the whole reply.
  if (stick.last?.capabilities?.includes("pause")) {
    const paused = !!stick.paused_until;
    const pause = act(paused ? "End pause" : "Pause", paused ? "end_pause" : "pause", paused
      ? () => { draft.note = ""; void sendCommand(stick, draft, "end_pause"); }
      : () => { draft.action = "pause"; draft.archiving = false; draft.note = ""; render("pause-minutes"); });
    pause.disabled = draft.busy;
    bar.appendChild(pause);
  }
  bar.appendChild(act("Archive", "archive", () => { draft.archiving = true; draft.action = null; render("act:archive-no"); }, "btn sm danger"));
  box.appendChild(bar);
  if (!stick.online) {
    box.appendChild(el("p", "hint", isRetired(stick) ? "The key has been retired. You can still archive this stick." : "The stick must be online to receive commands.")).id = "cmd-off";
  }

  if (draft.action) {
    const ask = el("div", "cmd-confirm");
    if (draft.action === "message") {
      const input = el("textarea");
      input.maxLength = 500;
      input.rows = 2;
      input.value = draft.text;
      input.dataset.key = "msg";
      input.setAttribute("aria-label", "Message for " + name);
      input.addEventListener("input", () => {
        draft.text = input.value;
        yes.disabled = draft.busy || !draft.text.trim();
      });
      ask.appendChild(input);
    }
    if (draft.action === "pause") {
      const minutes = el("input");
      minutes.type = "number"; minutes.min = "1"; minutes.max = "120";
      minutes.value = draft.minutes; minutes.dataset.key = "pause-minutes";
      minutes.setAttribute("aria-label", "Minutes of pause for " + name);
      minutes.addEventListener("input", () => { draft.minutes = minutes.value; });
      const reason = el("input");
      reason.type = "text"; reason.maxLength = 200; reason.value = draft.reason; reason.dataset.key = "pause-reason";
      reason.setAttribute("aria-label", "Reason for the pause (shown on the screen)");
      reason.addEventListener("input", () => { draft.reason = reason.value; });
      ask.append(minutes, reason);
    }
    const what = {
      pause: "Pause the contest for ",
      message: "Show this message on ",
      lock_screen: "Lock the screen of ",
      unlock_screen: "Unlock the screen of ",
      shutdown: "Shut down ",
      start_recording: "Start the screen recording of ",
      stop_recording: "Stop the screen recording of ",
    }[draft.action];
    const question = el("p", draft.action === "shutdown" ? "bad" : "", what + name + "?" +
      (draft.action === "shutdown" ? " The contestant will lose any unsaved work." : ""));
    question.id = "cmd-question";
    ask.appendChild(question);
    var yes = act("Confirm", "confirm", () => sendCommand(stick, draft), "btn sm pri");
    yes.disabled = draft.busy || (draft.action === "message" && !draft.text.trim());
    const buttons = el("div", "cmd-bar");
    buttons.appendChild(yes);
    const cancel = act("Cancel", "cancel", () => { const was = draft.action; draft.action = null; render("act:" + was); });
    // The panel is not live, so the focused button carries the question for screen readers.
    for (const button of [yes, cancel]) button.setAttribute("aria-describedby", "cmd-question");
    buttons.appendChild(cancel);
    ask.appendChild(buttons);
    box.appendChild(ask);
  }
  if (draft.archiving) {
    const ask = el("div", "cmd-confirm");
    const question = el("p", "", "Archive " + name + "? It will be deleted, together with its data, when the retention period ends.");
    question.id = "archive-question";
    ask.appendChild(question);
    const buttons = el("div", "cmd-bar");
    for (const days of [7, 30]) {
      buttons.appendChild(act("Archive for " + days + " days", "archive-" + days, () => {
        draft.archiving = false;
        void changeStick(stick, "POST", "/archive", { days }, "Stick archived.");
      }, "btn sm danger"));
    }
    buttons.appendChild(act("Cancel", "archive-no", () => { draft.archiving = false; render("act:archive"); }));
    for (const button of buttons.children) button.setAttribute("aria-describedby", "archive-question");
    ask.appendChild(buttons);
    box.appendChild(ask);
  }
  if (draft.note) {
    box.appendChild(el("p", draft.bad ? "bad" : "hint", draft.note));
  }
  return box;
}

// Notes an organizer wrote about a stick or a contest. They are only added, never changed. A note can also go to the
// stick, which keeps it in its evidence log; that is offered only when the stick lists the capability.
const noteLists = new Map();
const noteDrafts = new Map();

// A target is a stick or a contest: `key` names its cache entries, `path` its notes route.
function stickNotes(stick) {
  return { key: stick.stick_id, path: "/api/v1/orgs/" + encodeURIComponent(org) + "/sticks/" + encodeURIComponent(stick.stick_id) + "/notes", label: teamName(stick), stick };
}

function contestNotes(name) {
  return { key: "contest:" + org + ":" + name, path: "/api/v1/orgs/" + encodeURIComponent(org) + "/contests/" + encodeURIComponent(name) + "/notes", label: "contest " + name, stick: null };
}

async function fetchNotes(target) {
  const before = noteLists.get(target.key);
  noteLists.set(target.key, { at: Date.now(), data: before ? before.data : null, failed: false });
  const result = await call("GET", target.path);
  noteLists.set(target.key, { at: Date.now(), data: result.ok ? result.data : (before ? before.data : null), failed: !result.ok });
  render();
}

async function addNote(target, draft) {
  const stick = target.stick;
  draft.busy = true;
  render();
  const sending = !!stick && draft.send && stick.online && !!stick.last?.capabilities?.includes("evidence");
  const body = { text: draft.text.trim() };
  if (stick) body.send_to_stick = sending;
  const result = await call("POST", target.path, body);
  draft.busy = false;
  if (result.ok) {
    draft.text = "";
    draft.note = sending ? "The note has been saved and sent to the stick." : "The note has been saved.";
    draft.bad = false;
    noteLists.delete(target.key);
    if (stick) commandLists.delete(stick.stick_id);
  } else {
    draft.note = (result.data && result.data.error) || "The note could not be saved (HTTP " + result.status + ").";
    draft.bad = true;
  }
  render();
}

function notesPanel(target) {
  const stick = target.stick;
  const box = el("div", "net");
  box.appendChild(el("h3", "", "Notes"));
  const draft = noteDrafts.get(target.key) || { text: "", send: false, busy: false, note: "", bad: false };
  noteDrafts.set(target.key, draft);
  const input = el("textarea", "ck-input hub-note-input");
  input.maxLength = 500;
  input.rows = 3;
  input.placeholder = "Add a note…";
  input.value = draft.text;
  input.dataset.key = "note-text:" + target.key;
  input.setAttribute("aria-label", "New note about " + target.label);
  const save = act("Add note", "note-add", () => addNote(target, draft), "btn sm pri");
  save.disabled = draft.busy || !draft.text.trim();
  input.addEventListener("input", () => {
    draft.text = input.value;
    save.disabled = draft.busy || !draft.text.trim();
  });
  box.appendChild(input);
  const bar = el("div", "cmd-bar");
  bar.appendChild(save);
  if (stick?.last?.capabilities?.includes("evidence")) {
    const label = el("label", "check", " Also send to the stick");
    const check = el("input");
    check.type = "checkbox";
    check.checked = draft.send;
    check.disabled = !stick.online;
    check.addEventListener("change", () => { draft.send = check.checked; });
    label.prepend(check);
    bar.appendChild(label);
  }
  box.appendChild(bar);
  if (draft.note) box.appendChild(el("p", draft.bad ? "bad" : "hint", draft.note));
  const cached = noteLists.get(target.key);
  if (!cached || Date.now() - cached.at > 30000) void fetchNotes(target);
  if (!cached || !cached.data) {
    box.appendChild(cached && cached.failed ? el("p", "muted", "The notes could not be loaded. Please try again.") : skeleton());
  } else if (!cached.data.length) {
    box.appendChild(el("p", "muted", "No notes."));
  } else {
    box.appendChild(table(["Time", "Note", "By"], cached.data.map((n) => [[new Date(n.at).toLocaleString(), n.text + (n.command_id ? " (sent to the stick)" : ""), n.author], ""])));
  }
  return box;
}

// The evidence logs of a stick, decrypted by the Hub. Each fetch is a look in the activity log, so it
// is made once when the tab opens and again only on "Reload".
const evidenceLists = new Map();
const evidenceTimelines = new Map();

const TIMELINE_LABELS = {
  alert: "Firewall alert",
  submission: "Suspect submission",
  restart: "Restart",
  offline: "Offline",
  device: "Device",
  account: "Account",
  pc: "PC",
  network: "Network",
  command: "Command",
  note: "Note",
};

async function fetchEvidence(stick) {
  const session = sessionEnds;
  const mine = { data: null, failed: false };
  evidenceLists.set(stick.stick_id, mine);
  let result = { ok: false };
  try {
    result = await call("GET", "/api/v1/orgs/" + encodeURIComponent(org) + "/sticks/" + encodeURIComponent(stick.stick_id) + "/evidence");
  } catch {
    // a network failure shows as "could not be loaded"; Reload tries again
  }
  // Only the latest request for this stick may write, and not after the session ended.
  if (session !== sessionEnds || evidenceLists.get(stick.stick_id) !== mine) return;
  evidenceLists.set(stick.stick_id, { data: result.ok ? result.data : null, failed: !result.ok });
  render();
}

async function fetchEvidenceTimeline(stick) {
  const session = sessionEnds;
  const mine = { data: null, failed: false };
  evidenceTimelines.set(stick.stick_id, mine);
  let result = { ok: false };
  try {
    result = await call("GET", "/api/v1/orgs/" + encodeURIComponent(org) + "/sticks/" + encodeURIComponent(stick.stick_id) + "/evidence/timeline");
  } catch {
    // a network failure shows as "could not be loaded"; Reload tries again
  }
  if (session !== sessionEnds || evidenceTimelines.get(stick.stick_id) !== mine) return;
  evidenceTimelines.set(stick.stick_id, { data: result.ok ? result.data : null, failed: !result.ok });
  render();
}

// Newest first; neighbours with the same kind, level and text (and no picture) become one row with a count.
function groupTimeline(items) {
  const rows = [];
  for (const item of [...items].sort((x, y) => new Date(y.at) - new Date(x.at))) {
    const last = rows[rows.length - 1];
    if (last && !item.picture && !last.item.picture && last.item.kind === item.kind && last.item.level === item.level && last.item.summary === item.summary && last.item.detail === item.detail) {
      last.times.push(item.at);
    } else {
      rows.push({ item, times: [item.at] });
    }
  }
  return rows;
}

// Rows the owner opened stay open when the page redraws; a row is named by its newest time and text.
const evidenceOpen = new Set();

function evidenceRow({ item, times }) {
  const level = item.level === "bad" ? " refused" : item.level === "warn" ? " unconfirmed" : "";
  const head = [
    Object.assign(el("span", "ev-time muted", new Date(item.at).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })), { title: new Date(item.at).toLocaleString() }),
    el("span", "pill " + (item.level === "bad" ? "off" : item.level === "warn" ? "warn" : "new"), TIMELINE_LABELS[item.kind] || item.kind),
    el("span", "ev-text", item.summary.replace(/^Firewall alert: /, "") + (times.length > 1 ? "  x" + times.length : "")),
  ];
  const more = times.length > 1 || item.detail || item.picture;
  if (!more) {
    const row = el("div", "ev-row" + level);
    row.append(...head);
    return row;
  }
  const row = el("details", "ev-row" + level);
  const key = selected + "|" + item.at + "|" + item.kind + "|" + item.summary;
  row.open = evidenceOpen.has(key);
  row.addEventListener("toggle", () => { if (row.open) evidenceOpen.add(key); else evidenceOpen.delete(key); });
  const summary = el("summary", "ev-head");
  summary.dataset.key = "ev:" + key;
  summary.append(...head);
  row.appendChild(summary);
  const cell = el("div", "ev-cell");
  if (item.detail) cell.appendChild(el("div", "hint", item.detail));
  if (times.length > 1) cell.appendChild(el("div", "hint", times.map((t) => new Date(t).toLocaleTimeString()).join(" · ")));
  if (item.picture) {
    const img = el("img", "thumb");
    img.src = recordingUrl(item.picture);
    img.alt = "Screen capture for " + item.summary;
    img.loading = "lazy";
    const anchor = el("a", "ev-pic");
    anchor.href = recordingUrl(item.picture);
    anchor.target = "_blank";
    anchor.rel = "noopener";
    anchor.appendChild(img);
    cell.appendChild(anchor);
  }
  row.appendChild(cell);
  return row;
}

// One pill for the stick's own log: complete, damaged, or not received.
function logStatusPill(stick, cached) {
  if (!cached || (!cached.data && !cached.failed)) return el("span", "pill new", "Log loading");
  if (cached.failed) return el("span", "pill off", "Log not loaded");
  if (!cached.data.length) {
    const noKey = stick.last && Array.isArray(stick.last.capabilities) && !stick.last.capabilities.includes("evidence");
    const pill = el("span", "pill new", "Log not received yet");
    if (noKey) pill.title = "This stick has no data recipient key, so it keeps no encrypted log.";
    return pill;
  }
  const bad = cached.data.find((log) => !log.chain_ok);
  if (!bad) return el("span", "pill on", "Log complete");
  const pill = el("span", "pill off", "Log damaged");
  pill.title = bad.problem || "";
  return pill;
}

function evidencePanel(stick) {
  const box = el("div", "net");
  const cached = evidenceLists.get(stick.stick_id);
  const timeline = evidenceTimelines.get(stick.stick_id);
  if (!cached) void fetchEvidence(stick);
  if (!timeline) void fetchEvidenceTimeline(stick);
  const bar = el("div", "row");
  bar.appendChild(logStatusPill(stick, cached));
  const reload = act("Reload", "evidence-reload", () => {
    evidenceLists.delete(stick.stick_id);
    evidenceTimelines.delete(stick.stick_id);
    render();
  }, "btn sm");
  reload.title = "Each look at this tab is written to the activity log.";
  bar.appendChild(reload);
  box.appendChild(bar);

  if (!timeline || (!timeline.data && !timeline.failed)) {
    box.appendChild(skeleton());
  } else if (timeline.failed) {
    box.appendChild(el("p", "bad", "The timeline could not be loaded. Please try again."));
  } else if (!timeline.data.length) {
    box.appendChild(el("p", "muted", "No notable events yet."));
  } else {
    const list = el("div", "ev-list");
    for (const row of groupTimeline(timeline.data)) list.appendChild(evidenceRow(row));
    box.appendChild(list);
  }

  // The stick's own lines, for a dispute: the timeline above is made from them.
  if (cached && cached.data && cached.data.length) {
    const raw = el("details", "ev-raw");
    const rawSum = el("summary", "muted", "Raw log lines");
    rawSum.dataset.key = "ev-raw";
    raw.appendChild(rawSum);
    for (const log of cached.data) {
      raw.appendChild(el("h4", "", log.file));
      if (!log.chain_ok) raw.appendChild(el("p", "bad", log.problem));
      if (log.items.length) raw.appendChild(table(["Time", "Kind", "Item"], log.items.map((i) => [[String(i.at), i.kind, JSON.stringify(i.item)], ""]), log.file));
    }
    box.appendChild(raw);
  }
  return box;
}

// What was sent to this stick, and what became of it.
function commandHistory(stick) {
  const box = el("div", "net");
  const cached = commandLists.get(stick.stick_id);
  const open = cached && cached.data && cached.data.some((c) => c.state === "queued" || c.state === "delivered");
  if (!cached || Date.now() - cached.at > (open ? 4000 : 30000)) void fetchCommands(stick);
  if (!cached || !cached.data) {
    box.appendChild(cached && cached.failed ? el("p", "muted", "The commands could not be loaded. Please try again.") : skeleton());
    return box;
  }
  if (!cached.data.length) {
    box.appendChild(el("p", "muted", "No commands have been sent."));
    return box;
  }
  box.appendChild(proofTable(["Time", "Command", "By", "State"],
    cached.data.map((c) => [[
      new Date(c.created_at).toLocaleTimeString(),
      commandText(c),
      c.sent_by,
      c.action?.type === "screenshot" && c.state === "done" ? link("View picture", "/api/v1/orgs/" + encodeURIComponent(org) + "/commands/" + encodeURIComponent(c.id) + "/screenshot") : commandState(c),
    ], c.state === "refused" || c.state === "failed" ? "refused" : ""]), "commands"));
  return box;
}

// Recordings a stick uploaded: a list with a Watch link for each finished file. The link goes to the
// Hub, which sends a member of the organization on to a read-only link that works for a couple of
// hours; the file opens in its own tab.
const recordingLists = new Map();

async function fetchRecordings(stick) {
  const session = sessionEnds;
  const before = recordingLists.get(stick.stick_id);
  recordingLists.set(stick.stick_id, { at: Date.now(), data: before ? before.data : null, failed: false });
  let data = before ? before.data : null;
  let failed = false;
  try {
    const response = await fetch("/api/v1/orgs/" + encodeURIComponent(org) + "/sticks/" + encodeURIComponent(stick.stick_id) + "/recordings", { cache: "no-store" });
    if (!response.ok) throw new Error("HTTP " + response.status);
    data = await response.json();
  } catch (error) {
    failed = true;
  }
  // Signed out while it was on its way: the list is not for whoever is next.
  if (session !== sessionEnds) return;
  recordingLists.set(stick.stick_id, { at: Date.now(), data, failed });
  render();
}

const recordingUrl = (id) => "/api/v1/orgs/" + encodeURIComponent(org) + "/recordings/" + encodeURIComponent(id) + "/view";

const mediaDialog = document.getElementById("media-dialog");
// A click on the backdrop closes a dialog; one on its padding, or a drag that starts inside it, does not.
function closeOnBackdrop(dialog, close = () => dialog.close()) {
  const outside = (e) => { const b = dialog.getBoundingClientRect(); return e.clientX < b.left || e.clientX > b.right || e.clientY < b.top || e.clientY > b.bottom; };
  let pressed = false;
  dialog.addEventListener("mousedown", (e) => { pressed = e.target === dialog && outside(e); });
  dialog.addEventListener("click", (e) => { if (pressed && e.target === dialog && outside(e)) close(); pressed = false; });
}
// Every dialog but the stick and messages panels (their own motion) fades out before it closes; Escape and the backdrop go the same way.
// The timer is for a hidden tab, where no animation event comes.
const OWN_MOTION = new Set(["detail-dialog", "mp-dialog"]);
const closeDialogNow = HTMLDialogElement.prototype.close;
HTMLDialogElement.prototype.close = function (value) {
  if (!this.open || OWN_MOTION.has(this.id) || this.classList.contains("is-closing") || !matchMedia("(prefers-reduced-motion: no-preference)").matches) return closeDialogNow.call(this, value);
  this.classList.add("is-closing");
  const done = () => {
    this.removeEventListener("animationend", ended);
    if (!this.classList.contains("is-closing")) return;
    this.classList.remove("is-closing");
    closeDialogNow.call(this, value);
  };
  const ended = (event) => { if (event.target === this && event.animationName === "k-dialog-out") done(); };
  this.addEventListener("animationend", ended);
  setTimeout(done, 300);
};
document.addEventListener("cancel", (event) => {
  if (!(event.target instanceof HTMLDialogElement) || OWN_MOTION.has(event.target.id)) return;
  event.preventDefault();
  event.target.close();
}, true);
// ---- The pop-up kit: every dialog has the same header (title left, one X), body and footer (Cancel left of the primary),
// in one of three widths. Native <dialog>: Tab stays inside, Escape closes and focus goes back to the opener.
const KIT_WIDTH = { small: 420, medium: 560, large: 760 };
let kitCount = 0;

function kitButton(label, className, onClick, type = "button") {
  const button = el("button", className, label);
  button.type = type;
  if (onClick) button.addEventListener("click", onClick);
  return button;
}

function kitHead(title, close, sub) {
  const head = el("div", "kit-head");
  const text = el("div", "kit-title");
  text.appendChild(el("h2", "ck-h2", title));
  if (sub) text.appendChild(el("span", "hub-sub", sub));
  const x = iconButton("Close", "i-x");
  x.addEventListener("click", close);
  head.append(text, x);
  return head;
}

// `foot` holds the buttons, Cancel first and the primary last; `sticky` keeps a click on the scrim from closing a form or a
// destructive step; `focus` is the node that gets focus, else the first field, else the primary.
function openKit({ title, sub, size = "medium", body = [], foot = [], onClose, onSubmit, sticky = false, focus = null }) {
  const dialog = el("dialog", "ck-dialog");
  dialog.style.setProperty("--ck-dialog-w", KIT_WIDTH[size] + "px");
  const shell = el(onSubmit ? "form" : "div", "kit-shell");
  const head = kitHead(title, () => dialog.close(), sub);
  const titleId = "kit-title-" + ++kitCount;
  head.querySelector("h2").id = titleId;
  dialog.setAttribute("aria-labelledby", titleId);
  const main = el("div", "ck-dialog-body ck-stack");
  main.append(...body);
  const bottom = el("div", "ck-dialog-foot");
  bottom.append(...foot);
  shell.append(head, main);
  if (foot.length) shell.appendChild(bottom);
  if (onSubmit) shell.addEventListener("submit", (event) => { event.preventDefault(); onSubmit(event); });
  dialog.appendChild(shell);
  if (!sticky) closeOnBackdrop(dialog);
  dialog.addEventListener("close", () => { dialog.remove(); if (onClose) onClose(); }, { once: true });
  document.body.appendChild(dialog);
  dialog.showModal();
  const first = focus || main.querySelector("[autofocus], input:not([type=hidden]):not([type=checkbox]), textarea, select") || bottom.querySelector(".ck-btn--primary") || bottom.querySelector("button");
  if (first) first.focus();
  return { dialog, main, foot: bottom, close: () => dialog.close() };
}

// A yes or no. Destructive: the danger button names what is lost and Cancel has the focus.
function askConfirm({ title, text, ok, danger = false }) {
  return new Promise((resolve) => {
    let answer = false;
    const cancel = kitButton("Cancel", "btn", () => ui.close());
    const yes = kitButton(ok, danger ? "btn danger" : "btn pri", () => { answer = true; ui.close(); });
    const ui = openKit({ title, size: "small", body: [el("p", "", text)], foot: [cancel, yes], sticky: danger, focus: danger ? cancel : yes, onClose: () => resolve(answer) });
  });
}

// Fields in a small dialog, instead of window.prompt. Resolves with the typed values, or null when cancelled.
// Each field: { label, type, hint, autocomplete, inputMode, maxLength }.
function askFields({ title, intro, extra = [], fields, ok }) {
  return new Promise((resolve) => {
    let answer = null;
    const inputs = fields.map((f) => {
      const input = el("input", "input");
      input.type = f.type || "text";
      if (f.autocomplete) input.autocomplete = f.autocomplete;
      if (f.inputMode) input.inputMode = f.inputMode;
      if (f.maxLength) input.maxLength = f.maxLength;
      input.required = true;
      return input;
    });
    const body = [...(intro ? [el("p", "ck-muted", intro)] : []), ...extra,
      ...fields.map((f, i) => { const box = labelled(f.label, inputs[i]); if (f.hint) box.appendChild(el("span", "ck-hint", f.hint)); return box; })];
    const cancel = kitButton("Cancel", "btn", () => ui.close());
    const ui = openKit({
      title, size: "small", body, sticky: true,
      foot: [cancel, kitButton(ok, "btn pri", null, "submit")],
      onSubmit: () => { answer = inputs.map((input) => input.value); ui.close(); },
      onClose: () => resolve(answer),
    });
  });
}
// ---- A right-hand panel (420 px) for details that belong to a page: it is opened by a click, and its classes are cleared when the
// animation ends, so the redraw every few seconds never replays them. Header as in the kit: title and pills left, one X.
const spDialog = document.getElementById("sp-dialog");
let spOpener = null;

function closeSide() {
  if (!spDialog.open || spDialog.classList.contains("is-leaving")) return;
  const finish = () => { spDialog.classList.remove("is-leaving"); if (spDialog.open) spDialog.close(); };
  if (!slowMotion()) return finish();
  spDialog.classList.add("is-leaving");
  // animationend ends it; the timer is for a hidden tab, where no animation event comes.
  setTimeout(finish, 400);
}
spDialog.addEventListener("animationend", (event) => {
  if (event.target !== spDialog || event.pseudoElement) return;
  if (event.animationName === "detail-out") { spDialog.classList.remove("is-leaving"); if (spDialog.open) spDialog.close(); } else spDialog.classList.remove("is-entering");
});
spDialog.addEventListener("close", () => {
  spDialog.classList.remove("is-entering", "is-leaving");
  document.getElementById("sp").replaceChildren();
  if (spOpener && spOpener.isConnected) spOpener.focus({ preventScroll: true });
  spOpener = null;
});
spDialog.addEventListener("cancel", (event) => { event.preventDefault(); closeSide(); });
closeOnBackdrop(spDialog, closeSide);

// `title` may be a node (a name with its pill); `foot` holds the primary action, when there is one.
function openSide({ title, sub, body, foot }) {
  const box = document.getElementById("sp");
  const head = el("div", "kit-head");
  const text = el("div", "kit-title");
  const line = el("div", "row");
  line.appendChild(title instanceof Node ? title : el("h2", "ck-h2", title));
  text.appendChild(line);
  if (sub) text.appendChild(el("span", "hub-sub", sub));
  const x = iconButton("Close", "i-x");
  x.addEventListener("click", closeSide);
  head.append(text, x);
  const main = el("div", "sp-body ck-stack");
  main.append(...body);
  box.replaceChildren(head, main, ...(foot && foot.length ? [(() => { const bar = el("div", "ck-dialog-foot"); bar.append(...foot); return bar; })()] : []));
  if (!spDialog.open) {
    spOpener = document.activeElement;
    if (slowMotion()) spDialog.classList.add("is-entering");
    spDialog.showModal();
  }
  x.focus();
}

// Copies text without ever putting it in the page: the label tells which value it is.
function copyButton(label, text) {
  const button = iconButton(label, "i-copy");
  button.addEventListener("click", () => { void navigator.clipboard?.writeText(text); });
  return button;
}
document.getElementById("media-close").addEventListener("click", () => mediaDialog.close());
document.getElementById("media-done").addEventListener("click", () => mediaDialog.close());
closeOnBackdrop(mediaDialog);
// Closing stops the video: the player is thrown away with the pop-up's content.
mediaDialog.addEventListener("close", () => document.getElementById("media-box").replaceChildren());
function showMedia(recording, address) {
  const media = recording.kind === "video" ? el("video", "media") : el("img", "media");
  media.src = address;
  if (recording.kind === "video") { media.controls = true; media.autoplay = true; } else media.alt = recording.file;
  document.getElementById("media-title").textContent = recording.file;
  document.getElementById("media-box").replaceChildren(media);
  mediaDialog.showModal();
}

// How one stick's recordings are shown: which ones, how far back, in what order and how many.
const recordingViews = new Map();
const RECORDING_STEP = 60;
// A redraw reuses each picture's element: a new one would ask the Hub for the file again.
const thumbs = new Map();

function thumbOf(recording) {
  if (!thumbs.has(recording.id)) {
    const picture = el("img");
    picture.src = recordingUrl(recording.id);
    picture.alt = "";
    picture.loading = "lazy";
    // One that failed to load is asked for again at a later draw, not kept broken.
    picture.addEventListener("error", () => thumbs.delete(recording.id));
    thumbs.set(recording.id, picture);
  }
  return thumbs.get(recording.id);
}

const recordedAt = (r) => Date.parse(r.started_at || r.created_at);

function recordingCard(r, flagged) {
  const video = r.kind === "video";
  const time = new Date(recordedAt(r)).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", second: "2-digit" });
  const what = (video ? "video" : "screenshot") + " of " + time;
  const card = el("li", "rec-card" + (flagged ? " flagged" : ""));
  const opens = (node) => node.addEventListener("click", (event) => {
    // A click with a modifier key still opens the file in its own tab.
    if (event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey) return;
    event.preventDefault();
    showMedia(r, recordingUrl(r.id));
  });
  const face = r.complete ? link("", recordingUrl(r.id)) : el("span");
  face.className = "rec-face";
  if (r.complete && !video) face.appendChild(thumbOf(r));
  else face.textContent = !r.complete ? "Uploading " + r.chunks_received + " of " + r.chunks_total : "▶ Video";
  const top = el("div", "rec-line");
  top.append(el("b", "", time), el("span", "rec-sub", [r.duration_s ? span(r.duration_s) : "", bytesText(r.size)].filter(Boolean).join(" · ")));
  const body = el("div", "rec-body");
  const [words, tone] = flagged ? ["Taken at a blocked site", "off"] : video ? ["Video", "info"] : ["Screenshot", "new"];
  const kind = el("span", "pill " + tone, words);
  body.append(top, kind, el("span", "rec-sub", r.expires_at ? "Kept until " + new Date(r.expires_at).toLocaleDateString() : ""));
  if (r.complete) {
    face.setAttribute("aria-label", "View " + what);
    face.dataset.key = "rec-face:" + r.id;
    opens(face);
    const view = link("View", recordingUrl(r.id));
    view.dataset.key = "rec-view:" + r.id;
    view.setAttribute("aria-label", "View " + what);
    opens(view);
    // Saved by the browser, not opened in a tab: the Hub sends it with a download name.
    const save = link("Save", recordingUrl(r.id) + "?download=1");
    save.removeAttribute("target");
    save.download = r.file;
    save.dataset.key = "rec-save:" + r.id;
    save.setAttribute("aria-label", "Save " + what);
    const bar = el("div", "cmd-bar");
    view.className = save.className = ck("btn sm");
    bar.append(view, save);
    body.appendChild(bar);
  }
  card.append(face, body);
  return card;
}

// Recordings as a grid of pictures, newest first, in groups of one hour.
function recordingPanel(stick) {
  const box = el("div", "net");
  const cached = recordingLists.get(stick.stick_id);
  if (!cached || Date.now() - cached.at > 30000) void fetchRecordings(stick);
  if (!cached || !cached.data) {
    box.appendChild(cached && cached.failed ? el("p", "muted", "The recordings could not be loaded. Please try again.") : skeleton());
    return box;
  }
  if (!cached.data.length) {
    box.appendChild(el("p", "muted", "No recordings are available."));
    return box;
  }
  if (!recordingViews.has(stick.stick_id)) recordingViews.set(stick.stick_id, { show: "all", hour: false, oldest: false, rows: RECORDING_STEP });
  const view = recordingViews.get(stick.stick_id);
  // The Hub marks the pictures taken at an alert, also at alerts too old for the stick's list.
  const flagged = new Set(cached.data.filter((r) => r.flagged).map((r) => r.id));
  const kinds = {
    all: ["All", () => true], videos: ["Videos", (r) => r.kind === "video"],
    pictures: ["Screenshots", (r) => r.kind !== "video"], flagged: ["Flagged", (r) => flagged.has(r.id)],
  };
  const recent = cached.data.filter((r) => !view.hour || Date.now() - recordedAt(r) < 3600000);
  const chip = (label, key, on, pick) => {
    const button = act(label, "rec:" + key, () => { pick(); view.rows = RECORDING_STEP; render(); }, on ? "btn sm pri" : "btn sm");
    button.setAttribute("aria-pressed", String(on));
    return button;
  };
  const filters = el("div", "cmd-bar");
  for (const [id, [label, wanted]] of Object.entries(kinds)) {
    filters.appendChild(chip(label + " · " + recent.filter(wanted).length, id, view.show === id, () => { view.show = id; }));
  }
  const when = el("div", "cmd-bar");
  when.append(chip("Last hour", "hour", view.hour, () => { view.hour = true; }), chip("All time", "ever", !view.hour, () => { view.hour = false; }),
    act(view.oldest ? "Oldest first" : "Newest first", "rec:order", () => { view.oldest = !view.oldest; render(); }));
  const ready = cached.data.filter((r) => r.complete);
  if (ready.length) {
    const all = link("Download all (" + ready.length + " files, .zip)", "/api/v1/orgs/" + encodeURIComponent(org) + "/sticks/" + encodeURIComponent(stick.stick_id) + "/recordings/archive");
    all.removeAttribute("target");
    all.className = ck("btn sm");
    all.download = "recordings.zip";
    when.appendChild(all);
  }
  box.append(filters, when);
  const shown = recent.filter(kinds[view.show][1]).sort((a, b) => (view.oldest ? 1 : -1) * (recordedAt(a) - recordedAt(b)));
  if (!shown.length) box.appendChild(el("p", "muted", "Nothing matches these filters."));
  let hour = null;
  let grid = null;
  for (const r of shown.slice(0, view.rows)) {
    const start = new Date(recordedAt(r));
    start.setMinutes(0, 0, 0);
    if (start.getTime() !== hour) {
      hour = start.getTime();
      const end = new Date(hour + 3600000);
      const clock = { hour: "2-digit", minute: "2-digit" };
      box.appendChild(el("h4", "rec-hour", start.toLocaleDateString([], { day: "numeric", month: "short" }) + ", " + start.toLocaleTimeString([], clock) + " – " + end.toLocaleTimeString([], clock)));
      grid = box.appendChild(el("ul", "rec-grid"));
    }
    grid.appendChild(recordingCard(r, flagged.has(r.id)));
  }
  if (shown.length > view.rows) {
    box.appendChild(act("Show more (" + (shown.length - view.rows) + " left)", "rec:more", () => { view.rows += RECORDING_STEP; render(); }));
  }
  return box;
}

// The stick's own word about its protection; a changed system could say anything, so it is never shown as proof.
function protectionText(p) {
  if (!p) return "Not reported for this start-up";
  const yes = (on) => (on ? "yes" : "no");
  return { full: "Full", partial: "Partial", none: "None" }[p.level] + " (secure boot " + yes(p.secure_boot) + ", verified system " + yes(p.verity) + ", signed image " + yes(p.signed_uki) + ", " + p.boot_mode + "), fingerprint " + p.fingerprint_sha256.slice(0, 12);
}

function selfTestText(t) {
  if (!t) return "Never run";
  const label = { green: "Green", amber: "Amber", red: "Red" }[t.status];
  const when = new Date(t.at).toLocaleString();
  if (t.failing.length) return label + ": " + t.failing.map((f) => f.name + (f.detail ? " (" + f.detail + ")" : "")).join(", ") + " failed, " + (t.this_boot ? "" : "in an earlier start-up, ") + when;
  return label + ": " + t.checks + " check(s) passed, " + (t.this_boot ? when : "from an earlier start-up, " + when);
}

function fallbackText(w) {
  const at = (t) => new Date(t).toLocaleString();
  const where = w.ssid ? " on " + w.ssid : "";
  if (w.state === "open") return "open since " + at(w.opened_at) + where;
  if (w.state === "closed") return at(w.opened_at) + " to " + at(w.closed_at) + where + " (" + ({ contest_over: "contest over", hub_back: "the Hub was back" }[w.closed_reason] || "closed") + ")";
  return at(w.opened_at) + where + " (the end was not reported)";
}

function facts(stick) {
  const last = stick.last;
  const pairs = [];
  const add = (name, value) => {
    const pair = el("div");
    pair.appendChild(el("dt", "", name));
    const dd = el("dd");
    dd.append(value);
    pair.appendChild(dd);
    pairs.push(pair);
  };
  add("Contest", stick.contest);
  if (stick.site) add("Room", stick.site);
  // Created by is only a detail here (and a filter on the lists): the creator of the enrolment code, or Unknown.
  add("Created by", stick.created_by ? stick.created_by : el("span", "ck-muted", UNKNOWN));
  const idRow = el("span", "row");
  idRow.append(el("span", "ck-mono", stick.stick_id), copyButton("Copy the stick ID", stick.stick_id));
  add("Stick ID", idRow);
  if (stick.reported_team) add("Team", stick.reported_team);
  if (stick.reported_person) add("Person", stick.reported_person);
  if (stick.accounts && stick.accounts.length) add("Accounts seen", accountLinks(stick.accounts));
  if (stick.account_switched) add("Account switched", "Yes: a second account on the same site (suspicious)");
  if (stick.network_flag) add("Network flag", "An account is logged in on a site this contest does not use");
  add("Logged in as", stick.current_user || "No one is currently signed in");
  add("Last seen", last ? ago(last.seconds_ago) : "Never");
  add("Computer name", last ? last.hostname : "—");
  add("Running for", last ? span(last.uptime_s) : "—");
  // Only here, in the details: the low-battery warning is the alert.
  for (const pill of batteryPill(stick)) add("Battery", pill);
  // Set from Keeper Forge; absent until the stick and the Hub report it.
  add("Asks who is sitting", last ? ({ none: "No, nobody is asked", name: "Yes, the contestant's name", team: "Yes, the team name" }[last.identity_required] || "Not reported") : "—");
  add("Screen recording", last ? last.recorder + " (mode: " + last.recording_mode + ")" : "—");
  add("Keeper OS version", last ? last.image_version : "—");
  add("Protection (as the stick reports)", protectionText(stick.protection));
  // Not important: shown only when it is not green, and the failing check names are in the text.
  if (stick.self_test && stick.self_test.status !== "green") add("Self-test", selfTestText(stick.self_test));
  if (stick.fallback && stick.fallback.length) add("Network fallback", stick.fallback.map(fallbackText).join("; "));
  const disk = stick.hardware;
  if (disk) {
    add("USB stick", disk.serial_hint ? "serial ends in " + disk.serial_hint : "id " + disk.id);
    add("Written", disk.write_count === 1 ? "once" : disk.write_count + " times (rewritten)");
  }
  const queue = last && last.queue;
  if (queue) {
    const waiting = queue.pending + " report(s) waiting" + (queue.oldest_pending_seq ? " from #" + queue.oldest_pending_seq : "") + ", " + queue.recordings_pending + " recording(s) to upload, " + queue.disk_free_mb + " MB free";
    add("Report queue", queue.full_since ? "FULL since " + new Date(queue.full_since).toLocaleString() + ": " + waiting : waiting);
  }
  if (last && last.clock_offset_ms != null) add("Clock", Math.abs(last.clock_offset_ms) < 1000 ? "matches the Hub" : (Math.abs(last.clock_offset_ms) / 1000).toFixed(0) + " s " + (last.clock_offset_ms > 0 ? "ahead of" : "behind") + " the Hub");
  add("Web activity", stick.network_requests + " requests, " + stick.blocked_requests + " blocked");
  const refused = stick.refused_last_hour;
  if (refused) {
    const parts = [[refused.bad_signature, "bad signature"], [refused.malformed, "unreadable"], [refused.queued, "refused from the queue"], [refused.replay, "already received"]]
      .filter(([count]) => count > 0).map(([count, what]) => count + " " + what);
    if (parts.length) add("Reports refused (last hour)", parts.join(", "));
  }
  const silences = (stick.offline_spans || []).filter((s) => s.to);
  if (silences.length) {
    const time = (at) => new Date(at).toLocaleTimeString();
    add("Offline in the contest (last day)", silences.map((s) => time(s.from) + " to " + time(s.to) + (s.hub_outage ? " (Hub outage)" : "")).join(", "));
  }
  add("Submissions", String(stick.submissions));
  const sub = stick.last_submission;
  if (sub) {
    const parts = [sub.problem, languageName(sub.language, sub.platform), sub.submission_id ? "#" + sub.submission_id : null].filter(Boolean);
    add("Last submission", (parts.length ? parts.join(", ") + ", " : "") + new Date(sub.received_at).toLocaleTimeString());
  }
  return moreList(pairs, 5, "details", "facts:" + stick.stick_id, "dl", "facts");
}

// The judge accounts seen on the stick, each handle a link to its page on the judge (`site` comes with the account).
function accountLinks(accounts) {
  const out = el("span");
  accounts.forEach((a, at) => {
    if (at) out.append(", ");
    out.append(a.judge + ": ", a.site ? handleLink(a.handle, a.judge, a.site) : a.handle, a.current ? " (logged in)" : "");
  });
  return out;
}

// What the person has opened ("+N more", the device lists, ...) is kept in `ui.flags`, so a redraw keeps it open; see keepUi().
// The click animates (the height, in app.css).
const ui = { flags: new Set(), typedAt: 0, late: false };
function moreButton(target, count, noun, key, showAll) {
  const button = el("button", "btn sm more-btn");
  button.type = "button";
  button.dataset.key = "more:" + key;
  const sync = () => {
    const open = ui.flags.has(key);
    button.textContent = open ? "Show fewer" : showAll ? "Show all " + (count + showAll) : "+" + count + " more " + noun;
    button.setAttribute("aria-expanded", String(open));
    target.classList.toggle("open", open);
  };
  button.addEventListener("click", () => { if (!ui.flags.delete(key)) ui.flags.add(key); sync(); });
  sync();
  return button;
}

function moreList(items, keep, noun, key, tag, className, showAll) {
  const box = el("div");
  const part = (nodes) => { const node = el(tag, className); node.append(...nodes); return node; };
  box.appendChild(part(items.slice(0, keep)));
  if (items.length <= keep) return box;
  const wrap = el("div", "more-wrap");
  const inner = el("div", "more-inner");
  inner.appendChild(part(items.slice(keep)));
  wrap.appendChild(inner);
  box.append(wrap, moreButton(wrap, items.length - keep, noun, key, showAll ? keep : 0));
  return box;
}

// A table of cards (plainProofTable): the rows past `keep` are hidden until "+N more" is clicked.
function moreRows(scroll, keep, noun, key) {
  const rows = Array.from(scroll.querySelectorAll("tr")).slice(1 + keep);
  if (!rows.length) return scroll;
  for (const row of rows) row.classList.add("more-row");
  const box = el("div", "more-table");
  box.append(scroll, moreButton(box, rows.length, noun, key));
  return box;
}

// Sticks whose "Delete now…" was clicked: the next click on "Delete everything" deletes.
const confirmingDelete = new Set();

async function changeStick(stick, method, suffix, body, done) {
  const path = "/api/v1/orgs/" + encodeURIComponent(org) + "/sticks/" + encodeURIComponent(stick.stick_id) + suffix;
  const result = await call(method, path, body);
  confirmingDelete.delete(stick.stick_id);
  if (result.ok) {
    if (method === "DELETE" && chosen === stick.stick_id) {
      chosen = null;
      closeDetail();
    }
    notice(done, true);
    await refresh();
  } else {
    notice((result.data && result.data.error) || "The Hub refused the request (" + result.status + ").", false);
    render();
  }
}

const ICON_MAIL = "M3 5h18v14H3zM3 7l9 6 9-6";

function icon(path) {
  const svg = document.createElementNS(SVG_NS, "svg");
  svg.setAttribute("class", "ico");
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.setAttribute("fill", "none");
  svg.setAttribute("stroke", "currentColor");
  svg.setAttribute("stroke-width", "2");
  svg.setAttribute("stroke-linecap", "round");
  svg.setAttribute("stroke-linejoin", "round");
  svg.setAttribute("aria-hidden", "true");
  const shape = document.createElementNS(SVG_NS, "path");
  shape.setAttribute("d", path);
  svg.appendChild(shape);
  return svg;
}

function statusPill(stick) {
  if (isArchived(stick)) return el("span", "pill new", "Archived");
  if (isRetired(stick)) return el("span", "pill new", "Key retired");
  if (stick.online) return el("span", "pill on", "Online");
  if (!stick.activated || !stick.last) return el("span", "pill new", "Not activated");
  return el("span", "pill off", "Offline");
}

const detailDialog = document.getElementById("detail-dialog");
const slowMotion = () => !matchMedia("(prefers-reduced-motion: reduce)").matches;

// The panel moves only for a click: the class is set by the click and cleared when the animation ends. The page is
// drawn again every few seconds, and nothing in the stylesheet plays on its own for a new element.
function closeDetail() {
  if (!detailDialog.open || detailDialog.classList.contains("is-leaving")) return;
  const finish = () => {
    detailDialog.classList.remove("is-leaving");
    if (detailDialog.open) detailDialog.close();
  };
  if (!slowMotion()) return finish();
  detailDialog.classList.add("is-leaving");
  // animationend ends it; the timer is for a tab that was hidden, where no animation event comes.
  setTimeout(finish, 400);
}

detailDialog.addEventListener("animationend", (event) => {
  if (event.target !== detailDialog || event.pseudoElement) return;
  if (event.animationName === "detail-out") {
    detailDialog.classList.remove("is-leaving");
    if (detailDialog.open) detailDialog.close();
  } else {
    detailDialog.classList.remove("is-entering");
  }
});
detailDialog.addEventListener("close", () => {
  // The result of an earlier command is not news when the details are opened again.
  const draft = commandDrafts.get(selected);
  if (draft) draft.note = "";
  const closed = selected;
  selected = null;
  deviceDetailsCache = null;
  detailFull = false;
  detailMore = false;
  ui.flags.clear();
  detailDialog.classList.remove("is-entering", "is-leaving");
  detailDialog.dataset.mode = "panel";
  render();
  // The opener may have been drawn again since: find it by its key.
  const back = detailOpener && detailOpener.isConnected && detailOpener !== document.body ? detailOpener
    : document.querySelector('[data-key="' + (detailOpener?.dataset?.key || "row:" + closed) + '"]');
  if (back) back.focus({ preventScroll: true });
  detailOpener = null;
});
// Esc first closes the "More" menu, then folds the full screen back to the side panel, then closes.
detailDialog.addEventListener("cancel", (event) => {
  event.preventDefault();
  if (detailMore) { detailMore = false; render("tab:more"); } else if (detailFull) setDetailFull(false); else closeDetail();
});
document.addEventListener("click", (event) => {
  if (detailMore && !event.target.closest(".detail-more")) { detailMore = false; render(); }
});
// A click on the backdrop (the dialog itself, not its content) closes it.
closeOnBackdrop(detailDialog, closeDetail);

// The full screen covers the content and leaves the sidebar: it is as wide as what is right of the sidebar.
function fitDetail() {
  const rail = document.querySelector(".ck-rail");
  const left = rail ? Math.max(0, rail.getBoundingClientRect().right) : 0;
  detailDialog.style.setProperty("--detail-w", Math.max(0, innerWidth - left) + "px");
}
window.addEventListener("resize", () => { if (detailFull) fitDetail(); });

function setDetailFull(full) {
  detailFull = full;
  detailMore = false;
  if (full) {
    fitDetail();
    if (detailTab === "overview") detailTab = "devices";
  }
  detailFade = true;
  render("detail-size");
}

function selectStick(id) {
  selected = id;
  const opening = !detailDialog.open;
  if (opening) detailOpener = document.activeElement;
  render();
  if (!opening) return;
  if (slowMotion()) detailDialog.classList.add("is-entering");
  detailDialog.showModal();
  // Focus goes into the panel: the first button is its Expand button.
  document.querySelector("#detail button")?.focus();
}

let deviceDetailsCache = null;

function deviceState(device) {
  return (device.allowed ? "Allowed" : "Disallowed") + " · " + (device.blocked ? "Blocked" : "Unblocked");
}

function deviceName(device) {
  return device.name || [device.bus, device.class].join(" · ");
}

function deviceItem(item, attention) {
  const cls = "dev-item" + (attention ? " dev-attention" : "") + (item.mismatch ? " refused" : "");
  const details = el("details", cls);
  const summary = el("summary", "dev-summary");
  summary.appendChild(el("span", "dev-name", item.label));
  if (item.mismatch || item.blocked) {
    const state = item.mismatch ? deviceState(item) : "Blocked";
    summary.appendChild(el("span", "dev-state" + (item.mismatch ? " bad" : " muted"), state));
  }
  if (item.note) summary.appendChild(el("span", "dev-note", item.note));
  details.appendChild(summary);
  const meta = el("div", "dev-meta");
  meta.appendChild(plainProofTable(
    ["Name", "Bus", "Class", "Vendor:product", "Hashed serial or MAC", "State"],
    item.entries.map((d) => [[
      d.name || "—", d.bus, d.class, d.vendor_product || "—", d.serial_sha256 || "—",
      deviceState(d),
    ], d.blocked === d.allowed ? "refused" : ""]),
  ));
  details.appendChild(meta);
  return details;
}

function deviceChangeRow(entry) {
  const actions = { added: "Added", removed: "Removed", changed: "Changed" };
  const row = el("li", "dev-change" + (entry.mismatch ? " refused" : ""));
  const at = new Date(entry.received_at);
  const time = el("span", "dev-time muted", at.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" }));
  time.title = at.toLocaleString();
  row.appendChild(time);
  row.appendChild(el("span", "dev-name", entry.label));
  row.appendChild(el("span", "dev-action", entry.trigger === "boot" && entry.action === "added" ? "At boot" : actions[entry.action] || entry.action));
  if (entry.action === "changed" && entry.before && entry.after) {
    row.appendChild(el("span", "muted", deviceState(entry.before) + " → " + deviceState(entry.after)));
  } else {
    const sample = entry.after || entry.before;
    if (sample && (entry.mismatch || sample.blocked)) {
      row.appendChild(el("span", entry.mismatch ? "bad" : "muted", deviceState(sample)));
    }
  }
  return row;
}

function showDevices(stick, status, data) {
  const box = el("div", "net stack");
  const protection = { full: "Full", partial: "Partial", none: "Unprotected" }[stick.protection?.level ?? status.protection] || "Not reported";
  box.appendChild(el("p", "", "Protection reported · " + protection));
  const states = {
    awaiting_heartbeat: "Waiting for a heartbeat from the stick.",
    unavailable: "Device reporting is unavailable on this image.",
    waiting: "Waiting for an inventory that matches the heartbeat.",
    missing: "No inventory received for this boot.",
    unconfirmed: "The current inventory could not be confirmed.",
    current: "The latest heartbeat confirms this inventory.",
    stale: "This inventory was confirmed by an earlier heartbeat. The stick has gone quiet.",
  };
  if (states[status.state]) box.appendChild(el("p", "muted", states[status.state]));
  for (const flag of status.flags) box.appendChild(el("p", "bad", flag.text));

  const triggers = { boot: "Boot", change: "Change", selftest: "Self-test" };
  const last = data?.latest;
  const grouped = data?.grouped;
  const summary = data?.grouped_history;
  if (last) {
    box.appendChild(el("p", "", "Hub received " + new Date(last.received_at).toLocaleString()
      + " · " + triggers[last.trigger] + " · " + (last.policy_in_force ? "Controls in force" : "Controls reported unapplied")));
  }

  const stickKey = stick.stick_id || "";
  const allKey = "devices-all:" + stickKey;
  const builtInKey = "devices-builtin:" + stickKey;
  const showAll = ui.flags.has(allKey);
  // By default the history shows only what someone plugged in, like the list below it.
  const defaultChanges = Array.isArray(summary) ? summary.filter((c) => c.group !== "technical" && c.group !== "built_in") : [];
  const hiddenChanges = Array.isArray(summary) ? summary.length - defaultChanges.length : 0;
  const hiddenTech = grouped ? grouped.technical.length : 0;

  if (hiddenTech > 0 || hiddenChanges > 0) {
    const toggle = el("label", "tools dev-toggle");
    const check = el("input");
    check.type = "checkbox";
    check.checked = showAll;
    check.addEventListener("change", () => {
      if (check.checked) ui.flags.add(allKey);
      else ui.flags.delete(allKey);
      render();
    });
    toggle.appendChild(check);
    const parts = [];
    if (hiddenTech > 0) parts.push(hiddenTech + " technical");
    if (hiddenChanges > 0) parts.push(hiddenChanges + (hiddenChanges === 1 ? " hidden change" : " hidden changes"));
    toggle.appendChild(el("span", "", showAll ? "Show everything" : "Show everything (" + parts.join(", ") + ")"));
    box.appendChild(toggle);
  }

  if (Array.isArray(summary)) {
    const visibleChanges = showAll ? summary : defaultChanges;
    if (visibleChanges.length) {
      box.appendChild(el("h3", "", "Devices from boot to now"));
      const list = el("ul", "dev-changes");
      for (const entry of visibleChanges) list.appendChild(deviceChangeRow(entry));
      box.appendChild(list);
    }
  } else if (data?.history?.length) {
    box.appendChild(el("h3", "", "Inventory history"));
    const describe = (d) => deviceName(d) + " (" + deviceState(d) + ")";
    box.appendChild(proofTable(["Hub receipt time", "Trigger", "Change", "Device"],
      data.history.flatMap((entry) => entry.changes.map(({ before, after }) => [[
        new Date(entry.received_at).toLocaleString(), triggers[entry.trigger],
        before && after ? "Changed" : after ? "Added" : "Removed",
        before && after ? describe(before) + " → " + describe(after) : describe(after || before),
      ]])), "devices-history"));
  }

  if (last && grouped) {
    const total = grouped.attention.length + grouped.plugged_in.length + grouped.built_in.length + grouped.technical.length;
    if (!total) {
      box.appendChild(el("p", "muted", "The stick reported an empty inventory."));
    } else {
      if (grouped.attention.length) {
        box.appendChild(el("h3", "dev-head-attention", "Needs attention"));
        const list = el("div", "dev-list");
        for (const item of grouped.attention) list.appendChild(deviceItem(item, true));
        box.appendChild(list);
      }
      box.appendChild(el("h3", "", "Plugged in"));
      if (grouped.plugged_in.length) {
        const list = el("div", "dev-list");
        for (const item of grouped.plugged_in) list.appendChild(deviceItem(item, false));
        box.appendChild(list);
      } else {
        box.appendChild(el("p", "muted", "No plugged-in devices reported."));
      }
      if (grouped.built_in.length) {
        const count = grouped.built_in.length;
        const group = el("details", "dev-group");
        group.open = ui.flags.has(builtInKey);
        group.appendChild(el("summary", "dev-group-summary", "Built in (" + count + ")"));
        group.addEventListener("toggle", () => {
          if (group.open) ui.flags.add(builtInKey);
          else ui.flags.delete(builtInKey);
        });
        const list = el("div", "dev-list");
        for (const item of grouped.built_in) list.appendChild(deviceItem(item, false));
        group.appendChild(list);
        box.appendChild(group);
      }
      if (showAll && grouped.technical.length) {
        box.appendChild(el("h3", "", "Technical (" + grouped.technical.length + ")"));
        const list = el("div", "dev-list");
        for (const item of grouped.technical) list.appendChild(deviceItem(item, false));
        box.appendChild(list);
      }
    }
  } else if (last) {
    if (last.devices.length) {
      box.appendChild(moreRows(plainProofTable(["Device", "Bus", "Class", "Vendor:product", "Hashed serial or MAC", "State"],
        last.devices.map((d) => [[d.name || "—", d.bus, d.class, d.vendor_product || "—", d.serial_sha256 || "—",
          deviceState(d)], d.blocked === d.allowed ? "refused" : ""])), 3, "devices", "devices:" + stick.stick_id));
    } else {
      box.appendChild(el("p", "muted", "The stick reported an empty inventory."));
    }
  }

  return box;
}

function devicesPanel(stick) {
  const status = stick.device_status || { state: "awaiting_heartbeat", flags: [], reports: 0 };
  const url = "/api/v1/orgs/" + encodeURIComponent(org) + "/sticks/" + encodeURIComponent(stick.stick_id) + "/devices";
  const version = JSON.stringify([navGen, myEmail, url, stick.last?.boot_id, status.reports, status.latest_seq]);
  const previous = deviceDetailsCache;
  if (status.reports && (previous?.version !== version || (previous.failed && Date.now() >= previous.retry))) {
    const request = { version, data: null, failed: false };
    deviceDetailsCache = request;
    const generation = navGen;
    void fetch(url, { cache: "no-store" }).then((response) => {
      if (!response.ok) throw new Error("HTTP " + response.status);
      return response.json();
    }).then((data) => {
      if (deviceDetailsCache !== request || generation !== navGen) return;
      request.data = data;
      render();
    }).catch(() => {
      if (deviceDetailsCache !== request || generation !== navGen) return;
      request.failed = true;
      request.retry = Date.now() + REFRESH_MS;
      render();
    });
  }
  const cached = deviceDetailsCache?.version === version ? deviceDetailsCache : null;
  const panel = showDevices(stick, status, cached?.data);
  if (status.reports && !cached?.data) {
    panel.appendChild(cached?.failed ? el("p", "muted", "The inventory could not be loaded. Retrying…") : skeleton(2));
  }
  return panel;
}

const DETAIL_TABS = [
  ["overview", "Overview"],
  ["submissions", "Submissions"],
  ["network", "Network"],
  ["devices", "Devices"],
  ["recordings", "Recordings"],
  ["commands", "Commands"],
  ["messages", "Messages"],
  ["activity", "Activity"],
  ["evidence", "Evidence"],
];

// In the side panel only these tabs show; the rest are under "More". The full screen has room for all.
const PRIMARY_TABS = ["overview", "activity", "messages", "devices"];

function iconButton(label, symbol, id) {
  const button = el("button", "ck-btn ck-btn--icon ck-btn--ghost ck-btn--sm");
  button.type = "button";
  if (id) button.id = id;
  button.setAttribute("aria-label", label);
  button.title = label;
  const svg = document.createElementNS(SVG_NS, "svg");
  svg.setAttribute("class", "ck-ico");
  svg.setAttribute("aria-hidden", "true");
  const use = document.createElementNS(SVG_NS, "use");
  use.setAttribute("href", "#" + symbol);
  svg.appendChild(use);
  button.appendChild(svg);
  return button;
}

function detailHead(stick) {
  const head = el("div", "detail-head");
  const who = el("div", "detail-who");
  const line = el("div", "row");
  line.appendChild(el("h2", "", teamName(stick)));
  line.append(statusPill(stick), recorderPill(stick));
  who.appendChild(line);
  const place = [machineOf(stick), stick.last ? stick.last.hostname : "", stick.contest].filter(Boolean).join(" · ");
  if (place) who.appendChild(el("span", "muted", place));
  head.appendChild(who);
  const size = iconButton(detailFull ? "Back to side panel" : "Expand to full screen", detailFull ? "i-minimize" : "i-maximize");
  size.dataset.key = "detail-size";
  size.addEventListener("click", () => setDetailFull(!detailFull));
  head.appendChild(size);
  const close = iconButton("Close", "i-x", "detail-close");
  close.addEventListener("click", closeDetail);
  head.appendChild(close);
  return head;
}

function pickTab(stick, id) {
  // One fetch per opening of the Evidence tab: leaving it drops the list.
  if (detailTab === "evidence" && id !== "evidence") {
    evidenceLists.delete(stick.stick_id);
    evidenceTimelines.delete(stick.stick_id);
  }
  detailTab = id;
  detailMore = false;
  detailFade = true;
  // The tab needs more of the log than the bell polls: fetch it now rather than at the next refresh.
  if (id === "activity") { actTab.shown = ACT_PAGE; void loadActivity().then(() => render()); }
  render("tab:" + id);
}

function detailTabs(stick, shownTabs, activeTab) {
  const tabs = el("div", "tabs");
  tabs.setAttribute("role", "tablist");
  const inMore = [];
  for (const [id, label] of shownTabs) {
    if (!detailFull && !PRIMARY_TABS.includes(id)) { inMore.push([id, label]); continue; }
    const tab = el("button", "", label);
    tab.type = "button";
    tab.id = "detail-tab-" + id;
    tab.setAttribute("role", "tab");
    tab.setAttribute("aria-selected", String(activeTab === id));
    tab.setAttribute("aria-controls", "detail-panel");
    tab.dataset.key = "tab:" + id;
    if (id === "messages" && unreadMessages(stick)) {
      const dot = el("span", "msg-unread");
      dot.setAttribute("role", "img");
      dot.setAttribute("aria-label", "Unread");
      tab.appendChild(dot);
    }
    tab.addEventListener("click", () => pickTab(stick, id));
    tabs.appendChild(tab);
  }
  if (inMore.length) {
    const wrap = el("div", "ck-menu-wrap detail-more");
    const button = el("button", "", "More");
    button.type = "button";
    button.dataset.key = "tab:more";
    button.setAttribute("aria-haspopup", "menu");
    button.setAttribute("aria-expanded", String(detailMore));
    // A tab that lives under More marks the button, as the tab itself would be marked.
    if (inMore.some(([id]) => id === activeTab)) button.setAttribute("aria-current", "true");
    button.addEventListener("click", () => { detailMore = !detailMore; render("tab:more"); });
    wrap.appendChild(button);
    if (detailMore) {
      const menu = el("div", "ck-menu");
      menu.setAttribute("role", "menu");
      for (const [id, label] of inMore) {
        const item = el("button", "menu-item", label);
        item.type = "button";
        item.setAttribute("role", "menuitem");
        item.dataset.key = "tab:" + id;
        if (id === activeTab) item.setAttribute("aria-current", "true");
        item.addEventListener("click", () => pickTab(stick, id));
        menu.appendChild(item);
      }
      wrap.appendChild(menu);
    }
    tabs.appendChild(wrap);
  }
  return tabs;
}

function overviewPanel(stick) {
  const panel = el("div", "stack");
  for (const issue of issuesOf(stick)) {
    const note = el("div", "attn" + (issue.bad ? " bad" : issue.muted ? " muted" : ""));
    const why = el("div", "why");
    why.appendChild(el("b", "", issue.text));
    if (issue.fix) why.appendChild(el("span", "", issue.fix));
    note.appendChild(why);
    panel.appendChild(note);
  }
  for (const text of stick.notes) panel.appendChild(el("p", "hint", text));
  if (neverSeen(stick)) {
    const note = el("div", "attn");
    const why = el("div", "why");
    why.appendChild(el("b", "", "Not activated"));
    why.appendChild(el("span", "", "Please start a computer from this stick while online to activate it."));
    note.appendChild(why);
    panel.appendChild(note);
  }
  panel.appendChild(facts(stick));
  panel.appendChild(commandPanel(stick));
  if (isAdmin()) panel.appendChild(notesPanel(stickNotes(stick)));
  return panel;
}

function tabPanel(stick, id) {
  if (id === "submissions") return proofPanel(stick);
  if (id === "network") {
    // The firewall settings sit with the traffic they govern, and show even before any traffic is reported.
    const panel = el("div", "stack");
    if (!isInactive(stick)) panel.appendChild(stickSites(stick));
    panel.appendChild(networkSection(stick));
    panel.appendChild(bluetoothSection(stick));
    panel.appendChild(networkAlerts(stick));
    panel.appendChild(networkPanel(stick));
    return panel;
  }
  if (id === "devices") return devicesPanel(stick);
  if (id === "recordings") return recordingPanel(stick);
  if (id === "commands") return commandHistory(stick);
  if (id === "messages") return stickMessages(stick);
  if (id === "evidence") return evidencePanel(stick);
  if (id === "activity") return stickActivity(stick);
  return overviewPanel(stick);
}

function detailPanel(stick) {
  const box = document.getElementById("detail");
  box.replaceChildren();
  if (!stick) {
    box.appendChild(el("p", "muted", "Please select a stick to view its details."));
    const close = el("button", "btn", "Close");
    close.type = "button";
    close.addEventListener("click", closeDetail);
    box.appendChild(close);
    return;
  }
  detailDialog.dataset.mode = detailFull ? "full" : "panel";
  // The details stay scrolled across redraws, for the same stick and tab.
  box.dataset.scroll = "detail:" + stick.stick_id + ":" + detailTab;
  box.appendChild(detailHead(stick));

  // The evidence is for admins, and each look is written to the activity log.
  let shownTabs = DETAIL_TABS.filter(([id]) => (id !== "evidence" && id !== "activity") || isAdmin());
  const wanted = shownTabs.some(([id]) => id === detailTab) ? detailTab : "overview";
  // Full screen shows the overview beside the tab, so the tabs are the other pages.
  const activeTab = detailFull && wanted === "overview" ? "devices" : wanted;
  if (detailFull) shownTabs = shownTabs.filter(([id]) => id !== "overview");
  const tabs = detailTabs(stick, shownTabs, activeTab);
  const panel = tabPanel(stick, activeTab);
  panel.id = "detail-panel";
  panel.setAttribute("role", "tabpanel");
  panel.setAttribute("aria-labelledby", "detail-tab-" + activeTab);
  // Set by the click that changed the tab or the size, and cleared when it ends: the redraw never replays it.
  if (detailFade && slowMotion()) {
    panel.classList.add("swap-in");
    panel.addEventListener("animationend", (e) => { if (e.target === panel) panel.classList.remove("swap-in"); });
  }
  detailFade = false;
  if (detailFull) {
    const left = el("section", "detail-left stack");
    left.setAttribute("aria-label", "Overview");
    left.dataset.scroll = "detail-left:" + stick.stick_id;
    left.appendChild(overviewPanel(stick));
    const right = el("div", "detail-right stack");
    right.dataset.scroll = "detail-right:" + stick.stick_id + ":" + activeTab;
    right.append(tabs, panel);
    box.append(left, right);
  } else {
    box.append(tabs, panel);
  }
}

// One mechanism keeps the page as the person left it when a list is drawn again (a refresh every few seconds):
// the window and inner scrolls, the focus and caret, what was typed in a field, the folded and open <details>.
// What the person chose (tab, filter, search, selection, sort, "show more") is in variables the draws read, or in `ui.flags`.
// A node is found again by its id, data-key or data-scroll, or by its place under the nearest one that has one.
function uiKey(node) {
  const path = [];
  for (let n = node; n && n !== document.body && n.parentElement; n = n.parentElement) {
    const d = n.dataset || {};
    const anchor = n.id ? "#" + CSS.escape(n.id) : d.key ? "[data-key=" + JSON.stringify(d.key) + "]" : d.scroll ? "[data-scroll=" + JSON.stringify(d.scroll) + "]" : null;
    if (anchor) return JSON.stringify([anchor, path]);
    path.unshift(Array.prototype.indexOf.call(n.parentElement.children, n));
  }
  return JSON.stringify(["body", path]);
}

function uiFind(key) {
  const [anchor, path] = JSON.parse(key);
  let n = anchor === "body" ? document.body : document.querySelector(anchor);
  for (const at of path) n = n && n.children[at];
  return n || null;
}

// A field counts as edited only when the person did it: a value the page set is replaced by the next draw.
for (const type of ["input", "change"]) document.addEventListener(type, (e) => { if (e.isTrusted && e.target.dataset) e.target.dataset.edited = "1"; }, true);
document.addEventListener("keydown", () => { ui.typedAt = Date.now(); }, true);
document.addEventListener("toggle", (e) => { if (e.target.matches && e.target.matches("details")) e.target.dataset.opened = e.target.open ? "1" : "0"; }, true);

function uiSnapshot() {
  const shut = (n) => n.closest("dialog:not([open])");
  const boxes = new Map();
  for (const n of document.querySelectorAll("body *")) {
    if ((n.scrollTop || n.scrollLeft || n.dataset.scroll) && !shut(n)) boxes.set(uiKey(n), { top: n.scrollTop, left: n.scrollLeft, end: n.scrollHeight - n.scrollTop - n.clientHeight < 8 });
  }
  const fields = Array.from(document.querySelectorAll("[data-edited]"), (n) => ({ n, key: uiKey(n) })).filter((f) => !shut(f.n))
    .map(({ n, key }) => ({ key, tag: n.tagName, type: n.type, value: n.value, checked: n.checked }));
  const opened = Array.from(document.querySelectorAll("details[data-opened]"), (n) => [uiKey(n), n.dataset.opened === "1"]);
  const active = document.activeElement;
  const focus = active && active !== document.body && !shut(active)
    ? { key: uiKey(active), at: active.selectionStart ?? null, to: active.selectionEnd ?? null } : null;
  return { x: scrollX, y: scrollY, boxes, fields, opened, focus };
}

function uiRestore(snap, goto) {
  for (const f of snap.fields) {
    const n = uiFind(f.key);
    if (!n || n.tagName !== f.tag || n.type !== f.type) continue;
    if (n.type === "checkbox" || n.type === "radio") n.checked = f.checked; else n.value = f.value;
    n.dataset.edited = "1";
  }
  for (const [key, open] of snap.opened) {
    const n = uiFind(key);
    if (n && n.matches("details")) { n.open = open; n.dataset.opened = open ? "1" : "0"; }
  }
  scrollTo(snap.x, snap.y);
  for (const [key, was] of snap.boxes) {
    const n = uiFind(key);
    if (n && n.getAttribute("role") !== "log") n.scrollTo(was.left, was.top);
  }
  // A conversation read to the end follows new messages; one scrolled up stays; a new one starts at the end.
  for (const n of document.querySelectorAll('[role="log"][data-scroll]')) {
    const was = snap.boxes.get(uiKey(n));
    n.scrollTo(was ? was.left : 0, !was || was.end ? n.scrollHeight : was.top);
  }
  // A button that opens or closes a confirmation names where the focus goes, so it is never dropped on the page.
  const again = goto ? document.querySelector("[data-key=" + JSON.stringify(goto) + "]") : snap.focus && uiFind(snap.focus.key);
  if (!goto && !again) return;
  // If the opener went disabled (the stick dropped offline), use an enabled control in the same panel.
  const target = again && !again.disabled ? again : goto || again ? document.querySelector("#detail button:not([disabled])") : null;
  if (!target) return;
  // Giving the focus back after a redraw must not move what the person scrolled to.
  target.focus({ preventScroll: !goto });
  if (!goto && snap.focus && snap.focus.at !== null && target.setSelectionRange) {
    try { target.setSelectionRange(snap.focus.at, snap.focus.to); } catch { /* a type with no caret */ }
  }
}

function keepUi(draw, goto) {
  const snap = uiSnapshot();
  draw();
  uiRestore(snap, goto);
}

// Draw again only when what the draw reads has changed. `holder` remembers the last signature.
function changed(holder, signature) {
  if (holder.signature === signature) return false;
  holder.signature = signature;
  return true;
}

// The refresh waits while the person is in the middle of something; it runs once when they are done.
function uiPaused(f) {
  return f.hidden || f.dialog || f.dropdown || f.selecting || f.editing || Date.now() - f.typedAt < 10000;
}
const uiFacts = () => {
  const a = document.activeElement;
  const selection = getSelection();
  return {
    hidden: document.hidden,
    dialog: !!document.querySelector("dialog[open]"),
    dropdown: !!document.querySelector('[aria-haspopup][aria-expanded="true"], #gsearch[aria-expanded="true"]'),
    selecting: !!selection && !selection.isCollapsed && selection.toString() !== "",
    editing: !!a && a.tagName === "SELECT",
    typedAt: ui.typedAt,
  };
};

// Messages: one thread per stick. The page learns of a new message with the list of sticks, a
// heartbeat after the contestant wrote it, not at once. What was read is kept in this browser.
const threads = new Map();
// `text` is the draft of an announcement to the ticked sticks; a reply to one stick has its own, in `replies`.
const msg = { want: null, open: null, picked: new Set(), query: "", unread: false, text: "", busy: false, note: "", bad: false, era: 0 };
// Another organization or account starts clean, and an answer still on its way is not shown there.
function resetMessages() {
  Object.assign(msg, { open: null, picked: new Set(), query: "", text: "", busy: false, note: "", bad: false, era: msg.era + 1 });
  document.getElementById("msg-status").textContent = "";
  document.getElementById("messages").replaceChildren();
  // The side panel and the setup guide hold this account's sticks and a one-time code: neither outlives it.
  mpState.stick = null;
  if (mpDialog.open) mpDialog.close();
  resetSetup();
}
const seenKey = () => "ck-msg-seen:" + myEmail + ":" + org;
let seenFallback = {};

function seenMessages() {
  try { return JSON.parse(localStorage.getItem(seenKey())) || seenFallback; } catch (error) { return seenFallback; }
}

// Called with the time of the newest message of the thread as it was shown.
function markSeen(stick, at) {
  const seen = seenMessages();
  // Another tab may have read further already: the marker only moves forward.
  if (!at || (seen[stick.stick_id] && Date.parse(seen[stick.stick_id]) >= Date.parse(at))) return;
  seen[stick.stick_id] = at;
  seenFallback = seen;
  try { localStorage.setItem(seenKey(), JSON.stringify(seen)); } catch (error) { /* kept until the page closes */ }
}

function unreadMessages(stick) {
  if (!stick.last_message_at) return false;
  const seen = seenMessages()[stick.stick_id];
  return !seen || Date.parse(stick.last_message_at) > Date.parse(seen);
}

// Each request gets a number, and only the newest answer for a stick is kept.
let threadAsks = 0;

async function fetchThread(stick) {
  const before = threads.get(stick.stick_id);
  const ask = ++threadAsks;
  threads.set(stick.stick_id, { at: Date.now(), ask, data: before ? before.data : null, failed: false });
  let data = before ? before.data : null;
  let failed = false;
  try {
    const response = await fetch("/api/v1/orgs/" + encodeURIComponent(org) + "/sticks/" + encodeURIComponent(stick.stick_id) + "/messages", { cache: "no-store" });
    if (!response.ok) throw new Error("HTTP " + response.status);
    data = await response.json();
  } catch (error) {
    failed = true;
  }
  if (threads.get(stick.stick_id)?.ask !== ask) return;
  threads.set(stick.stick_id, { at: Date.now(), ask, data, failed });
  render();
}

// `state` is the draft being sent: the announcement's, or the reply to one stick.
async function sendMessage(ids, state) {
  state.busy = true;
  const sent = state.text;
  const era = msg.era;
  // The panel is rebuilt on every draw, so an announcement is spoken from a region that stays in the page.
  const speak = (text) => { if (state === msg) document.getElementById("msg-status").textContent = text; };
  // The outcome of an announcement says whom it is about: another conversation may be open by then.
  const named = state === msg ? sticks.filter((s) => ids.includes(s.stick_id)).map(teamName) : [];
  const about = named.length ? "To " + named.slice(0, 5).join(", ") + (named.length > 5 ? " and " + (named.length - 5) + " more" : "") + ": " : "";
  speak("Sending the announcement…");
  render();
  let result = null;
  try {
    result = await call("POST", "/api/v1/orgs/" + encodeURIComponent(org) + "/messages", { text: sent.trim(), stick_ids: ids });
  } catch (error) { /* the Hub could not be reached; the draft stays */ }
  // A reply's draft outlives the reset, so it must not stay waiting. The announcement's draft was
  // reset, and its flag may already belong to a newer send.
  if (msg.era !== era) {
    if (state !== msg) { state.busy = false; render(); }
    return;
  }
  state.busy = false;
  if (!result) {
    state.note = "The Hub could not be reached. The message may not have been sent; please check the thread before sending it again.";
    state.bad = true;
  } else if (result.ok) {
    const skipped = result.data.skipped.length;
    // What was typed while the message was on its way is not lost, and a draft nobody received stays.
    if (state.text === sent && result.data.sent > 0) state.text = "";
    state.bad = skipped > 0;
    state.note = "Sent to " + result.data.sent + (result.data.sent === 1 ? " stick" : " sticks") + ". Each stick receives it with its next heartbeat." +
      (skipped ? " Not sent to " + skipped + ": " + result.data.skipped.slice(0, 3).map((s) => s.error).join(" ") : "");
    for (const id of ids) threads.delete(id);
  } else {
    state.note = (result.data && result.data.error) || "The message could not be sent (HTTP " + result.status + ").";
    state.bad = true;
  }
  if (about) state.note = about + state.note;
  speak(state.note);
  render();
}

// The conversation with one stick, as the Messages page and the stick's popup show it. Showing it
// marks it read.
function threadLog(stick, surface) {
  const cached = threads.get(stick.stick_id);
  if (!cached || Date.now() - cached.at > REFRESH_MS) void fetchThread(stick);
  const log = el("div", "msg-thread");
  log.setAttribute("role", "log");
  // A new element has no height until it is on the page: the key lets keepUi place it then.
  log.dataset.scroll = "thread:" + surface + ":" + stick.stick_id + (cached && cached.data ? "" : ":loading");
  log.setAttribute("aria-label", "Messages of " + teamName(stick));
  if (!cached || !cached.data) {
    log.appendChild(cached && cached.failed ? el("p", "muted", "The messages could not be loaded.") : skeleton());
  } else if (!cached.data.length) {
    log.appendChild(el("p", "muted", "No messages yet."));
  }
  const shownItems = cached && cached.data ? cached.data : [];
  markSeen(stick, shownItems.filter((item) => item.from === "stick").map((item) => item.at).pop());
  for (const item of shownItems) {
    const bubble = el("div", "msg-bubble" + (item.from === "organizer" ? " mine" : ""), item.text);
    bubble.appendChild(el("small", "", [item.from === "organizer" ? item.by : "Contestant", new Date(item.at).toLocaleString(), item.state && item.state !== "done" ? item.state : ""].filter(Boolean).join(" · ")));
    log.appendChild(bubble);
  }
  return log;
}

// A conversation and a box to reply to it: the Messages tab of a stick's popup, and the Messages page.
// One draft per stick, so a send still on its way never touches another stick's draft.
const replies = new Map();
const QUICK_REPLIES = ["We are coming to you.", "Please check the statement again.", "Received."];
function stickMessages(stick, key = "reply", quick = false) {
  const panel = el("div", "stack");
  if (!replies.has(stick.stick_id)) replies.set(stick.stick_id, { text: "", busy: false, note: "", bad: false });
  const reply = replies.get(stick.stick_id);
  panel.appendChild(threadLog(stick, key));
  if (!isAdmin()) {
    panel.appendChild(el("p", "muted", "Only an administrator or owner can send messages."));
    return panel;
  }
  const text = el("textarea", "input");
  text.maxLength = 500;
  text.rows = 3;
  text.value = reply.text;
  text.dataset.key = key + "-text";
  text.placeholder = "Write a reply to this team…";
  text.setAttribute("aria-label", "Reply to " + teamName(stick));
  const send = el("button", "btn pri", "Send");
  send.type = "button";
  send.dataset.key = key + "-send";
  send.disabled = reply.busy || !reply.text.trim();
  text.addEventListener("input", () => { reply.text = text.value; send.disabled = reply.busy || !reply.text.trim(); });
  send.addEventListener("click", () => sendMessage([stick.stick_id], reply));
  if (quick) {
    const bar = el("div", "cmd-bar");
    // A ready answer fills an empty box, or is added to what is there: nothing is sent or lost.
    QUICK_REPLIES.forEach((words, n) => bar.appendChild(act(words, key + "-quick:" + n, () => {
      reply.text = (reply.text.trim() ? reply.text.trim() + " " + words : words).slice(0, 500);
      render(key + "-text");
    })));
    panel.appendChild(bar);
  }
  panel.appendChild(text);
  panel.appendChild(send);
  if (reply.note) panel.appendChild(el("p", reply.bad ? "bad" : "hint", reply.note));
  return panel;
}

// The laptop's battery, only while the stick is online and reports one (a PC has none). The Hub's
// "Battery N%" warning below 20% while not charging is the alert; the gauge shows the level by its fill and tint.
function batteryPill(stick) {
  const battery = stick.online && stick.last?.battery;
  if (!battery) return [];
  const { percent, charging } = battery;
  const tone = charging ? "on" : percent < 20 ? "off" : percent < 40 ? "warn" : "new";
  const pill = el("span", "pill batt " + tone);
  const label = "Battery " + percent + "%" + (charging ? ", charging" : "");
  pill.setAttribute("role", "img");
  pill.setAttribute("aria-label", label);
  pill.title = label;
  const gauge = el("span", "batt-gauge");
  const fill = el("i");
  fill.style.width = percent + "%";
  gauge.appendChild(fill);
  pill.append(gauge, el("span", "", percent + "%"));
  if (charging) pill.appendChild(el("span", "batt-bolt"));
  return [pill];
}

// What the stick is recording, from its latest report; an offline stick's last word may be old.
function recorderPill(stick) {
  if (!stick.online || !stick.last) return el("span", "pill new", "Recording unknown");
  const { recorder, recording_mode: mode } = stick.last;
  if (recorder === "recording") return el("span", "pill info", mode === "snapshots" ? "Screenshots only" : "Recording video");
  if (recorder === "off") return el("span", "pill new", "Not recording");
  return el("span", "pill warn", "Recorder " + recorder);
}

const machineOf = (stick) => (stick.machine_number ? "Machine " + stick.machine_number : "");

// One stick in the list of conversations.
function messageRow(stick, ticked) {
  const row = el("div", "msg-row" + (ticked ? " ticked" : ""));
  if (isAdmin()) {
    const pick = el("input");
    pick.type = "checkbox";
    pick.checked = ticked;
    pick.dataset.key = "msg-check:" + stick.stick_id;
    pick.setAttribute("aria-label", "Select " + teamName(stick));
    pick.addEventListener("change", () => { if (pick.checked) msg.picked.add(stick.stick_id); else msg.picked.delete(stick.stick_id); msg.note = ""; render(); });
    row.appendChild(pick);
  }
  const open = el("button", "msg-pick");
  open.type = "button";
  open.dataset.key = "msg-open:" + stick.stick_id;
  if (stick.stick_id === msg.open && !msg.picked.size) open.setAttribute("aria-current", "true");
  const top = el("span", "msg-line");
  top.appendChild(el("b", "", teamName(stick)));
  if (unreadMessages(stick)) top.appendChild(el("span", "pill info", "New message"));
  open.appendChild(top);
  open.appendChild(el("span", "msg-meta", [stick.reported_person, stick.site, machineOf(stick)].filter(Boolean).join(" · ")));
  if (stick.last_message_at) open.appendChild(el("span", "msg-meta", "Wrote " + new Date(stick.last_message_at).toLocaleString([], DAY_FORMAT)));
  open.addEventListener("click", () => {
    // Opening one conversation ends an announcement, so what is typed next goes only where it shows.
    msg.open = stick.stick_id; msg.picked.clear(); msg.note = "";
    // The address names the thread, so it can be shared or reloaded.
    history.replaceState(null, "", "/messages?stick=" + encodeURIComponent(stick.stick_id));
    render("msg-open:" + stick.stick_id);
  });
  row.appendChild(open);
  return row;
}

// One message for every ticked stick.
function announcement(targets) {
  const box = el("div", "stack");
  const head = el("div", "msg-announce");
  head.appendChild(el("h2", "ck-h2", targets.length === 1 ? "Message to " + teamName(targets[0]) : "Announcement to " + targets.length + " sticks"));
  head.appendChild(el("p", "", "Each team gets it in its own conversation. Replies come back one by one."));
  box.appendChild(head);
  const chips = el("div", "msg-chips");
  for (const stick of targets) {
    const chip = el("span", "ck-chip", teamName(stick) + (stick.machine_number ? " · " + stick.machine_number : ""));
    const drop = el("button", "msg-drop", "×");
    drop.type = "button";
    drop.dataset.key = "msg-drop:" + stick.stick_id;
    drop.setAttribute("aria-label", "Remove " + teamName(stick));
    drop.addEventListener("click", () => { msg.picked.delete(stick.stick_id); msg.note = ""; render(msg.picked.size ? "msg-text" : "msg-all"); });
    chip.appendChild(drop);
    chips.appendChild(chip);
  }
  box.appendChild(chips);
  const text = el("textarea", "input");
  text.maxLength = 500;
  text.rows = 5;
  text.value = msg.text;
  text.dataset.key = "msg-text";
  text.placeholder = "Write the announcement…";
  text.setAttribute("aria-label", "Announcement");
  const send = el("button", "btn pri", "Send to " + targets.length + (targets.length === 1 ? " stick" : " sticks"));
  send.type = "button";
  send.dataset.key = "msg-send";
  send.disabled = msg.busy || !msg.text.trim();
  text.addEventListener("input", () => { msg.text = text.value; send.disabled = msg.busy || !msg.text.trim(); });
  // The ticked sticks and nothing else, read when the button is pressed.
  send.addEventListener("click", () => sendMessage([...msg.picked], msg));
  box.appendChild(text);
  const bar = el("div", "cmd-bar");
  bar.append(send, act("Cancel", "msg-cancel", () => { msg.picked.clear(); msg.note = ""; render("msg-all"); }));
  box.appendChild(bar);
  if (msg.note) box.appendChild(el("p", msg.bad ? "bad" : "hint", msg.note));
  return box;
}

function drawMessages() {
  drawMsgPanel();
  const active = sticks.filter((s) => !isInactive(s));
  const unread = active.filter(unreadMessages).length;
  const badge = document.getElementById("nav-msg-count");
  badge.hidden = unread === 0;
  badge.textContent = unread;
  badge.setAttribute("aria-label", unread + " unread");
  const box = document.getElementById("messages");
  if (document.getElementById("view-messages").hidden) return;
  box.replaceChildren();
  // A link to /messages?stick=<id> opens that thread once the sticks are known.
  if (msg.want && sticksLoaded) {
    if (active.some((s) => s.stick_id === msg.want)) { msg.open = msg.want; msg.picked.clear(); msg.note = ""; }
    msg.want = null;
  }
  // A stick that was archived or belongs to another organization is no longer a recipient.
  if (sticksLoaded) for (const id of [...msg.picked]) if (!active.some((s) => s.stick_id === id)) msg.picked.delete(id);
  const stick = active.find((s) => s.stick_id === msg.open) || null;
  if (!stick && !msg.want) msg.open = null;

  const side = el("div", "card msg-side");
  if (isAdmin()) {
    side.appendChild(act("Announce to everyone", "msg-everyone", () => {
      for (const s of active) msg.picked.add(s.stick_id);
      msg.note = "";
      render("msg-text");
    }, "btn pri"));
  }
  const search = el("input", "input");
  search.type = "search";
  search.value = msg.query;
  search.dataset.key = "msg-search";
  search.setAttribute("aria-label", "Search sticks");
  search.placeholder = "Search team, person or machine";
  search.addEventListener("input", () => { msg.query = search.value; render(); });
  side.appendChild(search);
  const filters = el("div", "cmd-bar");
  for (const [only, label] of [[false, "All"], [true, "Unread · " + unread]]) {
    const button = act(label, "msg-filter:" + only, () => { msg.unread = only; render(); }, msg.unread === only ? "btn sm pri" : "btn sm");
    button.setAttribute("aria-pressed", String(msg.unread === only));
    filters.appendChild(button);
  }
  side.appendChild(filters);
  const query = msg.query.trim().toLowerCase();
  // Unread first, then whoever wrote last.
  const wrote = (s) => Date.parse(s.last_message_at) || 0;
  const shown = active.filter((s) => (!msg.unread || unreadMessages(s) || s.stick_id === msg.open) &&
    (!query || [teamName(s), s.reported_person, s.stick_id, s.machine_number, s.current_user].join(" ").toLowerCase().includes(query)))
    .sort((a, b) => Number(unreadMessages(b)) - Number(unreadMessages(a)) || wrote(b) - wrote(a) || (a.machine_number ?? 0) - (b.machine_number ?? 0));
  if (isAdmin()) {
    const all = el("label", "check", " Select all shown");
    const check = el("input");
    check.type = "checkbox";
    check.checked = shown.length > 0 && shown.every((s) => msg.picked.has(s.stick_id));
    check.dataset.key = "msg-all";
    check.addEventListener("change", () => {
      for (const s of shown) if (check.checked) msg.picked.add(s.stick_id); else msg.picked.delete(s.stick_id);
      msg.note = "";
      render();
    });
    all.prepend(check);
    side.appendChild(all);
  }
  const list = el("div", "msg-list");
  list.dataset.scroll = "msg-list";
  for (const s of shown) list.appendChild(messageRow(s, msg.picked.has(s.stick_id)));
  if (!shown.length) list.appendChild(!sticksLoaded ? skeleton(5) : el("p", "muted", msg.unread ? "Nothing unread." : "No sticks."));
  side.appendChild(list);
  if (isAdmin()) side.appendChild(el("p", "hint", "Tick teams to write them all one message."));
  box.appendChild(side);

  const main = el("div", "card msg-main");
  const targets = active.filter((s) => msg.picked.has(s.stick_id));
  // An announcement left while on its way still says how it went: some sticks may not have got it.
  if (!targets.length && (msg.busy || msg.note)) {
    main.appendChild(el("p", msg.bad ? "bad" : "hint", msg.busy ? "Sending the announcement…" : msg.note));
  }
  if (targets.length) {
    main.appendChild(announcement(targets));
  } else if (stick) {
    const head = el("div", "msg-head");
    const who = el("div", "grow");
    who.appendChild(el("h2", "ck-h2", teamName(stick)));
    const person = stick.reported_person || stick.current_user;
    who.appendChild(el("span", "msg-meta", [stick.site, machineOf(stick), person ? "signed in as " + person : ""].filter(Boolean).join(" · ")));
    head.append(who, statusPill(stick), recorderPill(stick), act("Open stick", "msg-stick", () => { navigate("/sticks"); selectStick(stick.stick_id); }));
    main.append(head, stickMessages(stick, "msg-reply", true));
  } else {
    main.appendChild(el("p", "muted", "Please select a stick to read its messages."));
    if (!isAdmin()) main.appendChild(el("p", "muted", "Only an administrator or owner can send messages."));
  }
  box.appendChild(main);
}

// The messages panel: the stick panel's way of opening (right side, 420px, Expand to full screen beside the
// sidebar), with the conversations of all sticks. It is moved only by a click: the classes are set by the click and
// cleared when the animation ends, so the redraw every few seconds never replays them.
const mpDialog = document.getElementById("mp-dialog");
const mpState = { full: false, stick: null, opener: null, fade: false };

function closeMp() {
  if (!mpDialog.open || mpDialog.classList.contains("is-leaving")) return;
  const finish = () => {
    mpDialog.classList.remove("is-leaving");
    if (mpDialog.open) mpDialog.close();
  };
  if (!slowMotion()) return finish();
  mpDialog.classList.add("is-leaving");
  // animationend ends it; the timer is for a hidden tab, where no animation event comes.
  setTimeout(finish, 400);
}

mpDialog.addEventListener("animationend", (event) => {
  if (event.target !== mpDialog || event.pseudoElement) return;
  mpDialog.classList.remove(event.animationName === "detail-out" ? "is-leaving" : "is-entering");
  if (event.animationName === "detail-out" && mpDialog.open) mpDialog.close();
});
mpDialog.addEventListener("close", () => {
  mpState.stick = null;
  mpState.full = false;
  mpDialog.classList.remove("is-entering", "is-leaving");
  mpDialog.dataset.mode = "panel";
  const back = mpState.opener && mpState.opener.isConnected ? mpState.opener : document.getElementById("act-messages");
  mpState.opener = null;
  render();
  if (back && !back.hidden) back.focus({ preventScroll: true });
});
// Esc folds the full screen back to the side panel first, then closes.
mpDialog.addEventListener("cancel", (event) => {
  event.preventDefault();
  if (mpState.full) setMpFull(false); else closeMp();
});
closeOnBackdrop(mpDialog, closeMp);

function fitMp() {
  const rail = document.querySelector(".ck-rail");
  mpDialog.style.setProperty("--detail-w", Math.max(0, innerWidth - (rail ? Math.max(0, rail.getBoundingClientRect().right) : 0)) + "px");
}
window.addEventListener("resize", () => { if (mpState.full) fitMp(); });

function setMpFull(full) {
  mpState.full = full;
  if (full) fitMp();
  mpState.fade = true;
  render("mp-size");
}

// `id` opens that stick's conversation; without it, the list of conversations.
function openMp(id) {
  mpState.stick = id || null;
  const opening = !mpDialog.open;
  if (opening) mpState.opener = document.activeElement;
  // Opened first: the panel is drawn only while it is open.
  if (opening) {
    if (slowMotion()) mpDialog.classList.add("is-entering");
    mpDialog.showModal();
  }
  render();
  if (opening) document.querySelector("#mp button")?.focus();
}
document.getElementById("act-messages").addEventListener("click", () => openMp(null));

const MP_LIST_LIMIT = 8;

function mpList(active) {
  const wrote = (s) => Date.parse(s.last_message_at) || 0;
  const list = el("div", "stack");
  list.dataset.scroll = "mp-list";
  const sorted = [...active].sort((a, b) => Number(unreadMessages(b)) - Number(unreadMessages(a)) || wrote(b) - wrote(a) || (a.machine_number ?? 0) - (b.machine_number ?? 0));
  for (const s of sorted.slice(0, MP_LIST_LIMIT)) {
    const row = el("button", "msg-pick");
    row.type = "button";
    row.dataset.key = "mp-open:" + s.stick_id;
    if (s.stick_id === mpState.stick) row.setAttribute("aria-current", "true");
    const top = el("span", "msg-line");
    top.appendChild(el("b", "", teamName(s)));
    if (unreadMessages(s)) top.appendChild(el("span", "pill info", "New message"));
    row.append(top, el("span", "msg-meta", s.last_message_at ? "Wrote " + new Date(s.last_message_at).toLocaleString([], DAY_FORMAT) : "No messages yet"));
    row.addEventListener("click", () => { mpState.stick = s.stick_id; mpState.fade = true; render("mp-back"); });
    list.appendChild(row);
  }
  if (sorted.length > MP_LIST_LIMIT) {
    const more = act("+" + (sorted.length - MP_LIST_LIMIT) + " more on the Messages page", "mp-more", () => { closeMp(); navigate("/messages"); });
    list.appendChild(more);
  }
  if (!sorted.length) list.appendChild(sticksLoaded ? el("p", "muted", "No sticks yet.") : skeleton(3));
  return list;
}

function drawMsgPanel() {
  if (!mpDialog.open) return;
  const box = document.getElementById("mp");
  const active = sticks.filter((s) => !isInactive(s));
  const stick = active.find((s) => s.stick_id === mpState.stick) || null;
  // A stick archived while its conversation is open is no longer there to write to.
  if (!stick) mpState.stick = null;
  mpDialog.dataset.mode = mpState.full ? "full" : "panel";
  const head = el("div", "detail-head");
  const who = el("div", "detail-who");
  if (stick && !mpState.full) {
    const back = iconButton("Back to conversations", "i-chevron-left");
    back.dataset.key = "mp-back";
    back.addEventListener("click", () => { mpState.stick = null; mpState.fade = true; render("mp-size"); });
    head.appendChild(back);
  }
  const line = el("div", "row");
  line.appendChild(el("h2", "", stick ? teamName(stick) : "Messages"));
  if (stick) line.appendChild(statusPill(stick));
  who.appendChild(line);
  if (stick) who.appendChild(el("span", "muted", [machineOf(stick), stick.site].filter(Boolean).join(" · ")));
  head.appendChild(who);
  const size = iconButton(mpState.full ? "Back to side panel" : "Expand to full screen", mpState.full ? "i-minimize" : "i-maximize");
  size.dataset.key = "mp-size";
  size.addEventListener("click", () => setMpFull(!mpState.full));
  head.appendChild(size);
  const close = iconButton("Close", "i-x");
  close.addEventListener("click", closeMp);
  head.appendChild(close);
  // The sticks' announcements and the contests' notes are on the page; the panel is for the conversations.
  const thread = stick ? stickMessages(stick, "mp-reply") : el("p", "muted", "Select a team to read its messages.");
  const swap = mpState.fade && slowMotion();
  mpState.fade = false;
  const main = el("div", "stack" + (swap ? " swap-in" : ""));
  if (swap) main.addEventListener("animationend", (e) => { if (e.target === main) main.classList.remove("swap-in"); });
  main.appendChild(thread);
  box.dataset.scroll = "mp:" + (stick ? stick.stick_id : "");
  box.replaceChildren(head);
  if (mpState.full) {
    const split = el("div", "mp-split");
    const left = el("div", "stack mp-left");
    left.dataset.scroll = "mp-left";
    left.appendChild(mpList(active));
    main.classList.add("mp-right");
    split.append(left, main);
    box.appendChild(split);
  } else {
    box.appendChild(stick ? main : mpList(active));
  }
}

// Actions: one action for the chosen sticks. It becomes the ordinary command of each stick, so the
// progress is read from those commands; the Hub says why a stick was skipped (offline, or no support).
// Each group: its title, and its buttons as [type, label, what a stick must support].
const BATCH_GROUPS = [
  // [type, what the run is called, the capability a stick reports, the button's own words]
  ["Screen", [["lock_screen", "Lock screens", null, "Lock"], ["unlock_screen", "Unlock screens", "screen_unlock", "Unlock"]]],
  ["Recording", [["start_recording", "Start recording", "recording_control", "Start"], ["stop_recording", "Stop recording", "recording_control", "Stop"], ["screenshot", "Take screenshot", "screenshot", "Screenshot"]]],
  ["Contestants", [["message", "Send message…", null, "Send message…"]]],
  // No run of its own: the pause form below has its own request.
  ["Contest", []],
  ["Power", [["shutdown", "Shut down computers…", null, "Shut down computers…"]]],
];
const BATCH_ACTIONS = BATCH_GROUPS.flatMap(([, actions]) => actions);
const batchLabel = (type) => BATCH_ACTIONS.find(([t]) => t === type)[1].replace("…", "");
// Ending something: the person confirms the number of sticks first (the Hub checks it too).
const BATCH_CONFIRM = new Set(["shutdown", "unlock_screen", "stop_recording"]);
// `asking` is the action waiting for a confirmation, `writing` the open message box, `ran` the last run.
const emptyBatch = () => ({ pausing: false, minutes: "10", reason: "", picked: new Set(), query: "", contest: "", room: "", show: "all", more: false, panelIn: false, writing: false, text: "", asking: null, busy: false, note: "", bad: false, result: null, ran: null, states: new Map(), timer: null });
const batch = emptyBatch();

// A batch belongs to one account in one organization: its result names sticks, and its poll asks the current one.
function resetBatch() {
  resetMessages();
  clearTimeout(batch.timer);
  Object.assign(batch, emptyBatch());
  document.getElementById("batch-status").textContent = "";
  // The rows drawn from it too: the view may be shown again before anything redraws it.
  document.getElementById("actions").replaceChildren();
}

const batchSticks = () => sticks.filter((s) => !isInactive(s));
const batchTargets = () => batchSticks().filter((s) => batch.picked.has(s.stick_id));

// `words` is what a message says: the draft, or what was sent before when it is retried.
async function runBatch(type, words = batch.text.trim()) {
  const targets = batchTargets();
  const action = type === "message" ? { type, text: words } : { type };
  batch.busy = true;
  batch.asking = null;
  batch.note = "";
  // The page is rebuilt on every draw, so the outcome is spoken from a region that stays in it.
  const speak = (words) => { document.getElementById("batch-status").textContent = words; };
  speak("Sending…");
  render();
  const states = batch.states;
  let result = null;
  try {
    result = await call("POST", "/api/v1/orgs/" + encodeURIComponent(org) + "/batches", { stick_ids: targets.map((s) => s.stick_id), actions: [action], confirm: targets.length });
  } catch (error) { /* the Hub could not be reached */ }
  // Reset while it was on its way: the answer is no longer for what is on the screen.
  if (batch.states !== states) return;
  batch.busy = false;
  if (!result) {
    batch.note = "The Hub could not be reached. The action may not have been sent; please check the sticks before running it again.";
    batch.bad = true;
  } else if (result.ok) {
    batch.result = result.data;
    batch.ran = { type, text: action.text, at: new Date() };
    // The message is on its way: the box closes, so it is not sent twice by habit. What was typed
    // since is not it, and stays.
    if (type === "message" && batch.text.trim() === action.text) { batch.writing = false; batch.text = ""; }
    batch.states = new Map();
    batch.note = "";
    batch.bad = false;
    void pollBatch();
  } else {
    batch.note = (result.data && result.data.error) || "The actions could not be sent (HTTP " + result.status + ").";
    batch.bad = true;
  }
  speak(batch.note || batchLabel(type) + ": " + batch.result.queued + " queued, " + batch.result.skipped + " skipped.");
  render();
}

const BATCH_DONE = new Set(["done", "failed", "refused", "expired"]);
const batchOpen = (result) => result.items.some((i) => i.command_id && !BATCH_DONE.has(batch.states.get(i.command_id)));

// Reads the commands of the batch every few seconds until each is settled; a stick answers at its heartbeat.
async function pollBatch() {
  clearTimeout(batch.timer);
  const asked = batch.result;
  if (!asked) return;
  for (const item of asked.items.filter((i) => i.command_id && !BATCH_DONE.has(batch.states.get(i.command_id)))) {
    try {
      const response = await fetch("/api/v1/orgs/" + encodeURIComponent(org) + "/commands/" + encodeURIComponent(item.command_id), { cache: "no-store" });
      if (response.ok) batch.states.set(item.command_id, (await response.json()).state);
    } catch (error) { /* tried again at the next round */ }
    if (batch.result !== asked) return;
  }
  render();
  if (batchOpen(asked)) batch.timer = setTimeout(pollBatch, 4000);
}

function batchStatus(item) {
  if (item.status === "skipped") return "Skipped";
  const state = batch.states.get(item.command_id) || "queued";
  return { queued: "Queued", delivered: "Sent", done: "Done", failed: "Failed", refused: "Refused", expired: "Expired" }[state] || state;
}

// Runs an action, or asks first when it ends something. A message is written first.
function startBatch(type, words) {
  batch.note = "";
  if (BATCH_CONFIRM.has(type)) { batch.asking = type; batch.writing = false; render("act:batch-cancel"); }
  else void runBatch(type, words);
}

// The added sites and a replaced whole list are applied, and reported, separately.
const waitingSites = (stick) => stick.sites_state === "pending" || stick.firewall.state === "pending";
function batchSitesCell(stick) {
  if (waitingSites(stick)) return el("span", "pill warn", "Firewall " + WALL_STATES.pending[0]);
  const whole = sitesPill(stick);
  if (whole) return whole;
  if (!stick.sites_state) return "Unknown";
  if (!stick.allowed_sites.length) return "No extra sites";
  if (stick.sites_state === "applied") return el("span", "pill on", "Extra sites applied");
  const outdated = el("span", "pill new", "Outdated image");
  outdated.title = "Extra sites need a newer Keeper OS image";
  return outdated;
}
const notRecording = (stick) => stick.online && stick.last?.recorder !== "recording";
const BATCH_SHOW = { all: () => true, online: (s) => s.online, offline: isOffline, recording: (s) => s.online && s.last?.recorder === "recording", quiet: notRecording, sites: waitingSites };

function showSticks(value) {
  batch.show = batch.show === value ? "all" : value;
  render();
}

// The numbers at the top; each one also filters the table.
function batchTiles(active) {
  const tiles = el("div", "ck-tiles");
  for (const [value, label, tone] of [["online", "Online", "ok"], ["offline", "Offline", "danger"], ["recording", "Recording", "info"], ["sites", "Sites waiting to apply", "warn"]]) {
    const tile = el("button", "ck-tile ck-tile--" + tone);
    tile.type = "button";
    tile.dataset.key = "batch-tile:" + value;
    tile.setAttribute("aria-pressed", String(batch.show === value));
    tile.append(el("span", "ck-tile-label", label), el("span", "ck-tile-value", String(active.filter(BATCH_SHOW[value]).length)));
    tile.addEventListener("click", () => showSticks(value));
    tiles.appendChild(tile);
  }
  return tiles;
}

function batchTools(active) {
  const tools = el("div", "act-tools");
  const search = el("input", "input");
  search.type = "search";
  search.value = batch.query;
  search.dataset.key = "batch-search";
  search.setAttribute("aria-label", "Search sticks");
  search.placeholder = "Find a team, person or machine";
  search.addEventListener("input", () => { batch.query = search.value; render(); });
  tools.appendChild(search);
  const choose = (key, label, all, names, value, set) => {
    const pick = el("select", "input");
    pick.dataset.key = key;
    pick.setAttribute("aria-label", label);
    pick.appendChild(new Option(all, "", false, value === ""));
    for (const name of names) pick.appendChild(new Option(name, name, false, value === name));
    pick.addEventListener("change", () => { set(pick.value); render(); });
    tools.appendChild(pick);
  };
  const names = (field) => [...new Set(active.map((s) => s[field]).filter(Boolean))].sort((a, b) => a.localeCompare(b));
  const contestNames = names("contest");
  if (contestNames.length > 0 || batch.contest) choose("batch-contest", "Contest", "All contests", contestNames, batch.contest, (v) => { batch.contest = v; });
  const rooms = names("site");
  if (rooms.length > 1 || batch.room) choose("batch-room", "Room", "All rooms", rooms, batch.room, (v) => { batch.room = v; });
  const seg = el("div", "ck-seg");
  seg.setAttribute("role", "radiogroup");
  seg.setAttribute("aria-label", "Which sticks");
  for (const [value, label] of [["all", "All " + active.length], ["online", "Online"], ["offline", "Offline"], ["quiet", "Not recording"]]) {
    const button = el("button", "", label);
    button.type = "button";
    button.setAttribute("role", "radio");
    button.setAttribute("aria-checked", String(batch.show === value));
    button.dataset.key = "act:batch-show:" + value;
    button.addEventListener("click", () => { batch.show = value; render(); });
    seg.appendChild(button);
  }
  tools.appendChild(seg);
  return tools;
}

// How an organizer hears about a stick that goes silent during the contest. Both are off until switched
// on here, and the browser asks for notifications only on that click, never when the page loads.
const offlineAlerts = { sound: false, notify: false };
try { Object.assign(offlineAlerts, JSON.parse(localStorage.getItem("ck-offline-alerts")) || {}); } catch (error) { /* both stay off */ }
const keepAlertChoice = () => { try { localStorage.setItem("ck-offline-alerts", JSON.stringify(offlineAlerts)); } catch (error) { /* lasts until the page closes */ } };

function alertSwitches() {
  const bar = el("div", "cmd-bar");
  const sound = act("Sound for offline alerts: " + (offlineAlerts.sound ? "on" : "off"), "alert-sound", () => {
    offlineAlerts.sound = !offlineAlerts.sound;
    keepAlertChoice();
    if (offlineAlerts.sound) beep();
    render();
  }, offlineAlerts.sound ? "btn sm pri" : "btn sm");
  sound.setAttribute("aria-pressed", String(offlineAlerts.sound));
  bar.appendChild(sound);
  if ("Notification" in window) {
    const notify = act("Notifications for offline alerts: " + (offlineAlerts.notify ? "on" : "off"), "alert-notify", async () => {
      if (!offlineAlerts.notify && Notification.permission !== "granted") {
        const answer = await Notification.requestPermission();
        if (answer !== "granted") { notice("The browser does not allow notifications from this page.", false); return; }
      }
      offlineAlerts.notify = !offlineAlerts.notify;
      keepAlertChoice();
      render();
    }, offlineAlerts.notify ? "btn sm pri" : "btn sm");
    notify.setAttribute("aria-pressed", String(offlineAlerts.notify));
    bar.appendChild(notify);
  }
  return bar;
}

// A short tone, made in the page so nothing is downloaded.
let audio = null;
function beep() {
  try {
    audio = audio || new AudioContext();
    const tone = audio.createOscillator();
    const gain = audio.createGain();
    tone.frequency.value = 880;
    gain.gain.value = 0.15;
    tone.connect(gain).connect(audio.destination);
    tone.start();
    tone.stop(audio.currentTime + 0.3);
  } catch (error) { /* no sound on this browser */ }
}

// The alerts already told about, by stick and start. The ones open when the page loads are not news.
let alertsKnown = null;
function announceOffline(list) {
  const open = list.filter((s) => !isInactive(s)).map((s) => [s, openOffline(s)]).filter(([, a]) => a && !a.hub_outage);
  const keys = new Set(open.map(([s, a]) => s.stick_id + "@" + a.from));
  if (alertsKnown === null) { alertsKnown = keys; return; }
  const fresh = open.filter(([s, a]) => !alertsKnown.has(s.stick_id + "@" + a.from));
  alertsKnown = keys;
  if (!fresh.length) return;
  if (offlineAlerts.sound) beep();
  if (offlineAlerts.notify && "Notification" in window && Notification.permission === "granted") {
    for (const [stick] of fresh) new Notification("Stick offline during the contest", { body: withPerson(stick) + (stick.site ? ", " + stick.site : ""), tag: "ck-offline-" + stick.stick_id });
  }
}

function batchShown(active) {
  const needle = batch.query.trim().toLowerCase();
  const matchesShow = BATCH_SHOW[batch.show] || BATCH_SHOW.all;
  return active.filter((s) => matchesShow(s) && (!batch.contest || s.contest === batch.contest) && (!batch.room || s.site === batch.room) &&
    (!needle || [teamName(s), s.reported_person, s.stick_id, s.machine_number, s.current_user].join(" ").toLowerCase().includes(needle)))
    .sort((a, b) => (a.machine_number ?? 0) - (b.machine_number ?? 0));
}

// Ticking from 0 to some opens the side panel: that click, and only that one, plays its entrance.
function pickSticks(ids, on) {
  if (on && batch.picked.size === 0 && ids.length) batch.panelIn = true;
  for (const id of ids) if (on) batch.picked.add(id); else batch.picked.delete(id);
  batch.asking = null;
  render();
}

function batchBar(shown) {
  const bar = el("div", "act-bar");
  const hidden = batchTargets().filter((s) => !shown.includes(s)).length;
  bar.setAttribute("role", "status");
  bar.append(el("b", "", batch.picked.size + " selected"), el("span", "", " · " + hidden + " hidden by the filter"));
  const grow = el("span", "grow");
  bar.appendChild(grow);
  bar.append(act("Select all " + shown.length, "batch-select-all", () => pickSticks(shown.map((s) => s.stick_id), true), "btn sm ghost"), act("Clear", "batch-clear", () => pickSticks([...batch.picked], false), "btn sm ghost"));
  return bar;
}

// What a click on a row of `order` picks, as [ids, on]. Shift+click sets the rows from the last clicked one to this
// one to this row's new state; any other click (Ctrl/Cmd+click too) toggles this row alone.
function rangePick(order, anchor, id, picked, shift) {
  const on = !picked.has(id);
  const from = shift ? order.indexOf(anchor) : -1;
  const to = order.indexOf(id);
  if (from < 0 || to < 0) return [[id], on];
  return [order.slice(Math.min(from, to), Math.max(from, to) + 1), on];
}

// A click on a control inside a row does what that control does, and a click that ends a text drag picks nothing.
function rowClickPicks(target, box, dragged) {
  const control = target.closest("a,button,input,select,textarea,summary,[data-no-select]");
  return (!control || control === box) && !dragged;
}

function batchTable(shown) {
  const wrap = el("div", "ck-table-wrap");
  const table = el("table", "ck-table");
  table.setAttribute("aria-label", "Sticks and their state");
  const head = el("tr");
  const first = el("th", "ck-td-check");
  first.scope = "col";
  if (isAdmin()) {
    const all = el("input", "ck-checkbox");
    all.type = "checkbox";
    all.checked = shown.length > 0 && shown.every((s) => batch.picked.has(s.stick_id));
    all.dataset.key = "batch-all";
    all.setAttribute("aria-label", "Select all shown sticks");
    all.addEventListener("change", () => pickSticks(shown.map((s) => s.stick_id), all.checked));
    first.appendChild(all);
  }
  head.appendChild(first);
  for (const name of ["Team", "Connection", "Recording", "Firewall", "Signed in"]) {
    const th = el("th", "", name);
    th.scope = "col";
    head.appendChild(th);
  }
  table.appendChild(el("thead")).appendChild(head);
  const body = table.appendChild(el("tbody"));
  for (const s of shown) {
    const row = body.appendChild(el("tr", batch.picked.has(s.stick_id) ? "is-selected" : ""));
    const check = cell(row, "", "ck-td-check");
    if (isAdmin()) {
      const box = el("input", "ck-checkbox");
      box.type = "checkbox";
      box.checked = batch.picked.has(s.stick_id);
      box.dataset.key = "batch-check:" + s.stick_id;
      box.setAttribute("aria-label", "Select " + teamName(s));
      box.addEventListener("keydown", (event) => { if (event.key === "Enter") { event.preventDefault(); box.click(); } });
      check.appendChild(box);
      // The whole row is the checkbox's target; its clicks (the box's own too) arrive here.
      row.dataset.clickable = "true";
      if (box.checked) row.dataset.selected = row.dataset.active = "true";
      // Shift would otherwise stretch a text selection to the clicked row.
      row.addEventListener("mousedown", (event) => { if (event.shiftKey && rowClickPicks(event.target, box, false)) event.preventDefault(); });
      // Space or Enter on the focused row picks it, like the box does.
      row.tabIndex = 0;
      row.dataset.key = "batch-row:" + s.stick_id;
      row.setAttribute("aria-selected", String(box.checked));
      row.addEventListener("keydown", (event) => {
        if (event.target !== row || (event.key !== " " && event.key !== "Enter")) return;
        event.preventDefault();
        batch.anchor = s.stick_id;
        pickSticks([s.stick_id], !batch.picked.has(s.stick_id));
      });
      row.addEventListener("click", (event) => {
        if (!rowClickPicks(event.target, box, String(document.getSelection() || "") !== "")) return;
        // The redraw sets the box; the browser must not flip it a second time.
        event.preventDefault();
        const [ids, on] = rangePick(shown.map((t) => t.stick_id), batch.anchor, s.stick_id, batch.picked, event.shiftKey);
        batch.anchor = s.stick_id;
        pickSticks(ids, on);
      });
    }
    const team = cell(row, "");
    team.append(el("b", "", teamName(s)), el("span", "act-sub", [s.site, machineOf(s)].filter(Boolean).join(" · ")));
    // The label is what a phone shows, where the row is a card and the column headings are gone.
    const person = el("span", "", s.reported_person || s.current_user || "Nobody signed in");
    const seen = el("span", "act-sub", s.last ? ago(s.last.seconds_ago) : "Never");
    const who = el("span");
    who.append(person, seen);
    for (const [label, value] of [["Connection", statusPill(s)], ["Recording", recorderPill(s)], ["Firewall", batchSitesCell(s)], ["Signed in", who]]) {
      cell(row, value).dataset.label = label;
    }
  }
  wrap.appendChild(table);
  if (!shown.length) wrap.appendChild(sticksLoaded ? el("p", "muted hub-pad", "No sticks match.") : skeleton(5));
  return wrap;
}

// What can be done with the chosen sticks, grouped by what it touches.
// What can be done with the chosen sticks, grouped by what it touches. The message form, the pause form and the
// question for an action that ends something open inside the group they belong to.
function batchPanel(targets) {
  const panel = el("section", "ck-panel act-panel");
  panel.setAttribute("aria-label", "Actions for the selected sticks");
  const count = el("div", "act-count");
  count.append(el("b", "", String(targets.length)), el("span", "", targets.length === 1 ? "stick selected" : "sticks selected"));
  panel.appendChild(count);
  for (const [title, actions] of BATCH_GROUPS) {
    const group = el("div", "act-group");
    const line = el("div", "act-line");
    line.appendChild(el("b", "", title));
    const flags = actions.map(([, , flag]) => flag).filter(Boolean);
    const notes = [...new Set(flags)].map((flag) => {
      const able = targets.filter((s) => s.last && s.last[flag] === true).length;
      const what = { screen_unlock: "can unlock", recording_control: "can start and stop", screenshot: "can take screenshots" }[flag];
      return able + " of " + targets.length + " " + what;
    });
    if (title === "Power") notes.push("Asks you to confirm");
    if (title === "Contestants") notes.push("Shown on the desktop");
    if (title === "Contest") notes.push(batch.contest || "Choose a contest in the list");
    line.appendChild(el("span", "act-sub", notes.join(" · ")));
    group.appendChild(line);
    const bar = el("div", "cmd-bar");
    for (const [type, , flag, short] of actions) {
      const start = type === "message" ? () => { batch.note = ""; batch.asking = null; batch.writing = true; render("batch-text"); } : () => startBatch(type);
      const button = act(short, "batch-do:" + type, start, type === "shutdown" ? "btn sm danger block" : type === "message" ? "btn sm pri" : "btn sm");
      button.disabled = batch.busy || !targets.length || (!!flag && !targets.some((s) => s.last && s.last[flag] === true));
      bar.appendChild(button);
    }
    if (title === "Contest") {
      const pause = act("Pause contest…", "batch-pause", () => { batch.note = ""; batch.pausing = true; render("batch-minutes"); });
      pause.disabled = batch.busy || !batch.contest;
      bar.appendChild(pause);
    }
    group.appendChild(bar);
    if (title === "Contestants" && batch.writing) group.appendChild(batchMessage(targets));
    if (title === "Contest" && batch.pausing && batch.contest) group.appendChild(batchPause());
    if (batch.asking && actions.some(([type]) => type === batch.asking)) group.appendChild(batchConfirm(targets));
    panel.appendChild(group);
  }
  if (batch.note) panel.appendChild(el("p", batch.bad ? "bad" : "hint", batch.note));
  // Set by the click that opened the panel and cleared when the animation ends: the redraw never replays it.
  if (batch.panelIn && slowMotion()) {
    panel.classList.add("side-in");
    panel.addEventListener("animationend", () => panel.classList.remove("side-in"), { once: true });
  }
  batch.panelIn = false;
  return panel;
}

// Every active stick of the chosen contest, as one organiser action.
async function pauseContest() {
  batch.busy = true;
  render();
  const states = batch.states; // resetBatch replaces it: a reply for another organization must not touch this one
  let result;
  try {
    result = await call("POST", "/api/v1/orgs/" + encodeURIComponent(org) + "/pauses", { contest: batch.contest, minutes: Number(batch.minutes) || 0, reason: batch.reason.trim() || null });
  } catch (error) {
    result = { ok: false, status: 0, data: { error: "The Hub did not answer, so the pause may or may not have started. Check the sticks before trying again." } };
  }
  if (states !== batch.states) return;
  batch.busy = false;
  batch.bad = !result.ok;
  batch.note = result.ok
    ? "Paused " + result.data.paused + " sticks." + (result.data.not_sent ? " " + result.data.not_sent + " of them were not told yet: check them." : "") + (result.data.failed.length ? " " + result.data.failed.length + " could not be paused: " + result.data.failed.map((f) => f.error).join(" ") : "")
    : (result.data && result.data.error) || "The pause failed (HTTP " + result.status + ").";
  if (result.ok) batch.pausing = false;
  render();
}

function batchPause() {
  const box = el("div", "stack act-form");
  box.appendChild(el("b", "", "Pause contest " + batch.contest));
  const minutes = el("input", "input");
  minutes.type = "number"; minutes.min = "1"; minutes.max = "120"; minutes.value = batch.minutes; minutes.dataset.key = "batch-minutes";
  minutes.setAttribute("aria-label", "Minutes of pause");
  minutes.addEventListener("input", () => { batch.minutes = minutes.value; });
  const reason = el("input", "input");
  reason.type = "text"; reason.maxLength = 200; reason.value = batch.reason; reason.dataset.key = "batch-reason";
  reason.placeholder = "Reason, shown on the screens";
  reason.setAttribute("aria-label", "Reason for the pause (shown on the screens)");
  reason.addEventListener("input", () => { batch.reason = reason.value; });
  const count = batchSticks().filter((s) => s.contest === batch.contest).length;
  const go = el("button", "btn pri sm", "Pause " + sticksOf(count));
  go.type = "button"; go.dataset.key = "batch-pause-go"; go.disabled = batch.busy;
  go.addEventListener("click", () => void pauseContest());
  const bar = el("div", "cmd-bar");
  bar.append(go, act("Cancel", "batch-pause-close", () => { batch.pausing = false; render("act:batch-pause"); }));
  box.append(minutes, reason, bar);
  return box;
}

function batchMessage(targets) {
  const box = el("div", "stack act-form");
  box.appendChild(el("b", "", "Message to " + sticksOf(targets.length)));
  const text = el("textarea", "input");
  text.maxLength = 500;
  text.rows = 3;
  text.value = batch.text;
  text.dataset.key = "batch-text";
  text.setAttribute("aria-label", "Message");
  text.placeholder = "Write the message…";
  const send = el("button", "btn pri sm", "Send to " + sticksOf(targets.length));
  send.type = "button";
  send.dataset.key = "batch-send";
  const left = el("span", "act-sub grow", batch.text.length + " of 500");
  const ready = () => !batch.busy && targets.length > 0 && batch.text.trim() !== "";
  send.disabled = !ready();
  text.addEventListener("input", () => { batch.text = text.value; left.textContent = text.value.length + " of 500"; send.disabled = !ready(); });
  send.addEventListener("click", () => void runBatch("message"));
  const bar = el("div", "cmd-bar");
  bar.append(send, act("Cancel", "batch-close", () => { batch.writing = false; render("act:batch-do:message"); }), left);
  box.append(text, bar);
  return box;
}

const batchFailed = (item) => ["Skipped", "Failed", "Refused", "Expired"].includes(batchStatus(item));

const BATCH_ROWS = 6;

function batchResult(result) {
  const box = el("section", "ck-panel act-last");
  const head = el("div", "act-ran");
  head.appendChild(el("b", "grow", "Last run"));
  const failed = result.items.filter(batchFailed);
  if (failed.length) {
    const retry = act("Retry the " + failed.length + " not done", "batch-retry", () => {
      // Only the sticks that did not do it; an action that ends something asks again, with the new number.
      batch.picked = new Set(failed.map((i) => i.stick_id));
      startBatch(batch.ran.type, batch.ran.text);
    });
    retry.disabled = batch.busy;
    head.appendChild(retry);
  }
  box.appendChild(head);
  const count = (...words) => result.items.filter((i) => words.includes(batchStatus(i))).length;
  box.appendChild(el("p", "hint", batchLabel(batch.ran.type) + " · " + sticksOf(result.targets) + " · " + batch.ran.at.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" }) + " · " +
    count("Done") + " done, " + count("Skipped") + " skipped, " + count("Failed", "Refused", "Expired") + " not done, " + count("Queued", "Sent") + " waiting."));
  const list = el("ul", "act-results");
  const clock = batch.ran.at.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
  for (const item of batch.more ? result.items : result.items.slice(0, BATCH_ROWS)) {
    const status = batchStatus(item);
    const [tone, words] = status === "Done" ? ["on", "done"] : batchFailed(item) ? ["off", status.toLowerCase()] : ["warn", "waiting for the next report"];
    const line = list.appendChild(el("li"));
    line.appendChild(el("span", "act-time", clock));
    const what = el("span", "act-what");
    what.append(el("b", "", item.name), " ", el("span", "pill " + tone, words));
    if (item.reason) what.appendChild(el("span", "act-sub", item.reason));
    line.appendChild(what);
  }
  box.appendChild(list);
  if (result.items.length > BATCH_ROWS) {
    box.appendChild(act(batch.more ? "Show fewer" : "+" + (result.items.length - BATCH_ROWS) + " more", "batch-more", () => { batch.more = !batch.more; render("act:batch-more"); }, "btn sm ghost"));
  }
  if (result.batch) box.appendChild(el("p", "act-sub", "Kept in the history as one Global entry for " + sticksOf(result.targets) + "."));
  return box;
}

function batchConfirm(targets) {
  const ask = el("div", "card cmd-confirm");
  const question = el("p", "bad", batchLabel(batch.asking) + " on " + targets.length + (targets.length === 1 ? " stick?" : " sticks?") + " This cannot be undone.");
  question.id = "batch-question";
  ask.appendChild(question);
  const buttons = el("div", "cmd-bar");
  const type = batch.asking;
  const yes = act("Yes, on " + targets.length, "batch-confirm", () => void runBatch(type), "btn sm danger");
  yes.setAttribute("aria-describedby", "batch-question");
  yes.disabled = batch.busy;
  buttons.append(yes, act("Cancel", "batch-cancel", () => { batch.asking = null; render("act:batch-do:" + type); }));
  ask.appendChild(buttons);
  return ask;
}

function drawActions() {
  const box = document.getElementById("actions");
  if (document.getElementById("view-actions").hidden) return;
  box.replaceChildren();
  const active = batchSticks();
  if (sticksLoaded) for (const id of [...batch.picked]) if (!active.some((s) => s.stick_id === id)) batch.picked.delete(id);
  const shown = batchShown(active);
  const table = el("section", "ck-panel ck-panel--flush");
  table.appendChild(batchTools(active));
  if (isAdmin()) table.appendChild(batchBar(shown));
  table.append(batchTable(shown), alertSwitches());
  if (!isAdmin()) {
    box.append(batchTiles(active), table, el("p", "muted", "Only an administrator or owner can run actions."));
    return;
  }
  const targets = batchTargets();
  if (!targets.length) batch.asking = null;
  // Right of the table when there is room, below it when there is not; empty until sticks are chosen.
  const side = el("aside", "act-side");
  if (targets.length) side.appendChild(batchPanel(targets));
  if (batch.result) side.appendChild(batchResult(batch.result));
  if (!targets.length && batch.note) side.appendChild(el("p", batch.bad ? "bad" : "hint", batch.note));
  const layout = el("div", "act-layout" + (side.children.length ? " has-side" : ""));
  layout.append(table, side);
  box.append(batchTiles(active), layout);
}

// The refresh draws only when the data it brought, the page or the minute (for "3 min ago") is different.
const drawn = {};
function renderIfChanged() {
  if (changed(drawn, JSON.stringify([currentPage(), org, myRole, sticksLoaded, sticks, contests, profiles, siteLists, activity, Math.floor(Date.now() / 60000)]))) render();
}

function render(goto) {
  keepUi(() => { drawSticks(); drawOverview(); drawContests(); drawProfiles(); drawMessages(); drawActions(); drawHistory(); }, goto);
}

// Contests: a stick belongs to the one whose name is in its Contest field. Rounds reuse contestPanel.
let contests = [];
let contestsLoaded = false;
// The organization `contests` was loaded for: another one's contests must never be looked up.
let contestsOrg = null;
let savesPending = 0;
let contestsAt = 0;
const ENDS_RETRY_MS = 30 * 1000;
const isAdmin = () => myRole === "owner" || myRole === "admin";
const contestUrl = (name) => "/api/v1/orgs/" + encodeURIComponent(org) + "/contests" + (name === undefined ? "" : "/" + encodeURIComponent(name));

// Both loaders say whether they got an answer for the organization that is still selected.
async function loadContests() {
  const asked = org;
  try {
    const response = await fetch(contestUrl(), { cache: "no-store" });
    if (!response.ok) return false;
    const list = await response.json();
    if (asked === org) { contests = list; contestsOrg = asked; contestsAt = Date.now(); }
    return true;
  } catch (error) {
    return false;
  }
}

// Saves go one after the other, and each builds its body from the contest as it is when its turn
// comes, so two quick edits cannot put an older default profile or round list back.
let contestSaves = Promise.resolve();
function saveContest(name, change) {
  const asked = org;
  savesPending++;
  contestSaves = contestSaves.then(async () => {
    // An edit queued in one organization must never be sent to another one selected meanwhile.
    const message = document.getElementById("contest-msg");
    if (asked !== org) {
      message.textContent = "A change was not saved because another organization was selected.";
      return false;
    }
    const next = change(contests.find((c) => c.name === name));
    if (!next) return false;
    const payload = { default_profile_id: next.default_profile_id, rounds: next.rounds, notice_language: next.notice_language || null };
    if (Object.hasOwn(next, "set_starts_at")) payload.starts_at = next.set_starts_at;
    if (Object.hasOwn(next, "set_ends_at")) payload.ends_at = next.set_ends_at;
    const response = await fetch(contestUrl(name), {
      method: "PUT",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(payload),
    });
    if (!response.ok) {
      const body = await response.json().catch(() => ({}));
      message.textContent = body.error || "The contest could not be saved (HTTP " + response.status + ").";
      return false;
    }
    message.textContent = "";
    // Kept at once, so a queued edit builds on this one even when the reload below fails.
    // Only while the organization it was saved in is still the one shown.
    const kept = { ...next };
    delete kept.set_starts_at;
    delete kept.set_ends_at;
    if (asked === org) contests = [...contests.filter((c) => c.name !== name), kept];
    await loadContests();
    render();
    return true;
  }).catch(() => { document.getElementById("contest-msg").textContent = "The Hub could not be reached."; return false; })
    .finally(() => { savesPending--; });
  return contestSaves;
}

// The firewall: the whole allowlist of a contest or a stick, edited as text. `siteLists` holds what
// was saved; a stick's `firewall` is what it should have and what it reports. The older added lists
// (`contests`, `sticks`) are all a stick with an older image can take; a reset drops them.
const noSites = () => ({ contests: {}, sticks: {}, contest_firewalls: {}, stick_firewalls: {} });
let siteLists = noSites();
// The editors that are open, by organization and target. A redraw keeps what is being typed.
const editors = new Map();
// The contests and sticks with a save on its way. A second one, from either text box, could arrive
// first and be overwritten by it, so nothing of that target is saved, opened or closed meanwhile.
const savingWalls = new Set();
// A contest may be named "constructor": only what the map itself holds counts.
const ownSites = (map, key) => (map && Object.hasOwn(map, key) ? map[key] : null);
const sitesUrl = () => "/api/v1/orgs/" + encodeURIComponent(org) + "/allowed-sites";
const WALL_STATES = { applied: ["applied", "on"], pending: ["waiting for next report", "warn"], unsupported: ["needs a newer image", "new"] };

async function loadSites() {
  const asked = org;
  try {
    const response = await fetch(sitesUrl(), { cache: "no-store" });
    if (!response.ok) return;
    const lists = await response.json();
    if (asked === org) siteLists = lists;
  } catch (error) {
    // The list shown stays; the next refresh asks again.
  }
}

const siteLines = (text) => [...new Set(text.split("\n").map((line) => line.trim().toLowerCase()).filter(Boolean))];

// The sites of the default profile of a contest, or null when there is none to read.
async function profileSites(contest) {
  if (!contest) return null;
  const response = await fetch(sitesUrl() + "?profile_of=" + encodeURIComponent(contest), { cache: "no-store" });
  if (!response.ok) throw new Error("HTTP " + response.status);
  return (await response.json()).profile;
}

// The list an editor starts from, and in words where it came from. A guess is never passed off as
// what a stick really allows.
async function fromProfile(contest, added) {
  const profile = await profileSites(contest);
  if (!profile || !profile.sites.length) {
    return { list: added, from: "The Hub does not know what is allowed now: no stick has reported its list" + (added.length ? ". Shown: only the sites added earlier." : ".") + " What you save replaces the whole list." };
  }
  return { list: [...new Set([...profile.sites, ...added])], from: "From the profile \"" + profile.name + "\", the default of the contest. No stick has reported its own list, so this may differ from what is allowed now." };
}

async function stickStart(stick) {
  const wall = stick.firewall;
  if (wall.saved && wall.saved_for === "stick") return { list: wall.saved, from: "This stick's own list, saved here." };
  if (wall.saved) return { list: wall.saved, from: "The list of the contest, saved here. Saving gives this stick its own list." };
  if (wall.reported) return { list: wall.reported, from: "What this stick reports it allows now.", cannot: wall.cannot_keep };
  return fromProfile(stick.contest, stick.allowed_sites);
}

async function contestStart(name, members) {
  const saved = ownSites(siteLists.contest_firewalls, name);
  if (saved) return { list: saved, from: "The list of this contest, saved here." };
  const reporting = members.filter((s) => s.firewall.reported && s.firewall.saved_for !== "stick");
  const groups = new Map();
  for (const s of reporting) {
    const same = JSON.stringify(s.firewall.reported);
    groups.set(same, [...(groups.get(same) || []), s]);
  }
  const most = [...groups.values()].sort((a, b) => b.length - a.length)[0];
  if (!most) return fromProfile(name, ownSites(siteLists.contests, name) || []);
  const from = groups.size === 1
    ? "What " + most.length + (most.length === 1 ? " stick reports it allows now." : " sticks report they allow now.")
    : "The sticks report different lists. Shown: the one " + most.length + " of " + reporting.length + " report. Saving gives all of them the same list.";
  return { list: most[0].firewall.reported, from, cannot: most[0].firewall.cannot_keep };
}

function sitePills(list, none) {
  const box = el("ul", "chiplist");
  for (const site of list) box.appendChild(el("li", "", site));
  if (!list.length) box.appendChild(el("li", "", none));
  return box;
}

async function openEditor(key, start) {
  const editor = { loading: true };
  editors.set(key, editor);
  render();
  try {
    const found = await start();
    Object.assign(editor, found, { loading: false, text: found.list.join("\n") });
  } catch (error) {
    Object.assign(editor, { loading: false, failed: "The list could not be loaded." });
  }
  if (editors.get(key) === editor) render("wall-text:" + key);
}

// `asked` is the organization the editor was drawn for: another one may have been selected since.
async function saveWall(asked, key, lock, change) {
  const editor = editors.get(key);
  if (asked !== org) {
    notice("The firewall was not changed because another organization was selected.", false);
    return;
  }
  if (savingWalls.has(lock)) return;
  savingWalls.add(lock);
  const sent = editor.text;
  try {
    const result = await call("POST", sitesUrl(), change);
    // Only the editor that saved is closed, and not over what was typed since.
    if (result.ok && editors.get(key) === editor && editor.text === sent) editors.delete(key);
    else if (result.ok) Object.assign(editor, { list: siteLines(sent), error: null });
    // A reset also drops the added sites, so the other text box of this target would save from a stale baseline: it reloads.
    if (result.ok && change.reset) for (const other of [lock, "added:" + lock]) if (other !== key) editors.delete(other);
    else editor.error = (result.data && result.data.error) || "The Hub refused the change (" + result.status + ").";
  } catch (error) {
    editor.error = "The Hub could not be reached, so the change may not have been saved.";
  }
  savingWalls.delete(lock);
  await refresh();
  // A redraw leaves alone a text box in use, so its buttons are switched back on here.
  for (const open of editors.values()) if (open.draw) open.draw();
}

function wallButton(label, key, className, onClick) {
  const button = el("button", className, label);
  button.type = "button";
  button.dataset.key = key;
  button.addEventListener("click", onClick);
  return button;
}

// The two lists a text box edits: everything a stick can open, and for an older image the sites on
// top of what it already allows, which is all it can take.
const WHOLE_LIST = {
  id: "", open: "Edit firewall", title: "Everything that can be opened", label: "Allowed sites, one per line",
  help: "One site per line. *.example.com includes subdomains. Add, change or delete any line.",
  change: (now) => ({ set: now }),
};
const ADDED_LIST = {
  id: "added:", open: "Edit added sites", title: "Sites added for older images", label: "Added sites, one per line",
  help: "One site per line. They are allowed on top of the stick's own list. Deleting a line takes an added site away.",
  change: (now, before) => ({ add: now.filter((s) => !before.includes(s)), remove: before.filter((s) => !now.includes(s)) }),
};

// `target` is {contest} or {stick}; `count` the sticks a save reaches; `canReset` whether there is
// something saved to take away; `start` gives the list to edit.
function wallEditor(target, count, canReset, start, kind = WHOLE_LIST) {
  const asked = org;
  const lock = asked + ":" + JSON.stringify(target);
  const key = kind.id + lock;
  const box = el("div", "stack");
  const editor = editors.get(key);
  if (!isAdmin()) return box;
  if (!editor) {
    const row = el("div", "row");
    const opener = wallButton(kind.open, "wall-open:" + key, "btn sm", () => void openEditor(key, start));
    opener.disabled = savingWalls.has(lock);
    row.appendChild(opener);
    box.appendChild(row);
    return box;
  }
  const close = () => { editors.delete(key); render("wall-open:" + key); };
  if (editor.loading || editor.failed) {
    box.appendChild(editor.failed ? el("p", "muted", editor.failed) : skeleton(2));
    box.appendChild(wallButton("Cancel", "wall-cancel:" + key, "btn sm", close));
    return box;
  }
  box.appendChild(el("b", "", kind.title));
  box.appendChild(el("p", "muted", kind.help));
  box.appendChild(el("p", "hint", editor.from));
  const text = el("textarea", "input sitesbox");
  text.value = editor.text;
  text.spellcheck = false;
  text.dataset.key = "wall-text:" + key;
  text.setAttribute("aria-label", kind.label);
  const changes = el("div", "stack");
  changes.setAttribute("aria-live", "polite");
  const save = wallButton("", "wall-save:" + key, "btn sm pri", () => {
    const set = siteLines(editor.text);
    // An empty list is a real choice, so it is asked for twice rather than refused.
    if (kind === WHOLE_LIST && !set.length && !editor.sure) { editor.sure = true; draw(); return; }
    save.disabled = true;
    void saveWall(asked, key, lock, { ...target, ...kind.change(set, editor.list) });
  });
  const reset = canReset ? wallButton("Reset to the profile list", "wall-reset:" + key, "btn sm", () => void saveWall(asked, key, lock, { ...target, reset: true })) : null;
  const cancel = wallButton("Cancel", "wall-cancel:" + key, "btn sm", close);
  const draw = () => {
    cancel.disabled = savingWalls.has(lock);
    if (reset) reset.disabled = cancel.disabled;
    const now = siteLines(editor.text);
    // Grows with the list, so a redraw never moves a scroll position inside it.
    text.rows = Math.max(10, editor.text.split("\n").length + 1);
    const added = now.filter((site) => !editor.list.includes(site));
    const removed = editor.list.filter((site) => !now.includes(site));
    const counts = el("div", "row");
    counts.append(el("span", "pill on", "+" + added.length + " added"), el("span", "pill off", removed.length + " removed"));
    changes.replaceChildren(counts);
    for (const [word, tone, sites] of [["added", "on", added], ["removed", "off", removed]]) {
      for (const site of sites) {
        const line = el("div", "row");
        line.append(el("span", "pill " + tone, word), el("span", "", site));
        changes.appendChild(line);
      }
    }
    const cannot = (editor.cannot || []).filter((site) => now.includes(site));
    if (cannot.length) changes.appendChild(el("p", "hint", "These lines are in the stick's own list but cannot be saved here, so delete them before saving: " + cannot.join(", ") + ". Reset keeps them."));
    const blocks = kind === WHOLE_LIST && !now.length;
    if (blocks) changes.appendChild(el("p", "hint", "The list is empty: every site will be blocked."));
    const sticksText = count + (count === 1 ? " stick" : " sticks");
    save.textContent = blocks && editor.sure ? "Yes, block every site" : "Save for " + sticksText;
    save.disabled = cancel.disabled;
  };
  text.addEventListener("input", () => { editor.text = text.value; editor.sure = false; draw(); });
  const buttons = el("div", "row");
  if (reset) buttons.appendChild(reset);
  buttons.append(cancel, save);
  editor.draw = draw;
  draw();
  box.append(text, changes, buttons);
  if (editor.error) {
    const error = el("p", "hint", editor.error);
    error.setAttribute("role", "alert");
    box.appendChild(error);
  }
  return box;
}

// Whether the stick has the saved list. Nothing to say when nothing was saved and its image can take one.
function sitesPill(stick) {
  if (stick.firewall.state === "unsupported") {
    const pill = el("span", "pill new", "Outdated image");
    pill.title = "Firewall needs a newer Keeper OS image";
    return pill;
  }
  const known = WALL_STATES[stick.firewall.state];
  return known ? el("span", "pill " + known[1], "Firewall " + known[0]) : null;
}

function stickSites(stick) {
  const box = el("div", "stack");
  const wall = stick.firewall;
  const head = el("div", "row");
  head.appendChild(el("h3", "", "Firewall: everything this stick can open"));
  const pill = sitesPill(stick);
  if (pill) head.appendChild(pill);
  box.appendChild(head);
  if (wall.saved) {
    box.appendChild(el("p", "muted", wall.saved_for === "stick" ? "This stick's own list. It ignores the list of the contest until you reset it." : "The list of the contest \"" + stick.contest + "\"."));
    box.appendChild(sitePills(wall.saved, "Nothing: every site is blocked"));
  } else if (wall.reported) {
    box.appendChild(el("p", "muted", "What this stick reports it allows now."));
    box.appendChild(sitePills(wall.reported, "Nothing: every site is blocked"));
  } else {
    box.appendChild(el("p", "muted", "This stick has not reported its list."));
  }
  if (wall.state === "unsupported") {
    box.appendChild(el("p", "hint", "This stick's Keeper OS cannot take a whole list, so a saved list does not reach it. Until it is created again with a newer image, it only takes added sites."));
    if (stick.allowed_sites.length) box.appendChild(el("p", "hint", "Added now, on top of its own list: " + stick.allowed_sites.join(", ")));
    const added = ownSites(siteLists.sticks, stick.stick_id) || [];
    box.appendChild(wallEditor({ stick: stick.stick_id }, 1, false, async () => ({ list: added, from: "The sites added for this stick." }), ADDED_LIST));
  }
  const canReset = !!(ownSites(siteLists.stick_firewalls, stick.stick_id) || ownSites(siteLists.sticks, stick.stick_id));
  if (canReset && ownSites(siteLists.contest_firewalls, stick.contest)) box.appendChild(el("p", "muted", "After a reset this stick follows the list of the contest."));
  box.appendChild(wallEditor({ stick: stick.stick_id }, 1, canReset, () => stickStart(stick)));
  return box;
}

// The profile's default list of a contest, shown when no list is saved. Cached for 30 s.
const profileViews = new Map();
const profileExpanded = new Set();

function profileListBox(contest) {
  const key = org + ":" + contest;
  const box = el("div", "stack");
  // The profile is for admins; a viewer after a sign-out must not see what an admin cached.
  if (!isAdmin()) { profileViews.clear(); return box; }
  const cached = profileViews.get(key);
  if (!cached || Date.now() - cached.at > 30000) {
    profileViews.set(key, { at: Date.now(), profile: cached ? cached.profile : undefined });
    void profileSites(contest).then((profile) => profileViews.set(key, { at: Date.now(), profile }), () => {}).then(() => render());
  }
  const profile = cached && cached.profile;
  if (!profile) {
    box.appendChild(el("p", "muted", cached && cached.profile === null ? "No list saved: sticks keep their own profile list." : "No list saved."));
    return box;
  }
  box.appendChild(el("p", "muted", "Default profile \"" + profile.name + "\" (new sticks start from it; a stick may differ):"));
  const open = profileExpanded.has(key);
  const list = open ? profile.sites : profile.sites.slice(0, 8);
  box.appendChild(sitePills(list, "Nothing: every site is blocked"));
  if (profile.sites.length > 8) {
    const toggle = act(open ? "Show fewer" : "+" + (profile.sites.length - 8) + " more", "profile-sites-more", () => {
      if (open) profileExpanded.delete(key); else profileExpanded.add(key);
      render();
    }, "btn sm");
    box.appendChild(toggle);
  }
  return box;
}

function contestSites(name, members) {
  const box = el("div", "stack");
  const live = members.filter((s) => !isInactive(s));
  const follow = live.filter((s) => s.firewall.saved_for !== "stick");
  const counts = el("div", "row");
  for (const [state, [words, tone]] of Object.entries(WALL_STATES)) {
    const n = follow.filter((s) => s.firewall.state === state).length;
    if (n) counts.appendChild(el("span", "pill " + tone, n + " " + words));
  }
  if (counts.childElementCount) box.appendChild(counts);
  const saved = ownSites(siteLists.contest_firewalls, name);
  if (saved) box.appendChild(sitePills(saved, "Nothing: every site is blocked"));
  else box.appendChild(profileListBox(name));
  const own = live.length - follow.length;
  if (own) box.appendChild(el("p", "muted", own + (own === 1 ? " stick has its own list" : " sticks have their own lists") + " and ignores this one until reset."));
  const canReset = !!(saved || ownSites(siteLists.contests, name));
  box.appendChild(wallEditor({ contest: name }, follow.length, canReset, () => contestStart(name, live)));
  const older = live.filter((s) => s.firewall.state === "unsupported").length;
  if (older) {
    const added = ownSites(siteLists.contests, name) || [];
    box.appendChild(el("p", "hint", older + (older === 1 ? " stick runs an older image, which only takes" : " sticks run an older image, which only takes") + " added sites." + (added.length ? " Added now: " + added.join(", ") : "")));
    box.appendChild(wallEditor({ contest: name }, live.length, false, async () => ({ list: added, from: "The sites added for this contest." }), ADDED_LIST));
  }
  return box;
}

// Profiles: seen and edited here; made in Keeper Forge. Only admins can read them.
let profiles = [];
const profileUrl = (id) => "/api/v1/orgs/" + encodeURIComponent(org) + "/profiles" + (id ? "/" + encodeURIComponent(id) : "");

async function loadProfiles() {
  if (!isAdmin()) { profiles = []; return true; }
  const asked = org;
  try {
    const response = await fetch(profileUrl(), { cache: "no-store" });
    if (!response.ok) return false;
    const list = await response.json();
    if (asked === org) profiles = list;
    return true;
  } catch (error) {
    return false;
  }
}

const RECORDING_CHOICES = [["off", "Off"], ["snapshots", "Screenshots"], ["low", "Video, low quality"], ["standard", "Video, standard quality"]];

function profileField(label, input) {
  const wrap = el("div", "field");
  const text = el("label", "", label);
  input.id = input.id || "pf-" + label.replace(/\W+/g, "-").toLowerCase();
  text.htmlFor = input.id;
  wrap.append(text, input);
  return wrap;
}

// A site is kept as its bare name, the way Keeper Forge writes it: no scheme, www., port or path.
// shortcut: no check that the name is a real domain, the stick's proxy ignores one that is not.
function siteName(text) {
  const host = text.trim().toLowerCase().replace(/^[a-z][a-z0-9+.-]*:\/\//, "").replace(/^www\./, "").split(/[\/?#:]/)[0];
  // Dots are trimmed with indexes, because a regular expression for it backtracks in quadratic time.
  let start = 0;
  let end = host.length;
  while (start < end && host[start] === ".") start += 1;
  while (end > start && host[end - 1] === ".") end -= 1;
  return host.slice(start, end);
}

// The sites of a profile as text, one per line. `read` gives the list to keep.
function siteList(sites) {
  const box = el("div", "stack");
  const text = el("textarea", "input sitesbox");
  text.value = sites.join("\n");
  text.rows = Math.max(6, sites.length + 1);
  text.spellcheck = false;
  text.setAttribute("aria-label", "Allowed sites, one per line");
  box.append(text);
  // A line left as it was is kept as it was; a typed address is cut down to its site name.
  const read = () => [...new Set(text.value.split("\n").map((line) => line.trim()).filter(Boolean)
    .map((line) => (sites.includes(line) ? line : siteName(line.replace(/^\*\./, "")) || line)))];
  return { box, text, read };
}

function choice(values, current) {
  const select = el("select", "input");
  for (const value of values) {
    const [v, label] = Array.isArray(value) ? value : [value, value];
    select.appendChild(new Option(label, v, false, v === current));
  }
  return select;
}

// A profile id is made here, as Keeper Forge makes its own: 1 to 64 of A-Za-z0-9_-.
const newProfileId = () => "p-" + Array.from(crypto.getRandomValues(new Uint8Array(9)), (b) => b.toString(36).padStart(2, "0")).join("");

// The sites a new profile starts with: what Keeper Forge's own new profile lets contestants reach (its default
// bookmarks, Codeforces and the C++ reference). The Keeper OS image itself ships an empty list.
const DEFAULT_PROFILE_SITES = [".codeforces.com", ".cppreference.com"];

// The Keeper OS documentation pages a language puts in the bookmarks: where the stick unpacks each package
// (/opt/ck-docs/<package>/, ck-os docs.rs). The language is not a setting of its own: a profile has it while its bookmarks
// hold these pages. shortcut: Python and Java join this table when their packages exist.
const DOCS_ROOT = "file:///opt/ck-docs/";
const LANGUAGES = {
  cpp: {
    label: "C++",
    bookmarks: [
      ["C++ reference (offline)", DOCS_ROOT + "cppreference/en/cpp.html"],
      ["Start here: Keeper OS", DOCS_ROOT + "start-here/index.html"],
      ["C++ on Keeper OS", DOCS_ROOT + "cpp-guide/index.html"],
      ["Where to look things up", DOCS_ROOT + "look-things-up/index.html"],
    ],
  },
};
const languageOf = (url) => Object.keys(LANGUAGES).find((key) => LANGUAGES[key].bookmarks.some(([, address]) => address === url));

function languageMarks(key) {
  return key ? LANGUAGES[key].bookmarks.map(([title, url]) => ({ title, url })) : [];
}

// A new profile starts with C++ selected, so its bookmarks hold the C++ pages.
function blankProfile() {
  return {
    id: newProfileId(), name: "", isNew: true,
    settings: {
      allowed_domains: [...DEFAULT_PROFILE_SITES], recording: { mode: "low" }, block_bluetooth: false,
      branding: { bookmarks: languageMarks("cpp").map((m) => ({ ...m })) },
    },
  };
}

function withoutContestKeys(settings) {
  for (const key of ["contest", "team", "site"]) delete settings[key];
  return settings;
}

// A titled group of rows in a tab of the profile dialog; the label sits left of its field.
function profileSection(title, ...rows) {
  const box = el("section", "pf-sec");
  box.append(el("h3", "", title), ...rows);
  return box;
}

function profileCheck(input, text) {
  const label = el("label", "check");
  label.append(input, text);
  return label;
}

// The one place that explains a field: a small (i) button whose tooltip and label carry the text.
function infoButton(text) {
  const button = iconButton(text, "i-info");
  button.classList.add("pf-info");
  return button;
}

function profileRow(label, control, info, forId) {
  const row = el("div", "field");
  const text = el("span", "pf-label");
  const name = el("label", "", label);
  if (forId) name.htmlFor = forId;
  text.appendChild(name);
  if (info) text.appendChild(infoButton(info));
  row.append(text, control);
  return row;
}

const profileInput = (id, value, max) => {
  const input = el("input", "input");
  input.id = "pf-" + id;
  input.value = value || "";
  if (max) input.maxLength = max;
  return input;
};

// The bookmarks: the ones a language brings are fixed (tagged), the profile's own can be edited and removed.
function bookmarkEditor(marks, langSelect) {
  const box = el("div", "pf-marks");
  const list = el("div", "stack");
  const own = marks.filter((m) => !languageOf(m.url)).map((m) => ({ title: m.title || "", url: m.url || "" }));
  const drawRows = () => {
    const rows = [];
    for (const m of languageMarks(langSelect.value)) {
      const row = el("div", "pf-mark");
      row.append(el("span", "pf-mark-name", m.title), el("span", "pill on", LANGUAGES[langSelect.value].label));
      rows.push(row);
    }
    own.forEach((m, i) => {
      const row = el("div", "pf-mark own");
      const title = el("input", "input"); title.value = m.title; title.maxLength = 100; title.placeholder = "Name";
      title.setAttribute("aria-label", "Bookmark name");
      const url = el("input", "input"); url.value = m.url; url.maxLength = 500; url.placeholder = "Address";
      url.setAttribute("aria-label", "Bookmark address");
      title.addEventListener("input", () => { m.title = title.value; });
      url.addEventListener("input", () => { m.url = url.value; });
      const remove = iconButton("Remove bookmark", "i-x");
      remove.addEventListener("click", () => { own.splice(i, 1); drawRows(); });
      row.append(title, url, remove);
      rows.push(row);
    });
    list.replaceChildren(...rows);
  };
  const add = kitButton("Add a bookmark", "btn sm", () => {
    own.push({ title: "", url: "" });
    drawRows();
    list.querySelector(".pf-mark.own:last-child input").focus();
  });
  langSelect.addEventListener("change", drawRows);
  drawRows();
  box.append(list, add);
  // Language pages first, then the profile's own; a half-filled row is left out.
  const read = () => [...languageMarks(langSelect.value), ...own.map((m) => ({ title: m.title.trim(), url: m.url.trim() })).filter((m) => m.title && m.url)];
  return { box, read };
}

// The Wi-Fi password: the Hub never gets the saved one back, only whether there is one. Typing sets a new one;
// Remove clears it; leaving it alone keeps it (the server keeps it while the network name stays).
function wifiPassword(saved) {
  const box = el("div", "pf-pass");
  const state = { clear: false, typed: "" };
  const input = el("input", "input"); input.type = "password"; input.id = "pf-wifi-password"; input.autocomplete = "new-password"; input.maxLength = 200;
  const eye = iconButton("Show password", "i-eye");
  eye.addEventListener("click", () => {
    const shown = input.type === "text";
    input.type = shown ? "password" : "text";
    eye.setAttribute("aria-label", shown ? "Show password" : "Hide password");
    eye.title = eye.getAttribute("aria-label");
  });
  const draw = () => {
    if (saved && !state.clear && !state.changing) {
      const change = kitButton("Change", "btn sm", () => { state.changing = true; draw(); input.focus(); });
      const remove = kitButton("Remove", "btn sm", () => { state.clear = true; draw(); });
      box.replaceChildren(el("span", "pf-saved", "••••••••  saved"), change, remove);
    } else if (state.clear) {
      box.replaceChildren(el("span", "pf-saved", "The saved password will be removed"), kitButton("Undo", "btn sm", () => { state.clear = false; draw(); }));
    } else {
      box.replaceChildren(input, eye);
    }
  };
  draw();
  return { box, state, input };
}

// The dialog to make or change a profile: five tabs. Whatever else the settings hold is sent back as it was, except the
// contest, team and site of an older profile, which belong to the contest and the stick and are dropped on the next save.
// A new profile (`isNew`) is created with the id made for it; `onSaved` lets a caller other than the Profiles page (the setup
// guide) carry on after the save.
function openProfileDialog(profile) {
  const settings = profile.settings;
  const recording = settings.recording || (settings.recording = {});
  const branding = settings.branding || {};
  const name = profileInput("profile-name", profile.name, 100);
  name.dataset.key = "pf-profile-name";
  const pattern = profileInput("computer-name", branding.computer_name_pattern, 63);
  pattern.placeholder = "{team}-{n}";
  const identity = el("input"); identity.type = "checkbox"; identity.checked = settings.identity_required === "name";
  const display = profileInput("desktop-name", branding.display_name, 100);
  const welcome = el("textarea", "input"); welcome.id = "pf-welcome-message"; welcome.value = branding.welcome_text || ""; welcome.rows = 3; welcome.maxLength = 2000;
  const ssid = profileInput("wifi-name", settings.wifi && settings.wifi.ssid, 32);
  const password = wifiPassword(!!profile.wifiPasswordSaved);
  const otherWifi = el("input"); otherWifi.type = "checkbox"; otherWifi.checked = !!settings.allow_other_wifi;
  const domains = siteList(settings.allowed_domains || []);
  domains.text.id = "pf-allowed-sites";
  domains.text.rows = 4;
  const language = choice([["", "None"], ...Object.entries(LANGUAGES).map(([key, value]) => [key, value.label])], languageOf(((branding.bookmarks || [])[0] || {}).url) || (branding.bookmarks || []).map((m) => languageOf(m.url)).find(Boolean) || "");
  language.id = "pf-language";
  const marks = bookmarkEditor(branding.bookmarks || [], language);
  const mode = choice(RECORDING_CHOICES, recording.mode || "off");
  mode.id = "pf-screen-recording";
  const bluetooth = el("input"); bluetooth.type = "checkbox"; bluetooth.checked = !!settings.block_bluetooth;
  const usb = el("input"); usb.type = "checkbox"; usb.checked = !!settings.block_usb_storage;
  const fileList = el("div", "pf-files");
  fileList.append(...(settings.files || []).map((file) => el("span", "", file.name || "")));
  if (!fileList.childElementCount) fileList.appendChild(el("span", "muted", "None"));

  const panels = [
    ["General", [
      profileSection("Profile", profileRow("Profile name", name, null, name.id),
        profileRow("Computer name", pattern, "Placeholders: {team}, {site} and {n}", pattern.id),
        profileRow("Contestant login", profileCheck(identity, "Ask each contestant for their name"))),
      profileSection("Desktop", profileRow("Name on the desktop", display, null, display.id),
        profileRow("Welcome message", welcome, null, welcome.id)),
    ]],
    ["Network", [
      profileSection("Wi-Fi", profileRow("Network name", ssid, null, ssid.id),
        profileRow("Password", password.box, "Leave empty if the network has no password", password.input.id),
        profileRow("Other networks", profileCheck(otherWifi, "Allow other networks"))),
      profileSection("Websites", profileRow("Allowed sites", domains.box, "One site per line. The contest's judge is added when the sticks are written.", domains.text.id)),
      profileSection("Documentation and bookmarks", profileRow("Language", language, "Puts its offline documentation on the stick and in the browser bookmarks", language.id),
        profileRow("Bookmarks", marks.box)),
    ]],
    ["Recording", [profileSection("Recording", profileRow("Screen recording", mode, null, mode.id))]],
    ["Devices", [profileSection("Devices", profileCheck(bluetooth, "Block Bluetooth"), profileCheck(usb, "Block other USB storage devices"))]],
    ["Advanced", [profileSection("Files", profileRow("Files", fileList,
      "Files are added in Keeper Forge or with the contest's documents; saving here keeps them."))]],
  ];

  const bar = el("div", "tabs pf-tabs");
  bar.setAttribute("role", "tablist");
  const views = [];
  const select = (index, focus) => {
    views.forEach(({ tab, view }, i) => {
      tab.setAttribute("aria-selected", String(i === index));
      tab.tabIndex = i === index ? 0 : -1;
      view.hidden = i !== index;
    });
    if (focus) views[index].tab.focus();
  };
  panels.forEach(([label, sections], i) => {
    const tab = el("button", "", label);
    tab.type = "button";
    tab.id = "pf-tab-" + i;
    tab.setAttribute("role", "tab");
    tab.setAttribute("aria-controls", "pf-panel-" + i);
    const view = el("div", "pf-panel stack");
    view.id = "pf-panel-" + i;
    view.setAttribute("role", "tabpanel");
    view.setAttribute("aria-labelledby", tab.id);
    view.append(...sections);
    tab.addEventListener("click", () => select(i, false));
    tab.addEventListener("keydown", (event) => {
      const step = { ArrowRight: 1, ArrowLeft: -1 }[event.key];
      if (step) { event.preventDefault(); select((i + step + panels.length) % panels.length, true); }
    });
    bar.appendChild(tab);
    views.push({ tab, view });
  });
  select(0, false);

  const message = el("p", "hint");
  message.setAttribute("role", "alert");
  const cancel = kitButton("Cancel", "btn", () => ui.close());
  const save = kitButton(profile.saveLabel || "Save profile", "btn pri", null, "submit");
  const ui = openKit({
    title: profile.isNew ? "New profile" : "Edit profile", sub: profile.isNew ? "" : profile.name, size: "large", sticky: true,
    body: [bar, ...views.map((v) => v.view), message], foot: [cancel, save], focus: name,
    onSubmit: async () => {
      const name_ = name.value.trim();
      if (!name_) { message.textContent = "Please name the profile."; select(0, false); name.focus(); return; }
      // An older profile may still hold these; they belong to the contest and the stick.
      withoutContestKeys(settings);
      settings.allowed_domains = domains.read();
      recording.mode = mode.value;
      settings.block_bluetooth = bluetooth.checked;
      settings.allow_other_wifi = otherWifi.checked;
      if (usb.checked) settings.block_usb_storage = true; else delete settings.block_usb_storage;
      const brand = { ...(settings.branding || {}), display_name: display.value.trim(), welcome_text: welcome.value.trim(), bookmarks: marks.read() };
      if (pattern.value.trim()) brand.computer_name_pattern = pattern.value.trim(); else delete brand.computer_name_pattern;
      if (settings.branding || brand.display_name || brand.welcome_text || brand.bookmarks.length || brand.computer_name_pattern) settings.branding = brand;
      if (ssid.value.trim()) {
        const wifi = { ...(settings.wifi || {}), ssid: ssid.value.trim() };
        if (password.input.value && !password.state.clear) wifi.password = password.input.value; else delete wifi.password;
        settings.wifi = wifi;
      } else delete settings.wifi;
      // Only "name" is this checkbox's to set; another value (the team name) stays until it is ticked.
      if (identity.checked) settings.identity_required = "name"; else if (settings.identity_required === "name") delete settings.identity_required;
      // A new profile goes through the route Keeper Forge saves with (the client makes the id); an existing one is edited.
      save.disabled = true;
      let sent = { ok: true };
      if (profile.isNew) {
        // The create route does not check site names and the edit route does, so the sites go in with the second save.
        sent = await call("PUT", "/api/v1/profiles/" + encodeURIComponent(profile.id), { name: name_, settings: { ...settings, allowed_domains: [], wifi: undefined }, wallpaper: null });
        if (sent.ok) profile.isNew = false;
      }
      if (sent.ok) sent = await call("PUT", profileUrl(profile.id) + "/settings", { name: name_, settings, clear_wifi_password: password.state.clear && !password.input.value });
      save.disabled = false;
      if (!sent.ok) {
        // The create route takes the one organization of the account; with several it cannot tell where the profile goes.
        message.textContent = sent.status === 409
          ? "This account belongs to several organizations, so a profile cannot be made here. Make it in Keeper Forge, or sign in with an account of one organization."
          : (sent.data && sent.data.error) || "The profile could not be saved (HTTP " + sent.status + ").";
        return;
      }
      await loadProfiles();
      ui.close();
      if (profile.onSaved) profile.onSaved({ id: profile.id, name: name_, settings });
      else render();
    },
  });
}

document.getElementById("profile-new").addEventListener("click", () => openProfileDialog(blankProfile()));

async function editProfile(id) {
  const response = await fetch(profileUrl(id), { cache: "no-store" });
  if (!response.ok) { document.getElementById("profile-msg").textContent = "The profile could not be loaded. Please try again."; return; }
  document.getElementById("profile-msg").textContent = "";
  const loaded = await response.json();
  openProfileDialog({ ...loaded, wifiPasswordSaved: loaded.wifi_password_saved });
}

function drawProfiles() {
  // The setup guide and the Overview card are drawn with the profiles: they read the same lists.
  drawSetup();
  const box = document.getElementById("profiles");
  const card = document.getElementById("profiles-card");
  card.hidden = !isAdmin();
  document.getElementById("profiles-empty").hidden = profiles.length > 0;
  box.replaceChildren(...profiles.map((profile) => {
    const users = contests.filter((c) => c.default_profile_id === profile.id).map((c) => c.name);
    const wrap = el("div", "card well stack");
    const head = el("div", "row");
    head.appendChild(el("h3", "", profile.name));
    if (users.length) head.appendChild(el("span", "pill on", "Default of " + users.join(", ")));
    if (profiles.some((p) => p.id !== profile.id && p.name === profile.name)) head.appendChild(el("span", "pill warn", "Same name as another"));
    head.appendChild(el("span", "grow"));
    if (profile.updated_at) head.appendChild(el("span", "muted", "Changed " + new Date(profile.updated_at).toLocaleDateString()));
    const edit = el("button", "btn sm", "Edit");
    edit.type = "button";
    edit.addEventListener("click", () => void editProfile(profile.id));
    head.appendChild(edit);
    const remove = el("button", "btn sm danger", "Delete");
    remove.type = "button";
    remove.addEventListener("click", () => void deleteProfile(profile));
    head.appendChild(remove);
    wrap.appendChild(head);
    return wrap;
  }));
}

// A contest's default profile is deleted only after a second yes: the Hub answers 409 and names the contests.
async function deleteProfile(profile) {
  const msg = document.getElementById("profile-msg");
  if (!await askConfirm({ title: "Delete profile?", text: "\"" + profile.name + "\" is removed from the Hub with its wallpaper and Wi-Fi password. Sticks already written keep working.", ok: "Delete profile", danger: true })) return;
  let sent = await call("DELETE", profileUrl(profile.id));
  if (sent.status === 409) {
    const text = (sent.data && sent.data.error) || "Contests start from this profile.";
    if (!await askConfirm({ title: "Delete it anyway?", text, ok: "Delete profile", danger: true })) return;
    sent = await call("DELETE", profileUrl(profile.id) + "?force=true");
  }
  msg.textContent = sent.ok || sent.status === 404 ? "" : (sent.data && sent.data.error) || "The profile could not be deleted (HTTP " + sent.status + ").";
  await Promise.all([loadProfiles(), loadContests()]);
  render();
}

// Set up: a first-run guide for a profile, a contest and sticks, without Keeper Forge. The organization exists
// already (the account is in it), so the guide starts at the profile. It reuses the profile form, the contest route
// and the enrolment code of the Hub. What stays outside the browser (writing a USB drive and the settings file on it)
// is said in the Sticks step.
const SETUP_STEPS = ["Organization", "Profile", "Contest", "Sticks"];
const setupInit = () => ({ step: 0, pick: null, draft: null, profile: null, contestPick: null, contestName: "", contest: null, images: null, how: false, code: null, expires: null, baseline: null, busy: false, note: "", seen: 0 });
let setup = setupInit();
// The guide lives in the help dialog; its box exists only while the guide is open.
const setupBox = () => document.getElementById("setup");

// Another account or organization starts clean, and a one-time code is never kept past it.
function resetSetup() {
  setup = setupInit();
  setupBox()?.replaceChildren();
  const status = document.getElementById("setup-status");
  if (status) status.textContent = "";
}

// A step change or a pick rebuilds the card; the redraw every few seconds leaves a form alone while it is typed in.
function setupGo(step) {
  if (step) setup.step = step;
  setup.note = "";
  setupBox()?.replaceChildren();
  render();
}

function setupStepper(current) {
  const row = el("ol", "setup-steps");
  SETUP_STEPS.forEach((label, i) => {
    const n = i + 1;
    const item = el("li", "setup-step" + (n === current ? " on" : n < current ? " done" : ""));
    if (n === current) item.setAttribute("aria-current", "step");
    item.append(el("span", "setup-dot", n < current ? "✓" : String(n)), el("span", "setup-label", label));
    row.appendChild(item);
  });
  return row;
}

function setupFoot(...buttons) {
  const foot = el("div", "ck-panel-foot setup-foot");
  foot.append(...buttons);
  return foot;
}

function setupButton(label, className, onClick, type = "button") {
  const button = el("button", className, label);
  button.type = type;
  if (onClick) button.addEventListener("click", onClick);
  return button;
}

function setupProfileStep() {
  const body = el("div", "stack");
  if (profiles.length) {
    const pick = choice([...profiles.map((p) => [p.id, p.name]), ["new", "New profile…"]], setup.pick);
    pick.addEventListener("change", () => { setup.pick = pick.value; setupGo(); });
    body.appendChild(profileField("Profile", pick));
  }
  if (setup.pick === "new") {
    body.appendChild(setupFoot(setupButton("Create the profile", "btn pri", () => openProfileDialog({
      ...blankProfile(), saveLabel: "Save and continue",
      onSaved: (saved) => { setup.profile = { id: saved.id, name: saved.name }; setupGo(3); },
    }))));
    return body;
  }
  const chosen = profiles.find((p) => p.id === setup.pick);
  body.appendChild(setupFoot(setupButton("Continue", "btn pri", () => {
    setup.profile = { id: chosen.id, name: chosen.name };
    setupGo(3);
  })));
  return body;
}

function setupContestStep() {
  const form = el("form", "stack");
  if (contests.length) {
    const pick = choice([...contests.map((c) => [c.name, c.name]), ["new", "New contest…"]], setup.contestPick);
    pick.addEventListener("change", () => { setup.contestPick = pick.value; setupGo(); });
    form.appendChild(profileField("Contest", pick));
  }
  const message = el("p", "hint");
  message.setAttribute("role", "status");
  const creating = setup.contestPick === "new";
  const name = el("input", "input");
  if (creating) {
    name.value = setup.contestName;
    name.maxLength = 200;
    name.dataset.key = "setup-contest-name";
    name.addEventListener("input", () => { setup.contestName = name.value; });
    form.append(profileField("Contest name", name), el("p", "muted", "A stick belongs to the contest whose name is in its Contest field. The judge round is added on the Contests page."));
  } else {
    form.appendChild(el("p", "muted", "The contest keeps the profile and the round it has."));
  }
  const next = setupButton(creating ? "Create and continue" : "Continue", "btn pri", null, "submit");
  form.append(message, setupFoot(setupButton("Back", "btn", () => setupGo(2)), next));
  form.addEventListener("submit", async (event) => {
    event.preventDefault();
    if (!creating) { setup.contest = setup.contestPick; setupGo(4); return; }
    const wanted = name.value.trim();
    if (!wanted) { message.textContent = "Please name the contest."; return; }
    // The save replaces a contest of the same name, round and all: an existing one is picked, never overwritten.
    if (contests.some((c) => c.name === wanted)) { message.textContent = "A contest with this name exists. Pick it from the list instead."; return; }
    next.disabled = true;
    const asked = org;
    const saved = await call("PUT", contestUrl(wanted), { default_profile_id: setup.profile.id, rounds: [] });
    next.disabled = false;
    if (asked !== org) return;
    if (!saved.ok) { message.textContent = (saved.data && saved.data.error) || "The contest could not be saved (HTTP " + saved.status + ")."; return; }
    await loadContests();
    setup.contest = wanted;
    setupGo(4);
  });
  return form;
}

async function loadSetupImage() {
  const mine = setup;
  mine.images = "loading";
  const result = await call("GET", "/api/v1/images");
  if (mine !== setup) return;
  const images = result.ok && result.data && Array.isArray(result.data.images) ? result.data.images : null;
  mine.images = images ? { image: pickRecommended(images) } : { failed: true };
  render();
}

async function newSetupCode() {
  const mine = setup;
  mine.busy = true;
  mine.note = "";
  render();
  const made = await call("POST", "/api/v1/orgs/" + encodeURIComponent(org) + "/enrolment-codes", { contest: mine.contest });
  if (mine !== setup) return;
  mine.busy = false;
  if (made.ok && made.data && made.data.code) {
    mine.code = made.data.code;
    mine.expires = made.data.expires_at;
    if (mine.baseline === null) mine.baseline = sticks.length;
  } else {
    mine.note = (made.data && made.data.error) || "The code could not be made (HTTP " + made.status + ").";
  }
  render();
}

function setupCard(title, text, ...actions) {
  const card = el("div", "card setup-item");
  const words = el("div", "grow");
  words.append(el("b", "", title), ...(text ? [el("div", "muted", text)] : []));
  card.append(words, ...actions);
  return card;
}

function setupSticksStep() {
  const body = el("div", "stack");
  if (!setup.images) void loadSetupImage();
  const found = setup.images && setup.images.image;
  const imageText = !setup.images || setup.images === "loading" ? "Looking for the image…"
    : setup.images.failed ? "The image list is unavailable. Try the Downloads page."
      : found ? "Keeper OS " + found.version + " · " + bytesText(found.size) + ". The same image serves every contest."
        : "No Keeper OS image is available yet.";
  const download = found ? link("Download image", found.url) : link("Downloads page", "/download/image");
  download.className = ck("btn sm");
  download.removeAttribute("target");
  body.appendChild(setupCard("1. Get the stick image", imageText, download));

  const how = setupButton(setup.how ? "Hide" : "Show how", "btn sm", () => { setup.how = !setup.how; setupGo(); });
  how.setAttribute("aria-expanded", String(setup.how));
  const writing = setupCard("2. Write it to a USB drive", "A browser cannot write a disk, so the Hub cannot do this step for you.", how);
  if (setup.how) {
    const more = el("p", "muted", "Writing a drive needs a program on the computer. Keeper Forge writes the image and the settings file the stick reads at first start, which also holds its enrolment code. ");
    more.appendChild(link("Get Keeper Forge", "/download/forge"));
    writing.appendChild(more);
    writing.classList.add("setup-wrap");
  }
  body.appendChild(writing);

  const when = setup.expires ? new Date(setup.expires).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" }) : "";
  const make = setupButton(setup.code ? "New code" : "Make a code", "btn sm", () => void newSetupCode());
  make.disabled = setup.busy;
  make.dataset.key = "setup-code";
  const code = el("span", "mono setup-code", setup.code || "—");
  code.setAttribute("aria-label", setup.code ? "Enrolment code " + setup.code.split("").join(" ") : "No code yet");
  body.appendChild(setupCard("3. Enrol it", setup.code ? "A stick claims this code at its first start, from its settings file; a local tool writes the code there. It works once, until " + when + "." : "A one-time code for one stick, set for “" + setup.contest + "”. A local tool writes it into the stick’s settings file.", code, make));
  if (setup.note) body.appendChild(el("p", "bad", setup.note));

  if (setup.baseline !== null) {
    const added = Math.max(0, sticks.length - setup.baseline);
    const line = el("div", "row muted");
    line.append(el("span", "pill " + (added ? "on" : "info"), added ? "Enrolled" : "Waiting"), el("span", "", added + (added === 1 ? " stick" : " sticks") + " enrolled since the code was made. This page updates when one appears."));
    body.appendChild(line);
  }
  body.appendChild(setupFoot(setupButton("Back", "btn", () => setupGo(3)), setupButton("Finish", "btn pri", () => { helpDialog.close(); navigate("/sticks"); })));
  return body;
}

function drawSetup() {
  drawSetupCard();
  if (!helpGuideOpen()) return;
  const box = setupBox();
  if (!box) return;
  if (!isAdmin()) { box.replaceChildren(el("p", "muted", "Only an administrator or owner can set up sticks.")); return; }
  if (!contestsLoaded) { if (!box.firstChild) box.appendChild(skeleton(3)); return; }
  if (!setup.step) setup.step = !profiles.length ? 2 : !contests.length ? 3 : 4;
  setup.pick = setup.pick || (profiles.length ? profiles[0].id : "new");
  setup.contestPick = setup.contestPick || "new";
  // Steps 3 and 4 need the earlier answers: a reload lands on the profile or contest it can name.
  if (setup.step >= 3 && !setup.profile) {
    const first = profiles.find((p) => p.id === setup.pick) || profiles[0];
    if (!first) { setup.step = 2; } else { setup.profile = { id: first.id, name: first.name }; }
  }
  if (setup.step === 4 && !setup.contest) {
    if (contests.length) setup.contest = contests[0].name; else setup.step = 3;
  }
  // A form being typed in is not drawn over.
  if (box.querySelector("form")) return;
  const panel = el("section", "ck-panel setup-panel");
  const titles = { 2: ["Profile", "What a stick does in the contest. You can change it later on the Profiles page."], 3: ["Contest", "A contest groups the sticks that sit it and names the profile they use."], 4: ["Sticks", "A stick is a USB drive that starts the contest computer."] };
  const [title, about] = titles[setup.step];
  const head = el("div", "ck-panel-head");
  const words = el("div");
  words.append(el("h2", "ck-h2", title), el("div", "ck-muted", about));
  head.appendChild(words);
  panel.append(head, setupStepper(setup.step), setup.step === 2 ? setupProfileStep() : setup.step === 3 ? setupContestStep() : setupSticksStep());
  const warn = el("div", "ck-note ck-note--warn");
  warn.setAttribute("role", "note");
  const text = el("span");
  text.append(el("b", "", "What still needs a local tool. "), "Writing a USB drive and its settings file need the computer’s disk, which a browser cannot reach. The Hub gives the image and the code.");
  warn.appendChild(text);
  box.replaceChildren(el("p", "ck-muted", "A first-run guide in the Hub: profile, contest, sticks. It uses the Hub’s own profile dialog and enrolment codes."), panel, ...(setup.step === 4 ? [warn] : []));
  const added = setup.baseline === null ? 0 : Math.max(0, sticks.length - setup.baseline);
  if (added !== setup.seen) {
    setup.seen = added;
    document.getElementById("setup-status").textContent = added + (added === 1 ? " stick enrolled." : " sticks enrolled.");
  }
}

// On the Overview, until the organization has a contest and a stick: what is done and what is next.
function drawSetupCard() {
  const box = document.getElementById("overview-setup");
  if (!isAdmin() || !contestsLoaded || !sticksLoaded || (profiles.length && contests.length && sticks.length)) { box.replaceChildren(); return; }
  const card = el("button", "card well stack hub-card-btn");
  card.type = "button";
  card.dataset.key = "setup-card";
  card.addEventListener("click", () => openHelp("guide"));
  const list = el("div", "stack");
  for (const [label, done] of [["Profile", profiles.length > 0], ["Contest", contests.length > 0], ["Sticks", sticks.length > 0]]) {
    const row = el("div", "row");
    row.append(el("span", "pill " + (done ? "on" : "new"), done ? "Done" : "To do"), el("span", "", label));
    list.appendChild(row);
  }
  card.append(el("h2", "", "Set up"), el("span", "muted", "A guide to a first profile, contest and sticks, without Keeper Forge."), list, el("b", "", "Continue setup"));
  box.replaceChildren(card);
}

// The contests whose admin password is on screen.
const shownPasswords = new Set();

// The password of the `admin` account on the contest's sticks. The Hub sends it only to admins.
function adminLogin(contest) {
  const key = org + ":" + contest.name;
  const shown = shownPasswords.has(key);
  const row = el("div", "row");
  row.append(el("span", "muted", "Stick admin: admin"), el("span", "mono", shown ? contest.admin_password : "•".repeat(8)));
  const reveal = el("button", "btn sm", shown ? "Hide password" : "Show password");
  reveal.type = "button";
  reveal.dataset.key = "pw-show:" + key;
  reveal.addEventListener("click", () => { if (shown) shownPasswords.delete(key); else shownPasswords.add(key); render(); });
  const copy = el("button", "btn sm", "Copy password");
  copy.type = "button";
  copy.dataset.key = "pw-copy:" + key;
  copy.addEventListener("click", async () => {
    const say = (text) => { document.getElementById("contest-msg").textContent = text; };
    // No clipboard on a page that is not a secure context: writeText is then missing or throws.
    try {
      await navigator.clipboard.writeText(contest.admin_password);
      say("The password was copied.");
    } catch (error) {
      say("The password could not be copied. Please show it and type it.");
    }
  });
  row.append(reveal, copy);
  return row;
}

// The "Keep only this round" button that waits for its confirmation.
let keepingRound = null;
// The contest whose "Delete contest" waits for its confirmation.
let deletingContest = null;

const DAY_FORMAT = { weekday: "short", day: "numeric", month: "short", hour: "2-digit", minute: "2-digit" };

// "5 h", "1 h 30 min": how long a round lasts.
function lasting(start, end) {
  const minutes = Math.round((Date.parse(end) - Date.parse(start)) / 60000);
  const hours = Math.floor(minutes / 60);
  const rest = minutes % 60;
  return [hours ? hours + " h" : "", rest || !hours ? rest + " min" : ""].filter(Boolean).join(" ");
}

function roundState(window, now) {
  if (now < Date.parse(window.start)) return ["Not started", "new"];
  return now < Date.parse(window.end) ? ["Running", "on"] : ["Ended", "new"];
}

// A round's line: the judge as a small label, then the round number.
function roundLabel(round) {
  const line = el("span", "contest-round");
  line.append(el("span", "contest-judge", judgeName(round.judge)), "Round " + round.round_id);
  return line;
}

// ["Sat 20 Dec, 16:00", "20:00", "4 h"]: the end's day is left out when it is the start's.
function windowRange(start, end) {
  const from = new Date(start);
  const to = new Date(end);
  const sameDay = from.toDateString() === to.toDateString();
  return [from.toLocaleString([], DAY_FORMAT), to.toLocaleString([], sameDay ? { hour: "2-digit", minute: "2-digit" } : DAY_FORMAT), lasting(start, end)];
}

// When a contest runs, in local time; the time zone and the UTC times are in the tooltip.
function windowLine(window) {
  const line = el("span", "contest-when");
  if (!window) {
    line.textContent = "Times not set";
    return line;
  }
  const [from, to, length] = windowRange(window.start, window.end);
  const at = (iso, text) => { const t = el("time", "", text); t.dateTime = iso; return t; };
  // A narrow list breaks the line only before "to", never inside the end or the duration.
  const rest = el("span");
  rest.append("to ", at(window.end, to), " (" + length + ")");
  line.append(at(window.start, from), " ", rest);
  const utc = (iso) => new Date(iso).toISOString().slice(0, 16).replace("T", " ");
  line.title = "Local time (" + Intl.DateTimeFormat().resolvedOptions().timeZone + "). UTC: " + utc(window.start) + " to " + utc(window.end);
  return line;
}

// The report and its downloads, in the header of the contest.
function juryReportLinks(name) {
  const row = el("div", "row");
  const url = contestUrl(name) + "/report";
  const print = link("Printable report", url);
  print.className = "ck-btn ck-btn--sm";
  // One download icon holds the formats; a dialog survives the 5 s redraw, a floating menu would not.
  const more = iconButton("Download the report", "i-download");
  more.addEventListener("click", () => {
    const list = el("div", "ck-stack");
    for (const [label, ext] of [["CSV", ".csv"], ["PDF", ".pdf"], ["JSON", ".json"]]) {
      const a = link(label, url + ext);
      a.className = "ck-btn";
      list.appendChild(a);
    }
    const kit = openKit({ title: "Download the report", size: "small", body: [list], foot: [kitButton("Done", "btn pri", () => kit.close())] });
  });
  row.append(print, more);
  return row;
}

// Optional CSV `handle,name[,team]` for the page and the report. Textual only: nothing is checked against it.
function namesUpload(name) {
  const row = el("div", "hub-file-row");
  const label = el("label", "hub-file-label");
  label.append(el("span", "ck-hint", "Names CSV (handle,name,team)"));
  const input = el("input", "hub-file-input");
  input.type = "file";
  input.accept = ".csv,text/csv,text/plain";
  const status = el("span", "muted");
  status.setAttribute("role", "status");
  input.addEventListener("change", async () => {
    const file = input.files[0];
    if (!file) return;
    status.textContent = "Uploading…";
    try {
      const response = await fetch(contestUrl(name) + "/names", { method: "PUT", headers: { "Content-Type": "application/octet-stream" }, body: file });
      const body = await response.json().catch(() => ({}));
      status.textContent = response.ok ? body.rows + " names saved." : body.error || "Could not save the names (HTTP " + response.status + ").";
    } catch {
      status.textContent = "Could not reach the Hub. Try again.";
    }
    input.value = "";
  });
  label.appendChild(input);
  row.append(label, status);
  return row;
}

const healthData = document.getElementById("health-data");
let healthRequest = null;

function clearHealth() {
  healthRequest = null;
  healthStatus = null;
  healthData.replaceChildren(skeleton(4));
}

async function loadHealth(requested, generation, session) {
  if (healthRequest && healthRequest.generation === generation && Date.now() - healthRequest.at < 30000) return;
  const request = { generation, at: Date.now() };
  healthRequest = request;
  try {
    const [response, status] = await Promise.all([call("GET", "/api/v1/orgs/" + encodeURIComponent(requested) + "/health"), call("GET", "/status.json")]);
    if (healthRequest !== request || generation !== navGen || session !== sessionEnds || requested !== org) return;
    if (!response.ok) throw new Error("Health unavailable");
    healthStatus = status.ok ? status.data : healthStatus;
    request.health = response.data;
    drawHealth(response.data, requested, session);
  } catch (error) {
    if (healthRequest === request && generation === navGen && session === sessionEnds && requested === org) {
      healthData.replaceChildren(el("p", "bad", "The health data could not be loaded. This page will retry."));
    }
  }
}

// Health is the Hub itself. The operator's admins get the Hub's own numbers; every member gets the public status the Hub
// publishes (the same as /status.json). Nothing here is about one organization's sticks or judges.
const STATUS_TILES = [["hub", "Hub", "Pages and sign-in"], ["stick_reports", "Stick reports", "Incoming sticks are accepted"], ["recording_uploads", "Recording uploads", "Recordings reach the Hub"], ["judge_reads", "Judge reads", "Standings are read from the judges"]];
const CONDITION = { ok: ["Operational", "ok", "circle-check"], delayed: ["Degraded", "warn", "alert"], outage: ["Outage", "danger", "alert"], idle: ["No recent data", "info", "info"] };
let healthStatus = null;
const COMPONENT_NAMES = { hub: "Hub", stick_reports: "Stick reports", recording_uploads: "Recording uploads", judge_reads: "Judge reads", downloads: "Image and Forge downloads", website: "Website" };

function statusTile(tone, icon, label, value, note) {
  const tile = el("div", "ck-tile ck-tile--" + tone);
  const head = el("span", "ck-tile-label");
  head.append(useIcon(icon), label);
  tile.append(head, el("span", "ck-tile-value hub-tile-text", value));
  if (note) tile.appendChild(el("span", "ck-hint", note));
  return tile;
}

function drawHealth(health, requested, session) {
  // Only the operator's admins receive the Hub-wide block, and only they may edit public incidents.
  const operator = health.version !== undefined;
  const status = healthStatus && healthStatus.components;
  const sections = [];
  const tiles = el("div", "ck-tiles");
  if (operator) {
    const { queue_counts: queue, last_hour: hour } = health;
    const waiting = queue ? queue.depth : null;
    const dead = queue ? queue.dead_letter : null;
    const calm = waiting === 0 && dead === 0;
    const banner = el("div", "ck-note ck-note--" + (calm ? "ok" : "warn"));
    banner.setAttribute("role", "status");
    banner.appendChild(useIcon(calm ? "circle-check" : "alert"));
    const text = el("span");
    text.append(el("b", "", calm ? "Everything is running. " : "Look at the queue. "), calm ? "The queue is empty and there are no dead letters." : "Waiting: " + (waiting ?? "unavailable") + ", dead letters: " + (dead ?? "unavailable") + ".");
    banner.appendChild(text);
    sections.push(banner);
    tiles.append(
      statusTile("info", "info", "Hub", health.version, "Version · up " + span(health.uptime_seconds)),
      statusTile(health.queueing ? "ok" : "warn", "circle-check", "Ingress queueing", health.queueing ? "On" : "Off", "Reports are queued, then stored"),
      statusTile(waiting ? "warn" : "ok", "circle-check", "Queue depth", String(waiting ?? "—"), "Waiting to be stored"),
      statusTile(dead ? "danger" : "ok", dead ? "alert" : "circle-check", "Dead letters", String(dead ?? "—"), "Failed after retries"),
    );
    sections.push(tiles);
    const counts = el("section", "ck-panel ck-panel--flush");
    const head = el("div", "ck-panel-head hub-pad");
    head.appendChild(el("h2", "ck-h2", "Past hour"));
    counts.appendChild(head);
    const list = el("ul", "ck-list");
    for (const [label, value, watch] of [["Events", hour.events], ["Completed uploads", hour.uploads], ["Refused bodies", hour.refused_bodies, true], ["Store errors", hour.store_errors, true], ["Recording blob errors", hour.blob_errors, true]]) {
      const row = el("li", "ck-row hub-split-row");
      row.append(el("span", "", label));
      const right = el("span", "row");
      if (watch) right.appendChild(el("span", "pill " + (value ? "warn" : "on"), value ? "Look" : "None"));
      right.appendChild(el("b", "", String(value)));
      row.appendChild(right);
      list.appendChild(row);
    }
    counts.append(list, el("p", "ck-hint hub-pad", "Hub-wide counts since start-up, up to the past hour."));
    sections.push(counts);
  } else {
    const bad = STATUS_TILES.filter(([key]) => status && status[key] && !["ok", "idle"].includes(status[key].state));
    const banner = el("div", "ck-note ck-note--" + (bad.length ? "warn" : "ok"));
    banner.setAttribute("role", "status");
    banner.appendChild(useIcon(bad.length ? "alert" : "circle-check"));
    const text = el("span");
    text.append(el("b", "", bad.length ? bad.map(([, name]) => name).join(", ") + (bad.length === 1 ? " is " : " are ") + "affected. " : "Everything is running. "), bad.length ? "The operators publish what they know below." : "The Hub, sticks and judges are working.");
    banner.appendChild(text);
    sections.push(banner);
    for (const [key, name, note] of STATUS_TILES) {
      const [word, tone, icon] = CONDITION[status && status[key] ? status[key].state : "idle"] || CONDITION.idle;
      tiles.appendChild(statusTile(tone, icon, name, word, note));
    }
    sections.push(tiles);
  }
  sections.push(incidentsCard(requested, session, operator));
  if (!operator) sections.push(el("p", "ck-muted", "Queue depth, dead letters and hourly counts are shown to the operator's admins only."));
  healthData.replaceChildren(...sections);
}

// The open incidents of the public status page. An operator admin publishes one in the right-hand panel and marks it resolved.
function incidentsCard(requested, session, operator) {
  const card = el("section", "ck-panel ck-panel--flush");
  const head = el("div", "ck-panel-head hub-pad");
  head.appendChild(el("h2", "ck-h2", "Public incidents"));
  if (operator) {
    const publish = kitButton("Publish incident…", "btn sm", () => incidentForm(requested, session));
    publish.prepend(useIcon("plus"));
    publish.dataset.key = "incident-new";
    head.appendChild(publish);
  } else head.appendChild(el("span", "ck-hint", "Same as the public status page"));
  card.appendChild(head);
  const open = ((healthStatus && healthStatus.incidents) || []).filter((entry) => !entry.end);
  const list = el("ul", "ck-list");
  for (const incident of open) {
    const row = el("li", "ck-row hub-split-row");
    const text = el("span", "stack");
    text.append(el("b", "", incident.title), el("span", "hub-sub", "Affects: " + incident.components.map((c) => COMPONENT_NAMES[c] || c).join(", ") + " · since " + new Date(incident.start).toLocaleString([], DAY_FORMAT)), el("span", "", incident.text));
    row.appendChild(text);
    if (operator) {
      row.appendChild(act("Mark resolved", "incident:" + incident.start, () => {
        void changeIncidents(requested, session, (latest) => {
          const match = latest.find((entry) => entry.title === incident.title && entry.start === incident.start && !entry.end);
          if (!match) throw new Error("This incident has already changed. Reload the page to refresh.");
          match.end = new Date().toISOString();
        });
      }, "btn sm"));
    } else row.appendChild(el("span", "pill warn", "Open"));
    list.appendChild(row);
  }
  if (!open.length) list.appendChild(el("li", "ck-row ck-muted", "No open incidents."));
  card.append(list, el("p", "ck-hint hub-pad", ""));
  card.lastChild.setAttribute("role", "status");
  card.lastChild.id = "incident-status";
  return card;
}

let incidentsBusy = false;
async function readIncidents() {
  const response = await call("GET", "/status.json");
  if (!response.ok || !Array.isArray(response.data?.incidents)) throw new Error("Public incidents could not be read.");
  const revision = response.headers.get("X-CK-Incidents-Revision");
  if (!revision) throw new Error("Public incidents are unavailable.");
  return { latest: response.data.incidents, revision, data: response.data };
}

// Reads the incidents again, lets `change` edit them and writes the whole list back with the revision it read: another
// administrator's change in between is refused by the Hub (412) and said, not overwritten.
async function changeIncidents(requested, session, change) {
  const say = (text) => { const line = document.getElementById("incident-status"); if (line) line.textContent = text; };
  const stillHere = () => org === requested && session === sessionEnds && isAdmin();
  if (incidentsBusy || !stillHere()) return false;
  incidentsBusy = true;
  say("Publishing…");
  try {
    const { latest, revision, data } = await readIncidents();
    if (!stillHere()) return false;
    change(latest);
    const response = await call("PUT", "/api/v1/orgs/" + encodeURIComponent(requested) + "/status/incidents", latest, { "X-CK-Incidents-Revision": revision });
    if (response.status === 412) throw new Error("Another administrator changed the incidents. Reload the page and try again.");
    if (!response.ok) throw new Error("The incident update could not be published.");
    healthStatus = { ...data, incidents: latest };
    if (healthRequest) drawHealth(healthRequest.health, requested, session);
    say("Published to the public status page.");
    return true;
  } catch (error) {
    say(error.message || "The incident update could not be published.");
    return false;
  } finally {
    incidentsBusy = false;
  }
}

function incidentForm(requested, session) {
  const title = el("input", "input");
  title.required = true;
  title.maxLength = 100;
  title.placeholder = "Short title";
  const text = el("textarea", "input");
  text.required = true;
  text.maxLength = 500;
  text.rows = 3;
  text.placeholder = "What people should know";
  const fields = el("fieldset", "hub-components");
  fields.appendChild(el("legend", "ck-label", "Affected components"));
  const checks = [];
  for (const [key, name] of Object.entries(COMPONENT_NAMES)) {
    const label = el("label", "check");
    const check = el("input", "ck-checkbox");
    check.type = "checkbox";
    check.value = key;
    checks.push(check);
    label.append(check, document.createTextNode(" " + name));
    fields.appendChild(label);
  }
  const status = el("p", "ck-hint");
  status.setAttribute("role", "status");
  const form = el("form", "ck-stack");
  const publish = kitButton("Publish incident", "btn pri", null, "submit");
  const cancel = kitButton("Cancel", "btn", closeSide);
  form.append(el("p", "ck-muted", "Publish service updates on the public status page. Keep organization and contestant details out."), labelled("Title", title), labelled("Public update", text), el("span", "ck-hint", "Up to 500 characters."), fields, status);
  form.id = "incident-form";
  publish.setAttribute("form", "incident-form");
  form.addEventListener("submit", async (event) => {
    event.preventDefault();
    const incident = { title: title.value.trim(), text: text.value.trim(), start: new Date().toISOString(), end: null, components: checks.filter((c) => c.checked).map((c) => c.value) };
    if (!incident.title || !incident.text || !incident.components.length) { status.textContent = "Enter a title and update, and select at least one affected component."; return; }
    publish.disabled = true;
    const done = await changeIncidents(requested, session, (latest) => latest.push(incident));
    publish.disabled = false;
    if (done) closeSide(); else status.textContent = document.getElementById("incident-status")?.textContent || "The incident update could not be published.";
  });
  openSide({ title: "Publish incident", sub: "Operator admins only · Every change is written to History", body: [form], foot: [cancel, publish] });
}

async function uploadContestDoc(base, file, limit, chunkSize, progress) {
  if (!file.size || file.size > limit) throw new Error("Choose a non-empty file under " + bytesText(limit) + ".");
  const blocks = [];
  for (let offset = 0; offset < file.size; offset += chunkSize) {
    const bytes = await file.slice(offset, offset + chunkSize).arrayBuffer();
    const hash = new Uint8Array(await crypto.subtle.digest("SHA-256", bytes));
    blocks.push(Array.from(hash, (byte) => byte.toString(16).padStart(2, "0")).join(""));
  }
  const start = await call("POST", base, { filename: file.name, size: file.size, blocks });
  if (!start.ok) throw new Error(start.data?.error || "Could not start the upload.");
  if (start.data.ready) return;
  const url = base + "/" + encodeURIComponent(start.data.id);
  for (let i = 0; i < blocks.length; i++) {
    progress("Uploading " + bytesText(Math.min(file.size, (i + 1) * chunkSize)) + " of " + bytesText(file.size) + "…");
    const result = await fetch(url + "/chunks/" + i, {
      method: "PUT",
      headers: { "Content-Type": "application/octet-stream" },
      body: file.slice(i * chunkSize, (i + 1) * chunkSize),
    });
    if (!result.ok) throw new Error("The upload was interrupted. Select the same file to retry.");
  }
  progress("Checking the document…");
  const done = await call("POST", url + "/complete");
  if (!done.ok) throw new Error(done.data?.error || "Could not finish the upload. Select the same file to retry.");
}

async function editContestDocs(contest) {
  const orgUrl = "/api/v1/orgs/" + encodeURIComponent(org);
  const base = orgUrl + "/docs";
  const url = contestUrl(contest.name) + "/docs";
  const intro = el("p", "ck-muted", "Tick the documents each contestant can open on their stick during this contest. Upload your own below.");
  const status = el("div", "ck-muted");
  status.setAttribute("role", "status");
  status.appendChild(skeleton(2));
  const choices = el("div", "ck-list");
  const uploadRow = el("div", "ck-row-gap");
  const kit = openKit({ title: "Documents for contestants", size: "medium", body: [intro, status, choices, uploadRow], foot: [kitButton("Cancel", "btn", () => kit.close())] });
  const dialog = kit.dialog;
  try {
    let [catalog, selected] = await Promise.all([call("GET", base), call("GET", url)]);
    if (!catalog.ok || !selected.ok) throw new Error("Could not load the document library.");
    const selectedFiles = selected.data.packages;
    const picked = new Set(selectedFiles.map((file) => file.id));
    const show = () => {
      const library = new Map(catalog.data.packages.map((file) => [file.id, file]));
      for (const file of selectedFiles) {
        if (picked.has(file.id) && !library.has(file.id)) library.set(file.id, file);
      }
      choices.replaceChildren();
      for (const file of library.values()) {
        const option = el("div", "ck-row");
        const label = el("label", "ck-check");
        const check = el("input", "ck-checkbox");
        check.type = "checkbox";
        check.checked = picked.has(file.id);
        check.addEventListener("change", () => {
          if (check.checked && picked.size >= catalog.data.max_picks) {
            check.checked = false;
            status.textContent = "Choose at most " + catalog.data.max_picks + " documents.";
            return;
          }
          if (check.checked) picked.add(file.id);
          else picked.delete(file.id);
        });
        const details = [];
        for (const language of file.languages || []) {
          details.push(({ c: "C", cpp: "C++", python3: "Python" })[language]);
        }
        details.push(bytesText(file.size));
        if (file.version) details.push(file.version);
        if (file.license) details.push(file.license);
        if (file.attribution) details.push(file.attribution);
        const text = el("span", "ck-stack");
        text.style.gap = "2px";
        text.append(el("strong", "", file.name), el("span", "ck-muted ck-small", details.join(" · ")));
        if (file.description) text.appendChild(el("span", "ck-muted ck-small", file.description));
        label.append(check, text);
        option.appendChild(label);
        const saved = selectedFiles.find((selected) => selected.id === file.id);
        if (saved) {
          const link = el("a", "ck-link", "Download");
          link.href = saved.url;
          option.appendChild(link);
        }
        choices.appendChild(option);
      }
      status.textContent = catalog.data.curated_unavailable
        ? "Curated packages are temporarily unavailable."
        : library.size ? "" : "The library is empty.";
    };
    const file = el("input", "ck-input");
    file.type = "file";
    file.accept = ".pdf,.html,.htm,.txt,.tar.zst";
    file.setAttribute("aria-label", "Organisation document to upload");
    const upload = el("button", "ck-btn", "Upload");
    const save = el("button", "ck-btn ck-btn--primary", "Save documents");
    upload.type = save.type = "button";
    file.addEventListener("change", () => { upload.disabled = !file.files.length; });
    upload.disabled = true;
    upload.addEventListener("click", async () => {
      const documentFile = file.files[0];
      if (!documentFile) return;
      upload.disabled = save.disabled = file.disabled = true;
      status.textContent = "Checking the file…";
      try {
        await uploadContestDoc(base, documentFile, catalog.data.max_bytes, catalog.data.chunk_size,
          (text) => { status.textContent = text; });
        const updated = await call("GET", base);
        if (!updated.ok) throw new Error("Document uploaded. Reopen the library to see it.");
        catalog = updated;
        file.value = "";
        show();
        status.textContent = "Document uploaded. Select it to include it in this contest.";
      } catch (error) {
        status.textContent = error.message || "Could not upload the document.";
      } finally {
        upload.disabled = !file.files.length;
        save.disabled = file.disabled = false;
      }
    });
    save.addEventListener("click", async () => {
      upload.disabled = save.disabled = file.disabled = true;
      try {
        const result = await call("PUT", url, { ids: [...picked] });
        if (!result.ok) throw new Error(result.data?.error || "Could not save the selected documents.");
        dialog.close();
      } catch (error) {
        status.textContent = error.message || "Could not save the selected documents.";
      } finally {
        upload.disabled = !file.files.length;
        save.disabled = file.disabled = false;
      }
    });
    uploadRow.append(file, upload);
    kit.foot.appendChild(save);
    show();
  } catch (error) {
    status.textContent = error.message || "Could not load the document library.";
  }
}


// Confirmation after a deletion, in English and Romanian. It names only what the deletion removes.
const DELETION_DONE = [
  ["en", ["Deletion completed.", "The records of this contestant in this contest \u2014 the events, self-test results, evidence references, recording and screenshot upload records, evidence logs, organiser notes, contest roster binding, name list entry, judge submissions, heartbeat, boot and offline records and dispute export files listed above \u2014 have been permanently removed from active systems. Anything not listed above (for example media without a capture time) is not covered. An anonymized count-only deletion entry has been logged for audit purposes. Isolated ransomware-protection copies expire automatically and permanently within 7 days (database backups) and 14 days (recording storage soft-delete) and cannot be accessed during that period."]],
  ["ro", ["\u0218tergere finalizat\u0103.", "Datele acestui concurent din acest concurs \u2014 evenimentele, rezultatele auto-testelor, referin\u021bele de dovezi, \u00eenregistr\u0103rile \u0219i capturile de ecran, jurnalele de dovezi, notele organizatorului, asocierea cu lista concursului, \u00eenregistrarea din lista de nume, submisiile juriului, semnalele de via\u021b\u0103 (heartbeat), pornirile, perioadele offline \u0219i fi\u0219ierele de export pentru dispute, enumerate mai sus \u2014 au fost eliminate definitiv din sistemele active. Ce nu este enumerat mai sus (de exemplu media f\u0103r\u0103 moment de captur\u0103) nu este acoperit. \u00cen jurnalul de audit s-a p\u0103strat exclusiv o \u00eenregistrare anonimizat\u0103 cu num\u0103rul de elemente \u0219terse. Copiile izolate de protec\u021bie expir\u0103 automat \u0219i definitiv \u00een 7 zile (copiile bazei de date) \u0219i 14 zile (stocarea \u00eenregistr\u0103rilor) \u0219i nu pot fi accesate \u00een acest interval."]],
];

function countRow(label, count) {
  const li = el("li", "ck-row");
  li.append(el("span", "", label), el("span", "ck-mono", String(count)));
  return li;
}

function previewContestantData(name) {
  const url = contestUrl(name) + "/contestant-deletion-preview";
  const form = el("form", "ck-row-gap");
  const mode = el("select", "ck-input");
  mode.style.width = "auto";
  mode.setAttribute("aria-label", "Find contestant by");
  mode.append(new Option("Stick ID", "stick_id"), new Option("Bound judge handle", "handle"));
  const value = el("input", "ck-input");
  value.style.flex = "1 1 14em";
  value.required = true;
  value.maxLength = 200;
  value.setAttribute("aria-label", "Stick ID or bound judge handle");
  const show = el("button", "ck-btn ck-btn--primary", "Preview");
  form.append(mode, value, show);
  const status = el("p", "ck-muted");
  status.setAttribute("role", "status");
  const list = el("ul", "ck-list");
  const erase = el("form", "ck-stack");
  erase.hidden = true;
  const code = el("input", "ck-input");
  code.required = true;
  code.inputMode = "numeric";
  code.autocomplete = "one-time-code";
  code.maxLength = 8;
  code.setAttribute("aria-label", "Authenticator code");
  code.placeholder = "Authenticator code";
  const remove = el("button", "ck-btn ck-btn--danger", "Delete this contestant permanently");
  erase.append(
    el("p", "ck-note ck-note--error", "This removes exactly the records counted above. It cannot be undone from the Hub; copies in database backups (7 days) and recording storage (14 days) expire on their own, so it is fully gone after 14 days. Only the contest owner can do it, with a fresh code from the authenticator app."),
    code,
    remove,
  );
  let selected = null;
  const labels = {
    events: "Other events", self_test_results: "Self-test results", evidence_refs: "Evidence references",
    recording_uploads: "Recorded video upload records", screenshot_uploads: "Screenshot upload records", evidence_logs: "Evidence logs",
    organizer_notes: "Organiser notes", dispute_exports: "Dispute export files", roster_bindings: "Contest roster bindings",
    contest_names: "Name list entries", judge_submissions: "Judge submissions", heartbeats: "Heartbeat records", boots: "Boot records", offline_spans: "Offline periods",
  };
  form.addEventListener("submit", async (event) => {
    event.preventDefault();
    list.replaceChildren();
    show.disabled = true;
    status.textContent = "Counting contest records…";
    try {
      const result = await call("POST", url, { [mode.value]: value.value.trim() });
      if (!result.ok) throw new Error(result.data?.error || "Could not load the preview.");
      for (const [kind, label] of Object.entries(labels)) {
        list.appendChild(countRow(label, result.data.counts[kind]));
      }
      status.textContent = "Counts cover Hub records attributed to this contest.";
      selected = { [mode.value]: value.value.trim() };
      erase.hidden = false;
    } catch (error) {
      status.textContent = error.message || "Could not load the preview.";
    } finally {
      show.disabled = false;
    }
  });
  erase.addEventListener("submit", async (event) => {
    event.preventDefault();
    if (!selected) return;
    remove.disabled = true;
    status.textContent = "Deleting…";
    try {
      const result = await call("POST", contestUrl(name) + "/contestant-deletion", selected, { "X-CK-TOTP": code.value.trim() });
      if (!result.ok) throw new Error(result.data?.error || "Could not delete the contestant.");
      list.replaceChildren();
      for (const [kind, label] of Object.entries(labels)) {
        if (kind in result.data.counts) list.appendChild(countRow(label, result.data.counts[kind]));
      }
      erase.hidden = true;
      selected = null;
      code.value = "";
      status.replaceChildren(...DELETION_DONE.map(([lang, text]) => {
        const p = el("p", "");
        p.lang = lang;
        p.append(el("strong", "", text[0]), " " + text[1]);
        return p;
      }));
    } catch (error) {
      status.textContent = error.message || "Could not delete the contestant.";
    } finally {
      remove.disabled = false;
    }
  });
  const kit = openKit({
    title: "Preview contestant data", size: "medium", sticky: true,
    body: [el("p", "ck-muted", "Look up one contestant to see how many records the Hub holds for them in this contest. Nothing is deleted until you confirm below."), form, status, list, erase],
    foot: [kitButton("Done", "btn pri", () => kit.close())],
  });
  const dialog = kit.dialog;
}


// The page shows one contest at a time: a list on the left, the chosen contest on the right.
let contestPick = null;
let contestTab = "overview";
// When a click on a tab or a contest happened: the content fades in for the next 160 ms (--k-dur-tab) only. A redraw
// inside that time (the notes arriving) continues the same fade; the redraw every few seconds never starts one.
let contestFade = 0;
const FADE_MS = 160;
let deleteFresh = false;
// What the Overview table shows: all sticks or the ones that need a look, and the words typed in its search.
let stickFilter = "all";
let stickQuery = "";
// Which contests the list shows: all, live, soon or ended.
let contestFilter = "all";
const LIST_KEEP = 6;
const STICK_KEEP = 8;

function useIcon(id) {
  const svg = document.createElementNS(SVG_NS, "svg");
  svg.setAttribute("class", "ck-ico");
  svg.setAttribute("aria-hidden", "true");
  const use = document.createElementNS(SVG_NS, "use");
  use.setAttribute("href", "#i-" + id);
  svg.appendChild(use);
  return svg;
}

// The first round's data, fetched again when older than 30 s.
function roundData(contest) {
  const round = contest.rounds[0];
  if (!round) return null;
  const cached = contestViews.get(contestKey(round.round_id, round.judge, contest.name));
  if (!cached || Date.now() - cached.at > 30000) void fetchContest(round.round_id, round.judge, contest.name);
  return cached && cached.data;
}

const WINDOW_SOURCE_LABELS = { profile: "From default profile", judge: "From judge", contest: "Typed on this contest" };

function contestWindow(contest, data) {
  if (contest.starts_at && contest.ends_at) return { start: contest.starts_at, end: contest.ends_at };
  return data && data.round ? data.round : null;
}

function toLocalInput(iso) {
  if (!iso) return "";
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return "";
  const pad = (n) => String(n).padStart(2, "0");
  return date.getFullYear() + "-" + pad(date.getMonth() + 1) + "-" + pad(date.getDate())
    + "T" + pad(date.getHours()) + ":" + pad(date.getMinutes());
}

function fromLocalInput(value) {
  if (!value) return null;
  const date = new Date(value);
  return Number.isNaN(date.getTime()) ? null : date.toISOString();
}

function contestState(contest, data) {
  const window = contestWindow(contest, data);
  if (window) return roundState(window, Date.now());
  if (!contest.rounds.length) return ["No round set", "off"];
  return null;
}

// What needs a look in a contest, in words: the warning bar says them and "See submissions" follows the last.
function contestNeeds(members, data) {
  const live = members.filter((s) => !isInactive(s));
  const count = (n, one, many) => (n ? n + " " + (n === 1 ? one : many) : "");
  return [
    count(live.filter(isOffline).length, "stick offline", "sticks offline"),
    count(live.filter(needsLook).length, "stick with a warning", "sticks with a warning"),
    count(live.filter((s) => s.firewall?.state === "pending").length, "stick waiting for its firewall", "sticks waiting for their firewall"),
    count((data && data.suspect) || 0, "suspect submission", "suspect submissions"),
  ].filter(Boolean);
}

// Offline, a warning or a firewall still waiting: the sticks "Needs a look" shows.
const stickProblem = (stick) => rank(stick) <= 1 || stick.firewall?.state === "pending";

function pickContestTab(id) {
  if (id === contestTab) return;
  slide = indNow && { from: indNow, at: performance.now() };
  contestTab = id;
  roomOpen = false;
  roomPick = "all";
  contestFade = performance.now();
  render("ctab:" + id);
}

// One tab bar for the life of the page, moved into each redraw: its underline then slides from tab to tab, and a redraw
// that changes nothing moves nothing.
let tabsBar = null;
let roomCount = 0;
function contestTabs(data) {
  if (!tabsBar) {
    tabsBar = el("div", "ck-tabs");
    tabsBar.setAttribute("role", "tablist");
    for (const [id, label] of [["overview", "Overview"], ["rooms", "Rooms"], ["submissions", "Submissions"], ["setup", "Setup"]]) {
      const tab = el("button", "", label);
      tab.type = "button";
      tab.id = "contest-tab-" + id;
      tab.dataset.tab = id;
      tab.setAttribute("role", "tab");
      tab.setAttribute("aria-controls", "contest-panel");
      tab.dataset.key = "ctab:" + id;
      tab.addEventListener("click", () => pickContestTab(id));
      tabsBar.appendChild(tab);
    }
  }
  for (const tab of tabsBar.children) {
    tab.setAttribute("aria-selected", String(contestTab === tab.dataset.tab));
    tab.querySelector(".ck-pill")?.remove();
    if (tab.dataset.tab === "rooms" && roomCount) tab.appendChild(el("span", "pill new", String(roomCount)));
    if (tab.dataset.tab === "submissions" && data && data.submissions.length) tab.appendChild(el("span", "pill " + (data.suspect ? "off" : "new"), String(data.suspect || data.submissions.length)));
  }
  return tabsBar;
}

// The underline sits under the selected tab. Each redraw puts it there without a transition; a click on a tab slides it
// (Web Animations on the ::after), and a redraw within the slide carries on from the same moment.
let indNow = null;
let slide = null;
function placeTabs() {
  const on = tabsBar && tabsBar.querySelector('[aria-selected="true"]');
  if (!on || !on.offsetWidth) return;
  const to = [on.offsetLeft, on.offsetWidth];
  tabsBar.dataset.ind = "";
  tabsBar.classList.add("is-placing");
  tabsBar.style.setProperty("--ind-x", to[0] + "px");
  tabsBar.style.setProperty("--ind-w", to[1] + "px");
  void tabsBar.offsetWidth;
  tabsBar.classList.remove("is-placing");
  const elapsed = slide ? performance.now() - slide.at : FADE_MS;
  if (slide && elapsed < FADE_MS && slowMotion()) {
    const at = (x, w) => ({ transform: "translateX(" + x + "px)", width: w + "px" });
    tabsBar.animate([at(...slide.from), at(...to)], { duration: FADE_MS, delay: -elapsed, easing: "cubic-bezier(0.32, 0.72, 0, 1)", pseudoElement: "::after" });
  } else slide = null;
  indNow = to;
}

function contestHead(contest, data) {
  const panel = el("section", "ck-panel ck-stack");
  const top = el("div", "row contest-top");
  top.appendChild(el("h2", "ck-h2", contest.name));
  const state = contestState(contest, data);
  if (state) top.appendChild(el("span", "pill " + state[1], state[0]));
  top.appendChild(el("span", "grow"));
  top.appendChild(juryReportLinks(contest.name));
  panel.appendChild(top);
  // A contest has one round. One stored with more keeps them until an admin chooses which stays.
  const window = contestWindow(contest, data);
  const about = el("div", "contest-about");
  if (contest.rounds.length) about.append(...contest.rounds.map(roundLabel));
  else about.appendChild(el("span", "muted", "No judge round is configured. Only stick reports are shown."));
  if (window || contest.rounds.length) about.appendChild(windowLine(window));
  panel.appendChild(about);
  panel.appendChild(contestTabs(data));
  return panel;
}

function contestAlert(needs, data) {
  const note = el("div", "ck-note ck-note--warn");
  note.setAttribute("role", "status");
  note.appendChild(useIcon("alert"));
  const body = el("div", "contest-alert");
  const text = el("span");
  text.append(el("b", "", needs.length + (needs.length === 1 ? " thing needs" : " things need") + " a look."), " " + needs.join(", ") + ".");
  body.appendChild(text);
  const links = el("span", "row");
  const go = (label, key, run) => {
    const button = el("button", "ck-btn ck-btn--sm ck-btn--ghost", label);
    button.type = "button";
    button.dataset.key = key;
    button.addEventListener("click", run);
    links.appendChild(button);
  };
  if (data && data.suspect) go("See suspect", "contest-see-suspect", () => pickContestTab("submissions"));
  if (needs.length > (data && data.suspect ? 1 : 0)) go("See sticks", "contest-see-sticks", () => { stickFilter = "look"; render("contest-see-sticks"); });
  body.appendChild(links);
  note.appendChild(body);
  return note;
}

// The numbers of a contest that matter during it: sticks, online, submissions, suspect.
function contestTiles(members, data) {
  const tiles = el("div", "tiles");
  tiles.appendChild(netTile(String(members.length), "Sticks"));
  tiles.appendChild(netTile(String(members.filter((s) => s.online).length), "Online"));
  if (data) {
    tiles.appendChild(netTile(String(data.submissions.length), "Submissions"));
    tiles.appendChild(netTile(String(data.suspect || 0), "Suspect", !!data.suspect));
  }
  return tiles;
}

// ---- Rooms: the sticks of a contest grouped by the room they sit in (the stick's Room, its `site`). The Room board page is gone;
// a room is a card on the contest's Rooms tab and opens as a board of tiles, each opening the stick panel.
const NO_ROOM = "No room set";
const roomOf = (stick) => (stick.site || "").trim() || NO_ROOM;
let roomOpen = false;
let roomPick = "all";
let roomProblems = false;
let stickRoom = "all";

const roomStatus = (stick) => (stick.paused ? "Paused" : stick.online ? "Online" : "Offline");
// Problems first: an open alert, a warning, a red self-test or a full disk, then offline, then anything amber, then the rest.
function roomRank(stick) {
  const status = roomStatus(stick);
  return openOffline(stick) || stick.warnings?.length || stick.self_test?.status === "red" || stick.last?.recorder === "low disk" ? 0
    : status === "Offline" ? 1
    : ["none", "partial"].includes(stick.protection?.level) || stick.self_test?.status === "amber" ? 2 : 3;
}
const byRoomRank = (a, b) => roomRank(a) - roomRank(b) || teamName(a).localeCompare(teamName(b), undefined, { numeric: true });

function roomList(members) {
  const by = new Map();
  for (const stick of members) {
    const name = roomOf(stick);
    if (!by.has(name)) by.set(name, []);
    by.get(name).push(stick);
  }
  return [...by].sort(([a], [b]) => (a === NO_ROOM) - (b === NO_ROOM) || a.localeCompare(b, undefined, { numeric: true }))
    .map(([name, list]) => ({ name, members: list.sort(byRoomRank) }));
}

const dotTone = (stick) => (roomRank(stick) === 0 ? "warn" : roomStatus(stick) === "Offline" ? "danger" : "ok");

function roomCard(room) {
  const card = el("button", "ck-panel hub-room-card");
  card.type = "button";
  card.dataset.key = "room:" + room.name;
  const online = room.members.filter((s) => s.online).length;
  const offline = room.members.filter((s) => roomStatus(s) === "Offline").length;
  const look = room.members.filter((s) => roomRank(s) === 0 && roomStatus(s) !== "Offline").length;
  const networks = [...new Set(room.members.map((s) => s.venue_network).filter(Boolean))];
  const top = el("span", "hub-split");
  top.append(el("h3", "ck-h3", room.name), useIcon("chevron-right"));
  card.append(top, el("span", "hub-sub", [networks.join(", "), plural(room.members.length, "stick", "sticks")].filter(Boolean).join(" · ")));
  const big = el("span", "hub-room-big");
  big.append(el("b", "", online + " of " + room.members.length), " online");
  const bar = el("span", "hub-room-bar");
  const fill = el("i");
  fill.style.width = Math.round((100 * online) / Math.max(1, room.members.length)) + "%";
  bar.appendChild(fill);
  const dots = el("span", "hub-dots");
  dots.setAttribute("role", "img");
  dots.setAttribute("aria-label", online + " of " + room.members.length + (room.members.length === 1 ? " stick online, " : " sticks online, ") + look + (look === 1 ? " needs a look, " : " need a look, ") + offline + " offline");
  for (const stick of room.members) {
    const dot = el("i", "hub-dot hub-dot--" + dotTone(stick));
    dot.title = teamName(stick) + ": " + roomStatus(stick);
    dots.appendChild(dot);
  }
  const badges = el("span", "row");
  if (look) badges.appendChild(el("span", "pill warn", look + (look === 1 ? " needs a look" : " need a look")));
  if (offline) badges.appendChild(el("span", "pill off", offline + " offline"));
  card.append(big, bar, dots, badges);
  const said = room.members.filter((s) => roomRank(s) === 0).slice(0, 2).map((s) => {
    const alert = openOffline(s);
    return teamName(s) + ": " + (s.warnings?.[0] || (alert ? "offline since " + new Date(alert.from).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" }) : "needs a look"));
  });
  if (said.length) card.appendChild(el("span", "hub-sub", said.join(" · ")));
  card.addEventListener("click", () => openRoom(room.name));
  return card;
}

function openRoom(name) {
  roomOpen = true;
  roomPick = name;
  contestFade = performance.now();
  render("room:" + name);
}

function roomTile(stick) {
  const tile = el("button", "ck-panel room-tile" + (roomRank(stick) < 3 ? " room-problem" : ""));
  tile.type = "button";
  tile.dataset.key = "rtile:" + stick.stick_id;
  const status = roomStatus(stick);
  const alert = openOffline(stick);
  tile.appendChild(el("strong", "", stick.bound_handle || teamName(stick)));
  const place = [stick.site, machineOf(stick)].filter(Boolean).join(" · ");
  if (place) tile.appendChild(el("span", "ck-muted", place));
  const badges = el("div", "row");
  badges.append(el("span", "pill " + { Online: "on", Offline: "off", Paused: "warn" }[status], status), recorderPill(stick));
  tile.append(badges,
    el("span", "", "Protection · " + ({ full: "Full", partial: "Partial", none: "None" }[stick.protection?.level] || "Not reported")),
    el("span", "", alert ? "1 open alert" : "0 open alerts"));
  const deviceFlags = stick.device_status?.flags;
  if (deviceFlags?.length) tile.append(el("span", "", plural(deviceFlags.length, "device flag", "device flags")), el("span", "ck-muted", deviceFlags[0].text));
  if (alert) tile.appendChild(el("span", "ck-muted", (alert.hub_outage ? "Hub outage" : "Stick offline during the contest") + " · " + new Date(alert.from).toLocaleString()));
  else if (stick.warnings?.length && stick.warnings[0] !== deviceFlags?.[0]?.text) tile.appendChild(el("span", "ck-muted", stick.warnings[0]));
  tile.addEventListener("click", () => selectStick(stick.stick_id));
  return tile;
}

// The Rooms tab: cards, or one room's (or every room's) board.
function contestRooms(contest, members) {
  const box = el("div", "ck-stack");
  const rooms = roomList(members);
  if (!members.length) { box.appendChild(el("p", "ck-muted", "No sticks yet: write one with this contest name.")); return box; }
  if (roomOpen && roomPick !== "all" && !rooms.some((r) => r.name === roomPick)) roomPick = "all";
  if (!roomOpen) {
    box.appendChild(el("p", "ck-muted", "A room groups the contest's sticks by where they sit. Open one to see its sticks as a board."));
    const grid = el("div", "hub-room-grid");
    grid.append(...rooms.map(roomCard));
    box.appendChild(grid);
    return box;
  }
  const shownRooms = roomPick === "all" ? rooms : rooms.filter((r) => r.name === roomPick);
  const inRoom = shownRooms.flatMap((r) => r.members);
  const bad = inRoom.filter((s) => roomRank(s) === 0).length;
  if (bad) {
    const note = el("div", "ck-note ck-note--warn");
    note.setAttribute("role", "status");
    note.appendChild(useIcon("alert"));
    const text = el("span");
    text.append(el("b", "", plural(bad, "stick", "sticks") + (roomPick === "all" ? "" : " in " + roomPick) + (bad === 1 ? " needs" : " need") + " a look. "), "Problems come first.");
    note.appendChild(text);
    box.appendChild(note);
  }
  const bar = el("div", "row hub-room-bar-row");
  const seg = el("div", "ck-seg");
  seg.setAttribute("role", "radiogroup");
  seg.setAttribute("aria-label", "Room");
  for (const [id, label] of [["all", "All rooms"], ...rooms.map((r) => [r.name, r.name])]) {
    const button = el("button", "", label);
    button.type = "button";
    button.setAttribute("role", "radio");
    button.setAttribute("aria-checked", String(roomPick === id));
    button.dataset.key = "room-pick:" + id;
    button.addEventListener("click", () => { roomPick = id; contestFade = performance.now(); render("room-pick:" + id); });
    seg.appendChild(button);
  }
  const only = el("label", "check");
  const check = el("input", "ck-checkbox");
  check.type = "checkbox";
  check.checked = roomProblems;
  check.dataset.key = "room-problems";
  check.addEventListener("change", () => { roomProblems = check.checked; render("room-problems"); });
  only.append(check, " Only problems");
  bar.append(seg, only, el("span", "grow"), el("span", "ck-muted", listedAt ? "Last updated " + listedAt.toLocaleTimeString() : ""));
  box.appendChild(bar);
  const tiles = el("div", "tiles");
  tiles.append(netTile(inRoom.filter((s) => s.online).length + " of " + inRoom.length, "Online"), netTile(String(bad), "Need a look", bad > 0),
    netTile(String(inRoom.filter((s) => s.online && s.last?.recorder === "recording").length), "Recording"), netTile(String(inRoom.reduce((n, s) => n + (s.submissions || 0), 0)), "Submissions"));
  box.appendChild(tiles);
  const shown = inRoom.filter((s) => !roomProblems || roomRank(s) < 3).sort(byRoomRank);
  if (!shown.length) box.appendChild(el("p", "ck-muted", "No sticks match this view."));
  else box.appendChild(moreList(shown.map(roomTile), 6, "in " + (roomPick === "all" ? "these rooms" : roomPick), "room-tiles:" + contest.name + ":" + roomPick, "div", "room-tiles"));
  return box;
}

// Keeper Hub > Org > Contests > Contest > Rooms > Hall A: the contest and the room are crumbs of the Contests page.
function drawCrumbs(contest) {
  const list = document.querySelector("#crumbs ol");
  for (const old of list.querySelectorAll(".crumb-extra")) old.remove();
  const page = document.getElementById("crumb-page");
  const extra = [];
  if (currentPage() === "contests" && contest) {
    extra.push([contest.name, null]);
    if (contestTab === "rooms") {
      extra.push(["Rooms", roomOpen ? () => { roomOpen = false; roomPick = "all"; contestFade = performance.now(); render("crumb-rooms"); } : null]);
      if (roomOpen && roomPick !== "all") extra.push([roomPick, null]);
    }
  }
  if (extra.length) page.removeAttribute("aria-current"); else page.setAttribute("aria-current", "page");
  extra.forEach(([text, go], i) => {
    const item = el("li", "crumb-extra");
    item.appendChild(useIcon("chevron-right"));
    const label = go ? el("button", "hub-linkbtn", text) : el("span", "", text);
    if (go) { label.type = "button"; label.dataset.key = "crumb-" + i; label.addEventListener("click", go); }
    if (i === extra.length - 1) label.setAttribute("aria-current", "page");
    item.appendChild(label);
    list.appendChild(item);
  });
}

// Problem sticks first; a click opens the stick panel; the ones past STICK_KEEP open on "+N more sticks".
function contestSticks(contest, members) {
  const panel = el("section", "ck-panel ck-panel--flush");
  const head = el("div", "ck-panel-head");
  head.appendChild(el("h2", "ck-h2", "Sticks"));
  head.appendChild(el("span", "muted", "Problems first"));
  panel.appendChild(head);
  if (!members.length) {
    panel.appendChild(el("p", "muted hub-pad", "No sticks yet: write one with this contest name."));
    return panel;
  }
  const tools = el("div", "ck-toolbar");
  const search = el("div", "ck-toolbar-search");
  const field = el("input", "input");
  field.type = "search";
  field.placeholder = "Find a team or person";
  field.setAttribute("aria-label", "Find a team or person");
  field.value = stickQuery;
  field.dataset.key = "contest-stick-q";
  field.dataset.live = "true";
  field.addEventListener("input", () => { stickQuery = field.value; render(); });
  search.append(useIcon("search"), field);
  const seg = el("div", "ck-seg");
  seg.setAttribute("role", "radiogroup");
  seg.setAttribute("aria-label", "Show sticks");
  const needing = members.filter(stickProblem).length;
  for (const [id, label] of [["all", "All " + members.length], ["look", "Needs a look " + needing]]) {
    const button = el("button", "", label);
    button.type = "button";
    button.setAttribute("role", "radio");
    button.setAttribute("aria-checked", String(stickFilter === id));
    button.dataset.key = "contest-stick-f:" + id;
    button.addEventListener("click", () => { stickFilter = id; render("contest-stick-f:" + id); });
    seg.appendChild(button);
  }
  tools.append(search, seg);
  const rooms = roomList(members);
  if (stickRoom !== "all" && !rooms.some((r) => r.name === stickRoom)) stickRoom = "all";
  if (rooms.length > 1) {
    const roomSeg = el("div", "ck-seg");
    roomSeg.setAttribute("role", "radiogroup");
    roomSeg.setAttribute("aria-label", "Room");
    for (const [id, label] of [["all", "All rooms"], ...rooms.map((r) => [r.name, r.name])]) {
      const button = el("button", "", label);
      button.type = "button";
      button.setAttribute("role", "radio");
      button.setAttribute("aria-checked", String(stickRoom === id));
      button.dataset.key = "contest-stick-room:" + id;
      button.addEventListener("click", () => { stickRoom = id; render("contest-stick-room:" + id); });
      roomSeg.appendChild(button);
    }
    tools.appendChild(roomSeg);
  }
  tools.appendChild(makerFilter("contest", members, () => render("maker:contest")));
  panel.appendChild(tools);
  const words = stickQuery.trim().toLowerCase();
  const shown = members
    .filter((s) => (stickRoom === "all" || roomOf(s) === stickRoom) && matchesMaker(s, makers.contest) && (stickFilter === "all" || stickProblem(s)) && (!words || [teamName(s), machineOf(s), s.reported_person, s.current_user].join(" ").toLowerCase().includes(words)))
    .sort((a, b) => Number(!stickProblem(a)) - Number(!stickProblem(b)) || rank(a) - rank(b) || (a.machine_number ?? 0) - (b.machine_number ?? 0));
  if (!shown.length) {
    panel.appendChild(el("p", "muted hub-pad", "No sticks match."));
    return panel;
  }
  const wrap = el("div", "ck-table-wrap");
  const table = el("table", "ck-table");
  table.setAttribute("aria-label", "Sticks of the contest");
  const header = el("tr");
  for (const name of ["Team", "Connection", "Warnings", "Signed in"]) {
    const th = el("th", "", name);
    th.scope = "col";
    header.appendChild(th);
  }
  table.appendChild(el("thead")).appendChild(header);
  const body = el("tbody");
  for (const stick of shown) {
    const row = el("tr");
    row.dataset.clickable = "true";
    const who = el("td");
    const pick = el("button", "hub-rowbtn hub-linkbtn", teamName(stick));
    pick.type = "button";
    pick.dataset.key = "crow:" + stick.stick_id;
    pick.setAttribute("aria-label", "Show details for " + teamName(stick));
    // The whole row opens the stick panel; the button is for the keyboard and screen readers.
    row.addEventListener("click", () => selectStick(stick.stick_id));
    who.appendChild(pick);
    const place = [machineOf(stick), stick.venue_network].filter(Boolean).join(" · ");
    if (place) who.appendChild(el("div", "hub-sub", place));
    const state = el("td");
    const pill = statusPill(stick);
    pill.title = stateOf(stick);
    state.appendChild(pill);
    const ready = el("td");
    const issues = stick.warnings;
    if (!issues.length) ready.append("—");
    else if (issues.length === 1) {
      ready.appendChild(el("div", "hub-sub", issues[0]));
    } else {
      const details = el("details", "hub-ready-details");
      details.addEventListener("click", (event) => event.stopPropagation());
      details.appendChild(el("summary", "hub-sub", issues.length + " issues"));
      const list = el("ul", "hub-ready-list");
      for (const issue of issues) list.appendChild(el("li", "", issue));
      details.appendChild(list);
      ready.appendChild(details);
    }
    const signed = el("td");
    signed.appendChild(document.createTextNode(stick.reported_person || stick.current_user || "Nobody signed in"));
    signed.appendChild(el("div", "hub-sub", stick.last ? ago(stick.last.seconds_ago) : "Never reported"));
    row.append(who, state, ready, signed);
    body.appendChild(row);
  }
  table.appendChild(body);
  wrap.appendChild(table);
  panel.appendChild(moreRows(wrap, STICK_KEEP, "sticks", "contest-sticks:" + contest.name));
  return panel;
}

function contestOverview(contest, members, data) {
  const box = el("div", "ck-stack");
  const needs = contestNeeds(members, data);
  if (needs.length) box.appendChild(contestAlert(needs, data));
  if (isAdmin()) {
    const bar = el("div", "row");
    bar.append(el("span", "grow"), act("Make announcement", "announce", () => openAnnouncement(contest, members)));
    box.appendChild(bar);
  }
  box.append(contestTiles(members, data), contestSticks(contest, members));
  return box;
}

// The Hub's own check of a message (ck-protocol is_valid_message_text), so the dialog says what is wrong before sending.
const ANNOUNCE_MAX = 500;
function announcementProblem(text) {
  const length = [...text.trim()].length;
  if (!length) return "Write the announcement.";
  if (length > ANNOUNCE_MAX) return "Shorten the announcement to " + ANNOUNCE_MAX + " characters (now " + length + ").";
  if (/[\u0000-\u0009\u000b-\u001f\u007f-\u009f\u202a-\u202e\u2066-\u2069]/.test(text)) return "Remove tabs and other invisible characters.";
  return "";
}

// One message to every stick of the contest. Sending asks once more with the number, so a stray click sends nothing.
function openAnnouncement(contest, members) {
  const offline = members.filter((s) => !s.online).length;
  const text = el("textarea", "input");
  text.rows = 6;
  // Room past the limit: a pasted text that is too long is said so, not cut silently.
  text.maxLength = ANNOUNCE_MAX * 2;
  text.setAttribute("aria-label", "Announcement");
  text.placeholder = "Write the announcement…";
  const left = el("span", "ck-hint");
  left.setAttribute("aria-live", "polite");
  const note = el("p", "ck-muted", "Every contestant of " + contest.name + " gets it in the Messages window of their stick." +
    (offline ? " " + sticksOf(offline) + " offline now get it if they come back within an hour." : ""));
  const status = el("p", "", "");
  status.setAttribute("role", "status");
  const cancel = kitButton("Cancel", "btn", () => ui.close());
  const send = kitButton("Send", "btn pri", null, "submit");
  let asked = false;
  let busy = false;
  const update = () => {
    const problem = announcementProblem(text.value);
    const count = [...text.value.trim()].length;
    left.textContent = problem && count ? problem : (ANNOUNCE_MAX - count) + " characters left";
    left.classList.toggle("bad", !!problem && count > 0);
    send.disabled = busy || !!problem;
    send.textContent = asked ? "Yes, send to " + sticksOf(members.length) : "Send";
  };
  text.addEventListener("input", () => { asked = false; status.textContent = ""; update(); });
  const submit = async () => {
    if (busy || announcementProblem(text.value)) return;
    if (!asked) { asked = true; status.className = "bad"; status.textContent = "Send to " + sticksOf(members.length) + "? Press again to confirm."; update(); return; }
    busy = true; asked = false; update();
    const result = await call("POST", "/api/v1/orgs/" + encodeURIComponent(org) + "/messages", { text: text.value.trim(), contest: contest.name });
    busy = false;
    if (result.ok) {
      const skipped = result.data.skipped.length;
      text.value = "";
      cancel.textContent = "Close";
      status.className = skipped ? "bad" : "";
      status.textContent = "Queued for " + sticksOf(result.data.sent) + (offline ? " (" + offline + " offline now)" : "") + ". Each stick shows it with its next report." +
        (skipped ? " Not sent to " + skipped + ": " + [...new Set(result.data.skipped.map((s) => s.error))].slice(0, 3).join(" ") : "");
      for (const stick of members) threads.delete(stick.stick_id);
    } else {
      status.className = "bad";
      status.textContent = (result.data && result.data.error) || "The announcement could not be sent (HTTP " + result.status + ").";
    }
    update();
  };
  const ui = openKit({ title: "Make announcement", sub: contest.name, sticky: true, body: [note, text, left, status], foot: [cancel, send], onSubmit: () => void submit(), focus: text });
  update();
}

function contestSubmissions(contest) {
  const box = el("div", "ck-stack sx-root");
  if (!contest.rounds.length) {
    const empty = el("section", "ck-panel ck-stack");
    empty.append(el("p", "ck-muted", "No judge round is configured yet. Add a judge round in Setup to see submissions here."));
    box.appendChild(empty);
  }
  for (const round of contest.rounds) {
    const panel = el("section", "ck-panel ck-stack");
    panel.appendChild(contestPanel(round.round_id, round.judge, contest.name, true));
    box.appendChild(panel);
  }
  return box;
}

const labelled = (text, input) => {
  const field = el("label", "field");
  field.append(el("span", "ck-label", text), input);
  return field;
};

function contestSetup(contest, members) {
  const box = el("div", "ck-stack");
  const section = (title, ...nodes) => {
    const panel = el("section", "ck-panel ck-stack");
    panel.append(el("h2", "ck-h2", title), ...nodes);
    box.appendChild(panel);
    return panel;
  };
  const admin = isAdmin();
  const known = profiles.find((p) => p.id === contest.default_profile_id);
  const defaults = [];
  const roundNodes = [];
  const several = contest.rounds.length > 1;
  if (several && admin) roundNodes.push(el("p", "hint", "Choose the one round to keep."));
  for (const round of contest.rounds) {
    const line = el("div", "row");
    line.appendChild(el("b", "", judgeName(round.judge) + " round " + round.round_id));
    if (admin) {
      line.appendChild(el("span", "grow"));
      const id = contestKey(round.round_id, round.judge, contest.name);
      const asked = keepingRound === id;
      const drop = el("button", "btn sm" + (asked ? " danger" : ""), !several ? "Remove round" : asked ? "Confirm: remove the other rounds" : "Keep only this round");
      drop.type = "button";
      drop.dataset.key = "round:" + id;
      drop.addEventListener("click", () => {
        if (several && !asked) { keepingRound = id; render(); return; }
        keepingRound = null;
        // The list may have changed while this save waited: never act on a round that is gone.
        const same = (r) => r.judge === round.judge && r.round_id === round.round_id;
        void saveContest(contest.name, (c) => c?.rounds.some(same) ? { ...c, rounds: several ? [round] : c.rounds.filter((r) => !same(r)) } : null);
      });
      line.appendChild(drop);
    }
    roundNodes.push(line);
  }
  if (admin && !contest.rounds.length) {
    const form = el("form", "row");
    const judge = el("select", "input");
    judge.setAttribute("aria-label", "Judge");
    for (const kind of ["codeforces", "vjudge"]) judge.appendChild(new Option(judgeName(kind), kind));
    const id = el("input", "input");
    id.type = "number";
    id.min = "1";
    id.required = true;
    id.placeholder = "Round number";
    id.setAttribute("aria-label", "Round number");
    form.append(judge, id, el("button", "btn sm", "Set round"));
    form.addEventListener("submit", (event) => {
      event.preventDefault();
      const added = { judge: judge.value, round_id: Number(id.value) };
      void saveContest(contest.name, (c) => c && !c.rounds.length ? { ...c, rounds: [added] } : null);
    });
    roundNodes.push(form);
  }
  if (admin) {
    const pick = el("select", "input");
    pick.setAttribute("aria-label", "Default profile");
    pick.appendChild(new Option("No default profile", ""));
    for (const p of profiles) pick.appendChild(new Option(p.name, p.id, false, p.id === contest.default_profile_id));
    pick.addEventListener("change", () => { pick.blur(); return saveContest(contest.name, (c) => c && ({ ...c, default_profile_id: pick.value || null })); });
    // The languages the stick has a notice in (NOTICE_LANGUAGES in contests.rs); English is first.
    const language = el("select", "input");
    language.setAttribute("aria-label", "Language the stick shows first");
    for (const [code, label] of [["", "English (default)"], ["ro", "Romanian"], ...(contest.notice_language && contest.notice_language !== "ro" ? [[contest.notice_language, contest.notice_language]] : [])]) language.appendChild(new Option(label, code, false, (contest.notice_language || "") === code));
    language.addEventListener("change", () => { language.blur(); return saveContest(contest.name, (c) => c && ({ ...c, notice_language: language.value || null })); });
    const fields = el("div", "hub-fields");
    fields.append(labelled("Default profile", pick), labelled("Language the stick shows first", language));
    defaults.push(fields);
  } else {
    if (contest.notice_language) defaults.push(el("p", "muted", "Stick language: " + contest.notice_language));
    if (contest.default_profile_id) defaults.push(el("p", "muted", "Default profile: " + (known ? known.name : contest.default_profile_id)));
  }
  if (admin && contest.rounds.length) roundNodes.push(el("p", "hint", "A contest has one round. Remove it to choose another."));
  section("Judge round", ...roundNodes);
  const timeNodes = [];
  if (contest.starts_at && contest.ends_at) {
    const source = WINDOW_SOURCE_LABELS[contest.window_source];
    timeNodes.push(el("p", "muted",
      new Date(contest.starts_at).toLocaleString([], DAY_FORMAT) + " to "
      + new Date(contest.ends_at).toLocaleString([], DAY_FORMAT)
      + " (" + lasting(contest.starts_at, contest.ends_at) + ")"
      + (source ? " · " + source : "")));
  } else if (!admin) {
    timeNodes.push(el("p", "muted", "No contest times set."));
  }
  if (admin) {
    const form = el("form", "ck-stack");
    const start = el("input", "input");
    start.type = "datetime-local";
    start.value = toLocalInput(contest.configured_starts_at);
    start.setAttribute("aria-label", "Contest start time");
    const end = el("input", "input");
    end.type = "datetime-local";
    end.value = toLocalInput(contest.configured_ends_at);
    end.setAttribute("aria-label", "Contest end time");
    const fields = el("div", "hub-fields");
    fields.append(labelled("Start (local time)", start), labelled("End (local time)", end));
    const actions = el("div", "row");
    const save = el("button", "btn sm", "Save times");
    save.type = "submit";
    actions.appendChild(save);
    if (contest.configured_starts_at || contest.configured_ends_at) {
      const clear = el("button", "btn sm", "Clear times");
      clear.type = "button";
      clear.addEventListener("click", () => void saveContest(contest.name, (c) => c && ({ ...c, set_starts_at: null, set_ends_at: null })));
      actions.appendChild(clear);
    }
    form.append(fields, actions);
    form.addEventListener("submit", (event) => {
      event.preventDefault();
      const message = document.getElementById("contest-msg");
      if (Boolean(start.value) !== Boolean(end.value)) {
        message.textContent = "Set both start and end times, or leave both empty.";
        return;
      }
      const startsAt = fromLocalInput(start.value);
      const endsAt = fromLocalInput(end.value);
      if (startsAt && endsAt && Date.parse(endsAt) <= Date.parse(startsAt)) {
        message.textContent = "The contest must end after it starts.";
        return;
      }
      message.textContent = "";
      void saveContest(contest.name, (c) => c && ({ ...c, set_starts_at: startsAt, set_ends_at: endsAt }));
    });
    timeNodes.push(form, el("p", "hint", "Used when neither the default profile nor the judge gives contest times. Judge times take precedence when available."));
  }
  section("Contest times", ...timeNodes);
  section("Defaults for new sticks", ...defaults);
  if (admin) {
    const docs = el("button", "btn sm", "Documents for contestants");
    docs.type = "button";
    docs.addEventListener("click", () => void editContestDocs(contest));
    const preview = el("button", "btn sm", "Preview contestant data");
    preview.type = "button";
    preview.addEventListener("click", () => previewContestantData(contest.name));
    const tools = el("div", "row");
    tools.append(docs, preview);
    section("Contestants", namesUpload(contest.name), tools);
  }
  section("Firewall", contestSites(contest.name, members));
  // Only to a current admin: a demoted user keeps the cached listing until the next load.
  if (admin && contest.admin_password) section("Stick admin", adminLogin(contest));
  if (admin) {
    const notes = el("section", "ck-panel");
    notes.appendChild(notesPanel(contestNotes(contest.name)));
    box.appendChild(notes);
    box.appendChild(deleteContest(contest));
  }
  return box;
}

function deleteContest(contest) {
  const key = org + ":" + contest.name;
  const asked = deletingContest === key;
  const panel = el("section", "ck-panel ck-stack contest-danger");
  const row = el("div", "row");
  const ask = el("button", "btn danger", "Delete contest");
  ask.type = "button";
  ask.dataset.key = "contest-delete-ask:" + key;
  ask.setAttribute("aria-expanded", String(asked));
  ask.addEventListener("click", () => { deletingContest = asked ? null : key; deleteFresh = !asked; render(); });
  row.append(ask, el("span", "muted", "Asks you to confirm first."));
  panel.appendChild(row);
  if (asked) {
    const bar = el("div", "k-expand");
    if (deleteFresh && slowMotion()) {
      bar.classList.add("is-opening");
      bar.addEventListener("animationend", () => bar.classList.remove("is-opening"), { once: true });
    }
    deleteFresh = false;
    const inner = el("div", "k-expand-inner row");
    const no = el("button", "btn sm", "Cancel");
    no.type = "button";
    no.addEventListener("click", () => { deletingContest = null; render("contest-delete-ask:" + key); });
    const del = el("button", "btn sm danger", "Confirm: delete contest");
    del.type = "button";
    del.dataset.key = "contest-delete:" + key;
    del.addEventListener("click", async () => {
      deletingContest = null;
      await fetch(contestUrl(contest.name), { method: "DELETE" });
      shownPasswords.delete(key);
      contestPick = null;
      contestTab = "overview";
      await loadContests();
      render();
    });
    inner.append(el("span", "", "Delete “" + contest.name + "”?"), el("span", "grow"), no, del);
    bar.appendChild(inner);
    panel.appendChild(bar);
  }
  return panel;
}

// all, live, soon or ended: a contest with no round is only in "all".
const contestKind = (state) => (state ? { Running: "live", "Not started": "soon", Ended: "ended" }[state[0]] : undefined);

function contestRow(contest, data, state) {
  const members = sticks.filter((s) => !isInactive(s) && s.contest === contest.name);
  const round = contest.rounds[0];
  const item = el("li");
  const button = el("button", "ck-row contest-pick");
  button.type = "button";
  button.dataset.key = "contest-pick:" + contest.name;
  if (contest.name === contestPick) button.setAttribute("aria-current", "true");
  const left = el("span", "contest-pick-name");
  left.appendChild(el("b", "", contest.name));
  if (round) left.appendChild(roundLabel(round));
  const window = contestWindow(contest, data);
  if (window || round) left.appendChild(windowLine(window));
  const side = el("span", "contest-pick-side");
  if (state) side.appendChild(el("span", "pill " + state[1], state[0]));
  side.appendChild(el("span", "hub-sub", members.length ? members.filter((s) => s.online).length + " of " + members.length + " online" : "No sticks"));
  button.append(left, side);
  button.addEventListener("click", () => {
    if (contest.name === contestPick) return;
    contestPick = contest.name;
    contestTab = "overview";
    stickFilter = "all";
    stickQuery = "";
    stickRoom = "all";
    roomOpen = false;
    roomPick = "all";
    makers.contest.clear();
    contestFade = performance.now();
    render("contest-pick:" + contest.name);
  });
  item.appendChild(button);
  return item;
}

function contestPage(contest) {
  const members = sticks.filter((s) => !isInactive(s) && s.contest === contest.name);
  const data = roundData(contest);
  const page = el("div", "ck-stack");
  page.appendChild(contestHead(contest, data));
  roomCount = roomList(members).length;
  const panel = contestTab === "submissions" ? contestSubmissions(contest) : contestTab === "setup" ? contestSetup(contest, members) : contestTab === "rooms" ? contestRooms(contest, members) : contestOverview(contest, members, data);
  panel.id = "contest-panel";
  panel.setAttribute("role", "tabpanel");
  panel.setAttribute("aria-labelledby", "contest-tab-" + contestTab);
  const elapsed = performance.now() - contestFade;
  if (contestFade && elapsed < FADE_MS && slowMotion()) {
    panel.classList.add("swap-in");
    panel.style.animationDelay = -elapsed + "ms";
    panel.addEventListener("animationend", (e) => { if (e.target === panel) panel.classList.remove("swap-in"); });
  }
  page.appendChild(panel);
  return page;
}

// The contests the Overview shows: the ones running now (until the same 30 min after the end as contestOver), else the
// last to end, and the next to start. One without a known start and end is left to the Contests page.
function overviewPicks(list, now, graceMs) {
  const known = list.filter((c) => Number.isFinite(c.start) && Number.isFinite(c.end));
  const live = known.filter((c) => c.start <= now && now <= c.end + graceMs);
  const ended = known.filter((c) => now > c.end + graceMs).sort((a, b) => b.end - a.end);
  const next = known.filter((c) => c.start > now).sort((a, b) => a.start - b.start)[0] || null;
  return { live, last: live.length ? null : ended[0] || null, next };
}

// "3 h 20 min" or, past a day and a half, "8 days".
const fromNow = (a, b) => (b - a >= 1.5 * 864e5 ? Math.round((b - a) / 864e5) + " days" : lasting(new Date(a).toISOString(), new Date(b).toISOString()));

// A link that opens a contest of the Contests page on one of its tabs.
function contestLink(contest, tab, className, text) {
  const a = el("a", className, text);
  a.href = "/contests";
  a.addEventListener("click", () => { contestPick = contest.name; contestTab = tab; });
  return a;
}

// The overview, one screen: the contest now (or the last one) with its numbers, what needs a person, the latest
// activity and the next contest. The other contests are on the Contests page.
function drawOverview() {
  const now = Date.now();
  const picks = overviewPicks(contests.map((contest) => {
    const window = contestWindow(contest, roundData(contest));
    return { contest, start: window ? Date.parse(window.start) : NaN, end: window ? Date.parse(window.end) : NaN };
  }), now, QUIET_AFTER_MS);
  const focus = picks.live.length ? picks.live : picks.last ? [picks.last] : [];
  const heads = focus.map(({ contest, start, end }) => {
    const head = el("div", "ov-head");
    const [state, tone] = roundState({ start: new Date(start).toISOString(), end: new Date(end).toISOString() }, now);
    head.append(el("span", "ov-eyebrow", now <= end ? "Now" : picks.live.length ? "Just ended" : "Last contest"),
      contestLink(contest, "overview", "ov-name", contest.name), el("span", "pill " + tone, state));
    const time = el("span", "muted ov-when", new Date(start).toLocaleString([], DAY_FORMAT) + " to " + new Date(end).toLocaleString([], DAY_FORMAT));
    time.appendChild(el("b", "", now < end ? " · ends in " + fromNow(now, end) : " · ended " + fromNow(end, now) + " ago"));
    head.appendChild(time);
    return head;
  });
  document.getElementById("overview-focus").replaceChildren(...heads);

  const tiles = document.getElementById("overview-tiles");
  if (!sticksLoaded) { if (!tiles.querySelector(".skel")) tiles.replaceChildren(skeleton(1)); }
  else {
    const live = sticks.filter((s) => !isInactive(s));
    const sticksLink = (value) => { const a = el("a"); a.href = "/sticks"; a.addEventListener("click", () => setFilter(value)); return a; };
    const tile = (a, title, big, note, tone) => {
      a.className = ck("ov-tile" + (tone ? " " + tone : ""));
      a.replaceChildren(el("span", "ov-label", title), el("b", "", big), el("span", "muted", note));
      return a;
    };
    const offline = live.filter(isOffline).length;
    const look = live.filter((s) => needsLook(s) && !contestOver(s)).length;
    const list = [
      tile(sticksLink(offline ? "offline" : "all"), "Online", live.filter((s) => s.online).length + " / " + live.length, offline ? offline + " offline" : "All reporting", offline && "warn"),
      tile(sticksLink("attn"), "Need a look", String(look), look ? "Sticks with a warning" : "No warnings", look && "warn"),
    ];
    for (const { contest } of focus) {
      const data = roundData(contest);
      const go = contestLink(contest, "submissions", "", "");
      const label = "Submissions" + (focus.length > 1 ? " · " + contest.name : "");
      const matched = data && (data.submissions || []).filter((x) => submissionState(x) === "matched").length;
      list.push(data ? tile(go, label, String((data.submissions || []).length), matched + " matched · " + (data.suspect || 0) + " suspect", data.suspect && "bad")
        : tile(go, label, "–", contest.rounds.length ? "" : "No judge round"));
    }
    tiles.replaceChildren(...list);
  }
  document.getElementById("overview-now").hidden = sticksLoaded && !focus.length && !sticks.length;
  drawOverviewContests(picks.next, now);
  drawOverviewActivity();
}

// The next contest in one line, and the way to all of them.
function drawOverviewContests(next, now) {
  const box = document.getElementById("overview-contests");
  if (!contests.length) { box.replaceChildren(); return; }
  const row = el("div", "ck-panel ov-next");
  if (next) {
    row.append(el("span", "ov-eyebrow", "Next"), contestLink(next.contest, "overview", "ov-name", next.contest.name),
      el("span", "muted", new Date(next.start).toLocaleString([], DAY_FORMAT) + " to " + new Date(next.end).toLocaleString([], DAY_FORMAT) + " · in " + fromNow(now, next.start)));
  } else row.appendChild(el("span", "muted", "No contest planned"));
  const all = el("a", "ck-link ov-all", "All contests (" + contests.length + ")");
  all.href = "/contests";
  row.appendChild(all);
  box.replaceChildren(row);
}

// The latest things done in the organization, for admins, who are the ones the Hub tells.
function drawOverviewActivity() {
  const box = document.getElementById("overview-activity");
  const entries = worthTelling();
  box.hidden = !isAdmin() || !entries.length;
  if (box.hidden) { box.replaceChildren(); return; }
  const list = el("ul", "ov-list");
  for (const entry of entries.sort((a, b) => Date.parse(b.at) - Date.parse(a.at)).slice(0, 5)) {
    const li = el("li");
    const seconds = Math.max(0, Math.round((Date.now() - Date.parse(entry.at)) / 1000));
    li.append(el("span", "ov-text", (entry.actor ? entry.actor + ": " : "") + entry.what), el("span", "muted", seconds < 86400 ? ago(seconds) : when(entry.at)));
    list.appendChild(li);
  }
  const more = el("a", "ck-link", "History");
  more.href = "/history";
  const head = el("div", "ov-panel-head");
  head.append(el("h2", "ck-h2", "Recent activity"), more);
  box.replaceChildren(head, list);
}

function drawContests() {
  const box = document.getElementById("contests");
  // A redraw every few seconds must not throw away what the admin is typing.
  const active = document.activeElement;
  if (box.contains(active) && ["INPUT", "SELECT", "TEXTAREA"].includes(active.tagName) && !active.dataset.live) return;
  document.getElementById("contest-new").hidden = !isAdmin();
  // Until the first answer: a skeleton, kept in place so the shimmer does not restart at every redraw.
  const waiting = !contestsLoaded && !contests.length;
  const empty = document.getElementById("contests-empty");
  empty.hidden = waiting || contests.length > 0;
  empty.textContent = isAdmin() ? "No contests yet. Choose New contest to add one." : "No contests yet.";
  // An open room folds the contest list away, so its board keeps the room beside the panel.
  document.getElementById("contest-side").hidden = waiting || !contests.length || (contestTab === "rooms" && roomOpen);
  if (waiting) {
    if (!box.querySelector(".skel")) box.replaceChildren(skeleton(3));
    return;
  }
  const current = contests.find((c) => c.name === contestPick) || contests[0];
  contestPick = current ? current.name : null;
  const query = document.getElementById("contest-search").value.trim().toLowerCase();
  const rows = contests.flatMap((c) => {
    const data = roundData(c);
    const state = contestState(c, data);
    return c.name.toLowerCase().includes(query) && (contestFilter === "all" || contestKind(state) === contestFilter) ? [contestRow(c, data, state)] : [];
  });
  for (const button of document.querySelectorAll("#contest-filter button")) button.setAttribute("aria-checked", String(button.dataset.f === contestFilter));
  document.getElementById("contest-list").replaceChildren(rows.length ? moreList(rows, LIST_KEEP, "contests", "contest-list", "ul", "ck-list") : el("p", "muted hub-pad", "No contest matches."));
  box.replaceChildren(...(current ? [contestPage(current)] : []));
  if (currentPage() === "contests") { placeTabs(); drawCrumbs(current); }
}

document.getElementById("contest-search").addEventListener("input", drawContests);
for (const button of document.querySelectorAll("#contest-filter button")) button.addEventListener("click", () => { contestFilter = button.dataset.f; drawContests(); });

// New contest: the name, and optionally the judge round and the default profile.
function newContestDialog() {
  let dialog;
  const name = el("input", "input");
  name.placeholder = "Contest name, e.g. RCPC";
  name.autocomplete = "off";
  name.required = true;
  const judge = el("select", "input");
  judge.setAttribute("aria-label", "Judge");
  for (const kind of ["codeforces", "vjudge"]) judge.appendChild(new Option(judgeName(kind), kind));
  const round = el("input", "input");
  round.type = "number";
  round.min = "1";
  round.setAttribute("aria-label", "Round number");
  round.placeholder = "e.g. 1842";
  const pick = el("select", "input");
  pick.setAttribute("aria-label", "Default profile");
  pick.appendChild(new Option("No default profile", ""));
  for (const p of profiles) pick.appendChild(new Option(p.name, p.id));
  const fields = el("div", "hub-fields");
  fields.append(labelled("Judge", judge), labelled("Round number", round));
  const start = el("input", "input");
  start.type = "datetime-local";
  start.setAttribute("aria-label", "Contest start time");
  const end = el("input", "input");
  end.type = "datetime-local";
  end.setAttribute("aria-label", "Contest end time");
  const timeFields = el("div", "hub-fields");
  timeFields.append(labelled("Start (local time)", start), labelled("End (local time)", end));
  const status = el("p", "ck-hint");
  status.setAttribute("role", "status");
  const body = [
    el("p", "ck-muted", "A stick joins a contest when it is written with the contest name."),
    labelled("Contest name", name),
    el("b", "", "Judge round (optional, can be set later)"), fields,
    el("b", "", "Contest times (optional, fallback when judge gives none)"), timeFields,
    labelled("Default profile", pick), el("p", "ck-hint", "Written to the sticks of this contest."), status];
  const cancel = el("button", "ck-btn", "Cancel");
  cancel.type = "button";
  cancel.addEventListener("click", () => dialog.close());
  const add = el("button", "ck-btn ck-btn--primary", "Add contest");
  add.type = "submit";
  const submit = async () => {
    // Sent as typed: the Hub refuses spaces around a name and says so.
    const text = name.value;
    // The same PUT replaces a contest, so a name already used must not send an empty one over it.
    if (contests.some((c) => c.name === text)) { status.textContent = "A contest with this name already exists."; return; }
    if (Boolean(start.value) !== Boolean(end.value)) { status.textContent = "Set both start and end times, or leave both empty."; return; }
    const startsAt = fromLocalInput(start.value);
    const endsAt = fromLocalInput(end.value);
    if (startsAt && endsAt && Date.parse(endsAt) <= Date.parse(startsAt)) { status.textContent = "The contest must end after it starts."; return; }
    const rounds = round.value ? [{ judge: judge.value, round_id: Number(round.value) }] : [];
    const created = { name: text, default_profile_id: pick.value || null, rounds };
    if (startsAt && endsAt) { created.set_starts_at = startsAt; created.set_ends_at = endsAt; }
    add.disabled = true;
    const saved = await saveContest(text, (c) => c ? null : created);
    add.disabled = false;
    // saveContest says why in the page's status line when the contest was not saved.
    if (!saved) { status.textContent = document.getElementById("contest-msg").textContent; return; }
    contestPick = text;
    contestTab = "overview";
    render();
    dialog.close();
  };
  const kit = openKit({ title: "New contest", size: "medium", sticky: true, body, foot: [cancel, add], onSubmit: submit, focus: name });
  dialog = kit.dialog;
}

document.getElementById("contest-new").addEventListener("click", newContestDialog);

// Escape closes an open confirmation in the stick details or people list and restores focus.
document.addEventListener("keydown", (event) => {
  if (event.key !== "Escape") return;
  if (confirmingRole && (document.activeElement.dataset.key || "").startsWith("people:r-")) {
    const was = confirmingRole.id;
    confirmingRole = null;
    event.preventDefault();
    drawPeople("people:r-" + was);
    return;
  }
  if (confirmingMember && document.getElementById("members").contains(document.activeElement)) {
    const was = confirmingMember;
    confirmingMember = null;
    confirmingRole = null;
    event.preventDefault();
    drawPeople("people:m-" + was);
    return;
  }
  if (!document.getElementById("detail").contains(document.activeElement)) return;
  const stick = sticks.find((s) => s.stick_id === selected);
  if (!stick) return;
  const draft = draftOf(stick);
  let back = null;
  if (draft.action) { back = "act:" + draft.action; draft.action = null; }
  else if (draft.archiving) { back = "act:archive"; draft.archiving = false; }
  else if (confirmingDelete.has(stick.stick_id)) { back = "act:delete"; confirmingDelete.delete(stick.stick_id); }
  if (back) { event.preventDefault(); render(back); }
});

const PAGE_SIZE = 25;
let pageNo = 0;

// What the stick is doing, from its last heartbeat and its warnings.
function stateOf(stick) {
  if (isArchived(stick)) return "Archived";
  if (isRetired(stick)) return "Key retired";
  if (!stick.activated || !stick.last) return "Waiting for the first heartbeat";
  if (!stick.online) return "Not reporting";
  if (stick.warnings.length) return stick.warnings[0];
  const rec = stick.last.recorder || "";
  return rec ? rec.charAt(0).toUpperCase() + rec.slice(1) : "Reporting";
}

function drawSticks() {
  const body = document.getElementById("rows");
  body.replaceChildren();
  const counts = { all: 0, online: 0, offline: 0, attn: 0, new: 0, archived: 0 };
  for (const stick of sticks) {
    if (isInactive(stick)) { counts.archived += 1; continue; }
    counts.all += 1;
    if (stick.online) counts.online += 1;
    if (isOffline(stick)) counts.offline += 1;
    if (needsLook(stick) && !contestOver(stick)) counts.attn += 1;
    if (neverSeen(stick)) counts.new += 1;
  }
  const navCount = document.getElementById("nav-count");
  navCount.hidden = counts.attn === 0;
  navCount.textContent = counts.attn;
  navCount.setAttribute("aria-label", counts.attn + (counts.attn === 1 ? " needs a look" : " need a look"));
  drawTools();

  drawAttention();
  document.getElementById("creator-slot").replaceChildren(makerFilter("sticks", sticks, () => render("maker:sticks")));

  const shown = sticks.filter(matches).sort((a, b) =>
    rank(a) - rank(b) || (a.machine_number ?? 0) - (b.machine_number ?? 0));
  const chips = [];
  if (filter !== "all") chips.push([document.querySelector('#status-filter option[value="' + filter + '"]')?.textContent || filter, () => setFilter("all")]);
  if (makers.sticks.size) chips.push([makerText(makers.sticks), () => { makers.sticks.clear(); render(); }]);
  const chipBox = chipRow(chips, shown.length + " of " + counts.all + (counts.all === 1 ? " stick" : " sticks"), () => { makers.sticks.clear(); setFilter("all"); });
  chipBox.id = "stick-chips";
  document.getElementById("stick-chips").replaceWith(chipBox);
  const pages = Math.max(1, Math.ceil(shown.length / PAGE_SIZE));
  pageNo = Math.min(pageNo, pages - 1);
  const first = pageNo * PAGE_SIZE;
  const visible = shown.slice(first, first + PAGE_SIZE);
  for (const stick of visible) {
    const row = el("tr", stick.stick_id === selected ? "is-selected" : "");
    row.dataset.clickable = "true";
    const check = cell(row, "", "ck-td-check");
    if (isAdmin() && filter !== "archived") {
      const box = el("input", "ck-checkbox");
      box.type = "checkbox";
      box.checked = bulk.has(stick.stick_id);
      box.dataset.key = "pick:" + stick.stick_id;
      box.setAttribute("aria-label", "Select " + teamName(stick));
      box.addEventListener("click", (event) => event.stopPropagation());
      box.addEventListener("change", () => { if (box.checked) bulk.add(stick.stick_id); else bulk.delete(stick.stick_id); render(); });
      check.appendChild(box);
    }
    const statusCell = cell(row, "");
    const statusWrap = el("span", "hub-status-pills");
    const pill = statusPill(stick);
    pill.title = stateOf(stick);
    statusWrap.appendChild(pill);
    if (needsLook(stick)) {
      const warn = el("span", "pill warn", stick.warnings.length === 1 ? "Warning" : stick.warnings.length + " warnings");
      warn.title = stick.warnings.join("\n");
      statusWrap.appendChild(warn);
    }
    statusCell.appendChild(statusWrap);
    const name = cell(row, "");
    const pick = el("button", "ck-th-btn hub-rowbtn", stick.machine_number ? "Machine " + stick.machine_number : "Stick");
    pick.type = "button";
    pick.dataset.key = "row:" + stick.stick_id;
    pick.setAttribute("aria-label", "Show details for " + teamName(stick));
    if (stick.stick_id === selected) pick.setAttribute("aria-current", "true");
    // The whole row opens the details; the button stays for the keyboard and screen readers.
    row.addEventListener("click", () => selectStick(stick.stick_id));
    name.appendChild(pick);
    if (stick.protection) {
      const note = el("span", "ck-muted", " reports " + { full: "full", partial: "partial", none: "no" }[stick.protection.level] + " protection, fingerprint " + stick.protection.fingerprint_sha256.slice(0, 8));
      note.title = "The stick's own word; a changed system could say anything.";
      name.appendChild(note);
    }
    cell(row, withPerson(stick));
    cell(row, stick.last ? ago(stick.last.seconds_ago) : "Never", stick.last ? "" : "ck-muted");
    cell(row, String(stick.submissions ?? 0), "ck-td-num");
    const state = cell(row, "", "ck-td-num");
    if (!isInactive(stick)) {
      const talk = el("button", "ck-th-btn hub-rowbtn", "");
      talk.appendChild(icon(ICON_MAIL));
      talk.title = "Messages";
      talk.type = "button";
      talk.dataset.key = "talk:" + stick.stick_id;
      talk.setAttribute("aria-label", "Messages of " + teamName(stick));
      talk.addEventListener("click", (event) => { event.stopPropagation(); navigate("/messages?stick=" + encodeURIComponent(stick.stick_id)); });
      state.appendChild(talk);
      if (unreadMessages(stick)) {
        const dot = el("span", "msg-unread");
        dot.setAttribute("role", "img");
        dot.setAttribute("aria-label", "Unread message");
        state.appendChild(dot);
      }
    }
    body.appendChild(row);
  }
  document.getElementById("pager-count").textContent = !sticksLoaded ? "" : shown.length
    ? (first + 1) + "-" + (first + visible.length) + " of " + shown.length + (shown.length === 1 ? " stick" : " sticks")
    : "0 sticks";
  document.getElementById("page-of").textContent = "Page " + (pageNo + 1) + " of " + pages;
  document.getElementById("page-prev").disabled = pageNo === 0;
  document.getElementById("page-next").disabled = pageNo >= pages - 1;
  drawBulk(shown, visible);
  const empty = document.getElementById("empty");
  empty.hidden = shown.length > 0;
  if (!sticksLoaded) { if (!empty.firstElementChild) empty.replaceChildren(skeleton(5)); } else empty.textContent = sticks.length ? "No sticks match your search." : "No sticks yet. Create them in Keeper Forge.";

  // The contests page opens the same stick panel from its sticks table.
  if (!["sticks", "overview", "contests"].includes(currentPage())) return;
  const current = sticks.find((s) => s.stick_id === selected);
  detailPanel(current);
}

// Old addresses: the Room board is now Contests > Rooms, and the setup guide opens inside Help and guides.
let guideWanted = false;
function currentPage() {
  if (location.pathname === "/room") history.replaceState(null, "", "/contests");
  if (location.pathname === "/setup") { history.replaceState(null, "", "/"); guideWanted = true; }
  if (location.pathname === "/forge/connect" || location.pathname === "/code") return "forge";
  if (location.pathname === "/download/image") return "downloads";
  if (location.pathname === "/people") return "people";
  if (location.pathname === "/sticks") return "sticks";
  if (location.pathname === "/health") return "health";
  if (location.pathname === "/history") return "history";
  if (location.pathname === "/messages") return "messages";
  if (location.pathname === "/actions") return "actions";
  if (location.pathname === "/contests") return "contests";
  if (location.pathname === "/profiles") return "profiles";
  return "overview";
}

// The pages that show the organization's sticks, contests and profiles.
const DATA_PAGES = new Set(["overview", "sticks", "health", "history", "messages", "actions", "contests", "profiles"]);

// The admin opens /code and types the code Keeper Forge shows; Forge may also open /code?code=K7QM-42XP. Legacy ?port=..&state=.. .
function currentForgeAsk() {
  return location.pathname === "/forge/connect" || location.pathname === "/code" ? new URLSearchParams(location.search) : null;
}
const imageStatus = document.getElementById("image-download-status");
const imageRetry = document.getElementById("image-download-retry");
const imageList = document.getElementById("image-download-list");
const imageTable = document.getElementById("image-table");
const TITLES = { login: "Log in", forge: "Connect Keeper Forge", overview: "Overview", sticks: "Sticks", health: "Health", history: "History", messages: "Messages", actions: "Actions", contests: "Contests", profiles: "Profiles", people: "People", downloads: "Downloads" };
let downloadsLoaded = false;
let filesOrg = null; // the organization whose contestant files an admin may list

// What organizers call each Linux; a family not listed (a retired one such as debian-light in an old manifest) shows its own name capitalised.
const LINUX_NAMES = { ubuntu: "Ubuntu", debian: "Debian", mint: "Linux Mint" };
// Develop builds are "<version>-dev.<run>.<attempt>[-family]"; a release is "<version>[-family]", e.g. 0.4.0-debian.
const isDevBuild = (image) => /-dev\./.test(image.version);
// The Linux the Hub recommends: only its newest release gets the Recommended pill, and it is listed first.
const RECOMMENDED_FAMILY = "debian";
let recommendedImage = null;

// The newest stable image of the recommended Linux across all hardware profiles, or null.
function pickRecommended(images) {
  const newer = (a, b) => a.version.localeCompare(b.version, undefined, { numeric: true }) > 0;
  return images
    .filter((image) => image.family === RECOMMENDED_FAMILY && !isDevBuild(image))
    .reduce((best, image) => (!best || newer(image, best) ? image : best), null);
}

// The version may end in a build date: keeper-os-0.3.0-dev.20261130.2 was built on 30 Nov 2026.
function imageDate(image) {
  const m = /(?:^|[-.])(20\d\d)(\d\d)(\d\d)(?:[-.]|$)/.exec(image.version);
  if (!m) return "";
  return new Date(Date.UTC(+m[1], +m[2] - 1, +m[3])).toLocaleDateString(undefined, { day: "numeric", month: "short", year: "numeric", timeZone: "UTC" });
}

function imageSub(image) {
  const linux = LINUX_NAMES[image.family] || image.family.charAt(0).toUpperCase() + image.family.slice(1);
  return [linux, image.profile, imageDate(image)].filter(Boolean);
}

// Details open in the right-hand panel: the file facts (no checksum: the user chose not to show SHA-256).
function imageDetails(image) {
  const recommended = image === recommendedImage;
  const title = el("div", "row");
  title.appendChild(el("h2", "ck-h2", "Keeper OS " + image.version));
  if (recommended) title.appendChild(el("span", "pill on", "Recommended"));
  if (isDevBuild(image)) title.appendChild(el("span", "pill warn", "Development"));
  const card = (heading, ...nodes) => { const box = el("section", "ck-panel ck-stack"); box.append(el("h3", "ck-h3", heading), ...nodes); return box; };
  const file = el("dl", "facts");
  for (const [name, value] of [["File", image.filename || image.id], ["Linux", imageSub(image)[0]], ["Profile", image.profile], ["Built", imageDate(image)], ["Size", bytesText(image.size)]]) {
    if (!value) continue;
    const pair = el("div");
    pair.append(el("dt", "", name), el("dd", name === "File" ? "ck-mono" : "", value));
    file.appendChild(pair);
  }
  const body = [card("File", file)];
  if (image.source_offer_url) {
    const offer = el("div", "ck-note ck-note--info");
    offer.append(useIcon("info"));
    const text = el("div");
    text.append(el("b", "", "Keeper OS includes free software. "), "You can ask for its source code. ", link("Read the offer", image.source_offer_url));
    offer.appendChild(text);
    body.push(offer);
  }
  body.push(el("p", "ck-hint", "Working offline? Download an image, then select Import file in Keeper Forge."));
  const get = link("Download · " + bytesText(image.size), image.url);
  get.className = "ck-btn ck-btn--primary";
  get.prepend(useIcon("download"));
  openSide({ title, sub: imageSub(image).slice(0, 2).join(" · "), body, foot: [get] });
}

function imageRow(image) {
  const recommended = image === recommendedImage;
  const row = el("tr");
  const name = el("td");
  const top = el("div", "row");
  top.appendChild(el("b", "", "Keeper OS " + image.version));
  if (recommended) top.appendChild(el("span", "pill on", "Recommended"));
  if (isDevBuild(image)) top.appendChild(el("span", "pill warn", "Dev"));
  name.append(top, el("div", "hub-sub", imageSub(image).join(" · ")));
  const size = el("td", "", bytesText(image.size));
  const actions = el("td", "hub-actions");
  const details = iconButton("Details of Keeper OS " + image.version, "i-info");
  details.dataset.key = "image-details:" + image.id;
  details.addEventListener("click", () => imageDetails(image));
  const get = link(recommended ? "Download" : "", image.url);
  get.className = "ck-btn" + (recommended ? "" : " ck-btn--icon ck-btn--ghost ck-btn--sm");
  get.prepend(useIcon("download"));
  if (!recommended) { get.setAttribute("aria-label", "Download Keeper OS " + image.version); get.title = "Download"; }
  actions.append(details, get);
  row.append(name, size, actions);
  return row;
}

// The newest of each kind first (the recommended one on top), the rest behind "+N older".
let imagesOlderOpen = false;
async function loadImageDownloads() {
  imageRetry.hidden = true;
  imageStatus.replaceChildren(skeleton(2));
  try {
    const result = await call("GET", "/api/v1/images");
    if (result.status === 401) { downloadsLoaded = false; location.reload(); return; }
    const images = result.data?.images;
    if (!result.ok || !Array.isArray(images)) throw new Error("The image list is unavailable");
    downloadsLoaded = true;
    imageStatus.textContent = images.length ? "" : "No Keeper OS images are available yet.";
    recommendedImage = pickRecommended(images);
    const newest = images.filter((image) => image.latest)
      .sort((a, b) => (b === recommendedImage) - (a === recommendedImage));
    const older = images.filter((image) => !image.latest);
    imageTable.hidden = images.length === 0;
    imagesOlderOpen = false;
    const draw = () => {
      const rows = [...newest, ...(imagesOlderOpen ? older : [])].map(imageRow);
      imageList.replaceChildren(...rows);
      if (older.length && !imagesOlderOpen) {
        const more = el("tr");
        const td = el("td");
        td.colSpan = 3;
        const button = kitButton("+" + older.length + " older", "btn sm ghost", () => {
          imagesOlderOpen = true;
          draw();
          // Only this click opens them, with a height change; the list is not drawn again by the refresh.
          if (slowMotion()) for (const row of [...imageList.children].slice(newest.length)) { row.classList.add("is-opening"); row.addEventListener("animationend", () => row.classList.remove("is-opening"), { once: true }); }
        });
        td.appendChild(button);
        more.appendChild(td);
        imageList.appendChild(more);
      }
    };
    draw();
  } catch (error) {
    downloadsLoaded = false;
    imageStatus.textContent = "Keeper OS images are currently unavailable.";
    imageRetry.hidden = false;
  }
}

imageRetry.addEventListener("click", loadImageDownloads);

// Contestant files: the documents Keeper Forge also offers for a stick's desktop (the org docs catalog, admins only).
// Preview opens the details; download uses the admin catalog download route; upload lives in a contest's Documents for contestants.
const docLanguage = (language) => ({ c: "C", cpp: "C++", python3: "Python" })[language] || language;

function docDownloadUrl(file) {
  return "/api/v1/orgs/" + encodeURIComponent(filesOrg) + "/docs/" + encodeURIComponent(file.id) + "/download";
}

// A new tab; the session cookie authorizes it, so the URL carries no token.
function docPreviewLink(file, text, className) {
  const a = link(text, "/api/v1/orgs/" + encodeURIComponent(filesOrg) + "/docs/" + encodeURIComponent(file.id) + "/preview");
  if (className) a.className = className;
  return a;
}

function docFileDetails(file) {
  const facts = el("dl", "facts");
  for (const [name, value] of [["Name", file.filename], ["For", (file.languages || []).map(docLanguage).join(", ") || "All"], ["Size", bytesText(file.size)], ["Version", file.version], ["License", file.license], ["Source", file.attribution]]) {
    if (!value) continue;
    const pair = el("div");
    pair.append(el("dt", "", name), el("dd", name === "Name" ? "ck-mono" : "", value));
    facts.appendChild(pair);
  }
  const box = el("section", "ck-panel ck-stack");
  if (file.description) box.appendChild(el("p", "", file.description));
  box.append(el("h3", "ck-h3", "File"), facts);
  const get = link("Download", docDownloadUrl(file));
  get.className = "ck-btn ck-btn--primary";
  get.prepend(useIcon("download"));
  const view = docPreviewLink(file, "Preview", "ck-btn");
  openSide({ title: file.name, sub: "Shown on the contestant desktop", body: [box], foot: [view, get] });
}

async function loadContestantFiles() {
  const status = document.getElementById("dl-files-status");
  const table = document.getElementById("dl-files-table");
  status.replaceChildren(skeleton(2));
  try {
    const result = await call("GET", "/api/v1/orgs/" + encodeURIComponent(filesOrg) + "/docs");
    const files = result.data?.packages;
    if (!result.ok || !Array.isArray(files)) throw new Error("unavailable");
    // Curated guides carry a description; list them first (stable for the rest).
    files.sort((a, b) => Boolean(b.description) - Boolean(a.description));
    status.textContent = files.length ? "" : "No files are offered yet.";
    table.hidden = files.length === 0;
    document.getElementById("dl-files-list").replaceChildren(...files.map((file) => {
      const row = el("tr");
      const name = el("td");
      const title = el("b");
      title.appendChild(docPreviewLink(file, file.name));
      name.appendChild(title);
      if (file.description) name.appendChild(el("div", "ck-muted ck-small", file.description));
      const forWhat = el("td");
      for (const language of file.languages?.length ? file.languages : ["All"]) forWhat.appendChild(el("span", "pill", docLanguage(language)));
      const details = iconButton("Details of " + file.name, "i-eye");
      details.addEventListener("click", () => docFileDetails(file));
      const get = el("a", "ck-btn ck-btn--icon ck-btn--ghost ck-btn--sm");
      get.href = docDownloadUrl(file);
      get.title = get.ariaLabel = "Download " + file.name;
      get.appendChild(iconButton("", "i-download").firstChild); // the sprite icon, built without markup
      const actions = el("td");
      const group = el("div", "hub-actions");
      group.append(details, get);
      actions.appendChild(group);
      row.append(name, forWhat, el("td", "", bytesText(file.size)), actions);
      return row;
    }));
  } catch (error) {
    table.hidden = true;
    status.textContent = "The files are currently unavailable.";
  }
}

// Switching is a click, so nothing is replayed by the refresh.
function pickDownloadsTab(files) {
  document.getElementById("dl-os").hidden = files;
  document.getElementById("dl-files").hidden = !files;
  document.getElementById("dl-tab-os").setAttribute("aria-selected", String(!files));
  document.getElementById("dl-tab-files").setAttribute("aria-selected", String(files));
  if (files) void loadContestantFiles();
}
document.getElementById("dl-tab-os").addEventListener("click", () => pickDownloadsTab(false));
document.getElementById("dl-tab-files").addEventListener("click", () => pickDownloadsTab(true));


// Keeper Forge opens /forge/connect?code=K7QM-42XP: the code it shows on its own screen. The older
// /forge/connect?port=..&state=.. still works for a Forge that has not been updated.
function forgeCodeInfo(forgeAsk) {
  const pairingCode = forgeAsk ? (forgeAsk.get("code") || "").toUpperCase() : "";
  const validPairingCode = /^[A-Z0-9]{4}-?[A-Z0-9]{4}$/.test(pairingCode);
  return { pairingCode, validPairingCode };
}
let forgeCompleted = false;
document.getElementById("forge-back")?.addEventListener("click", () => {
  forgeCompleted = false;
  for (const id of ["forge-who", "forge-org", "forge-code"]) {
    const el = document.getElementById(id);
    if (el) el.textContent = "";
  }
  const res = document.getElementById("forge-result");
  if (res) { res.textContent = ""; res.hidden = true; }
});

function showForge(email, orgs) {
  if (forgeCompleted) return;
  const forgeAsk = currentForgeAsk();
  const { pairingCode, validPairingCode } = forgeCodeInfo(forgeAsk);
  document.getElementById("forge-who").textContent = email;
  const orgLabel = orgs.length === 1
    ? orgs[0].name
    : orgs.length === 0
      ? "None yet"
      : orgs.map((o) => o.name).join(", ");
  document.getElementById("forge-org").textContent = orgLabel;
  const typing = location.pathname === "/code" && !forgeAsk.has("code");
  const pairing = !!forgeAsk && forgeAsk.has("code");
  document.getElementById("forge-code-form").hidden = !typing;
  for (const id of ["forge-who", "forge-org"]) document.getElementById(id).closest("dl").hidden = typing;
  document.getElementById("forge-yes").hidden = typing;
  document.getElementById("forge-no").hidden = typing;
  if (typing) { document.getElementById("forge-result").hidden = true; return; }
  document.getElementById("forge-no").hidden = false;
  document.getElementById("forge-code-box").hidden = !pairing;
  if (pairing) document.getElementById("forge-code").textContent = pairingCode;
  const yes = document.getElementById("forge-yes");
  yes.textContent = pairing ? "Yes, connect Keeper Forge" : "Connect Keeper Forge";
  document.getElementById("forge-no").textContent = pairing ? "No" : "Cancel";
  if (pairing && !validPairingCode) {
    forgeMessage("bad", "This link does not contain a valid code. Please start the sign-in again in Keeper Forge.");
    yes.disabled = true;
  } else if (orgs.length === 0) {
    forgeMessage("bad", "You are not yet a member of any organization. Please ask an owner to add you before connecting Keeper Forge.");
    yes.disabled = true;
  } else if (orgs.length > 1) {
    forgeMessage("bad", "Keeper Forge requires an account that belongs to one organization. This account belongs to " + orgs.length + " (" + orgs.map((o) => o.name).join(", ") + "). Please sign in with an account that belongs to a single organization.");
    yes.disabled = true;
  } else {
    document.getElementById("forge-result").hidden = true;
    yes.disabled = false;
  }
}

document.getElementById("forge-code-form").addEventListener("submit", (event) => {
  event.preventDefault();
  const typed = document.getElementById("forge-code-input").value.toUpperCase().replace(/[^A-Z0-9]/g, "");
  if (typed.length !== 8) { forgeMessage("bad", "The code consists of 8 letters and digits, for example K7QM-42XP."); return; }
  location.assign("/code?code=" + typed.slice(0, 4) + "-" + typed.slice(4));
});

function forgeMessage(kind, text) {
  const result = document.getElementById("forge-result");
  result.hidden = false;
  result.className = "ck-note ck-note--" + (kind === "ok" ? "ok" : "error");
  result.textContent = text;
}

function forgeDone(text) {
  forgeCompleted = true;
  forgeMessage("ok", text);
  document.getElementById("forge-code-box").hidden = true;
  document.getElementById("forge-code-form").hidden = true;
  document.getElementById("forge-yes").hidden = true;
  document.getElementById("forge-no").hidden = true;
}

async function answerPairing(approve) {
  const { pairingCode } = forgeCodeInfo(currentForgeAsk());
  const response = await fetch("/api/v1/forge/pairings/answer", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ code: pairingCode, approve }),
  });
  if (response.ok) return true;
  document.getElementById("forge-yes").disabled = false;
  forgeMessage("bad", response.status === 429 ? "There have been too many attempts. Please wait a few minutes, then start again in Keeper Forge."
    : "This code is no longer valid. Please start the sign-in again in Keeper Forge.");
  return false;
}

document.getElementById("forge-no").addEventListener("click", async () => {
  const forgeAsk = currentForgeAsk();
  if (!forgeAsk || !forgeAsk.has("code")) { location.assign("/"); return; }
  const { validPairingCode } = forgeCodeInfo(forgeAsk);
  document.getElementById("forge-yes").disabled = true;
  try { if (await answerPairing(false)) forgeDone("Keeper Forge was not connected. If you did not start this request, you may close this tab."); }
  catch (error) {
    // An invalid code stays unanswerable; a valid one can still be approved after a network failure.
    document.getElementById("forge-yes").disabled = !validPairingCode;
    forgeMessage("bad", "The Hub could not be reached. Please check your connection and try again.");
  }
});

document.getElementById("forge-yes").addEventListener("click", async () => {
  const forgeAsk = currentForgeAsk();
  const button = document.getElementById("forge-yes");
  const fail = (text) => { forgeMessage("bad", text); button.disabled = false; };
  button.disabled = true;
  if (forgeAsk && forgeAsk.has("code")) {
    try { if (await answerPairing(true)) forgeDone("Keeper Forge is connected. You may close this tab; Keeper Forge will continue automatically within a few seconds."); }
    catch (error) { fail("The Hub could not be reached. Please check your connection and try again."); }
    return;
  }
  let response;
  try {
    response = await fetch("/api/v1/forge/connect", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ port: Number(forgeAsk.get("port")), state: forgeAsk.get("state") || "" }),
    });
  } catch (error) { fail("The Hub could not be reached. Please check your connection and try again."); return; }
  if (!response.ok) { fail("This request did not come from Keeper Forge. Please start the sign-in again in Keeper Forge."); return; }
  const { redirect } = await response.json();
  forgeDone("Connected. You may close this tab and return to Keeper Forge.");
  location.assign(redirect);
});

// One view at a time. Pages without the sidebar (log in, Keeper Forge) have the bar on top instead.
let view = null;
function show(next) {
  const changed = next !== view;
  view = next;
  document.getElementById("booting").hidden = true;
  const inApp = next !== "login" && next !== "forge";
  const frame = document.getElementById("frame");
  frame.classList.toggle("ck-frame--sidebar", inApp);
  frame.classList.toggle("ck-frame--bare", !inApp);
  frame.classList.toggle("ck-frame--centered", !inApp);
  document.getElementById("login-center").hidden = next !== "login";
  document.getElementById("forge-center").hidden = next !== "forge";
  for (const name of DATA_PAGES) document.getElementById("view-" + name).hidden = next !== name;
  document.getElementById("view-people").hidden = next !== "people";
  document.getElementById("view-downloads").hidden = next !== "downloads";
  document.getElementById("side").hidden = !inApp;
  document.getElementById("topline").hidden = inApp;
  for (const [name, id] of [["overview", "nav-overview"], ["sticks", "nav-sticks"], ["health", "nav-health"], ["history", "nav-history"], ["messages", "nav-messages"], ["actions", "nav-actions"], ["contests", "nav-contests"], ["profiles", "nav-profiles"], ["people", "nav-people"], ["downloads", "nav-downloads"]]) {
    const link = document.getElementById(id);
    if (next === name) link.setAttribute("aria-current", "page"); else link.removeAttribute("aria-current");
  }
  const orgName = document.getElementById("org-name").textContent;
  document.getElementById("pagehead").hidden = !inApp;
  document.getElementById("crumb-org").textContent = orgName;
  document.getElementById("crumb-page").textContent = TITLES[next];
  if (next !== "contests") {
    for (const old of document.querySelectorAll("#crumbs .crumb-extra")) old.remove();
    document.getElementById("crumb-page").setAttribute("aria-current", "page");
  }
  document.getElementById("page-title").textContent = TITLES[next];
  document.getElementById("live").hidden = next !== "sticks" && next !== "contests";
  // The Messages button is on the Sticks and Overview headers; Refresh and Export belong to Sticks.
  document.getElementById("page-actions").hidden = next !== "sticks" && next !== "overview";
  for (const id of ["act-refresh", "act-export"]) document.getElementById(id).hidden = next !== "sticks";
  document.getElementById("contest-actions").hidden = next !== "contests";
  // The page fades in for a route change only: the class is set here and cleared when the fade ends.
  const shown = document.getElementById("view-" + next);
  if (changed && shown && slowMotion()) {
    shown.classList.remove("page-in");
    void shown.offsetWidth;
    shown.classList.add("page-in");
    shown.addEventListener("animationend", (e) => { if (e.target === shown) shown.classList.remove("page-in"); });
  }
  document.title = (next === "login" ? MODES[mode].title : TITLES[next]) + " · Keeper Hub";
}

const RANK = { owner: 3, admin: 2, viewer: 1 };
const rolesBelow = (role) => Object.keys(RANK).filter((r) => RANK[r] < RANK[role]);
const ROLE_TEXT = { owner: "Full control, including managing people.", admin: "Can manage sticks and invite people.", viewer: "Can view sticks, but cannot make changes." };
const capital = (word) => word.charAt(0).toUpperCase() + word.slice(1);
let inviteToken = null;
let myRole = null;
let myEmail = null;
let noticeTimer = null;
let confirmingMember = null;
let confirmingRole = null;
const changingRole = new Set();
let peopleData = null;

async function call(method, path, body, headers = {}) {
  let response;
  try {
    response = await fetch(path, {
      method,
      cache: "no-store",
      headers: body ? { "Content-Type": "application/json", ...headers } : headers,
      body: body ? JSON.stringify(body) : undefined,
    });
  } catch (error) {
    // A network failure is an answer too: callers release their buttons and show it, and the outcome is unknown.
    return { ok: false, status: 0, data: { error: "The Hub did not answer, so the outcome is unknown. Check before trying again." }, headers: new Headers() };
  }
  let data = null;
  try { data = await response.json(); } catch (error) { /* no body, or not JSON */ }
  return { ok: response.ok, status: response.status, data, headers: response.headers };
}

function notice(text, good) {
  const box = document.getElementById("notice");
  box.textContent = text;
  box.className = "ck-note ck-note--flash ck-note--" + (good ? "ok" : "error");
  box.hidden = false;
  clearTimeout(noticeTimer);
  noticeTimer = setTimeout(() => { box.hidden = true; }, 20000);
}

// The owner accepts the current Terms of Service and DPA once; the Hub keeps who, which version and when.
const termsDone = new Set(); // organizations known to have accepted
let termsFor = null; // the organization being asked or shown
async function checkTerms(slug) {
  // The banner belongs to one organization: drop it before looking at another.
  if (termsFor !== slug) document.getElementById("terms-banner")?.remove();
  if (termsDone.has(slug) || termsFor === slug) return;
  termsFor = slug;
  const base = "/api/v1/orgs/" + encodeURIComponent(slug) + "/terms";
  let seen;
  try { seen = await call("GET", base); } catch (error) { if (termsFor === slug) termsFor = null; return; }
  if (termsFor !== slug) return; // another organization was opened meanwhile
  if (!seen.ok || !seen.data) { termsFor = null; return; }
  const { tos_version, dpa_version } = seen.data.current;
  if (seen.data.accepted.some((a) => a.tos_version === tos_version && a.dpa_version === dpa_version)) { termsDone.add(slug); termsFor = null; return; }
  const banner = el("div", "ck-note ck-note--info");
  banner.id = "terms-banner";
  const body = el("div", "");
  const text = el("p", "", "Before this organization is used, its owner accepts the Terms of Service and the Data Processing Agreement (version " + tos_version + ").");
  // Only there when the Hub has an address for the terms.
  const legal = document.querySelector(".hub-legal");
  const label = el("label", "ck-check");
  const check = document.createElement("input");
  check.type = "checkbox";
  text.id = "terms-banner-text";
  check.setAttribute("aria-describedby", "terms-banner-text");
  label.append(check, el("span", "", "I accept them for this organization"));
  const button = el("button", "ck-btn ck-btn--primary", "Accept");
  button.type = "button";
  button.disabled = true;
  check.addEventListener("change", () => { button.disabled = !check.checked; });
  button.addEventListener("click", async () => {
    button.disabled = true;
    let r;
    try { r = await call("POST", base, { tos_version, dpa_version, language: "en" }); } catch (error) { r = { ok: false, status: 0, data: { error: "The Hub did not answer, so the acceptance may not be saved. Try again." } }; }
    if (r.ok) { termsDone.add(slug); termsFor = null; banner.remove(); } else { button.disabled = !check.checked; notice((r.data && r.data.error) || "The Hub refused (" + r.status + ").", false); }
  });
  const actions = el("div", "terms-actions");
  actions.append(label, button);
  body.append(el("strong", "", "Accept the terms"), text);
  if (legal) body.append(legal.cloneNode(true));
  body.append(actions);
  banner.append(body);
  document.getElementById("terms-banner")?.remove();
  document.getElementById("notice").insertAdjacentElement("afterend", banner);
}

// Account and organization of each invitation already tried by itself, so a failing one is left to the button.
// Keyed by them, not the invitation id (a restored invitation gets a new id), and by the account so that
// another tab signing in someone else does not inherit the attempts.
const autoAccepted = new Set();
// Counts the sessions that ended, so a loop started under an earlier one cannot record attempts in the next.
let sessionEnds = 0;
let invitationsShown = "[]";
// Invitations for the logged-in address, accepted here without the mailed link.
function drawMyInvitations(invitations) {
  // Redrawn only on a change, so the periodic refresh does not take the focus off a button.
  const next = JSON.stringify(invitations);
  if (next === invitationsShown) return;
  invitationsShown = next;
  const box = document.getElementById("my-invitations");
  box.replaceChildren();
  for (const invitation of invitations) {
    const row = el("div", "ck-note");
    row.appendChild(el("span", "", "You are invited to " + invitation.organization + " as " + invitation.role + ". "));
    const accept = el("button", "btn sm", "Accept");
    accept.type = "button";
    accept.setAttribute("aria-label", "Accept the invitation to " + invitation.organization);
    accept.addEventListener("click", async () => {
      accept.disabled = true;
      try {
        const result = await call("POST", "/api/v1/invitations/" + encodeURIComponent(invitation.id) + "/accept");
        if (result.ok) {
          org = result.data.organization.slug;
          // At once: a poll still running must not ask the new organization.
          resetBatch();
          notice("You have joined " + result.data.organization.name + " as " + result.data.role + ".", true);
        } else {
          notice((result.data && result.data.error) || "This invitation could not be accepted.", false);
        }
      } catch (error) { notice("The Hub could not be reached. Please try again.", false); }
      accept.disabled = false;
      await refresh();
    });
    row.appendChild(accept);
    // Only there when the Hub has an address for the privacy notice and the terms.
    const legal = document.querySelector(".hub-legal");
    if (legal) row.appendChild(legal.cloneNode(true));
    box.appendChild(row);
  }
}

function say2(id, text, good) {
  const box = document.getElementById(id);
  box.textContent = text;
  box.className = "form-msg" + (good ? "" : " bad");
}

function actionButton(label, what, onClick, key) {
  const button = el("button", "btn sm" + (/^(Remove|Leave|Cancel|Confirm)/.test(label) ? " danger" : ""), label);
  button.type = "button";
  button.dataset.key = "people:" + key;
  button.setAttribute("aria-label", label.replace("…", "") + " " + what);
  button.addEventListener("click", onClick);
  return button;
}

function drawPeople(goto) {
  if (!peopleData) return;
  const { base, members, invitations, roles } = peopleData;
  if (confirmingMember && !members.some((m) => m.user_id === confirmingMember)) confirmingMember = null;
  keepUi(() => {
    const choices = document.getElementById("invite-roles");
    if (choices.dataset.roles !== roles.join()) {
      choices.dataset.roles = roles.join();
      choices.replaceChildren(choices.firstElementChild, ...roles.map((r, at) => {
        const card = el("label", "role");
        const radio = el("input");
        radio.type = "radio";
        radio.name = "invite-role";
        radio.value = r;
        radio.checked = at === 0;
        card.appendChild(radio);
        card.appendChild(el("b", "", capital(r)));
        card.appendChild(el("span", "", ROLE_TEXT[r]));
        return card;
      }));
    }

    document.getElementById("mem-count").textContent = members.length;
    const memberRows = document.getElementById("members");
    memberRows.replaceChildren();
    for (const member of members) {
      const row = el("li", "ck-row");
      const text = el("div");
      text.appendChild(el("b", "", member.email));
      const own = member.email === myEmail;
      if (own) { text.appendChild(document.createTextNode(" ")); text.appendChild(el("span", "pill new", "You")); }
      row.appendChild(text);
      // Nobody changes their own role.
      if (myRole === "owner" && !own) {
        const change = async (role) => {
          confirmingRole = null;
          // One change at a time per member: two in flight could commit in the wrong order.
          const key = base + "/" + member.user_id;
          changingRole.add(key);
          drawPeople();
          try {
            const result = await call("PATCH", base + "/members/" + encodeURIComponent(member.user_id), { role });
            if (result.ok) say2("people-msg", "", true);
            else say2("people-msg", (result.data && result.data.error) || "The request could not be completed. Please try again.", false);
          } catch (error) {
            say2("people-msg", "The request could not be completed. Please try again.", false);
          }
          changingRole.delete(key);
          await refresh();
          // The selector was disabled while the request ran, which dropped the focus: give it back.
          if (document.activeElement === document.body) drawPeople("people:r-" + member.user_id);
        };
        if (confirmingRole && confirmingRole.base === base && confirmingRole.id === member.user_id) {
          const role = confirmingRole.role;
          const ask = el("div", "cmd-confirm");
          const qId = "role-q-" + member.user_id;
          const question = el("p", "bad", "Make " + member.email + " an owner?");
          question.id = qId;
          ask.appendChild(question);
          const buttons = el("div", "cmd-bar");
          const yes = actionButton("Confirm", member.email, () => change(role), "r-yes-" + member.user_id);
          buttons.appendChild(yes);
          const no = el("button", "btn sm", "Cancel");
          no.type = "button";
          no.dataset.key = "people:r-no-" + member.user_id;
          no.addEventListener("click", () => { confirmingRole = null; drawPeople("people:r-" + member.user_id); });
          for (const b of [yes, no]) b.setAttribute("aria-describedby", qId);
          buttons.appendChild(no);
          ask.appendChild(buttons);
          row.appendChild(ask);
        } else {
          const pick = el("select");
          pick.dataset.key = "people:r-" + member.user_id;
          pick.disabled = changingRole.has(base + "/" + member.user_id);
          pick.setAttribute("aria-label", "Role of " + member.email);
          for (const r of ["owner", "admin", "viewer"]) pick.appendChild(new Option(capital(r), r, false, r === member.role));
          pick.addEventListener("change", () => {
            if (pick.value === "owner") { confirmingRole = { base, id: member.user_id, role: pick.value }; drawPeople("people:r-no-" + member.user_id); }
            else void change(pick.value);
          });
          row.appendChild(pick);
        }
      } else {
        row.appendChild(el("span", "muted", capital(member.role)));
      }
      if (own || RANK[myRole] > RANK[member.role]) {
        if (confirmingMember === member.user_id) {
          const ask = el("div", "cmd-confirm");
          const qId = "member-q-" + member.user_id;
          const question = el("p", "bad", own ? "Would you like to leave this organization?" : "Remove " + member.email + "?");
          question.id = qId;
          ask.appendChild(question);
          const buttons = el("div", "cmd-bar");
          const yes = actionButton("Confirm", member.email, async () => {
            confirmingMember = null;
            const result = await call("DELETE", base + "/members/" + encodeURIComponent(member.user_id));
            if (!result.ok) say2("people-msg", (result.data && result.data.error) || "The request could not be completed. Please try again.", false);
            await refresh();
          }, "m-yes-" + member.user_id);
          const no = el("button", "btn sm", "Cancel");
          no.type = "button";
          no.dataset.key = "people:m-no-" + member.user_id;
          no.addEventListener("click", () => { confirmingMember = null; drawPeople("people:m-" + member.user_id); });
          for (const b of [yes, no]) b.setAttribute("aria-describedby", qId);
          buttons.appendChild(yes);
          buttons.appendChild(no);
          ask.appendChild(buttons);
          row.appendChild(ask);
        } else {
          row.appendChild(actionButton(own ? "Leave…" : "Remove…", member.email, () => {
            confirmingMember = member.user_id;
            drawPeople("people:m-no-" + member.user_id);
          }, "m-" + member.user_id));
        }
      }
      memberRows.appendChild(row);
    }

    const inviteRows = document.getElementById("invitations");
    inviteRows.replaceChildren();
    for (const invitation of invitations) {
      const row = el("li", "ck-row");
      const text = el("div");
      text.appendChild(el("b", "", invitation.email));
      text.appendChild(el("div", "hint", capital(invitation.role) + " · expires " + new Date(invitation.expires_at).toLocaleString()));
      row.appendChild(text);
      if (RANK[myRole] > RANK[invitation.role]) {
        row.appendChild(actionButton("Send again", invitation.email, async () => {
          const result = await call("POST", base + "/invitations", { email: invitation.email, role: invitation.role });
          say2("people-msg", result.ok ? "If this address is eligible to join, a new link has been sent to " + invitation.email + "." : (result.data && result.data.error) || "The request could not be completed. Please try again.", result.ok);
        }, "s-" + invitation.id));
        row.appendChild(actionButton("Cancel invitation", invitation.email, async () => {
          const result = await call("DELETE", base + "/invitations/" + encodeURIComponent(invitation.id));
          if (!result.ok) say2("people-msg", (result.data && result.data.error) || "The request could not be completed. Please try again.", false);
          await loadPeople();
        }, "c-" + invitation.id));
      }
      inviteRows.appendChild(row);
    }
    document.getElementById("no-invitations").hidden = invitations.length > 0;
  }, goto);
}

async function loadPeople() {
  const admin = myRole === "owner" || myRole === "admin";
  document.getElementById("people").hidden = !admin;
  document.getElementById("people-denied").hidden = admin;
  if (!admin || !org) { peopleData = null; return; }
  const requestedOrg = org;
  const memberList = document.getElementById("members");
  if (!peopleData && !memberList.querySelector(".skel")) memberList.replaceChildren(skeleton(3));
  const roles = rolesBelow(myRole).reverse();
  const base = "/api/v1/orgs/" + encodeURIComponent(org);
  const [members, invitations] = await Promise.all([call("GET", base + "/members"), call("GET", base + "/invitations")]);
  if (org !== requestedOrg) return;
  if (!members.ok || !invitations.ok) {
    say2("people-msg", "The list of people could not be loaded. Another attempt will be made automatically.", false);
    return;
  }
  peopleData = { base, members: members.data, invitations: invitations.data, roles };
  drawPeople();
}

async function loadStaff(canStaff) {
  const panel = document.getElementById("staff");
  panel.hidden = !canStaff;
  if (!canStaff) return;
  const pendingOk = await loadPending();
  if (!pendingOk) { panel.hidden = true; return; }
  const result = await call("GET", "/api/v1/staff/organizations");
  if (!result.ok) {
    if (result.status === 403 || result.status === 404) panel.hidden = true;
    return;
  }
  const rows = document.getElementById("all-orgs");
  rows.replaceChildren();
  for (const entry of result.data) {
    const row = el("li", "ck-row");
    row.appendChild(document.createTextNode(entry.name));
    row.appendChild(el("span", "muted mono", entry.slug));
    rows.appendChild(row);
  }
  document.getElementById("orgs-summary").textContent = result.data.length + (result.data.length === 1 ? " existing organization" : " existing organizations");
}

let pendingShown = null;
async function loadPending() {
  const result = await call("GET", "/api/v1/staff/accounts");
  if (!result.ok) return result.status !== 403 && result.status !== 404;
  // Redrawn only on a change, so the periodic refresh does not take the focus off a button.
  const next = JSON.stringify(result.data);
  if (next === pendingShown) return true;
  pendingShown = next;
  const rows = document.getElementById("pending-accounts");
  rows.replaceChildren();
  for (const account of result.data) {
    const row = el("li", "ck-row");
    row.appendChild(el("b", "", account.email));
    const approve = el("button", "btn sm", "Approve");
    approve.type = "button";
    approve.setAttribute("aria-label", "Approve " + account.email);
    approve.addEventListener("click", async () => {
      approve.disabled = true;
      let done = false;
      try { done = (await call("POST", "/api/v1/staff/accounts/" + encodeURIComponent(account.id) + "/approve")).ok; } catch (error) { /* said below */ }
      say2("pending-msg", done ? account.email + " can log in now." : "The request could not be completed. Please try again.", done);
      pendingShown = null;
      try { await loadPending(); } catch (error) { approve.disabled = false; }
    });
    row.appendChild(approve);
    rows.appendChild(row);
  }
  if (!result.data.length) rows.appendChild(el("li", "ck-hint", "No accounts are waiting for approval."));
  return true;
}

let navGen = 0;
let refreshFailed = false;
// When the stick list on the page was received.
let listedAt = null;

function showProblem(problem, text) {
  // Rebuilt only when the words change, so a screen reader is not told again every few seconds.
  if (problem.dataset.said !== text || !problem.querySelector("button")) {
    problem.dataset.said = text;
    const retry = el("button", "btn sm", "Retry");
    retry.type = "button";
    retry.addEventListener("click", () => refresh());
    problem.replaceChildren(el("span", "", text), retry);
  }
  problem.hidden = false;
}

// The order the stick lists were asked for, so a late answer to an older question is dropped.
let listsAsked = 0;
let listShown = 0;

async function refresh() {
  const problem = document.getElementById("problem");
  const myGen = navGen;
  const session = sessionEnds;
  const page = currentPage();
  try {
    let me = await fetch("/api/v1/me", { cache: "no-store" });
    if (myGen !== navGen) return;
    if (me.status === 401) {
      refreshFailed = false;
      // The next account to sign in gets its own first automatic attempt.
      sessionEnds += 1;
      autoAccepted.clear();
      // The unsent draft and the chosen sticks are not for the next account to see.
      replies.clear();
      threads.clear();
      // Nor are the recordings and their pictures.
      recordingLists.clear();
      evidenceLists.clear();
      evidenceTimelines.clear();
      recordingViews.clear();
      thumbs.clear();
      // An open stick or picture would stay on top of the sign-in page.
      mediaDialog.close();
      detailDialog.close();
      document.getElementById("media-box").replaceChildren();
      document.getElementById("detail").replaceChildren();
      resetBatch();
      clearHealth();
      drawMyInvitations([]);
      downloadsLoaded = false;
      peopleData = null;
      confirmingMember = null;
      confirmingRole = null;
      sticks = [];
      sticksLoaded = false;
      activity = [];
      contests = [];
      contestsOrg = null;
      siteLists = noSites();
      editors.clear();
      profiles = [];
      contestsLoaded = false;
      drawTools();
      document.getElementById("gsearch").value = "";
      document.getElementById("gresults").replaceChildren();
      show("login");
      problem.hidden = true;
      return;
    }
    if (me.ok && inviteToken) {
      const token = inviteToken;
      inviteToken = null;
      const result = await call("POST", "/api/v1/invitations/accept", { token });
      if (result.ok) {
        org = result.data.organization.slug;
        // At once: a poll still running must not ask the new organization.
        resetBatch();
        notice("You have joined " + result.data.organization.name + " as " + result.data.role + ".", true);
      } else {
        notice((result.data && result.data.error) || "This invitation could not be accepted.", false);
      }
      me = await fetch("/api/v1/me", { cache: "no-store" });
      if (myGen !== navGen) return;
    }
    if (!me.ok) throw new Error("HTTP " + me.status);
    const account = await me.json();
    if (myGen !== navGen || session !== sessionEnds) return;
    // An account with no organization yet joins what it was invited to at once: confirming the email loads
    // the page again, so the mailed link's token is gone by the first login. Members are asked instead.
    const first = account.organizations.length ? [] : (account.invitations || []).filter((i) => !autoAccepted.has(account.email + "|" + i.organization));
    if (first.length) {
      for (const invitation of first) {
        if (session !== sessionEnds || myGen !== navGen) break;
        autoAccepted.add(account.email + "|" + invitation.organization);
        const result = await call("POST", "/api/v1/invitations/" + encodeURIComponent(invitation.id) + "/accept");
        if (result.ok) notice("You have joined " + result.data.organization.name + " as " + result.data.role + ".", true);
      }
      if (myGen === navGen) await refresh();
      return;
    }
    const orgs = account.organizations;
    const invitations = account.invitations || [];
    drawMyInvitations(invitations);
    const select = document.getElementById("org");
    if (!orgs.some((o) => o.slug === org)) org = orgs.length ? orgs[0].slug : null;
    if (select.options.length !== orgs.length) {
      select.replaceChildren(...orgs.map((o) => new Option(o.name, o.slug)));
    }
    knownOrgs = orgs;
    select.value = org || "";
    // The account too: another tab may have signed someone else in before this one saw a 401.
    if (org !== activityOrg || account.email !== myEmail) {
      sticks = [];
      sticksLoaded = false;
      listedAt = null;
      activity = [];
      activityOrg = org;
      if (account.email !== myEmail) { evidenceLists.clear(); evidenceTimelines.clear(); } // a late answer for the old account finds its entry gone and is dropped
      clearHealth();
      // Also where the picker was not used: an invitation, or an organization that is gone.
      resetBatch();
    }
    const current = orgs.find((o) => o.slug === org);
    myRole = current ? current.role : null;
    if (myRole === "owner") void checkTerms(org); else { termsFor = null; document.getElementById("terms-banner")?.remove(); }
    myEmail = account.email;
    document.getElementById("org-name").textContent = current ? current.name : "No organization yet";
    const who = account.email + (current ? " · " + capital(current.role) : "");
    document.getElementById("who-name").textContent = who;
    document.getElementById("who-name").title = who;
    document.getElementById("nav-people").hidden = !(myRole === "owner" || myRole === "admin" || account.staff === true);
    document.getElementById("nav-profiles").hidden = !isAdmin();
    document.getElementById("nav-history").hidden = !isAdmin();
    // Draw the loading text first: show() takes the boot indicator away, and the sticks have not come yet.
    if (!sticksLoaded) drawSticks();
    show(page);
    if (guideWanted) { guideWanted = false; openHelp("guide"); }
    // Not waited for: the page does not depend on the log. It never rejects.
    void loadActivity().then(() => { drawTools(); if (page === "history" || detailTab === "activity") render(); });
    if (page === "forge") {
      refreshFailed = false;
      problem.hidden = true;
      showForge(account.email, orgs);
      return;
    }
    if (page === "downloads") {
      refreshFailed = false;
      problem.hidden = true;
      // This page returns before the organization and role are set below, so read them from the account.
      const here = account.organizations.find((o) => o.slug === org) || account.organizations[0];
      filesOrg = here && (here.role === "owner" || here.role === "admin") ? here.slug : null;
      document.getElementById("dl-tabs").hidden = !filesOrg;
      if (!downloadsLoaded) await loadImageDownloads();
      return;
    }
    if (page === "people") {
      await loadStaff(account.staff === true && account.totp === true);
      if (myGen !== navGen) return;
    }
    if (!org) {
      refreshFailed = false;
      sticks = [];
      sticksLoaded = true; // no organization, so there is nothing to wait for
      if (DATA_PAGES.has(page)) render();
      if (page === "health") healthData.replaceChildren();
      if (page === "people") await loadPeople();
      if (myGen !== navGen) return;
      problem.textContent = "You are not yet a member of any organization. Please ask an owner to add you.";
      problem.hidden = invitations.length > 0;
      return;
    }
    if (page === "people") {
      await loadPeople();
      if (myGen !== navGen) return;
      refreshFailed = false;
      problem.hidden = true;
      return;
    }
    if (page === "health") {
      refreshFailed = false;
      problem.hidden = true;
      await loadHealth(org, myGen, session);
      return;
    }
    const requested = org;
    const asked = ++listsAsked;
    const response = await fetch("/api/v1/orgs/" + encodeURIComponent(org) + "/sticks", { cache: "no-store" });
    if (myGen !== navGen) return;
    if (!response.ok) throw new Error("HTTP " + response.status);
    const loadedSticks = await response.json();
    // Checked before storing: an answer for the organization left behind must not be kept.
    if (myGen !== navGen || requested !== org || asked < listShown) return;
    listShown = asked;
    sticks = loadedSticks;
    sticksLoaded = true;
    announceOffline(sticks);
    listedAt = new Date();
    toastNewAlerts();
    drawTools();
    // The sticks do not wait for contests and profiles; the draw after them adds their data. Not for the
    // Contests page: its form must stay hidden until the contest list is known, or a save could replace one.
    if (page === "sticks" || page === "overview") renderIfChanged();
    // Whatever changed the organization, its contests are loaded again.
    if (contestsOrg !== org) contestsLoaded = false;
    // Marked loaded only when both answered, so a failure is tried again by the next refresh.
    if (!contestsLoaded) {
      const asked = org;
      const loaded = (await loadProfiles()) && (await loadContests());
      // An organization switched meanwhile has its own load to make.
      if (asked === org) contestsLoaded = loaded;
    }
    // The Hub works out contest end times after it answers, so a list may still lack some: asked again,
    // but not at every poll. Not while a save is under way.
    if (contestsLoaded && !savesPending && Date.now() - contestsAt > ENDS_RETRY_MS
      && contests.some((c) => c.rounds && c.rounds.length && !c.ends_at)) await loadContests();
    // Every time, not once like the contests: another admin may be changing them during the round.
    await loadSites();
    if (myGen !== navGen) return;
    refreshFailed = false;
    renderIfChanged();
    document.getElementById("live-text").textContent = "Live · updated " + new Date().toLocaleTimeString();
    problem.hidden = true;
  } catch (error) {
    if (myGen !== navGen) return;
    refreshFailed = true;
    const what = /^HTTP \d+$/.test(error.message) ? "The Hub returned an error (" + error.message + ")." : "The Hub could not be reached.";
    const list = listedAt ? "The list below was received at " + listedAt.toLocaleTimeString() + "." : "No list has been received yet.";
    showProblem(problem, what + " " + (DATA_PAGES.has(page) ? list : "This page will retry automatically."));
    if (page === "sticks" && !listedAt) document.getElementById("empty").hidden = true;
  }
}

document.getElementById("org").addEventListener("change", (event) => {
  const picked = knownOrgs.find((o) => o.slug === event.target.value);
  if (!picked) return;
  org = picked.slug;
  resetBatch();
  activity = [];
  contests = [];
  contestsOrg = null;
  siteLists = noSites();
  profiles = [];
  contestsLoaded = false;
  confirmingMember = null;
  confirmingRole = null;
  peopleData = null;
  listedAt = null;
  clearHealth();
  sticks = [];
  sticksLoaded = false;
  // Another organization's open alerts are not news either.
  alertsKnown = null;
  // Show the cleared list now, not the old rows until the Hub answers.
  if (["sticks", "overview"].includes(currentPage())) render();
  navGen += 1;
  void refresh();
});

const MODES = {
  login: { title: "Welcome back", intro: "Sign in to your Keeper Hub account.", email: true, pass: "Password", autocomplete: "current-password", button: "Log in", path: "/api/v1/login" },
  register: { title: "Create an account", intro: "Please confirm your email address. Without an invitation, an administrator must approve the account.", email: true, pass: "Password", help: "At least 12 characters are required.", autocomplete: "new-password", button: "Create account", path: "/api/v1/register", done: "Please check your email for the link." },
  forgot: { title: "Reset your password", intro: "We will email you a reset link that is valid for one hour.", email: true, pass: null, button: "Send reset link", path: "/api/v1/password-reset", done: "Please check your email. If an account exists for this address, a link has been sent." },
  reset: { title: "Choose a new password", intro: "Enter a new password for your account.", email: false, pass: "New password", help: "At least 12 characters are required.", autocomplete: "new-password", button: "Change password", path: "/api/v1/password-reset/confirm", done: "Your password has been changed. Please log in with the new password." },
};
let mode = "login";
let resetToken = null;

function say(text, good) {
  const message = document.getElementById("login-error");
  message.textContent = text;
  message.hidden = !text;
  message.className = "ck-note ck-note--" + (good ? "ok" : "error");
}

function setMode(next) {
  mode = next;
  const m = MODES[next];
  document.getElementById("login-title").textContent = m.title;
  document.getElementById("login-intro").textContent = m.intro;
  document.getElementById("email-row").hidden = !m.email;
  document.getElementById("user").required = m.email;
  document.getElementById("pass-row").hidden = m.pass === null;
  document.getElementById("pass").required = m.pass !== null;
  if (m.pass) {
    document.getElementById("pass-label").textContent = m.pass;
    document.getElementById("pass").autocomplete = m.autocomplete;
    const help = document.getElementById("pass-help");
    help.hidden = !m.help;
    help.textContent = m.help || "";
  }
  setPasswordShown(false);
  document.getElementById("code-row").hidden = true;
  document.getElementById("login-submit").textContent = m.button;
  document.getElementById("to-forgot").hidden = next !== "login";
  document.getElementById("new-here").hidden = next !== "login";
  document.getElementById("to-login").hidden = next === "login";
  if (view === "login") document.title = m.title + " · Keeper Hub";
  say("", false);
}

function setPasswordShown(shown) {
  document.getElementById("pass").type = shown ? "text" : "password";
  const toggle = document.getElementById("pw-toggle");
  toggle.querySelector("use").setAttribute("href", shown ? "#i-eye-off" : "#i-eye");
  toggle.setAttribute("aria-label", shown ? "Hide password" : "Show password");
  toggle.setAttribute("aria-pressed", String(shown));
}

document.getElementById("pw-toggle").addEventListener("click", () => setPasswordShown(document.getElementById("pass").type === "password"));

for (const [id, target] of [["to-register", "register"], ["to-forgot", "forgot"], ["to-login", "login"]]) {
  document.getElementById(id).addEventListener("click", (event) => { event.preventDefault(); setMode(target); });
}

document.getElementById("login").addEventListener("submit", async (event) => {
  event.preventDefault();
  const m = MODES[mode];
  say("", false);
  const email = document.getElementById("user").value.trim();
  const password = document.getElementById("pass").value;
  // Said next to the form, in words that say what to do, before anything is sent.
  if (m.email && !/^[^@\s]+@[^@\s]+$/.test(email)) { say("Please enter your email address, for example name@school.example.", false); document.getElementById("user").focus(); return; }
  if (m.pass !== null && !password) { say("Please enter your password.", false); document.getElementById("pass").focus(); return; }
  const body = mode === "forgot" ? { email }
    : mode === "reset" ? { token: resetToken, password }
    : { email, password, code: document.getElementById("code").value.trim() || undefined };
  const submit = document.getElementById("login-submit");
  submit.disabled = true;
  let response;
  try {
    response = await fetch(m.path, { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) });
  } catch (error) {
    submit.disabled = false;
    say("The Hub could not be reached. Please check your connection and try again.", false);
    return;
  }
  submit.disabled = false;
  let waitingForCode = false;
  if (response.ok) document.getElementById("pass").value = "";
  if (mode === "login" && response.ok) { document.getElementById("code-row").hidden = true; document.getElementById("code").value = ""; await refresh(); return; }
  if (response.ok) {
    const done = m.done;
    if (mode === "reset") { resetToken = null; setMode("login"); }
    say(done, true);
    return;
  }
  const generic = "The request could not be completed. Please try again in a moment.";
  let said = generic;
  try {
    // The Hub answers plain text when it cannot reach its database (503): show that instead of a guess.
    // Plain text is read as text first, because a bare word such as "Failed" is not JSON but "42" would be.
    if ((response.headers.get("content-type") || "").toLowerCase().startsWith("text/plain")) said = (await response.text()).trim() || generic;
    else {
      const data = await response.json();
      said = data.error || generic;
      // The password was right: ask for the code and keep the email.
      if (data.totp_required) { waitingForCode = true; document.getElementById("code-row").hidden = false; document.getElementById("code").value = ""; document.getElementById("code").focus(); }
    }
  } catch (error) { /* the body could not be read or is not what was expected: keep the generic message */ }
  // The password stays while the form waits for the code, so the second step is one field.
  if (!waitingForCode) document.getElementById("pass").value = "";
  say(said, false);
});

document.getElementById("invite-form").addEventListener("submit", async (event) => {
  event.preventDefault();
  const email = document.getElementById("invite-email").value;
  const chosen = document.querySelector("input[name='invite-role']:checked");
  say2("invite-msg", "", true);
  if (!chosen) { say2("invite-msg", "Please select a role.", false); return; }
  try {
    const result = await call("POST", "/api/v1/orgs/" + encodeURIComponent(org) + "/invitations", { email, role: chosen.value });
    if (result.ok) {
      document.getElementById("invite-email").value = "";
      say2("invite-msg", "If this address is eligible to join, a link has been sent to " + email + ".", true);
      await loadPeople();
    } else {
      say2("invite-msg", (result.data && result.data.error) || "The request could not be completed. Please try again.", false);
    }
  } catch (error) { say2("invite-msg", "The Hub could not be reached. Please try again.", false); }
});

document.getElementById("staff-form").addEventListener("submit", async (event) => {
  event.preventDefault();
  const body = {
    slug: document.getElementById("staff-slug").value,
    name: document.getElementById("staff-name").value,
    owner_email: document.getElementById("staff-owner").value,
  };
  say2("staff-msg", "", true);
  try {
    const result = await call("POST", "/api/v1/staff/organizations", body);
    if (result.ok) {
      for (const id of ["staff-slug", "staff-name", "staff-owner"]) document.getElementById(id).value = "";
      say2("staff-msg", "The organization has been created. A link was sent to the owner by email.", true);
      await loadStaff(true);
    } else {
      say2("staff-msg", (result.data && result.data.error) || "The request could not be completed. Please try again.", false);
    }
  } catch (error) { say2("staff-msg", "The Hub could not be reached. Please try again.", false); }
});

document.getElementById("logout").addEventListener("click", async () => {
  shownPasswords.clear();
  try { await fetch("/api/v1/logout", { method: "POST" }); } catch (error) { /* refresh shows it */ }
  navGen += 1;
  forgetNews();
  activity = [];
  await refresh();
});

// A link from a mail carries its token after the #, so it never reaches a server log, and a mail
// scanner that fetches the page does not use the link up.
async function openedFromMail() {
  const [kind, token] = location.hash.slice(1).split("=");
  if (kind !== "verify" && kind !== "reset" && kind !== "invite") return;
  history.replaceState(null, "", location.pathname);
  if (kind === "invite") {
    // Used once the browser has a session: right away if there is one, otherwise after the login.
    inviteToken = token;
    setMode("login");
    say("Please log in, or create an account, using the address the invitation was sent to.", true);
    return;
  }
  if (kind === "reset") {
    // The form only shows to someone who is logged out, so end this browser's session first.
    shownPasswords.clear();
    try { await fetch("/api/v1/logout", { method: "POST" }); } catch (error) { /* refresh shows it */ }
    resetToken = token;
    setMode("reset");
    return;
  }
  try {
    const response = await fetch("/api/v1/verify-email", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ token }) });
    if (response.ok) say("Your email address has been confirmed. You can now log in.", true);
    else say("This link is no longer valid.", false);
  } catch (error) { say("The Hub could not be reached. Please try again.", false); }
}

function resetRouteState(guardLogin) {
  navGen += 1;
  confirmingMember = null;
  confirmingRole = null;
  peopleData = null;
  say2("people-msg", "", true);
  if (!guardLogin || (view && view !== "login")) show(currentPage());
  void refresh();
}

const wantedStick = () => (location.pathname === "/messages" ? new URLSearchParams(location.search).get("stick") : null);

function navigate(path) {
  if (location.pathname + location.search !== path) history.pushState(null, "", path);
  msg.want = wantedStick();
  resetRouteState(false);
}

const SPA_ROUTES = new Set(["/", "/sticks", "/health", "/history", "/messages", "/actions", "/contests", "/profiles", "/people", "/download/image"]);
for (const root of [document.getElementById("side"), document.getElementById("main")]) {
  root.addEventListener("click", (event) => {
    if (event.defaultPrevented || event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
    const anchor = event.target.closest("a[href]");
    if (!anchor || anchor.target || anchor.hasAttribute("download")) return;
    const url = new URL(anchor.href, location.href);
    if (url.origin !== location.origin || !SPA_ROUTES.has(url.pathname)) return;
    event.preventDefault();
    navigate(url.pathname);
  });
}

window.addEventListener("popstate", () => { msg.want = wantedStick(); resetRouteState(true); });
msg.want = wantedStick();

setMode("login");
document.getElementById("search").addEventListener("input", (event) => {
  query = event.target.value.trim().toLowerCase();
  render();
});

function setFilter(value) {
  filter = value;
  pageNo = 0;
  document.getElementById("status-filter").value = value;
  for (const tile of document.querySelectorAll("#stick-tiles .ck-tile")) tile.setAttribute("aria-pressed", String(tile.dataset.tile === value));
  render();
}
document.getElementById("status-filter").addEventListener("change", (event) => setFilter(event.target.value));


void openedFromMail().then(refresh);
window.addEventListener("hashchange", () => openedFromMail());
function tick() {
  if (!(DATA_PAGES.has(view) || view === "people" || refreshFailed)) return;
  // Asked again as soon as the person is done, instead of redrawing under their hands.
  ui.late = uiPaused(uiFacts());
  if (!ui.late) void refresh();
}
setInterval(tick, REFRESH_MS);
document.addEventListener("visibilitychange", () => { if (ui.late && !document.hidden) tick(); });
document.addEventListener("close", () => { if (ui.late) setTimeout(tick, 0); }, true);

// Sidebar tools: status tiles, notifications from what already needs a look, search over what is loaded, collapse.
const bell = {};
function drawTools() {
  // All sticks & Online always match the table; Needs attention & Offline exclude ended contests just like matchesFilter().
  const active = sticks.filter((s) => !isInactive(s));
  const live = sticks.filter((s) => !isInactive(s) && !contestOver(s));
  const n = { all: active.length, online: active.filter((s) => s.online).length, attn: live.filter(needsLook).length, offline: live.filter(isOffline).length, new: active.filter(neverSeen).length };
  for (const [id, key] of [["t-all", "all"], ["t-online", "online"], ["t-attn", "attn"], ["t-offline", "offline"]]) document.getElementById(id).textContent = n[key];
  const email = (document.getElementById("who-name").textContent || "").split(" · ")[0];
  document.getElementById("acct-avatar").textContent = email.slice(0, 2).toUpperCase();
  document.getElementById("acct-label").textContent = document.getElementById("org-name").textContent || "Account";
  document.getElementById("acct-sub").textContent = email;
  const rows = attentionRows();
  const read = readItems();
  const unread = rows.filter((row) => row.items.some((item) => !read.has(item.key))).length;
  const count = document.getElementById("notif-count");
  count.hidden = unread === 0;
  count.textContent = unread;
  document.getElementById("notif-btn").setAttribute("aria-label", unread ? "Notifications, " + unread + " need attention" : "Notifications");
  const menu = document.getElementById("notif-menu");
  const signature = JSON.stringify(rows.map((row) => [row.key, row.what, row.items.map((item) => [item.key, read.has(item.key)])]));
  if (!changed(bell, signature)) return;
  const hadFocus = menu.contains(document.activeElement);
  // Only what needs a person; the record of what happened is on the stick's Activity tab and on History.
  keepUi(() => {
    const head = el("div", "menu-head-row");
    head.appendChild(el("h2", "menu-head", "Needs attention"));
    if (rows.length) head.appendChild(act("Clear all", "attn-clear-all-bell", () => dismissItems(rows.flatMap((row) => row.items.map((item) => item.key))), "btn sm"));
    menu.replaceChildren(head);
    if (!rows.length) menu.append(el("p", "muted menu-empty", "Nothing needs attention."));
    else menu.append(moreList(rows.map((row) => attentionRow(row, read)), BELL_ROWS, "items", "bell-more", "ul", "attn-rows", true));
  });
  if (hadFocus) document.getElementById("notif-btn").focus();
}

// The activity log the Hub keeps, for admins and owners.
let activity = [];
let activityOrg = null;
// The bell polls a short list; the History page and a stick's Activity tab ask for all the Hub keeps.
const wantsFullActivity = () => currentPage() === "history" || (detailTab === "activity" && detailDialog.open);
const activityPath = () => "/api/v1/orgs/" + encodeURIComponent(org) + "/activity" + (wantsFullActivity() ? "?limit=1000" : "");
let activityLoaded = false;
let logsAsked = 0;
let logShown = 0;
const CLOCK_SLACK_MS = 5 * 60 * 1000;

async function loadActivity() {
  const gen = navGen;
  const asked = ++logsAsked;
  if (!org || !isAdmin()) { activity = []; return; }
  try {
    const response = await fetch(activityPath(), { cache: "no-store" });
    if (!response.ok) return;
    const entries = await response.json();
    if (gen !== navGen || asked < logShown) return;
    logShown = asked;
    activity = entries;
    activityLoaded = true;
  } catch (error) { return; /* the list from before stays; the next refresh asks again */ }
}

// Entries about everyday editing: kept in the Hub's log, left out of the bell and the overview.
const ROUTINE = /^((saved|edited) the profile |opened (recording|screenshot) |downloaded all recordings)/;
const worthTelling = () => activity.filter((entry) => !ROUTINE.test(entry.what));

// ---- Activity views: a stick's Activity tab and the History page. Both read `activity`, the log the Hub keeps. ----
const ACT_PAGE = 15;
const HIST_PAGE = 12;
const actTab = { filter: "all", shown: ACT_PAGE, open: new Set(), opening: null };
const hist = { kind: "all", query: "", days: 7, shown: HIST_PAGE, open: new Set(), opening: null };
const RESULT_PILL = { queued: ["Queued", "info"], done: ["Done", "on"], failed: ["Failed", "off"], refused: ["Refused", "off"], skipped: ["Skipped", "warn"] };
const BAD_RESULT = new Set(["failed", "refused", "skipped"]);
const sentence = (text) => text.charAt(0).toUpperCase() + text.slice(1);
const clockOf = (at) => new Date(at).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
const stickLabel = (id) => { const s = sticks.find((x) => x.stick_id === id); return s ? teamName(s) : id; };
const sticksOf = (n) => n + (n === 1 ? " stick" : " sticks");
const byNewest = (a, b) => Date.parse(b.at) - Date.parse(a.at);

function dayLabel(at) {
  const day = (d) => new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime();
  const gap = Math.round((day(new Date()) - day(new Date(at))) / 86400000);
  if (gap === 0) return "Today";
  return gap === 1 ? "Yesterday" : new Date(at).toLocaleDateString([], { weekday: "short", day: "numeric", month: "short" });
}

// The History page's chips. A line about a stick is a stick line; the rest is told apart by its words.
const KIND_WORDS = [["people", /invit|member|joined|left the organization|role/i], ["settings", /retention|privacy notice|terms|firewall|sites|profile|settings file|two-factor|authenticator/i], ["contests", /contest|round|names|document|dispute/i]];
function entryKind(entry) {
  if (entry.stick_id) return "sticks";
  for (const [kind, words] of KIND_WORDS) if (words.test(entry.what)) return kind;
  return /stick|batch|message|pause/i.test(entry.what) ? "sticks" : "settings";
}

// How a batch went for each stick it names: a stick's own answer settles what the send only queued.
function reachOf(batchId) {
  const rank = { bad: 3, done: 2, waiting: 1 };
  const per = new Map();
  for (const entry of activity) {
    if (entry.batch !== batchId || !entry.stick_id) continue;
    const state = BAD_RESULT.has(entry.result) ? "bad" : entry.result === "done" ? "done" : "waiting";
    if (!per.has(entry.stick_id) || rank[state] > rank[per.get(entry.stick_id)]) per.set(entry.stick_id, state);
  }
  return per;
}

function resultPill(entry) {
  if (entry.batch && !entry.stick_id) {
    const states = [...reachOf(entry.batch).values()];
    const bad = states.filter((s) => s === "bad").length;
    if (bad) return el("span", "pill warn", states.length - bad + " done · " + bad + " failed");
    if (states.length && states.every((s) => s === "done")) return el("span", "pill on", "Done");
    return el("span", "pill info", "Queued");
  }
  const [label, tone] = RESULT_PILL[entry.result] || ["Logged", "new"];
  return el("span", "pill " + tone, label);
}

// The sticks a batch reached and the ones that failed, opened in place. The class that plays the opening is set by the
// click and cleared when it ends: the page is drawn again every few seconds and must not replay it.
function reachBox(entry, state) {
  const wrap = el("div", "hist-exp");
  const inner = el("div", "hist-exp-in");
  wrap.appendChild(inner);
  const per = reachOf(entry.batch);
  const count = (s) => [...per.values()].filter((v) => v === s).length;
  inner.appendChild(el("p", "hint", "Sent to " + sticksOf(entry.batch_size) + " · " + count("done") + " done, " + count("bad") + " failed" + (count("waiting") ? ", " + count("waiting") + " waiting" : "")));
  const chips = el("div", "cmd-bar");
  for (const [id, s] of per) {
    const mark = { done: ["on", "Done"], bad: ["off", "Failed"], waiting: ["info", "Waiting"] }[s];
    chips.appendChild(el("span", "pill " + mark[0], stickLabel(id) + " · " + mark[1]));
  }
  if (per.size < entry.batch_size) chips.appendChild(el("span", "pill new", entry.batch_size - per.size + " not in the loaded entries"));
  inner.appendChild(chips);
  if (state.opening === entry.id && slowMotion()) {
    wrap.classList.add("is-opening");
    wrap.addEventListener("animationend", () => wrap.classList.remove("is-opening"), { once: true });
  }
  return wrap;
}

function toggleReach(state, entry) {
  if (state.open.has(entry.id)) { state.open.delete(entry.id); state.opening = null; } else { state.open.add(entry.id); state.opening = entry.id; }
  render("act:reach:" + entry.id);
  state.opening = null;
}

const globalTag = (entry) => el("span", "pill info", "Global · " + sticksOf(entry.batch_size));

function reachButton(state, entry) {
  const open = state.open.has(entry.id);
  const button = act(open ? "Hide the sticks" : "Show all " + sticksOf(entry.batch_size), "reach:" + entry.id, () => toggleReach(state, entry), "btn sm ghost");
  button.setAttribute("aria-expanded", String(open));
  return button;
}

// One entry of a stick's own timeline.
function activityCard(entry) {
  const item = el("div", "hist-item");
  item.appendChild(el("span", "hist-time", clockOf(entry.at)));
  const card = el("article", "hist-card" + (entry.batch ? " is-global" : ""));
  const top = el("div", "hist-card-top");
  top.appendChild(el("b", "", sentence(entry.what)));
  if (entry.batch) top.appendChild(globalTag(entry));
  top.appendChild(el("span", "hist-who", entry.actor || "Hub"));
  card.append(top, resultPill(entry));
  if (entry.batch) {
    card.appendChild(reachButton(actTab, entry));
    if (actTab.open.has(entry.id)) card.appendChild(reachBox(entry, actTab));
  }
  item.appendChild(card);
  return item;
}

function earlierButton(state, left, step) {
  const more = act("+" + left + " earlier", "earlier", () => { state.shown += step; render("act:earlier"); }, "btn sm ghost");
  return more;
}

function stickActivity(stick) {
  const panel = el("div", "stack");
  const seg = el("div", "ck-seg");
  seg.setAttribute("role", "radiogroup");
  seg.setAttribute("aria-label", "Which entries");
  for (const [value, label] of [["all", "All"], ["global", "Global"], ["own", "This stick only"]]) {
    const button = el("button", "", label);
    button.type = "button";
    button.setAttribute("role", "radio");
    button.setAttribute("aria-checked", String(actTab.filter === value));
    button.dataset.key = "act-filter:" + value;
    button.addEventListener("click", () => { actTab.filter = value; actTab.shown = ACT_PAGE; render("act-filter:" + value); });
    seg.appendChild(button);
  }
  panel.appendChild(seg);
  if (!activityLoaded) { panel.appendChild(skeleton(3)); return panel; }
  const mine = activity.filter((e) => e.stick_id === stick.stick_id && (actTab.filter === "all" || (actTab.filter === "global") === !!e.batch)).sort(byNewest);
  if (!mine.length) { panel.appendChild(el("p", "muted", "Nothing in the last " + ACTIVITY_KEPT_DAYS + " days.")); return panel; }
  let day = null;
  for (const entry of mine.slice(0, actTab.shown)) {
    if (dayLabel(entry.at) !== day) { day = dayLabel(entry.at); panel.appendChild(el("h3", "hist-day", day)); }
    panel.appendChild(activityCard(entry));
  }
  if (mine.length > actTab.shown) panel.appendChild(earlierButton(actTab, mine.length - actTab.shown, ACT_PAGE));
  return panel;
}

// ---- History: every entry of the organization, nothing hidden. Filtering is live, over the entries loaded (what the Hub keeps). ----
const ACTIVITY_KEPT_DAYS = 30;
const HIST_KINDS = [["all", "Everything"], ["sticks", "Sticks"], ["contests", "Contests"], ["settings", "Settings"], ["people", "People"]];
// What an entry did, worked out from its words: the Hub's log has no type of its own, so an action not named here is "Other".
const ACTION_TYPES = [
  ["message", "Message", /message|announce/i], ["lock", "Lock", /\b(un)?lock/i], ["recording", "Recording", /recording/i], ["screenshot", "Screenshot", /screenshot/i],
  ["shutdown", "Shutdown", /shut ?down/i], ["pause", "Pause", /pause/i], ["settings", "Settings", /settings|retention|privacy|terms|firewall|sites|two-factor/i],
  ["invitations", "Invitations", /invit/i], ["selftest", "Self-test", /self-?test/i], ["profile", "Profile", /profile/i],
];
const HIST_RESULTS = [["done", "Done"], ["failed", "Failed"], ["queued", "Queued"], ["skipped", "Skipped"]];
const actionOf = (entry) => (ACTION_TYPES.find(([, , words]) => words.test(entry.what)) || ["other"])[0];
const entryStick = (entry) => (entry.stick_id ? sticks.find((s) => s.stick_id === entry.stick_id) : null);

// A day typed in a date box: only a real YYYY-MM-DD counts; anything else leaves the range open.
function dayStart(text, end) {
  if (!/^\d{4}-\d{2}-\d{2}$/.test(text || "")) return null;
  const t = Date.parse(text + (end ? "T23:59:59.999" : "T00:00:00"));
  return Number.isNaN(t) ? null : t;
}

const histEmpty = () => ({ who: "", stick: "", contest: "", room: "", action: "", result: "", global: false, from: "", to: "" });
Object.assign(hist, histEmpty(), { drawer: false, opening: false });
const histFilterCount = () => [hist.who, hist.stick.trim(), hist.contest, hist.room, hist.action, hist.result, hist.global, hist.from, hist.to, makers.history.size].filter(Boolean).length;
const histAnyFilter = () => histFilterCount() > 0 || hist.kind !== "all" || hist.query.trim() !== "";

function histFits(entry, needle) {
  if (hist.kind !== "all" && entryKind(entry) !== hist.kind) return false;
  if (needle && ![entry.actor, entry.what, entry.stick_id ? stickLabel(entry.stick_id) : ""].join(" ").toLowerCase().includes(needle)) return false;
  if (hist.who && (entry.actor || "Hub") !== hist.who) return false;
  if (hist.action && actionOf(entry) !== hist.action) return false;
  if (hist.result && (entry.result || "") !== hist.result && !(hist.result === "failed" && entry.result === "refused")) return false;
  const stick = entryStick(entry);
  const stickWords = hist.stick.trim().toLowerCase();
  if (stickWords && !(entry.stick_id && [stickLabel(entry.stick_id), entry.stick_id].join(" ").toLowerCase().includes(stickWords))) return false;
  if (hist.contest && !(stick && stick.contest === hist.contest)) return false;
  if (hist.room && !(stick && roomOf(stick) === hist.room)) return false;
  if (makers.history.size && !(stick && matchesMaker(stick, makers.history))) return false;
  return true;
}

// A batch is one row: its summary line when the log has one, else its first entry; the rest are in its expansion.
function historyRows() {
  const now = Date.now();
  const from = hist.days ? now - hist.days * 86400000 : dayStart(hist.from, false) ?? now - ACTIVITY_KEPT_DAYS * 86400000;
  const to = hist.days ? Infinity : dayStart(hist.to, true) ?? Infinity;
  const needle = hist.query.trim().toLowerCase();
  const heads = new Map();
  const rows = [];
  const mine = activity.filter((e) => { const t = Date.parse(e.at); return t >= from && t <= to; }).sort(byNewest);
  for (const entry of mine) {
    if (!entry.batch) { rows.push(entry); continue; }
    const head = heads.get(entry.batch);
    if (!head) { heads.set(entry.batch, entry); rows.push(entry); } else if (!entry.stick_id && head.stick_id) { rows[rows.indexOf(head)] = entry; heads.set(entry.batch, entry); }
  }
  const members = (e) => mine.filter((m) => m.batch === e.batch);
  const wanted = (e) => (!hist.global || e.batch) && (e.batch ? members(e).some((m) => histFits(m, needle)) : histFits(e, needle));
  return { rows: rows.filter(wanted), all: mine.filter((e) => rows.includes(e) || (e.batch && rows.some((r) => r.batch === e.batch))), total: mine.length };
}

// Formulas are defused as the Hub's own CSV report does: the actor and the texts come from people and sticks.
function historyCsv(entries) {
  const head = ["Time", "Who", "What", "Stick", "Contest", "Room", "Result", "Batch", "Sticks in batch"];
  const lines = [head, ...entries.map((e) => { const s = entryStick(e); return [e.at, e.actor || "Hub", e.what, e.stick_id ? stickLabel(e.stick_id) : "", s ? s.contest : "", s ? roomOf(s) : "", e.result || "", e.batch || "", e.batch_size || ""]; })];
  return lines.map((line) => line.map(csvCell).join(",")).join("\r\n") + "\r\n";
}

function exportHistory(entries) {
  const url = URL.createObjectURL(new Blob(["﻿" + historyCsv(entries)], { type: "text/csv;charset=utf-8" }));
  const link = el("a");
  link.href = url;
  link.download = "history-" + org + "-" + new Date().toISOString().slice(0, 10) + ".csv";
  document.body.appendChild(link);
  link.click();
  link.remove();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

const histRerun = (key) => { hist.shown = HIST_PAGE; render(key); };

function histSelect(label, key, options, value, set) {
  const select = el("select", "input");
  select.dataset.key = key;
  select.setAttribute("aria-label", label);
  select.appendChild(new Option(options[0], ""));
  for (const [id, text] of options.slice(1)) select.appendChild(new Option(text, id, false, value === id));
  select.value = value;
  select.addEventListener("change", () => { set(select.value); histRerun(key); });
  return labelled(label, select);
}

function histDrawer() {
  const drawer = el("div", "hist-drawer k-expand" + (hist.opening && slowMotion() ? " is-opening" : ""));
  hist.opening = false;
  const inner = el("div", "k-expand-inner");
  const grid = el("div", "hist-grid");
  const actors = [...new Set(activity.map((e) => e.actor || "Hub"))].sort((a, b) => String(a).localeCompare(String(b)));
  const contestNames = [...new Set(sticks.filter((s) => !isInactive(s) && s.contest).map((s) => s.contest))].sort((a, b) => String(a).localeCompare(String(b)));
  const roomNames = [...new Set(sticks.filter((s) => !isInactive(s)).map(roomOf))].sort((a, b) => String(a).localeCompare(String(b)));
  grid.appendChild(histSelect("Who", "hist-who", ["Anyone", ...actors.map((a) => [a, a])], hist.who, (v) => { hist.who = v; }));
  const stick = el("input", "input");
  stick.type = "search";
  stick.value = hist.stick;
  stick.placeholder = "Any stick";
  stick.dataset.key = "hist-stick";
  stick.dataset.live = "true";
  stick.addEventListener("input", () => { hist.stick = stick.value; histRerun(); });
  grid.appendChild(labelled("Stick", stick));
  grid.appendChild(histSelect("Contest", "hist-contest", ["Any contest", ...contestNames.map((c) => [c, c])], hist.contest, (v) => { hist.contest = v; }));
  grid.appendChild(histSelect("Room", "hist-room", ["Any room", ...roomNames.map((r) => [r, r])], hist.room, (v) => { hist.room = v; }));
  grid.appendChild(histSelect("Result", "hist-result", ["Any result", ...HIST_RESULTS], hist.result, (v) => { hist.result = v; }));
  const makerBox = el("div", "ck-field");
  makerBox.append(el("span", "ck-label", "Created by"), makerFilter("history", sticks, () => histRerun("maker:history")));
  grid.appendChild(makerBox);
  for (const [label, key] of [["From", "from"], ["To", "to"]]) {
    const date = el("input", "input");
    date.type = "date";
    date.value = hist[key];
    date.dataset.key = "hist-" + key;
    date.addEventListener("change", () => { hist[key] = /^\d{4}-\d{2}-\d{2}$/.test(date.value) ? date.value : ""; hist.days = 0; histRerun("hist-" + key); });
    grid.appendChild(labelled(label, date));
  }
  grid.appendChild(histSelect("Action type", "hist-action", ["Any action", ...ACTION_TYPES.map(([id, name]) => [id, name])], hist.action, (v) => { hist.action = v; }));
  const scope = el("label", "check hist-scope");
  const only = el("input", "ck-checkbox");
  only.type = "checkbox";
  only.checked = hist.global;
  only.dataset.key = "hist-global";
  only.addEventListener("change", () => { hist.global = only.checked; histRerun("hist-global"); });
  scope.append(only, " Global actions only");
  const scopeBox = el("div", "ck-field");
  scopeBox.append(el("span", "ck-label", "Scope"), scope);
  grid.appendChild(scopeBox);
  inner.appendChild(grid);
  drawer.appendChild(inner);
  return drawer;
}

function histClear() {
  Object.assign(hist, histEmpty(), { kind: "all", query: "", days: 7, shown: HIST_PAGE });
  makers.history.clear();
}

function drawHistory() {
  const view = document.getElementById("view-history");
  if (view.hidden) return;
  const box = document.getElementById("history");
  box.replaceChildren();
  if (!isAdmin()) { box.appendChild(el("p", "muted", "Only an owner or administrator can read the history.")); return; }
  const note = el("div", "ck-note ck-note--info");
  note.append(useIcon("info"), el("span", "", ""));
  note.lastChild.append(el("b", "", "Kept for " + ACTIVITY_KEPT_DAYS + " days. "), "Older entries are deleted by the Hub. Export before then to keep them.");
  const panel = el("section", "ck-panel ck-panel--flush");
  const head = el("div", "ck-panel-head hub-pad");
  head.appendChild(el("h2", "ck-h2", "All activity"));
  panel.appendChild(head);
  const tools = el("div", "act-tools hist-tools");
  const chips = el("div", "ck-seg");
  chips.setAttribute("role", "radiogroup");
  chips.setAttribute("aria-label", "What kind");
  for (const [value, label] of HIST_KINDS) {
    const button = el("button", "", label);
    button.type = "button";
    button.setAttribute("role", "radio");
    button.setAttribute("aria-checked", String(hist.kind === value));
    button.dataset.key = "hist-kind:" + value;
    button.addEventListener("click", () => { hist.kind = value; histRerun("hist-kind:" + value); });
    chips.appendChild(button);
  }
  const searchBox = el("div", "ck-toolbar-search");
  const search = el("input", "input");
  search.type = "search";
  search.value = hist.query;
  search.dataset.key = "hist-search";
  search.placeholder = "Find who, what or where";
  search.setAttribute("aria-label", "Search the history");
  search.addEventListener("input", () => { hist.query = search.value; histRerun(); });
  searchBox.append(useIcon("search"), search);
  const { rows, all, total } = historyRows();
  const shownEntries = () => all.filter((e) => rows.some((r) => r === e || (r.batch && r.batch === e.batch)));
  const exportButton = el("button", "ck-btn ck-btn--sm");
  exportButton.type = "button";
  exportButton.append(useIcon("download"), "Export CSV");
  exportButton.dataset.key = "hist-export";
  exportButton.addEventListener("click", () => exportHistory(shownEntries()));
  tools.append(chips, searchBox, el("span", "grow"), exportButton);
  panel.appendChild(tools);
  const bar = el("div", "hist-filterbar");
  const filters = el("button", "ck-btn ck-btn--sm hist-filters");
  filters.type = "button";
  filters.dataset.key = "hist-filters";
  filters.setAttribute("aria-expanded", String(hist.drawer));
  filters.append(useIcon("sliders"), "Filters");
  if (histFilterCount()) filters.appendChild(el("span", "pill new", String(histFilterCount())));
  filters.addEventListener("click", () => { hist.drawer = !hist.drawer; hist.opening = hist.drawer; render("hist-filters"); });
  const presets = el("div", "ck-seg");
  presets.setAttribute("role", "radiogroup");
  presets.setAttribute("aria-label", "How far back");
  for (const [days, label] of [[1, "24 h"], [7, "7 days"], [30, "30 days"], [0, "Custom"]]) {
    const button = el("button", "", label);
    button.type = "button";
    button.setAttribute("role", "radio");
    button.setAttribute("aria-checked", String(hist.days === days));
    button.dataset.key = "hist-days:" + days;
    button.addEventListener("click", () => { hist.days = days; if (days) { hist.from = ""; hist.to = ""; } else hist.drawer = true; histRerun("hist-days:" + days); });
    presets.appendChild(button);
  }
  bar.append(filters, presets);
  panel.appendChild(bar);
  const labelFor = [];
  const drop = (label, clear) => labelFor.push([label, () => { clear(); histRerun(); }]);
  if (hist.kind !== "all") drop("Kind: " + HIST_KINDS.find(([k]) => k === hist.kind)[1], () => { hist.kind = "all"; });
  if (hist.query.trim()) drop("Search: " + hist.query.trim(), () => { hist.query = ""; });
  if (hist.who) drop("Who: " + hist.who, () => { hist.who = ""; });
  if (hist.stick.trim()) drop("Stick: " + hist.stick.trim(), () => { hist.stick = ""; });
  if (hist.contest) drop("Contest: " + hist.contest, () => { hist.contest = ""; });
  if (hist.room) drop("Room: " + hist.room, () => { hist.room = ""; });
  if (hist.action) drop("Action: " + (ACTION_TYPES.find(([k]) => k === hist.action) || [0, hist.action])[1], () => { hist.action = ""; });
  if (hist.result) drop("Result: " + hist.result.charAt(0).toUpperCase() + hist.result.slice(1), () => { hist.result = ""; });
  if (makers.history.size) drop(makerText(makers.history), () => makers.history.clear());
  if (hist.global) drop("Global actions only", () => { hist.global = false; });
  if (hist.from) drop("From " + hist.from, () => { hist.from = ""; });
  if (hist.to) drop("To " + hist.to, () => { hist.to = ""; });
  const range = hist.days === 1 ? "last 24 h" : hist.days ? "last " + hist.days + " days" : "custom range";
  panel.appendChild(chipRow(labelFor, rows.length + " of " + total + " entries · " + range, () => { histClear(); render(); }));
  if (!labelFor.length) {
    const count = el("p", "ck-muted hist-count", rows.length + (rows.length === 1 ? " entry" : " entries") + " · " + range);
    panel.appendChild(count);
  }
  if (hist.drawer) panel.appendChild(histDrawer());
  const wrap = el("div", "ck-table-wrap");
  const table = el("table", "ck-table");
  table.setAttribute("aria-label", "History");
  const header = el("tr");
  for (const name of ["Time", "Who", "Action", "Where", "Result"]) { const th = el("th", "", name); th.scope = "col"; header.appendChild(th); }
  table.appendChild(el("thead")).appendChild(header);
  const body = table.appendChild(el("tbody"));
  let day = null;
  for (const entry of rows.slice(0, hist.shown)) {
    if (dayLabel(entry.at) !== day) {
      day = dayLabel(entry.at);
      const separator = body.appendChild(el("tr", "hist-dayrow"));
      const th = el("th", "", day);
      th.colSpan = 5;
      th.scope = "colgroup";
      separator.appendChild(th);
    }
    const row = body.appendChild(el("tr", entry.batch ? "is-global" : ""));
    cell(row, clockOf(entry.at), "hist-time");
    cell(row, entry.actor || "Hub");
    const what = cell(row, "");
    what.appendChild(el("b", "", sentence(entry.what)));
    if (entry.batch) what.append(" ", globalTag(entry), " ", reachButton(hist, entry));
    const stick = entryStick(entry);
    cell(row, entry.stick_id ? [stickLabel(entry.stick_id), stick && stick.site].filter(Boolean).join(" · ") : entry.batch ? "All " + sticksOf(entry.batch_size) : "");
    cell(row, resultPill(entry));
    if (entry.batch && hist.open.has(entry.id)) {
      const more = body.appendChild(el("tr", "is-global"));
      const td = el("td");
      td.colSpan = 5;
      td.appendChild(reachBox(entry, hist));
      more.appendChild(td);
    }
  }
  wrap.appendChild(table);
  if (!rows.length) wrap.appendChild(activityLoaded ? el("p", "muted hub-pad", "Nothing matches.") : skeleton(4));
  panel.appendChild(wrap);
  const foot = el("div", "ck-panel-foot");
  if (rows.length > hist.shown) foot.appendChild(earlierButton(hist, rows.length - hist.shown, HIST_PAGE));
  else if (rows.length) foot.appendChild(el("span", "muted", "No earlier entries match" + (histAnyFilter() ? ". Clear a filter to see more." : ".")));
  panel.appendChild(foot);
  box.append(note, panel);
}

// A contest is over a while after its last round ends; the Hub says when. Its sticks then stop
// notifying, as they go offline while the room packs up. Their own pages still show everything.
const QUIET_AFTER_MS = 30 * 60 * 1000;
const QUIET_BEFORE_MS = 30 * 60 * 1000;
function contestOf(stick) {
  return stick && contestsOrg === org && contests.find((c) => c.name === stick.contest);
}
function contestOver(stick) {
  const contest = contestOf(stick);
  return !!(contest && contest.ends_at && Date.now() > Date.parse(contest.ends_at) + QUIET_AFTER_MS);
}
function beforeContest(stick) {
  const contest = contestOf(stick);
  return !!(contest && contest.starts_at && Date.now() < Date.parse(contest.starts_at) - QUIET_BEFORE_MS);
}
// Outside the contest window (more than 30 min before start or after end). Without a known boundary
// this returns false so an offline stick keeps its red check-power/network advice.
const outsideContest = (stick) => contestOver(stick) || beforeContest(stick);
const stickOver = (id) => contestOver(sticks.find((s) => s.stick_id === id));

// What needs a person now, worked out from the sticks as they are: the bell and the overview show the
// same list, worst first.
const ATTENTION = [
  // [kind, pill, tone, severity]. "serious" alone raises a toast.
  ["blocked", "Blocked site", "off", "serious"],
  ["bluetooth", "Bluetooth", "off", "serious"],
  ["verify", "Verify contestant", "warn", "warning"],
  ["warning", "Warning", "warn", "warning"],
  ["message", "Message", "info", "notice"],
  ["offline", "Offline", "new", "warning"],
];
const attentionKind = (kind) => ATTENTION.find(([k]) => k === kind);
const BELL_ROWS = 8;
// As many rows as the window leaves room for (about 53px each, 520px for the rest of the page); the others are behind "Show all".
const overviewRows = () => Math.max(3, Math.min(10, Math.floor((innerHeight - 520) / 53)));
const when = (at) => (at ? new Date(at).toLocaleString([], DAY_FORMAT) : "");

function openStick(id) {
  if (currentPage() !== "overview") navigate("/sticks");
  detailTab = "overview";
  evidenceLists.clear();
  evidenceTimelines.clear();
  selectStick(id);
}

function attentionOf(stick) {
  if (isInactive(stick) || contestOver(stick)) return [];
  const list = [];
  const name = teamName(stick);
  const place = [stick.site, machineOf(stick)].filter(Boolean).join(" · ");
  // `mark` says which occurrence this is, so a new one counts as unread again.
  // `group` joins the same trouble on several sticks into one line ("5 sticks offline").
  const add = (kind, mark, at, what, detail, label = "Open stick", run = () => openStick(stick.stick_id), group) =>
    list.push({ kind, key: kind + ":" + stick.stick_id + ":" + mark, at: Date.parse(at) || 0, who: name, what, title: name + " " + what, detail, label, run, group });
  const [alert, ...earlier] = stick.network_alerts || [];
  if (alert) {
    const picture = alert.recording_id ? ["Screenshot taken", pictureDelay(alert)].filter(Boolean).join(", ") : alert.screenshot ? "Screenshot on its way" : "No screenshot";
    const detail = [picture, earlier.length ? earlier.length + " earlier" : "", place].filter(Boolean).join(" · ");
    const see = alert.recording_id ? () => showMedia({ kind: "snapshot", file: alert.screenshot }, recordingUrl(alert.recording_id)) : undefined;
    add("blocked", alert.at, alert.at, "the firewall flagged " + alert.what, detail, see && "See screenshot", see);
  }
  const [radio, ...earlierRadio] = stick.bluetooth_alerts || [];
  if (radio) {
    const detail = [earlierRadio.length ? earlierRadio.length + " earlier" : "", place].filter(Boolean).join(" · ");
    const see = radio.recording_id ? () => showMedia({ kind: "snapshot", file: radio.screenshot }, recordingUrl(radio.recording_id)) : undefined;
    add("bluetooth", radio.at, radio.at, radio.what, detail, see && "See screenshot", see);
  }
  if (stick.account_switched) {
    for (const judge of new Set(stick.accounts.map((a) => a.judge))) {
      const used = stick.accounts.filter((a) => a.judge === judge);
      if (used.length < 2) continue;
      add("verify", judge + ":" + used.map((a) => a.handle).join(","), used.map((a) => a.first_seen).sort().pop(),
        "a second account on " + judgeName(judge), "Accounts: " + used.map((a) => a.handle).join(", "), "Review");
    }
  }
  // The Hub's warning about two accounts says what the "verify" item above already says.
  const said = (warning) => stick.account_switched && /^More than one .* account was used/.test(warning);
  // The network flag is one of the warnings already.
  for (const warning of stick.warnings.filter((w) => !said(w))) {
    add("warning", warning, null, warning, fixFor(warning), undefined, undefined, "warning:" + warning);
  }
  if (unreadMessages(stick)) {
    add("message", stick.last_message_at, stick.last_message_at, "wrote to you", place,
      "Reply", () => navigate("/messages?stick=" + encodeURIComponent(stick.stick_id)));
  }
  if (isOffline(stick)) {
    add("offline", stick.last.received_at, stick.last.received_at, "stopped reporting", [stick.last.hostname, place].filter(Boolean).join(" · "), undefined, undefined, "offline");
  }
  return list;
}

function attention() {
  const rank = (item) => ATTENTION.indexOf(attentionKind(item.kind));
  return sticks.flatMap(attentionOf).sort((a, b) => rank(a) - rank(b) || b.at - a.at);
}

// One line for each thing, or for each trouble shared by several sticks. `items` are already ranked; a group sits
// where its first item is, and `at` is its newest item.
function groupAttention(items) {
  const rows = [];
  const byGroup = new Map();
  for (const item of items) {
    const row = item.group && byGroup.get(item.group);
    if (row) { row.items.push(item); row.at = Math.max(row.at, item.at); continue; }
    const made = { kind: item.kind, key: item.group || item.key, items: [item], at: item.at };
    if (item.group) byGroup.set(item.group, made);
    rows.push(made);
  }
  return rows.map((row) => {
    const first = row.items[0];
    if (row.items.length < 2) return { ...row, who: first.who, what: first.what, detail: first.detail, label: first.label, run: first.run, title: first.title };
    return { ...row, who: row.items.length + " sticks", what: first.what, detail: first.kind === "warning" ? first.detail : "", label: "Show sticks", title: row.items.length + " sticks " + first.what,
      run: () => { navigate("/sticks"); setFilter(first.kind === "offline" ? "offline" : "attn"); } };
  });
}

// What the person cleared with the cross or "Clear all". Kept as item keys in this browser, per account and
// organization, and dropped once the cause is gone, so the same trouble coming back shows again.
const dismissKey = () => "ck-dismiss:" + myEmail + ":" + org;
const dismissFallback = new Map();
function dismissedItems() {
  if (dismissFallback.has(dismissKey())) return dismissFallback.get(dismissKey());
  try {
    const kept = JSON.parse(localStorage.getItem(dismissKey()));
    if (Array.isArray(kept)) return new Set(kept);
  } catch (error) { /* storage blocked or damaged: nothing is cleared */ }
  return new Set();
}
function saveDismissed(keys) {
  try {
    localStorage.setItem(dismissKey(), JSON.stringify([...keys]));
    dismissFallback.delete(dismissKey());
  } catch (error) { dismissFallback.set(dismissKey(), new Set(keys)); }
}
function dismissItems(keys) {
  saveDismissed(new Set([...dismissedItems(), ...keys]));
  render();
}
// The rows on screen: ranked, not cleared, grouped. Also forgets cleared items whose cause went away.
function attentionRows() {
  const all = attention();
  const kept = dismissedItems();
  if (sticksLoaded && [...kept].some((k) => !all.some((item) => item.key === k))) {
    for (const k of [...kept]) if (!all.some((item) => item.key === k)) kept.delete(k);
    saveDismissed(kept);
  }
  return groupAttention(all.filter((item) => !kept.has(item.key)));
}

// The same line in the bell and on the Overview: severity, who, what, when, one action and a cross; the advice
// and the sticks of a group are behind "Details".
const openAttn = new Set();
function attentionRow(row, read) {
  const [, words, tone] = attentionKind(row.kind);
  const fresh = row.items.some((item) => !read.has(item.key));
  const li = el("li", "attn-row attn-" + row.kind + (fresh ? " unread" : ""));
  const text = el("span", "attn-text");
  text.append(el("b", "", row.who), " " + row.what);
  if (fresh) text.appendChild(el("span", "sr", " (unread)"));
  const keys = row.items.map((item) => item.key);
  const open = act(row.label, "attn-open:" + row.key, () => { markRead(...keys); closeMenus(); row.run(); }, "btn sm");
  open.setAttribute("aria-label", row.label + ": " + row.title);
  const clear = act("×", "attn-clear:" + row.key, () => dismissItems(keys), "btn sm");
  clear.setAttribute("aria-label", "Dismiss: " + row.title);
  const ageOf = (at) => (at ? ago(Math.max(0, Math.round((Date.now() - at) / 1000))) : "");
  li.append(el("span", "pill " + tone, words), text, el("span", "ck-muted attn-when", ageOf(row.at)), open, clear);
  if (row.detail || row.items.length > 1) {
    const more = el("details", "attn-extra");
    more.dataset.key = "attn-extra:" + row.key;
    more.open = openAttn.has(row.key);
    more.addEventListener("toggle", () => { if (more.open) openAttn.add(row.key); else openAttn.delete(row.key); });
    more.appendChild(el("summary", "", "Details"));
    if (row.detail) more.appendChild(el("p", "attn-sub", row.detail));
    if (row.items.length > 1) {
      const list = el("ul", "attn-members");
      for (const item of row.items) {
        const member = el("li");
        const go = el("button", "ck-link", item.who);
        go.type = "button";
        go.addEventListener("click", () => { markRead(item.key); closeMenus(); item.run(); });
        member.append(go, el("span", "ck-muted", " " + ageOf(item.at)));
        list.appendChild(member);
      }
      more.appendChild(list);
    }
    li.appendChild(more);
  }
  return li;
}

// Serious new alerts raise one toast; the ones open at load are not news.
let toasted = null;
function toastNewAlerts() {
  const cleared = dismissedItems();
  const serious = attention().filter((item) => attentionKind(item.kind)[3] === "serious" && !cleared.has(item.key));
  const fresh = toasted && toasted.org === org ? serious.filter((item) => !toasted.keys.has(item.key)) : [];
  toasted = { org, keys: new Set(serious.map((item) => item.key)) };
  if (fresh.length) notice(fresh.length === 1 ? fresh[0].title : fresh.length + " new serious alerts. See the bell.", false);
}
// Which items were read is kept in this browser, as their keys; they hold no names of people.
const readKey = () => "ck-attn:" + myEmail + ":" + org;
const readFallback = new Map();

function readItems() {
  if (readFallback.has(readKey())) return readFallback.get(readKey());
  try {
    const kept = JSON.parse(localStorage.getItem(readKey()));
    if (Array.isArray(kept)) return new Set(kept);
  } catch (error) { /* storage blocked or damaged: nothing counts as read */ }
  return new Set();
}

// An entry is read when it is opened, never in bulk: a click that hides every warning is how a real problem is missed.
// Keys of entries that are handled (gone from the list) are dropped here, so the list kept in the browser stays short.
function markRead(...opened) {
  const now = new Set(attention().map((item) => item.key));
  const keys = [...readItems()].filter((k) => now.has(k));
  for (const key of opened) if (!keys.includes(key)) keys.push(key);
  try {
    localStorage.setItem(readKey(), JSON.stringify(keys));
    readFallback.delete(readKey());
  } catch (error) { readFallback.set(readKey(), new Set(keys)); }
  drawTools();
}

// The list on the Overview: the worst rows first, the rest behind "Show all N".
function drawAttention() {
  const box = document.getElementById("attn-list");
  box.hidden = !sticksLoaded || !sticks.length;
  const rows = attentionRows();
  const read = readItems();
  const head = el("div", "ov-panel-head");
  head.appendChild(el("h2", "ck-h2", "Needs attention"));
  if (rows.length) head.append(el("span", "pill warn", String(rows.length)), el("span", "grow"), act("Clear all", "attn-clear-all", () => dismissItems(rows.flatMap((row) => row.items.map((item) => item.key))), "btn sm"));
  if (!rows.length) { box.replaceChildren(head, el("p", "muted", "Nothing needs attention.")); return; }
  box.replaceChildren(head, moreList(rows.map((row) => attentionRow(row, read)), overviewRows(), "items", "attn-more", "ul", "attn-rows", true));
}

// Team names and user names must not stay behind on a shared computer.
function forgetNews() {
  readFallback.clear();
  dismissFallback.clear();
  try {
    for (const key of Object.keys(localStorage)) if (/^ck-(news|attn|dismiss):/.test(key)) localStorage.removeItem(key);
  } catch (error) { /* storage blocked: nothing was written */ }
}

for (const tile of document.querySelectorAll("#stick-tiles .ck-tile")) {
  tile.addEventListener("click", () => setFilter(tile.dataset.tile));
}

const notifBtn = document.getElementById("notif-btn");
const notifMenu = document.getElementById("notif-menu");
function closeMenus() {
  for (const id of ["help-menu", "acct-menu"]) {
    const menu = document.getElementById(id);
    if (menu) menu.hidden = true;
  }
  for (const id of ["help-btn", "acct-btn"]) {
    const button = document.getElementById(id);
    if (button) button.setAttribute("aria-expanded", "false");
  }
  notifMenu.hidden = true;
  notifBtn.setAttribute("aria-expanded", "false");
  document.getElementById("gresults").hidden = true;
  document.getElementById("gsearch").setAttribute("aria-expanded", "false");
  document.getElementById("gsearch").removeAttribute("aria-activedescendant");
}
notifBtn.addEventListener("click", () => {
  const open = notifMenu.hidden;
  closeMenus();
  notifMenu.hidden = !open;
  notifBtn.setAttribute("aria-expanded", String(open));
  if (open) render();
});
document.addEventListener("keydown", (event) => { if (event.key === "Escape") closeMenus(); });
document.addEventListener("click", (event) => { if (!event.target.closest(".ck-menu-wrap, .ck-chrome-search")) closeMenus(); });

const PAGES = [["Overview", "/"], ["Sticks", "/sticks"], ["Messages", "/messages"], ["Actions", "/actions"], ["Contests", "/contests"], ["Profiles", "/profiles"], ["People", "/people"], ["Downloads", "/download/image"]];
// Per group, so a word every stick shares does not push the contests and people out of the list.
const FIND_GROUP_MAX = 5;
function searchIndex(data, text) {
  if (!fold(text).trim()) return [];
  const out = [];
  const take = (group, list, hay, label, sub) => {
    let n = 0;
    for (const item of list || []) {
      if (n === FIND_GROUP_MAX) break;
      if (textHas(hay(item), text)) out.push({ group, item, key: group + ":" + n++, text: label(item), sub: sub(item) });
    }
  };
  const rounds = (c) => (c.rounds || []).map((r) => r.judge + " " + r.round_id).join(", ");
  take("Sticks", data.sticks, stickText, withPerson, (s) => [machineOf(s), s.last?.hostname, s.contest].filter(Boolean).join(" · "));
  take("Contests", data.contests, (c) => c.name + " " + rounds(c), (c) => c.name, rounds);
  take("Profiles", data.profiles, (p) => p.name, (p) => p.name, () => "");
  take("People", data.people?.members, (m) => m.email, (m) => m.email, (m) => m.role || "");
  take("People", data.people?.invitations, (i) => i.email, (i) => i.email, () => "Invited");
  take("Pages", data.pages, (p) => p[0], (p) => p[0], () => "");
  return out;
}

// The pages that do not list sticks (People, Health, Downloads, Forge) never load them, and the people
// are only loaded on People, so the box keeps its own copy for the organization, asked for when it is used.
// Kept per account too, so the next one to sign in never sees the last one's people.
const findCache = { who: null, at: 0 };
const findWho = () => org + "|" + myEmail;
let findAsking = false;
function findData() {
  const own = findCache.who === findWho() ? findCache : {};
  return {
    sticks: sticksLoaded ? sticks : own.sticks,
    contests: contestsLoaded ? contests : own.contests,
    profiles: contestsLoaded ? profiles : own.profiles,
    people: peopleData || own.people,
    pages: PAGES,
  };
}
async function loadFindData() {
  if (!org || findAsking || (findCache.who === findWho() && Date.now() - findCache.at < 30000)) return;
  findAsking = true;
  const asked = org;
  const who = findWho();
  const get = (path) => fetch("/api/v1/orgs/" + encodeURIComponent(asked) + path, { cache: "no-store" })
    .then((r) => (r.ok ? r.json() : null)).catch(() => null);
  const admin = isAdmin();
  const [s, c, p, m, i] = await Promise.all([get("/sticks"), get("/contests"), admin ? get("/profiles") : null,
    admin ? get("/members") : null, admin ? get("/invitations") : null]);
  findAsking = false;
  // An answer for the organization or account left behind is dropped.
  if (who !== findWho()) return;
  Object.assign(findCache, { who, at: Date.now(), sticks: s || [], contests: c || [], profiles: p || [],
    people: m && i ? { members: m, invitations: i } : null });
  if (!gresults.hidden) showFound();
}

const gsearch = document.getElementById("gsearch");
const gresults = document.getElementById("gresults");
gresults.setAttribute("role", "listbox");
gresults.setAttribute("aria-label", "Search results");
let found = [];
let foundAt = -1;
function openFound(item) {
  closeMenus();
  gsearch.value = "";
  if (item.group === "Sticks") { navigate("/sticks"); selectStick(item.item.stick_id); }
  else if (item.group === "Contests") { contestPick = item.item.name; contestTab = "overview"; navigate("/contests"); }
  else if (item.group === "Profiles") { navigate("/profiles"); void editProfile(item.item.id); }
  else if (item.group === "People") navigate("/people");
  else navigate(item.item[1]);
}
function markFound(at) {
  foundAt = at;
  gresults.querySelectorAll("[role=option]").forEach((li, n) => li.setAttribute("aria-selected", String(n === at)));
  const active = at >= 0 && document.getElementById("gfind-" + at);
  if (active) { gsearch.setAttribute("aria-activedescendant", active.id); active.scrollIntoView({ block: "nearest" }); }
  else gsearch.removeAttribute("aria-activedescendant");
}
function showFound() {
  // The highlighted result stays highlighted when the list is drawn again with new data.
  const keep = found[foundAt]?.key;
  found = searchIndex(findData(), gsearch.value);
  const open = !!gsearch.value.trim();
  gresults.replaceChildren();
  gresults.hidden = !open;
  gsearch.setAttribute("aria-expanded", String(open));
  if (open && !found.length) gresults.append(el("li", "muted menu-empty", findAsking ? "Searching…" : "No matches"));
  found.forEach((item, n) => {
    if (item.group !== found[n - 1]?.group) {
      const head = el("li", "ck-find-group", item.group);
      head.setAttribute("role", "presentation");
      gresults.append(head);
    }
    const li = el("li", "menu-item ck-find-item");
    li.id = "gfind-" + n;
    li.setAttribute("role", "option");
    li.append(el("span", "ck-find-name", item.text));
    if (item.sub) li.append(el("span", "ck-find-sub", item.sub));
    // Not on click: the input would lose focus first and close the list under the pointer.
    li.addEventListener("mousedown", (event) => { event.preventDefault(); openFound(item); });
    gresults.append(li);
  });
  markFound(found.findIndex((item) => item.key === keep));
  document.getElementById("gstatus").textContent = open ? (found.length === 1 ? "1 result" : found.length + " results") : "";
}
let findTimer = 0;
gsearch.addEventListener("focus", () => void loadFindData());
gsearch.addEventListener("input", () => {
  void loadFindData();
  clearTimeout(findTimer);
  findTimer = setTimeout(showFound, 120);
});
gsearch.addEventListener("keydown", (event) => {
  if (event.key === "ArrowDown" || event.key === "ArrowUp") {
    event.preventDefault();
    if (gresults.hidden) { showFound(); return; }
    if (!found.length) return;
    const step = event.key === "ArrowDown" ? 1 : -1;
    markFound((foundAt + step + found.length + (foundAt < 0 && step < 0 ? 1 : 0)) % found.length);
  } else if (event.key === "Enter") {
    clearTimeout(findTimer);
    showFound();
    const item = found[Math.max(foundAt, 0)];
    if (item) openFound(item);
  }
});
document.addEventListener("keydown", (event) => {
  if (event.key === "/" && !/^(INPUT|TEXTAREA|SELECT)$/.test(document.activeElement.tagName) && !document.getElementById("side").hidden) { event.preventDefault(); gsearch.focus(); }
});

const railToggle = document.getElementById("rail-toggle");
function setRail(collapsed) {
  document.getElementById("frame").dataset.rail = collapsed ? "collapsed" : "open";
  railToggle.setAttribute("aria-pressed", String(collapsed));
  railToggle.setAttribute("aria-expanded", String(!collapsed));
  const label = collapsed ? "Expand navigation" : "Collapse navigation";
  railToggle.setAttribute("aria-label", label);
  railToggle.title = label;
  try { localStorage.setItem("ck-rail", collapsed ? "collapsed" : "open"); } catch (error) { /* the choice lasts until the page closes */ }
}
railToggle.addEventListener("click", () => setRail(railToggle.getAttribute("aria-pressed") !== "true"));
try { setRail(localStorage.getItem("ck-rail") === "collapsed"); } catch (error) { setRail(false); }

// Table or board, and bulk archive of the ticked sticks.
let stickView = "table";
const bulk = new Set();
let bulkAsking = false;
const bulkBox = document.getElementById("bulk");

function drawBulk(shown, visible) {
  // A tick that the filter or an archive has since hidden must not be archived unseen.
  for (const id of [...bulk]) if (!shown.some((s) => s.stick_id === id && !isInactive(s))) bulk.delete(id);
  const all = document.getElementById("pick-all");
  const ids = visible.filter((s) => !isInactive(s)).map((s) => s.stick_id);
  all.hidden = !isAdmin() || ids.length === 0;
  all.checked = ids.length > 0 && ids.every((id) => bulk.has(id));
  all.indeterminate = !all.checked && ids.some((id) => bulk.has(id));
  all.onchange = () => { for (const id of ids) { if (all.checked) bulk.add(id); else bulk.delete(id); } render(); };
  bulkBox.replaceChildren();
  bulkBox.hidden = bulk.size === 0;
  if (bulk.size === 0) { bulkAsking = false; } else {
    bulkBox.appendChild(el("b", "", bulk.size + (bulk.size === 1 ? " stick selected" : " sticks selected")));
    if (bulkAsking) {
      const question = el("span", "", "Would you like to archive them? Each will be deleted, with its data, when the retention period ends.");
      question.id = "bulk-question";
      bulkBox.appendChild(question);
      for (const days of [7, 30]) bulkBox.appendChild(bulkButton("Archive for " + days + " days", "btn sm danger", () => archiveSelected(days), "archive-" + days));
      bulkBox.appendChild(bulkButton("Cancel", "btn sm", () => { bulkAsking = false; render("bulk:ask"); }, "cancel"));
    } else {
      bulkBox.appendChild(bulkButton("Archive…", "btn sm danger", () => { bulkAsking = true; render("bulk:cancel"); }, "ask"));
      bulkBox.appendChild(bulkButton("Clear selection", "btn sm", () => { bulk.clear(); render(); }, "clear"));
    }
  }
  drawBoard(shown);
}

function bulkButton(label, className, onClick, key) {
  const button = el("button", className, label);
  button.dataset.key = "bulk:" + key;
  button.type = "button";
  button.addEventListener("click", onClick);
  return button;
}

async function archiveSelected(days) {
  const ids = [...bulk];
  const started = org; // a switch of organization must not send the rest of the batch to another one
  let failed = 0;
  for (const id of ids) {
    if (org !== started) { failed += ids.length - ids.indexOf(id); break; }
    try {
      const result = await call("POST", "/api/v1/orgs/" + encodeURIComponent(started) + "/sticks/" + encodeURIComponent(id) + "/archive", { days });
      if (result.ok) bulk.delete(id); else failed += 1;
    } catch (error) {
      failed += 1;
    }
  }
  bulkAsking = false;
  notice(failed ? failed + " of " + ids.length + " sticks could not be archived." : ids.length + (ids.length === 1 ? " stick archived." : " sticks archived."), failed === 0);
  await refresh();
}

function drawBoard(shown) {
  const board = document.getElementById("board");
  // Classic has no board, and archived sticks are only reachable from the table.
  const shownView = stickView === "board" && document.documentElement.dataset.look !== "classic" && filter !== "archived" ? "board" : "table";
  board.hidden = shownView !== "board";
  document.getElementById("table-view").hidden = shownView === "board";
  for (const button of document.querySelectorAll("[data-view]")) button.setAttribute("aria-checked", String(button.dataset.view === shownView));
  board.replaceChildren();
  if (shownView !== "board") return;
  if (!sticksLoaded) {
    board.appendChild(skeleton(5));
    return;
  }
  const columns = [["Needs attention", (s) => needsLook(s)], ["Offline", (s) => !needsLook(s) && isOffline(s)], ["Online", (s) => !needsLook(s) && s.online]];
  if (shown.some((s) => !isInactive(s) && !needsLook(s) && neverSeen(s))) columns.push(["Not activated", (s) => !needsLook(s) && neverSeen(s)]);
  const TONES = { "Needs attention": "ck-pill--warn", Offline: "", Online: "ck-pill--ok", "Not activated": "" };
  for (const [title, test] of columns) {
    const inColumn = shown.filter((s) => !isInactive(s) && test(s));
    const column = el("section", "ck-board-col");
    column.setAttribute("aria-label", title);
    const head = el("div", "ck-board-head");
    head.appendChild(el("span", "ck-pill " + TONES[title], title));
    head.appendChild(el("span", "ck-muted", String(inColumn.length)));
    column.appendChild(head);
    if (!inColumn.length) column.appendChild(el("p", "ck-muted", "None."));
    for (const stick of inColumn) {
      const card = el("button", "ck-card");
      card.type = "button";
      const top = el("span", "hub-split");
      top.appendChild(el("span", "hub-strong", stick.machine_number ? "Machine " + stick.machine_number : "Stick"));
      if (unreadMessages(stick)) {
        const dot = el("span", "msg-unread");
        dot.setAttribute("role", "img");
        dot.setAttribute("aria-label", "Unread message");
        top.appendChild(dot);
      }
      card.appendChild(top);
      card.appendChild(el("span", "", teamName(stick)));
      card.appendChild(el("span", "ck-hint", [stateOf(stick), stick.last ? ago(stick.last.seconds_ago) : ""].filter(Boolean).join(" · ")));
      card.addEventListener("click", () => selectStick(stick.stick_id));
      column.appendChild(card);
    }
    board.appendChild(column);
  }
  const total = sticks.filter((s) => !isInactive(s)).length;
  board.appendChild(el("p", "ck-muted hub-board-foot", shown.filter((s) => !isInactive(s)).length + " of " + total + (total === 1 ? " stick" : " sticks") + ", grouped by status"));
}

for (const button of document.querySelectorAll("[data-view]")) {
  button.addEventListener("click", () => { stickView = button.dataset.view; render(); });
}

// Help and account menus.
// ---- Help and guides: one large dialog with search, the setup guide, a checklist for a contest, short answers and a reference.
// It describes only what the Hub does today. It is drawn by clicks (and the setup guide by the page redraw), never replayed.
const SUPPORT = "support@contestkeeper.com";
const helpDialog = document.getElementById("help-dialog");
const help = { view: "home", arg: null, query: "", opener: null, fade: false };

const HELP_ARTICLES = [
  { id: "how", title: "How Contest Keeper works", group: "start", steps: [
    "Keeper Forge writes Keeper OS and your profile to a USB stick.",
    "A contestant starts a computer from the stick. It reports to this Hub about every 15 seconds.",
    "Sticks shows which sticks are online, offline or need a look. Open one to read its details and send it commands.",
    "Contests and Profiles group the sticks and keep the settings Keeper Forge wrote. People manages who can see this organization.",
  ] },
  { id: "wrong", title: "When something looks wrong", group: "start", steps: [
    "Loading: the list is being retrieved. It refreshes by itself every few seconds.",
    "The Hub could not be reached: the list shown is the last one received. Check your connection; the page retries.",
    "Your session has expired: log in again to continue.",
    "No sticks yet: create them in Keeper Forge. They appear here once they report.",
  ] },
  { id: "enrol", title: "Enrol a stick", group: "how", steps: [
    "Open Help and guides, then Get started, and go to the Sticks step.",
    "Download the Keeper OS image there and write it to a USB drive with Keeper Forge.",
    "Make a one-time code for the stick. It works once, until the time shown.",
    "When the stick starts and claims its code, it appears in Sticks.",
  ] },
  { id: "message", title: "Message everyone", group: "how", steps: [
    "Open Messages, or Actions with the sticks you want ticked.",
    "Write the message and send it. Each stick shows it to the contestant.",
    "Replies from a contestant appear under that stick in Messages.",
  ] },
  { id: "pause", title: "Pause a contest", group: "how", steps: [
    "Open Actions and choose the contest.",
    "Enter the minutes (1 to 120) and, if you like, a reason contestants will see.",
    "Confirm. Each stick shows a message and the pause ends by itself.",
  ] },
  { id: "recordings", title: "Download recordings", group: "how", steps: [
    "Open the stick from Sticks, or from a contest's Overview.",
    "Open its recordings in the panel and choose the ones you want.",
    "Each opening and download is written to History.",
  ] },
  { id: "sites", title: "Change allowed sites mid-contest", group: "how", steps: [
    "Open Contests, choose the contest and open its Setup tab.",
    "Edit the list of allowed sites and save.",
    "Sticks pick the new list up at their next report; the contest Overview shows which ones still wait.",
  ] },
  { id: "delete", title: "Delete a contestant's data", group: "how", steps: [
    "Open Contests, choose the contest and open its Setup tab.",
    "Choose Preview contestant data and look the contestant up by stick ID or judge handle.",
    "Read the counts. Deleting needs the owner's two-factor code and is written to History.",
  ] },
  { id: "history", title: "Find who did what in History", group: "how", steps: [
    "Open History. Use the chips, the search, the date presets or Filters.",
    "Each active filter is a chip you can remove; Clear all starts again.",
    "Export CSV saves exactly the entries shown.",
  ] },
];
const HELP_CHECKLIST = [
  ["Before", ["Check that no stick shows a warning on the contest's Overview", "Set the allowed sites (the firewall) on the contest's Setup tab", "Set the judge round of the contest"]],
  ["During", ["Watch the contest's Overview and Sticks", "Message everyone from Messages", "Pause the contest from Actions if needed", "Send an action to many sticks; History tags it Global"]],
  ["After", ["Open the jury report from the contest's header", "Export History as CSV before it passes 30 days"]],
];
const HELP_SHORTCUTS = [["/", "Find a stick or person"], ["Esc", "Close a menu, dialog or panel"], ["Enter", "Open the first search result"]];
const HELP_GLOSSARY = [
  ["Stick", "a USB drive that starts the contest computer and reports to the Hub about every 15 seconds."],
  ["Profile", "what a stick does in a contest: allowed sites, recording, wallpaper."],
  ["Round", "one judge round of a contest, with its own number."],
  ["Firewall", "the allowed sites; everything else is blocked."],
  ["Global action", "one action sent to many sticks at once; History tags it Global."],
];
// Taken from CHANGELOG.md (the release notes), newest first.
const HELP_NEWS = [
  ["0.8.0 · 13 Dec 2026", "Reworked contests, actions, history, setup and messages"],
  ["0.7.0 · 13 Dec 2026", "Reworked the stick panel and removed the rehearsal flag"],
  ["0.7.0 · 13 Dec 2026", "The macOS download comes first for visitors on a Mac"],
  ["0.6.2 · 13 Dec 2026", "Contestant documents and their preview are readable"],
  ["0.6.1 · 12 Dec 2026", "The stick list is served from cached network checks"],
];
const helpDone = () => [profiles.length > 0, contests.length > 0, sticks.length > 0];

function helpSteps() {
  const done = helpDone();
  const next = ["Profile", "Contest", "Sticks"][done.findIndex((d) => !d)];
  return { count: 1 + done.filter(Boolean).length, next };
}

const helpGuideOpen = () => helpDialog.open && help.view === "guide";

function openHelp(view = "home", arg = null) {
  help.view = view;
  help.arg = arg;
  help.fade = true;
  if (!helpDialog.open) {
    help.opener = document.activeElement;
    helpDialog.showModal();
  }
  drawHelp();
  closeMenus();
}

helpDialog.addEventListener("close", () => {
  help.view = "home";
  help.arg = null;
  help.query = "";
  document.getElementById("help-root").replaceChildren();
  if (help.opener && help.opener.isConnected) help.opener.focus({ preventScroll: true });
  help.opener = null;
});
closeOnBackdrop(helpDialog);

function helpRow(icon, label, go, tag) {
  const row = el("button", "hub-help-row");
  row.type = "button";
  row.append(useIcon(icon), el("span", "grow", label));
  if (tag) row.appendChild(el("span", "pill info", tag));
  row.appendChild(useIcon("chevron-right"));
  row.addEventListener("click", go);
  return row;
}

function helpSection(title, ...nodes) {
  const box = el("section", "hub-help-sec");
  box.appendChild(el("h3", "hub-help-h", title));
  box.append(...nodes);
  return box;
}

function helpSearchResults(query) {
  const words = query.toLowerCase();
  const out = el("div", "stack");
  const articles = HELP_ARTICLES.filter((a) => (a.title + " " + a.steps.join(" ")).toLowerCase().includes(words));
  const terms = HELP_GLOSSARY.filter(([t, d]) => (t + " " + d).toLowerCase().includes(words));
  const keys = HELP_SHORTCUTS.filter(([k, d]) => (k + " " + d).toLowerCase().includes(words));
  if (!articles.length && !terms.length && !keys.length) { out.appendChild(el("p", "ck-muted", "No help matches “" + query + "”.")); return out; }
  if (articles.length) out.appendChild(helpSection("Guides", ...articles.map((a) => helpRow("help", a.title, () => openHelp("article", a.id)))));
  if (terms.length) out.appendChild(helpSection("Glossary", ...terms.map(([t, d]) => { const p = el("p", "hub-help-term"); p.append(el("b", "", t + " "), d); return p; })));
  if (keys.length) out.appendChild(helpSection("Shortcuts", ...keys.map(([k, d]) => { const p = el("p", "hub-help-term"); p.append(el("kbd", "hub-kbd", k), " " + d); return p; })));
  return out;
}

function helpHome(body) {
  const search = el("input", "input");
  search.type = "search";
  search.placeholder = "Search help: enrol a stick, firewall, pause…";
  search.setAttribute("aria-label", "Search help");
  search.value = help.query;
  search.id = "help-search";
  const results = el("div", "stack");
  const sync = () => { results.replaceChildren(); help.query = search.value.trim(); if (help.query) results.appendChild(helpSearchResults(help.query)); home.hidden = !!help.query; };
  search.addEventListener("input", sync);
  const box = el("div", "ck-toolbar-search hub-help-search");
  box.append(useIcon("search"), search);
  const home = el("div", "stack");
  if (isAdmin()) {
    const { count, next } = helpSteps();
    const card = el("section", "ck-panel hub-help-start");
    const text = el("div", "grow");
    text.append(el("b", "", "Get started"), el("span", "hub-sub", "Set up your first contest in four short steps."));
    const bar = el("span", "hub-room-bar");
    const fill = el("i");
    fill.style.width = (count * 25) + "%";
    bar.appendChild(fill);
    const progress = el("div", "stack hub-help-progress");
    progress.append(bar, el("span", "hub-sub", count + " of 4 done"));
    const go = kitButton(next ? "Continue: " + next : "Open the guide", "btn pri", () => openHelp("guide"));
    card.append(useIcon("circle-check"), text, progress, go);
    home.appendChild(card);
  }
  const run = el("section", "ck-panel hub-help-run");
  const title = el("h3", "hub-help-h", "Run a contest");
  const cols = el("div", "hub-help-cols");
  for (const [when, items] of HELP_CHECKLIST) {
    const col = el("div", "stack");
    col.appendChild(el("h4", "hub-help-h", when));
    for (const item of items) { const line = el("p", "hub-help-check"); line.append(useIcon("check"), item); col.appendChild(line); }
    cols.appendChild(col);
  }
  run.append(title, cols);
  home.appendChild(run);
  const how = HELP_ARTICLES.filter((a) => a.group === "how");
  home.appendChild(helpSection("How do I…", el("div", "hub-help-grid", ""))).querySelector(".hub-help-grid").append(...how.map((a) => helpRow("help", a.title, () => openHelp("article", a.id))));
  const ref = el("div", "hub-help-cols");
  const keys = el("div", "stack");
  keys.id = "help-shortcuts";
  keys.appendChild(el("h4", "hub-help-h hub-help-ref", "Shortcuts"));
  for (const [k, d] of HELP_SHORTCUTS) { const p = el("p", "hub-help-term"); p.append(el("kbd", "hub-kbd", k), " " + d); keys.appendChild(p); }
  const gloss = el("div", "stack");
  gloss.id = "help-glossary";
  gloss.appendChild(el("h4", "hub-help-h hub-help-ref", "Glossary"));
  for (const [t, d] of HELP_GLOSSARY) { const p = el("p", "hub-help-term"); p.append(el("b", "", t + " "), d); gloss.appendChild(p); }
  const news = el("div", "stack");
  news.id = "help-news";
  news.appendChild(el("h4", "hub-help-h hub-help-ref", "What's new"));
  for (const [v, d] of HELP_NEWS) { const p = el("p", "hub-help-term"); p.append(el("b", "", d), el("span", "hub-sub", v)); news.appendChild(p); }
  news.appendChild(el("span", "ck-hint", "From the Hub's release notes."));
  ref.append(keys, gloss, news);
  home.appendChild(helpSection("Reference", ref));
  body.append(box, results, home);
  sync();
  return search;
}

function helpArticle(body) {
  const article = HELP_ARTICLES.find((a) => a.id === help.arg);
  if (!article) { help.view = "home"; return helpHome(body); }
  const list = el("ol", "hub-steps");
  article.steps.forEach((step, i) => { const li = el("li"); li.append(el("span", "hub-num", String(i + 1)), el("span", "", step)); list.appendChild(li); });
  body.append(list);
  return null;
}

// The setup guide is the Setup page's four steps, drawn by drawSetup into this box (the page redraw keeps it current).
function helpGuide(body) {
  const box = el("div", "ck-stack");
  box.id = "setup";
  const status = el("p", "ck-sr");
  status.id = "setup-status";
  status.setAttribute("role", "status");
  body.append(box, status);
  return null;
}

function drawHelp() {
  const root = document.getElementById("help-root");
  const titles = { home: "Help & guides", guide: "Setup guide" };
  const article = help.view === "article" ? HELP_ARTICLES.find((a) => a.id === help.arg) : null;
  const head = el("div", "kit-head");
  const text = el("div", "kit-title");
  const line = el("div", "row");
  if (help.view !== "home") {
    const back = iconButton("Back to Help and guides", "i-chevron-left");
    back.addEventListener("click", () => openHelp("home"));
    line.appendChild(back);
  }
  line.appendChild(el("h2", "ck-h2", article ? article.title : titles[help.view] || "Help & guides"));
  text.appendChild(line);
  if (help.view !== "home") text.appendChild(el("span", "hub-sub", "Help & guides" + (article ? " · How do I…" : "")));
  const x = iconButton("Close", "i-x");
  x.addEventListener("click", () => helpDialog.close());
  head.append(text, x);
  const body = el("div", "ck-dialog-body ck-stack hub-help-body" + (help.fade && slowMotion() ? " swap-in" : ""));
  help.fade = false;
  body.addEventListener("animationend", () => body.classList.remove("swap-in"), { once: true });
  const focus = help.view === "article" ? helpArticle(body) : help.view === "guide" ? helpGuide(body) : helpHome(body);
  const foot = el("div", "ck-dialog-foot hub-help-foot");
  const mail = el("a", "", SUPPORT);
  mail.href = "mailto:" + SUPPORT;
  const still = el("span", "ck-muted hub-help-still");
  still.append("Still stuck? ", el("b", "", ""));
  still.lastChild.appendChild(mail);
  foot.append(still, kitButton("Done", "btn pri", () => helpDialog.close()));
  root.replaceChildren(head, body, foot);
  helpDialog.style.setProperty("--ck-dialog-w", KIT_WIDTH.large + "px");
  if (help.view === "guide") drawSetup();
  (focus || x).focus();
}

// The sidebar menu: search, the setup progress, the main sections and the support address.
function drawHelpMenu() {
  const menu = document.getElementById("help-menu");
  menu.replaceChildren();
  const search = el("input", "input");
  search.type = "search";
  search.placeholder = "Search help";
  search.setAttribute("aria-label", "Search help");
  search.addEventListener("keydown", (event) => { if (event.key === "Enter" && search.value.trim()) { help.query = search.value.trim(); openHelp("home"); } });
  menu.appendChild(search);
  const item = (icon, label, go, tag, id) => {
    const button = el("button", "ck-menu-item hub-help-item");
    button.type = "button";
    button.setAttribute("role", "menuitem");
    button.append(useIcon(icon), el("span", "grow", label));
    if (tag) button.appendChild(tag);
    button.addEventListener("click", go);
    return button;
  };
  const scrollTo = (id) => () => { openHelp("home"); document.getElementById(id)?.scrollIntoView({ block: "start" }); };
  if (isAdmin()) menu.appendChild(item("circle-check", "Get started", () => openHelp("guide"), el("span", "pill info", helpSteps().count + " of 4")));
  menu.append(item("info", "How Contest Keeper works", () => openHelp("article", "how")), item("calendar", "Run a contest", () => openHelp("home")), item("help", "How do I…", () => openHelp("home")));
  menu.appendChild(el("hr", "hub-menu-rule"));
  menu.append(item("keyboard", "Keyboard shortcuts", scrollTo("help-shortcuts"), el("kbd", "hub-kbd", "/")), item("book", "Glossary", scrollTo("help-glossary")), item("sparkle", "What's new", scrollTo("help-news")));
  menu.appendChild(el("hr", "hub-menu-rule"));
  const mail = el("a", "ck-menu-item hub-help-item");
  mail.href = "mailto:" + SUPPORT;
  mail.setAttribute("role", "menuitem");
  const mailText = el("span", "hub-help-stack");
  mailText.append(el("span", "", "Contact support"), el("span", "ck-hint", SUPPORT));
  mail.append(useIcon("mail"), mailText);
  menu.appendChild(mail);
}

function toggleMenu(button, menu) {
  const open = menu.hidden;
  closeMenus();
  menu.hidden = !open;
  button.setAttribute("aria-expanded", String(open));
}
document.getElementById("help-btn").addEventListener("click", () => { drawHelpMenu(); toggleMenu(document.getElementById("help-btn"), document.getElementById("help-menu")); });
document.getElementById("acct-btn").addEventListener("click", () => {
  const who = (document.getElementById("who-name").textContent || "").split(" · ");
  document.getElementById("acct-name").textContent = who[0];
  document.getElementById("acct-email").textContent = who[1] || "";
  document.getElementById("acct-org").textContent = document.getElementById("org-name").textContent;
  toggleMenu(document.getElementById("acct-btn"), document.getElementById("acct-menu"));
});
document.getElementById("acct-appearance").addEventListener("click", () => { closeMenus(); document.querySelector("#settings-host .set-btn").click(); });
document.getElementById("acct-totp").addEventListener("click", async () => {
  closeMenus();
  const failed = (r) => notice((r.data && r.data.error) || "The Hub refused (" + r.status + ").", false);
  try {
    const me = await call("GET", "/api/v1/me");
    if (me.data && me.data.totp) {
      const typed = await askFields({ title: "Turn off two-factor sign-in", intro: "Enter a code from your authenticator app to turn it off.", ok: "Turn off",
        fields: [{ label: "Code from your authenticator app", inputMode: "numeric", autocomplete: "one-time-code", maxLength: 6 }] });
      if (!typed) return;
      const r = await call("POST", "/api/v1/totp/disable", { code: typed[0].trim() });
      if (r.ok) { notice("Two-factor sign-in is off. Please log in again.", true); await refresh(); } else failed(r);
      return;
    }
    const begun = await call("POST", "/api/v1/totp/begin");
    if (!begun.ok) { failed(begun); return; }
    const key = el("code", "setup-code ck-mono", begun.data.secret);
    const copy = el("button", "btn sm", "");
    copy.type = "button";
    copy.append(useIcon("copy"), "Copy");
    copy.setAttribute("aria-label", "Copy the key");
    copy.addEventListener("click", () => { void navigator.clipboard?.writeText(begun.data.secret); });
    const keyRow = el("div", "hub-totp-row");
    keyRow.append(key, copy);
    const typed = await askFields({ title: "Turn on two-factor sign-in", ok: "Turn on",
      intro: "Add this key to your authenticator app (time based, 6 digits), then enter the code it shows. Turning this on logs you out everywhere.",
      extra: [keyRow],
      fields: [{ label: "Your password", type: "password", autocomplete: "current-password" }, { label: "Code from your authenticator app", inputMode: "numeric", autocomplete: "one-time-code", maxLength: 6 }] });
    if (!typed) return;
    const r = await call("POST", "/api/v1/totp/enable", { password: typed[0], pending: begun.data.pending, code: typed[1].trim() });
    if (r.ok) { notice("Two-factor sign-in is on. Please log in again.", true); await refresh(); } else failed(r);
  } catch (error) { notice("Could not reach the Hub. Please try again.", false); }
});
document.getElementById("acct-logout").addEventListener("click", () => { closeMenus(); document.getElementById("logout").click(); });

// Narrow screens: the navigation slides over the page.
const shell = document.getElementById("frame");
const navScrim = document.getElementById("nav-scrim");
function setNavOpen(open, animate = true) {
  if (animate) shell.dataset.railAnim = "true";
  else delete shell.dataset.railAnim;
  shell.dataset.railOpen = String(open);
  navScrim.hidden = !open;
  document.getElementById("nav-open").setAttribute("aria-expanded", String(open));
}
document.getElementById("nav-open").addEventListener("click", () => setNavOpen(true));
document.getElementById("nav-close").addEventListener("click", () => setNavOpen(false));
navScrim.addEventListener("click", () => setNavOpen(false));
document.addEventListener("keydown", (event) => { if (event.key === "Escape") setNavOpen(false); });
document.getElementById("side").addEventListener("click", (event) => { if (event.target.closest("a[href], #rail-toggle")) setNavOpen(false); });
const desktopRailMq = matchMedia("(min-width: 600px)");
desktopRailMq.addEventListener("change", () => setNavOpen(false, false));

// Pages of the table, the row height, and the two actions of the page header.
document.getElementById("page-prev").addEventListener("click", () => { pageNo = Math.max(0, pageNo - 1); render(); });
document.getElementById("page-next").addEventListener("click", () => { pageNo += 1; render(); });
document.getElementById("density").addEventListener("click", (event) => {
  const compact = event.currentTarget.getAttribute("aria-pressed") !== "true";
  event.currentTarget.setAttribute("aria-pressed", String(compact));
  document.getElementById("sticks-table").dataset.density = compact ? "compact" : "comfortable";
});
document.getElementById("act-refresh").addEventListener("click", () => refresh());
function csvCell(value) {
  const text = String(value ?? "");
  // Spreadsheet apps can discard leading whitespace before interpreting a formula.
  const prefix = /^[\t\r\n]|^\s*[=+\-@%|＝＋－＠]/u.test(text) ? "'" : "";
  return '"' + prefix + text.replace(/"/g, '""') + '"';
}

function saveCsv(lines, filename) {
  const url = URL.createObjectURL(new Blob([lines.join("\r\n")], { type: "text/csv;charset=utf-8" }));
  const anchor = document.createElement("a");
  anchor.href = url;
  anchor.download = filename;
  anchor.click();
  // Revoking at once cancels the download in some browsers.
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

document.getElementById("act-export").addEventListener("click", () => {
  const lines = [["Machine", "Stick", "Team", "Status", "Last seen (s)", "Submissions", "State"].join(",")];
  for (const stick of sticks.filter(matches)) {
    lines.push([stick.machine_number, stick.stick_id, teamName(stick), stick.online ? "online" : "offline", stick.last ? stick.last.seconds_ago : "", stick.submissions, stateOf(stick)].map(csvCell).join(","));
  }
  saveCsv(lines, "sticks.csv");
});

// The visitor's own system first: on a Mac the macOS button becomes the main one and moves to the front.
// An iPad in desktop mode also says "Mac", but has a touch screen.
if (/Mac/.test(navigator.userAgent) && !/iPhone|iPad|iPod/.test(navigator.userAgent) && navigator.maxTouchPoints < 2) {
  const mac = document.querySelector('a[href="/download/forge/macos"]');
  const win = document.querySelector('a[href="/download/forge"]');
  if (mac && win) {
    mac.classList.add("ck-btn--primary");
    win.classList.remove("ck-btn--primary");
    win.before(mac);
  }
}
