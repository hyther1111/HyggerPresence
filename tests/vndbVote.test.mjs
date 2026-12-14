import test from "node:test";
import assert from "node:assert/strict";
import { formatVote, parseVote } from "../src/lib/vndbVote.ts";

test("VNDB display and API units round-trip without losing tenths", () => {
  for (const [api, text] of [[25, "2.5"], [100, "10"], [10, "1"], [null, ""], [78, "7.8"]]) {
    assert.equal(formatVote(api), text);
    assert.equal(parseVote(text), api);
  }
  for (let i = 10; i <= 100; i++) assert.equal(parseVote(formatVote(i)), i);
  assert.equal(parseVote("10.0"), 100);
  assert.equal(parseVote("1.0"), 10);
});

test("reject invalid input instead of rounding, clamping or clearing", () => {
  for (const bad of ["0", "0.9", "10.1", "11", "2.55", "2.", "-1", "1e1", "x"]) {
    assert.equal(parseVote(bad), undefined);
  }
});
