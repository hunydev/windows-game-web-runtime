import assert from "node:assert/strict";
import test from "node:test";

import { collectDroppedRuntimeFiles } from "./local_file_drop.js";

test("walks dropped folders and opens only supported formats", async () => {
  const opened = [];
  const root = directory("Game", [
    file("RUNTIME.EXE", opened),
    file("readme.txt", opened),
    directory("data", [
      file("field.fld", opened),
      file("audio.wlk", opened),
      directory("music", [file("music.mlk", opened), file("cover.dat", opened)]),
    ]),
  ]);

  const result = await collectDroppedRuntimeFiles(transfer([entryItem(root)]));

  assert.deepEqual(
    result.files.map((item) => item.name).sort(),
    ["RUNTIME.EXE", "audio.wlk", "field.fld", "music.mlk"],
  );
  assert.deepEqual(opened.sort(), ["RUNTIME.EXE", "audio.wlk", "field.fld", "music.mlk"]);
  assert.equal(result.truncated, false);
  assert.equal(
    result.files.find((item) => item.name === "music.mlk").localRelativePath,
    "Game/data/music/music.mlk",
  );
});

test("reads directory listings that arrive in several batches", async () => {
  const children = Array.from({ length: 5 }, (_, index) => file(`skip-${index}.txt`, []));
  children.push(file("late.sf2", []));
  const root = directory("Many", children, 2);

  const result = await collectDroppedRuntimeFiles(transfer([entryItem(root)]));

  assert.deepEqual(result.files.map((item) => item.name), ["late.sf2"]);
});

test("stops descending past the depth limit and reports truncation", async () => {
  let node = directory("leaf", [file("deep.exe", [])]);
  for (let depth = 0; depth < 12; depth += 1) {
    node = directory(`level-${depth}`, [node]);
  }

  const result = await collectDroppedRuntimeFiles(transfer([entryItem(node)]));

  assert.deepEqual(result.files, []);
  assert.equal(result.truncated, true);
});

test("falls back to plain files when entries are unavailable", async () => {
  const plain = { name: "runtime.exe", size: 1 };
  const withItems = await collectDroppedRuntimeFiles(
    transfer([{ kind: "file", getAsFile: () => plain }, { kind: "string" }]),
  );
  assert.deepEqual(withItems.files, [plain]);

  const withoutItems = await collectDroppedRuntimeFiles({ files: [plain] });
  assert.deepEqual(withoutItems.files, [plain]);
});

function transfer(items) {
  return { items, files: [] };
}

function entryItem(entry) {
  return { kind: "file", webkitGetAsEntry: () => entry };
}

function file(name, opened, parentPath = "") {
  return {
    name,
    isFile: true,
    isDirectory: false,
    fullPath: `${parentPath}/${name}`,
    file(resolve) {
      opened.push(name);
      resolve({ name, size: 1 });
    },
  };
}

function directory(name, children, batchSize = 100, parentPath = "") {
  const fullPath = `${parentPath}/${name}`;
  const placed = children.map((child) => reparent(child, fullPath));
  return {
    name,
    isFile: false,
    isDirectory: true,
    fullPath,
    children: placed,
    batchSize,
    createReader() {
      let offset = 0;
      return {
        readEntries(resolve) {
          const batch = placed.slice(offset, offset + batchSize);
          offset += batch.length;
          resolve(batch);
        },
      };
    },
  };
}

function reparent(entry, parentPath) {
  if (entry.isDirectory) {
    return directory(
      entry.name,
      entry.children,
      entry.batchSize,
      parentPath,
    );
  }
  return { ...entry, fullPath: `${parentPath}/${entry.name}` };
}
