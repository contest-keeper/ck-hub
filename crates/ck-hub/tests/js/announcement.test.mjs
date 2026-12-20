// node --test crates/ck-hub/tests/js: the announcement dialog refuses what the Hub would refuse.
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import "./texts.mjs";

const app = readFileSync(new URL("../../src/page/app.js", import.meta.url), "utf8");
const source = app.match(/const ANNOUNCE_MAX = \d+;\nfunction announcementProblem\(text\) \{[\s\S]*?\n\}\n/);
assert.ok(source, "announcementProblem is in app.js");
const announcementProblem = new Function(source[0] + "return announcementProblem;")();

test("a plain announcement with lines passes", () => {
  assert.equal(announcementProblem("  Lunch is at 12.\nKeep coding.  "), "");
  assert.equal(announcementProblem("x".repeat(500)), "");
  // Counted in characters, as the Hub counts them, not UTF-16 units.
  assert.equal(announcementProblem("😀".repeat(500)), "");
});

test("empty, too long and hidden characters are refused", () => {
  assert.notEqual(announcementProblem(""), "");
  assert.notEqual(announcementProblem(" \n "), "");
  assert.match(announcementProblem("x".repeat(501)), /now 501/);
  // Only the overflow of the trimmed text counts.
  assert.equal(announcementProblem(" ".repeat(10) + "x".repeat(500)), "");
  for (const bad of ["a\tb", "a\rb", "a\u001bb", "a\u0085b", "a\u202eb", "a\u2066b"]) {
    assert.notEqual(announcementProblem(bad), "", JSON.stringify(bad));
  }
});
