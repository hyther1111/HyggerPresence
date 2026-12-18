import test from "node:test";
import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import { components, preferences, startup, pendingUpdates } from "../src/lib/updates.ts";

test("startup and automatic installation are independent for each component", () => {
  const config = { auto_check: false, skip_version: "v2", updates: {} };
  for (const key of components) {
    assert.deepEqual(preferences(config, key), {
      check_on_startup: key !== "app", auto_update: false, skipped_version: key === "app" ? "v2" : "",
    });
    config.updates[key] = { check_on_startup: false };
    assert.equal(startup(preferences(config, key)), false);
    config.updates[key].auto_update = true;
    assert.equal(startup(preferences(config, key)), true);
    for (const other of components.filter(k => k !== key)) assert.equal(preferences(config, other).auto_update, false);
    delete config.updates[key];
  }
});

test("dismiss and clear only affect the offered version and component", () => {
  const offers = Object.fromEntries(components.map(key => [key, { current: "1", latest: "v2" }]));
  const config = { updates: {} };
  for (const key of components) {
    assert.deepEqual(pendingUpdates(config, offers), components);
    config.updates[key] = { skipped_version: "2.0" };
    assert.deepEqual(pendingUpdates(config, offers), components.filter(other => other !== key));
    offers[key].latest = "3";
    assert.deepEqual(pendingUpdates(config, offers), components);
    offers[key].latest = "v2";
    config.updates[key].skipped_version = "";
    assert.deepEqual(pendingUpdates(config, offers), components);
  }
  offers.app.outcome = "scheduled";
  offers.lunahook.outcome = "installed";
  offers.wordcount.current = "";
  assert.deepEqual(pendingUpdates(config, offers), []);
});

test("all embedded locales have identical keys and ordered format arguments", () => {
  const dir = new URL("../src-tauri/resources/locales/", import.meta.url);
  const read = file => JSON.parse(readFileSync(new URL(file, dir), "utf8").replace(/^\uFEFF/, ""));
  const base = read("en.json");
  const files = readdirSync(dir).filter(f => f.endsWith(".json"));
  const rust = readFileSync(new URL("../src-tauri/src/i18n.rs", import.meta.url), "utf8");
  const supported = [...rust.split("const EMBEDDED_EN_JSON")[0].matchAll(/\("([a-z]{2}(?:_[A-Z]{2})?)",/g)];
  assert.deepEqual(files.sort(), supported.map(m => m[1] + ".json").sort());
  const placeholders = s => s.match(/%(?:\.\d+)?[sdf%]|\{\w+\}/g) ?? [];
  for (const file of files) {
    const locale = read(file);
    assert.deepEqual(Object.keys(locale).sort(), Object.keys(base).sort(), file);
    for (const [key, value] of Object.entries(locale)) {
      assert.ok(typeof value === "string" && value.trim(), file + " " + key);
      assert.deepEqual(placeholders(value), placeholders(key), file + " " + key);
    }
  }
});
