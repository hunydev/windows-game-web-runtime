import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";

import {
  collectLocalRuntimeFiles,
  createLocalRuntimeSelection,
  isSupportedLocalRuntimeFileName,
  readLocalRuntimeFiles,
} from "./local_file_selection.js";

test("exposes separate file and recursive folder pickers", async () => {
  const html = await readFile(new URL("./index.html", import.meta.url), "utf8");

  assert.match(html, /id="runtime-files-input"[\s\S]*?\bmultiple\b/u);
  assert.match(
    html,
    /id="runtime-folder-input"[\s\S]*?\bwebkitdirectory\b[\s\S]*?\bmultiple\b/u,
  );
  assert.match(html, /data-pick="runtime-files-input"[^>]*>파일 선택<\/button>/u);
  assert.match(html, /data-pick="runtime-folder-input"[^>]*>폴더 선택<\/button>/u);
});

test("asks for the game before the files and leaves the slots to the catalog", async () => {
  const html = await readFile(new URL("./index.html", import.meta.url), "utf8");

  // Slot rows come from the chosen game's file set, not from the markup.
  assert.match(html, /<ul id="runtime-slot-list"[^>]*><\/ul>/u);
  assert.doesNotMatch(html, /data-slot="/u);
  assert.ok(html.indexOf('id="game-list"') > 0);
  assert.ok(html.indexOf('id="game-list"') < html.indexOf('id="runtime-dropzone"'));
  assert.deepEqual(
    [...html.matchAll(/<li data-step="([a-z]+)"/gu)].map((match) => match[1]),
    ["game", "mount", "boot", "run"],
  );
  for (const slot of [".exe", ".fld", ".wlk", ".mlk", ".sf2"]) {
    assert.equal(isSupportedLocalRuntimeFileName(`FILE${slot.toUpperCase()}`), true);
  }
  assert.equal(isSupportedLocalRuntimeFileName("readme.txt"), false);
  assert.equal(isSupportedLocalRuntimeFileName("no-extension"), false);
});

test("reads one complete runtime set selected from a folder", async () => {
  const files = [
    fakeFile("runtime.exe", [1], "Game/runtime.exe"),
    fakeFile("field.fld", [2], "Game/field.fld"),
    fakeFile("audio.wlk", [3], "Game/audio.wlk"),
    fakeFile("music.mlk", [4], "Game/music.mlk"),
    fakeFile("readme.txt", [5], "Game/readme.txt"),
  ];

  const selection = await readLocalRuntimeFiles(files);

  assert.deepEqual([...selection.runtimeAssets.executable], [1]);
  assert.deepEqual([...selection.runtimeAssets.fieldData], [2]);
  assert.deepEqual([...selection.runtimeAssets.pcmData], [3]);
  assert.deepEqual([...selection.runtimeAssets.midiData], [4]);
  assert.equal(selection.soundFont, null);
});

test("reads an optional local soundfont", async () => {
  const selection = await readLocalRuntimeFiles([
    fakeFile("runtime.EXE", [1]),
    fakeFile("field.FLD", [2]),
    fakeFile("audio.WLK", [3]),
    fakeFile("music.MLK", [4]),
    fakeFile("local.SF2", [5, 6]),
  ]);

  assert.deepEqual([...selection.soundFont], [5, 6]);
});

test("ignores unsupported files but reports missing required formats", () => {
  assert.throws(
    () => collectLocalRuntimeFiles([
      fakeFile("runtime.exe", [1]),
      fakeFile("notes.txt", [2]),
    ]),
    /필수 형식이 빠졌습니다: \.fld, \.wlk, \.mlk/u,
  );
});

test("reports ambiguous duplicate formats with folder-relative paths", () => {
  assert.throws(
    () => collectLocalRuntimeFiles([
      fakeFile("first.exe", [1], "Game/first.exe"),
      fakeFile("second.exe", [2], "Game/tools/second.exe"),
    ]),
    /\.exe 파일은 하나만 선택해 주세요: Game\/first\.exe, Game\/tools\/second\.exe/u,
  );
});

test("rejects empty and oversized supported files", () => {
  assert.throws(
    () => collectLocalRuntimeFiles([
      fakeFile("runtime.exe", []),
    ]),
    /\.exe 파일 크기를 처리할 수 없습니다/u,
  );
  assert.throws(
    () => collectLocalRuntimeFiles([
      fakeFile("runtime.exe", [1], "", 256 * 1024 * 1024 + 1),
    ]),
    /\.exe 파일 크기를 처리할 수 없습니다/u,
  );
});

test("accumulates a runtime set across several picks", async () => {
  const selection = createLocalRuntimeSelection();

  assert.deepEqual(selection.snapshot().missing, [".exe", ".fld", ".wlk", ".mlk"]);
  assert.equal(selection.snapshot().complete, false);

  const first = selection.add([
    fakeFile("runtime.exe", [1]),
    fakeFile("notes.txt", [9]),
  ]);
  assert.deepEqual(first, { accepted: [".exe"], replaced: [], ignored: 1 });
  assert.deepEqual(selection.snapshot().missing, [".fld", ".wlk", ".mlk"]);

  selection.add([fakeFile("field.fld", [2]), fakeFile("audio.wlk", [3])]);
  const last = selection.add([fakeFile("music.mlk", [4]), fakeFile("local.sf2", [5])]);
  assert.deepEqual(last.accepted, [".mlk", ".sf2"]);

  const snapshot = selection.snapshot();
  assert.equal(snapshot.complete, true);
  assert.deepEqual(snapshot.missing, []);
  assert.deepEqual(
    snapshot.slots.map((slot) => [slot.extension, slot.required, slot.file?.name ?? null]),
    [
      [".exe", true, "runtime.exe"],
      [".fld", true, "field.fld"],
      [".wlk", true, "audio.wlk"],
      [".mlk", true, "music.mlk"],
      [".sf2", false, "local.sf2"],
    ],
  );

  const loaded = await readLocalRuntimeFiles(selection.files());
  assert.deepEqual([...loaded.runtimeAssets.executable], [1]);
  assert.deepEqual([...loaded.runtimeAssets.midiData], [4]);
  assert.deepEqual([...loaded.soundFont], [5]);
});

test("a later pick replaces the same format and a rejected batch changes nothing", () => {
  const selection = createLocalRuntimeSelection();
  selection.add([fakeFile("old.exe", [1]), fakeFile("field.fld", [2])]);

  const replaced = selection.add([fakeFile("new.exe", [7, 7], "Game/new.exe")]);
  assert.deepEqual(replaced.replaced, [".exe"]);
  assert.deepEqual(selection.snapshot().slots[0].file, {
    name: "new.exe",
    path: "Game/new.exe",
    size: 2,
  });

  assert.throws(
    () => selection.add([
      fakeFile("audio.wlk", [3]),
      fakeFile("a.mlk", [4]),
      fakeFile("b.mlk", [5]),
    ]),
    /\.mlk 파일은 하나만 선택해 주세요/u,
  );
  assert.deepEqual(selection.snapshot().missing, [".wlk", ".mlk"]);

  selection.clear();
  assert.deepEqual(selection.files(), []);
});

function fakeFile(name, bytes, webkitRelativePath = "", size = bytes.length) {
  const payload = Uint8Array.from(bytes);
  return {
    name,
    size,
    webkitRelativePath,
    async arrayBuffer() {
      return payload.buffer.slice(
        payload.byteOffset,
        payload.byteOffset + payload.byteLength,
      );
    },
  };
}
