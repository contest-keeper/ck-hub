// node --test crates/ck-hub/tests/js: the refresh redraws only changed data and waits while the person is busy.
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

const app = readFileSync(new URL("../../src/page/app.js", import.meta.url), "utf8");
const pick = (name) => { const m = app.match(new RegExp("function " + name + "\\([\\s\\S]*?\\n\\}\\n")); assert.ok(m, name + " is in app.js"); return m[0]; };
const { changed, uiPaused } = new Function(pick("changed") + pick("uiPaused") + "return { changed, uiPaused };")();

test("the same data draws once", () => {
  const holder = {};
  assert.equal(changed(holder, "a"), true);
  assert.equal(changed(holder, "a"), false);
  assert.equal(changed(holder, "b"), true);
});

test("the refresh waits for a hidden tab, a dialog, a menu, a selection or typing, and not otherwise", () => {
  const idle = { hidden: false, dialog: false, dropdown: false, selecting: false, editing: false, typedAt: 0 };
  assert.equal(uiPaused(idle), false);
  for (const busy of ["hidden", "dialog", "dropdown", "selecting", "editing"]) assert.equal(uiPaused({ ...idle, [busy]: true }), true, busy);
  assert.equal(uiPaused({ ...idle, typedAt: Date.now() - 1000 }), true);
  assert.equal(uiPaused({ ...idle, typedAt: Date.now() - 60000 }), false);
});

// A small DOM, just what keepUi reads: the redraw below throws every node away and builds new ones, as the page does.
class Node {
  constructor(tag, attrs = {}) {
    Object.assign(this, { tagName: tag.toUpperCase(), attrs, children: [], parentElement: null, dataset: {}, id: attrs.id || "",
      scrollTop: 0, scrollLeft: 0, scrollHeight: 1000, clientHeight: 100, value: "", checked: false, open: false, type: attrs.type });
    for (const [k, v] of Object.entries(attrs)) if (k.startsWith("data-")) this.dataset[k.slice(5).replace(/-(\w)/g, (_, c) => c.toUpperCase())] = v;
  }
  append(...nodes) { for (const n of nodes) { n.parentElement = this; this.children.push(n); } return this; }
  replaceChildren(...nodes) { this.children = []; return this.append(...nodes); }
  getAttribute(name) { return name.startsWith("data-") ? this.dataset[name.slice(5)] ?? null : this.attrs[name] ?? null; }
  scrollTo(left, top) { this.scrollLeft = left; this.scrollTop = Math.min(top, this.scrollHeight - this.clientHeight); }
  focus() { doc.activeElement = this; }
  setSelectionRange(a, b) { this.selectionStart = a; this.selectionEnd = b; }
  matches(sel) {
    const [, tag, id, rest] = sel.match(/^([a-z]*)(?:#([\w-]+))?((?:\[[^\]]+\])*)$/) || [];
    if (tag === undefined || (tag && this.tagName !== tag.toUpperCase()) || (id && this.id !== id)) return false;
    return [...rest.matchAll(/\[([\w-]+)(?:=("[^"]*"))?\]/g)].every(([, name, value]) => {
      const have = name === "id" ? this.id || null : this.getAttribute(name.startsWith("data-") ? name.replace(/-(\w)/g, (_, c, at) => (at < 5 ? "-" + c : c.toUpperCase())) : name);
      return value === undefined ? have !== null && have !== undefined : have === JSON.parse(value);
    });
  }
  closest(sel) { for (let n = this; n; n = n.parentElement) if (sel === "dialog:not([open])" ? n.tagName === "DIALOG" && !n.open : n.matches(sel)) return n; return null; }
  all() { return this.children.flatMap((c) => [c, ...c.all()]); }
  querySelectorAll(sel) { return sel === "body *" ? doc.body.all() : sel.includes(":not(") ? [] : this.all().filter((n) => n.matches(sel)); }
  querySelector(sel) { return this.querySelectorAll(sel)[0] || null; }
}
const doc = { body: new Node("body"), activeElement: null };
doc.querySelectorAll = (sel) => doc.body.querySelectorAll(sel);
doc.querySelector = (sel) => doc.body.querySelector(sel);
const win = { x: 0, y: 0 };
const ui = { flags: new Set() };
const { keepUi } = new Function("document", "CSS", "win", "ui",
  "let scrollX = 0, scrollY = 0; const scrollTo = (x, y) => { win.x = x; win.y = y; };"
  + ["uiKey", "uiFind", "uiSnapshot", "uiRestore", "keepUi"].map(pick).join("") + "return { keepUi };")(doc, { escape: (s) => s }, win, ui);

// The page as a draw builds it from the data: a scrolled main, a row with a field, a note, a fold and a log.
function draw(server) {
  const main = new Node("main", { id: "main" });
  const row = new Node("div", { "data-key": "row:7" }).append(new Node("input", { type: "text" }), new Node("input", { type: "checkbox" }));
  row.children[0].value = server;
  const note = new Node("textarea", { "data-key": "note" });
  note.value = server;
  const fold = new Node("details").append(new Node("summary"));
  const log = new Node("div", { role: "log", "data-scroll": "thread" });
  main.append(row, note, fold, log);
  doc.body.replaceChildren(main);
}

test("a redraw keeps the scroll, the focus and caret, what was typed, the ticks and the open folds", () => {
  draw("from the hub");
  const [main] = doc.body.children;
  const [row, note, fold, log] = main.children;
  main.scrollTop = 420;
  row.children[0].value = "typed"; row.children[0].dataset.edited = "1";
  row.children[1].checked = true; row.children[1].dataset.edited = "1";
  fold.open = true; fold.dataset.opened = "1";
  log.scrollTop = 900; // read to the end
  note.focus(); note.selectionStart = 2; note.selectionEnd = 5;
  keepUi(() => draw("newer from the hub"));
  const [main2] = doc.body.children;
  const [row2, note2, fold2, log2] = main2.children;
  assert.notEqual(main2, main, "the draw built new nodes");
  assert.equal(main2.scrollTop, 420);
  assert.equal(row2.children[0].value, "typed", "an edited field is not overwritten by the server");
  assert.equal(row2.children[1].checked, true);
  assert.equal(note2.value, "newer from the hub", "a field nobody edited shows the new value");
  assert.equal(fold2.open, true);
  assert.equal(log2.scrollTop, 900, "a log read to the end follows it");
  assert.equal(doc.activeElement, note2);
  assert.deepEqual([note2.selectionStart, note2.selectionEnd], [2, 5]);
});

test("a draft the page keeps in its own state is emptied by Send, not put back", () => {
  draw("");
  const field = () => doc.body.children[0].children[0].children[0];
  field().value = "half a message"; field().dataset.edited = "1";
  keepUi(() => draw("half a message")); // the draw while sending shows the state's draft
  keepUi(() => draw("")); // sent: the state is empty
  assert.equal(field().value, "");
});

test("a fold with a data-key opens again when it is drawn away and back", () => {
  const fold = new Node("details", { "data-key": "earlier:cf" });
  ui.flags.add("open:earlier:cf");
  keepUi(() => doc.body.replaceChildren(new Node("main")));
  keepUi(() => doc.body.replaceChildren(fold));
  assert.equal(fold.open, true);
});

test("a box that stays in the page and is drawn from state is not ticked again after Clear selection", () => {
  assert.ok(/all\.checked = [^\n]*\n\s*delete all\.dataset\.edited;/.test(app), "drawBulk gives up the tick it draws");
  const all = new Node("input", { type: "checkbox", id: "pick-all" });
  doc.body.replaceChildren(all);
  all.checked = true; all.dataset.edited = "1"; // Select all
  keepUi(() => { all.checked = false; delete all.dataset.edited; }); // Clear selection: drawBulk, same node
  assert.equal(all.checked, false);
});

test("the refresh redraws when the first activity answer is empty, and the bell and Overview folds have their own keys", () => {
  assert.match(app, /siteLists, activity, activityLoaded, Math\.floor/);
  assert.match(app, /attentionRow\(row, read, "bell:"\)\), BELL_ROWS/);
  assert.match(app, /"attn-extra:" \+ where \+ row\.key/);
});
