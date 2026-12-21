// Visual Search on the search page: which request each mode sends, what
// the page says about Visual Search, and the Immich settings it saves.

import { test } from "node:test";
import assert from "node:assert/strict";

import { immichUpdate, rebuildLabel, searchMessage, visualStatusText } from "../core/visual.js";

test("text mode sends Text Search with the query", () => {
  assert.deepEqual(searchMessage("text", "invoice", { sender: "bank" }, 20, 10), {
    type: "text_search", query: "invoice", filters: { sender: "bank" }, offset: 20, limit: 10,
  });
});

test("visual mode sends Visual Search with the query as the description", () => {
  assert.deepEqual(searchMessage("visual", "receipt on wooden table", {}, 0, 20), {
    type: "visual_search", description: "receipt on wooden table", filters: {}, offset: 0, limit: 20,
  });
});

test("Visual Search switched off says so and how to switch it on", () => {
  const { text, usable } = visualStatusText({ state: "disabled", model: "ViT-B-32__openai", embedded: 0, images: 3 });
  assert.equal(usable, false);
  assert.match(text, /off/);
});

test("available Visual Search counts the images it can search", () => {
  const { text, usable } = visualStatusText({ state: "available", model: "ViT-B-32__openai", embedded: 12, images: 14 });
  assert.equal(usable, true);
  assert.equal(text, "Visual Search ready: 12 of 14 images embedded with ViT-B-32__openai");
});

test("unavailable Visual Search gives Immich's error", () => {
  const { text, usable } = visualStatusText({
    state: "unavailable", model: "m", embedded: 0, images: 1, error: "cannot reach Immich ML: connection refused",
  });
  assert.equal(usable, false);
  assert.equal(text, "Visual Search unavailable: cannot reach Immich ML: connection refused");
});

test("during a rebuild Visual Search stays usable and shows rebuilding N/M", () => {
  const { text, usable } = visualStatusText({
    state: "available", model: "ViT-B-32__openai", embedded: 3, images: 14, rebuild: { done: 3, total: 14, queued: 2 },
  });
  assert.equal(usable, true);
  assert.equal(text, "Visual Search ready: rebuilding 3/14 images with ViT-B-32__openai");
});

test("a rebuild waiting for Immich says so", () => {
  const { text } = visualStatusText({
    state: "unavailable", model: "m", embedded: 3, images: 14, error: "connection refused", rebuild: { done: 3, total: 14, queued: 0 },
  });
  assert.equal(text, "Visual Search unavailable: connection refused (rebuilding 3/14 waits for Immich)");
});

test("rebuild progress is a short label, empty when there is no rebuild", () => {
  assert.equal(rebuildLabel({ state: "available", rebuild: { done: 3, total: 14, queued: 0 } }), "rebuilding 3/14");
  assert.equal(rebuildLabel({ state: "available", embedded: 14, images: 14 }), "");
  assert.equal(rebuildLabel(undefined), "");
});

test("a Status from an older daemon has no Visual Search", () => {
  assert.equal(visualStatusText(undefined).usable, false);
});

test("Immich settings are saved trimmed", () => {
  assert.deepEqual(immichUpdate({ enabled: true, endpoint: " http://127.0.0.1:3003 ", model: " ViT-B-32__openai\n" }), {
    enabled: true, endpoint: "http://127.0.0.1:3003", model: "ViT-B-32__openai",
  });
});
