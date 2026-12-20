// node --test crates/ck-hub/tests/js: the bell and the Overview join the same trouble on several sticks into one line.
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import "./texts.mjs";

const app = readFileSync(new URL("../../src/page/app.js", import.meta.url), "utf8");
const source = app.match(/function groupAttention\(items\) \{[\s\S]*?\n\}\n/);
assert.ok(source, "groupAttention is in app.js");
const sticksOf = app.match(/const sticksOf = [^\n]*;\n/);
assert.ok(sticksOf, "sticksOf is in app.js");
const groupAttention = new Function(sticksOf[0] + source[0] + "return groupAttention;")();

const item = (kind, who, what, at, group) => ({ kind, key: kind + ":" + who, who, what, at, group, title: who + " " + what, detail: "advice", label: "Open stick", run() {} });

test("sticks with the same trouble become one line, in the place of the first", () => {
  const rows = groupAttention([
    item("blocked", "A", "the firewall flagged x", 5),
    item("warning", "B", "Recorder stopped", 3, "warning:Recorder stopped"),
    item("warning", "C", "Recorder stopped", 9, "warning:Recorder stopped"),
    item("offline", "D", "stopped reporting", 1, "offline"),
  ]);
  assert.deepEqual(rows.map((r) => [r.who, r.what]), [["A", "the firewall flagged x"], ["2 sticks", "Recorder stopped"], ["D", "stopped reporting"]]);
  assert.equal(rows[1].at, 9);
  assert.deepEqual(rows[1].items.map((i) => i.who), ["B", "C"]);
});

test("one stick keeps its own name, action and advice; a group has its own action", () => {
  const [single] = groupAttention([item("offline", "D", "stopped reporting", 1, "offline")]);
  assert.equal(single.label, "Open stick");
  assert.equal(single.detail, "advice");
  const [many] = groupAttention([item("offline", "D", "x", 1, "offline"), item("offline", "E", "x", 2, "offline")]);
  assert.equal(many.label, "Show sticks");
  assert.equal(many.title, "2 sticks x");
});

test("an alert without a group is never merged, even with the same words", () => {
  assert.equal(groupAttention([item("blocked", "A", "same", 1), item("blocked", "B", "same", 2)]).length, 2);
});
