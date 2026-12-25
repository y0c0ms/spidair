import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { favoriteGroup, type CatalogRegistry } from "./catalog.ts";
import { loadFavorites, saveFavorites, withRecent } from "../../lib/favorites/favorites.mjs";

const dir = () => mkdtempSync(join(tmpdir(), "fav-"));

test("a missing favourites file means none; saved favourites load back, recent order kept", () => {
  const d = dir();
  assert.deepEqual([...loadFavorites(d).ids], []);
  saveFavorites(d, { ids: new Set(["a/x", "b/y"]), recent: ["b/y"] });
  const back = loadFavorites(d);
  assert.deepEqual([...back.ids].sort(), ["a/x", "b/y"]);
  assert.deepEqual(back.recent, ["b/y"]);
});

test("a favourites file that is not an object is reported and left as it was", () => {
  const d = dir();
  writeFileSync(join(d, "favorite-models.json"), "[1]");
  assert.throws(() => loadFavorites(d), /not a JSON object/);
  assert.equal(readFileSync(join(d, "favorite-models.json"), "utf8"), "[1]");
});

test("switching moves a model to the front of recent use, without duplicates", () => {
  const start = { ids: new Set(["a/x"]), recent: ["a/x", "b/y"] };
  assert.deepEqual(withRecent(start, "b/y").recent, ["b/y", "a/x"]);
  assert.deepEqual(withRecent(start, "c/z").recent, ["c/z", "a/x", "b/y"]);
});

const registry: CatalogRegistry = {
  getAll: () => [
    { provider: "p", id: "one", name: "One", reasoning: false, contextWindow: 1000, cost: { input: 1, output: 2 } },
    { provider: "p", id: "two", name: "Two", reasoning: false, contextWindow: 1000, cost: { input: 1, output: 2 } },
    { provider: "p", id: "three", name: "Three", reasoning: false, contextWindow: 1000, cost: { input: 1, output: 2 } },
    { provider: "q", id: "gone-from-gateway", name: "Gone", reasoning: false, contextWindow: 1000, cost: { input: 0, output: 0 } },
  ],
  getProviderDisplayName: (p) => p,
  getProviderAuthStatus: () => ({ configured: true }),
};

test("/switch lists only favourites the registry knows, most recently used first, then the rest by key", () => {
  const group = favoriteGroup(registry, undefined, {
    ids: new Set(["p/one", "p/three", "p/two", "q/missing"]),
    recent: ["p/two", "p/one"],
  });
  assert.deepEqual(group.rows.map((r) => r.label), ["two", "one", "three"]);
  assert.ok(group.rows.every((r) => r.favorite === true));
});

test("with no favourite in the registry the group is empty", () => {
  assert.equal(favoriteGroup(registry, undefined, { ids: new Set(["q/missing"]), recent: [] }).rows.length, 0);
});
