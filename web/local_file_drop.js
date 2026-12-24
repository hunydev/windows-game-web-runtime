import { isSupportedLocalRuntimeFileName } from "./local_file_selection.js";

const MAX_DIRECTORY_DEPTH = 8;
const MAX_VISITED_ENTRIES = 20_000;

/**
 * Resolves the files of a drag-and-drop gesture, descending into dropped
 * folders. Only names with a supported extension are materialised as File
 * objects, so unrelated folder contents are never opened. Nothing is read
 * here beyond directory listings; bytes stay on disk until the caller reads
 * the returned File objects in this tab.
 */
export async function collectDroppedRuntimeFiles(dataTransfer) {
  // Entries must be captured synchronously: the item list is emptied once the
  // drop event handler returns.
  const roots = [];
  const looseFiles = [];
  for (const item of dataTransfer?.items ?? []) {
    if (item.kind !== "file") {
      continue;
    }
    const entry = item.webkitGetAsEntry?.() ?? null;
    if (entry) {
      roots.push(entry);
      continue;
    }
    const file = item.getAsFile?.();
    if (file) {
      looseFiles.push(file);
    }
  }
  if (!roots.length && !looseFiles.length) {
    return { files: [...(dataTransfer?.files ?? [])], visited: 0, truncated: false };
  }

  const state = { files: looseFiles, visited: 0, truncated: false };
  for (const root of roots) {
    await visitEntry(root, 0, state);
  }
  return state;
}

async function visitEntry(entry, depth, state) {
  if (state.visited >= MAX_VISITED_ENTRIES) {
    state.truncated = true;
    return;
  }
  state.visited += 1;
  if (entry.isFile) {
    if (!isSupportedLocalRuntimeFileName(entry.name)) {
      return;
    }
    const file = await entryFile(entry).catch(() => null);
    if (file) {
      tagRelativePath(file, entry.fullPath);
      state.files.push(file);
    }
    return;
  }
  if (!entry.isDirectory) {
    return;
  }
  if (depth >= MAX_DIRECTORY_DEPTH) {
    state.truncated = true;
    return;
  }
  const reader = entry.createReader();
  while (true) {
    // readEntries returns results in batches and signals the end with an
    // empty batch.
    const batch = await readEntryBatch(reader).catch(() => []);
    if (!batch.length) {
      return;
    }
    for (const child of batch) {
      await visitEntry(child, depth + 1, state);
      if (state.visited >= MAX_VISITED_ENTRIES) {
        state.truncated = true;
        return;
      }
    }
  }
}

function entryFile(entry) {
  return new Promise((resolve, reject) => entry.file(resolve, reject));
}

function readEntryBatch(reader) {
  return new Promise((resolve, reject) => reader.readEntries(resolve, reject));
}

function tagRelativePath(file, fullPath) {
  const relative = String(fullPath ?? "").replace(/^\/+/, "");
  if (!relative || relative === file.name) {
    return;
  }
  try {
    Object.defineProperty(file, "localRelativePath", { value: relative });
  } catch {
    // The path is only used to describe duplicates; ignore sealed objects.
  }
}
