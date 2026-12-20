// node --test crates/ck-hub/tests/js: deleting the stick whose panel is open closes the panel and refreshes.
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

const app = readFileSync(new URL("../../src/page/app.js", import.meta.url), "utf8");
const source = app.match(/async function changeStick\([\s\S]*?\n\}\n/);
assert.ok(source, "changeStick is in app.js");

// changeStick with the page's state and helpers replaced by records of what it did.
function load(selected) {
  const seen = { closed: 0, refreshed: 0, notices: [] };
  const make = new Function(
    "state",
    "seen",
    `let selected = state.selected;
     const org = "o", confirmingDelete = new Set();
     const call = async () => ({ ok: true });
     const closeDetail = () => { seen.closed += 1; };
     const notice = (text, ok) => { seen.notices.push([text, ok]); };
     const refresh = async () => { seen.refreshed += 1; };
     ${source[0]}
     return { changeStick, selected: () => selected };`,
  );
  return { ...make({ selected }, seen), seen };
}

test("deleting the open stick closes its panel, says so and refreshes", async () => {
  const page = load("s1");
  await page.changeStick({ stick_id: "s1" }, "DELETE", "", null, "Deleted.");
  assert.equal(page.selected(), null);
  assert.equal(page.seen.closed, 1);
  assert.deepEqual(page.seen.notices, [["Deleted.", true]]);
  assert.equal(page.seen.refreshed, 1);
});

test("deleting another stick leaves the open panel alone", async () => {
  const page = load("s2");
  await page.changeStick({ stick_id: "s1" }, "DELETE", "", null, "Deleted.");
  assert.equal(page.selected(), "s2");
  assert.equal(page.seen.closed, 0);
  assert.equal(page.seen.refreshed, 1);
});
