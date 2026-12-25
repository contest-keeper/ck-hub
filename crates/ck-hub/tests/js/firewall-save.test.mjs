// node --test crates/ck-hub/tests/js: what the firewall editor says after a save.
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

const app = readFileSync(new URL("../../src/page/app.js", import.meta.url), "utf8");
const source = app.match(/async function saveWall\([\s\S]*?\n\}\n/);
assert.ok(source, "saveWall is in app.js");

// saveWall with an open editor; `answer` is the Hub's, `typed` what the admin adds while it is on its way.
async function save(answer, typed) {
  const editor = { text: "a.example", error: null };
  const editors = new Map([["k", editor]]);
  const saveWall = new Function(
    "editors",
    "call",
    `const org = "o", savingWalls = new Set();
     const t = (key) => key, notice = () => {}, sitesUrl = () => "", refresh = async () => {};
     const siteLines = (text) => text.split("\\n");
     ${source[0]}
     return saveWall;`,
  )(editors, async () => { editor.text += typed; return answer; });
  await saveWall("o", "k", "lock", { set: ["a.example"] });
  return { editor, open: editors.has("k") };
}

test("a save that worked is not called refused when more was typed meanwhile", async () => {
  const { editor, open } = await save({ ok: true, status: 200 }, "\nb.example");
  assert.equal(open, true);
  assert.equal(editor.error, null);
  assert.deepEqual(editor.list, ["a.example"]);
});

test("a refused save says why", async () => {
  const { editor } = await save({ ok: false, status: 400, data: { error: "bad site" } }, "");
  assert.equal(editor.error, "bad site");
});
