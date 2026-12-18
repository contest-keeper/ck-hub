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
