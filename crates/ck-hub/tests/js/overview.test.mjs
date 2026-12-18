// node --test crates/ck-hub/tests/js: which contests the Overview shows.
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

const app = readFileSync(new URL("../../src/page/app.js", import.meta.url), "utf8");
const source = app.match(/function overviewPicks\(list, now, graceMs\) \{[\s\S]*?\n\}\n/);
assert.ok(source, "overviewPicks is in app.js");
const overviewPicks = new Function(source[0] + "return overviewPicks;")();

const H = 36e5, GRACE = 30 * 60 * 1000, NOW = 100 * H;
const c = (name, start, end) => ({ name, start: start === null ? NaN : NOW + start * H, end: end === null ? NaN : NOW + end * H });
const names = (r) => ({ live: r.live.map((x) => x.name), last: r.last && r.last.name, next: r.next && r.next.name });

test("the running contest and the next one; the rest is left out", () => {
  const r = overviewPicks([c("old", -50, -45), c("now", -1, 2), c("soon", 5, 8), c("later", 30, 33)], NOW, GRACE);
  assert.deepEqual(names(r), { live: ["now"], last: null, next: "soon" });
});

test("with none running, the most recent ended contest", () => {
  const r = overviewPicks([c("a", -50, -45), c("b", -20, -10), c("c", 9, 10)], NOW, GRACE);
  assert.deepEqual(names(r), { live: [], last: "b", next: "c" });
});

test("two live contests are both shown; the grace after the end keeps one live", () => {
  assert.deepEqual(names(overviewPicks([c("a", -3, 1), c("b", -2, 2)], NOW, GRACE)).live, ["a", "b"]);
  assert.deepEqual(names(overviewPicks([c("a", -3, -0.4)], NOW, GRACE)).live, ["a"]);
  assert.equal(names(overviewPicks([c("a", -3, -0.6)], NOW, GRACE)).last, "a");
});

test("a contest without times is left out", () => {
  const r = overviewPicks([c("none", null, null), c("half", -1, null)], NOW, GRACE);
  assert.deepEqual(names(r), { live: [], last: null, next: null });
});

test("the attention list shows as many rows as the window leaves room for, between 3 and 10", () => {
  const src = app.match(/const overviewRows = [^\n]*;/);
  assert.ok(src, "overviewRows is in app.js");
  const rows = (innerHeight) => new Function("innerHeight", src[0] + "return overviewRows();")(innerHeight);
  assert.deepEqual([400, 768, 1080, 3000].map(rows), [3, 4, 10, 10]);
});
