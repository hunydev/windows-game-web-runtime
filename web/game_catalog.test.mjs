import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";

import {
  GAME_CATALOG,
  defaultGameId,
  describeGameFormats,
  findGame,
  gameStatusLabel,
  selectableGames,
} from "./game_catalog.js";
import {
  LOCAL_RUNTIME_SLOTS,
  createLocalRuntimeSelection,
} from "./local_file_selection.js";

function fakeFile(name, size = 1) {
  return { name, size, arrayBuffer: async () => new Uint8Array(size).buffer };
}

test("every catalog entry is complete and uniquely identified", () => {
  assert.ok(selectableGames().length >= 1);
  assert.equal(new Set(GAME_CATALOG.map((game) => game.id)).size, GAME_CATALOG.length);
  for (const game of GAME_CATALOG) {
    assert.match(game.id, /^[a-z0-9-]+$/u);
    assert.ok(game.title.trim());
    assert.ok(game.platform.trim());
    assert.equal(typeof game.available, "boolean");
    assert.ok(gameStatusLabel(game));
    assert.ok(game.files.some((file) => file.required));
    assert.equal(new Set(game.files.map((file) => file.extension)).size, game.files.length);
    for (const file of game.files) {
      assert.match(file.extension, /^\.[a-z0-9]+$/u);
      assert.ok(file.role.trim());
    }
    assert.ok(Object.isFrozen(game) && Object.isFrozen(game.files));
  }
});

test("catalog titles are the ones in the compatibility list", async () => {
  const list = await readFile(new URL("../docs/COMPATIBILITY.md", import.meta.url), "utf8");
  for (const game of GAME_CATALOG) {
    assert.ok(list.includes(`| ${game.title} |`), `${game.id} is missing from docs/COMPATIBILITY.md`);
  }
});

test("selectable file sets match what the local reader loads", () => {
  for (const game of selectableGames()) {
    assert.deepEqual(
      game.files.map((file) => [file.extension, file.key, file.required]),
      LOCAL_RUNTIME_SLOTS.map((slot) => [slot.extension, slot.key, slot.required]),
    );
  }
});

test("preselects the remembered game, else the only selectable one", () => {
  const one = [{ id: "a", available: true }, { id: "soon", available: false }];
  assert.equal(defaultGameId(null, one), "a");
  assert.equal(defaultGameId("soon", one), "a");
  assert.equal(defaultGameId("gone", one), "a");

  const two = [{ id: "a", available: true }, { id: "b", available: true }];
  assert.equal(defaultGameId(null, two), null);
  assert.equal(defaultGameId("b", two), "b");
  assert.equal(defaultGameId("gone", two), null);
  assert.equal(defaultGameId(null, []), null);

  assert.equal(findGame("b", two).id, "b");
  assert.equal(findGame("missing", two), null);
});

test("labels status and formats for the game list", () => {
  assert.equal(gameStatusLabel({ available: true, status: "experimental" }), "실험적 지원");
  assert.equal(gameStatusLabel({ available: true, status: "supported" }), "지원");
  assert.equal(gameStatusLabel({ available: false, status: "supported" }), "준비 중");
  assert.deepEqual(
    describeGameFormats({
      files: [
        { extension: ".exe", required: true },
        { extension: ".dat", required: true },
        { extension: ".sf2", required: false },
      ],
    }),
    { required: ["EXE", "DAT"], optional: ["SF2"] },
  );
});

test("a selection follows the chosen game's file set", () => {
  const selection = createLocalRuntimeSelection([
    { extension: ".exe", key: "executable", required: true },
    { extension: ".dat", key: "data", required: true },
  ]);
  const added = selection.add([fakeFile("a.exe"), fakeFile("b.fld"), fakeFile("c.dat")]);
  assert.deepEqual(added, { accepted: [".exe", ".dat"], replaced: [], ignored: 1 });
  assert.equal(selection.snapshot().complete, true);
  assert.deepEqual(selection.snapshot().slots.map((slot) => slot.extension), [".exe", ".dat"]);
});
