export const LOCAL_RUNTIME_SLOTS = Object.freeze([
  Object.freeze({ extension: ".exe", key: "executable", required: true }),
  Object.freeze({ extension: ".fld", key: "fieldData", required: true }),
  Object.freeze({ extension: ".wlk", key: "pcmData", required: true }),
  Object.freeze({ extension: ".mlk", key: "midiData", required: true }),
  Object.freeze({ extension: ".sf2", key: "soundFont", required: false }),
]);

const REQUIRED_EXTENSIONS = Object.freeze(
  LOCAL_RUNTIME_SLOTS.filter((slot) => slot.required).map((slot) => slot.extension),
);
const SUPPORTED_EXTENSIONS = new Set(LOCAL_RUNTIME_SLOTS.map((slot) => slot.extension));
const MAX_LOCAL_FILE_SIZE = 256 * 1024 * 1024;

export async function readLocalRuntimeFiles(files) {
  const byExtension = collectLocalRuntimeFiles(files);
  const [executable, fieldData, pcmData, midiData, soundFont] = await Promise.all([
    readLocalFile(byExtension.get(".exe")),
    readLocalFile(byExtension.get(".fld")),
    readLocalFile(byExtension.get(".wlk")),
    readLocalFile(byExtension.get(".mlk")),
    byExtension.has(".sf2") ? readLocalFile(byExtension.get(".sf2")) : null,
  ]);
  return {
    runtimeAssets: { executable, fieldData, pcmData, midiData },
    soundFont,
  };
}

export function collectLocalRuntimeFiles(files) {
  const { byExtension } = scanLocalRuntimeFiles(files);
  const missing = REQUIRED_EXTENSIONS.filter(
    (extension) => !byExtension.has(extension),
  );
  if (missing.length) {
    throw new Error(`필수 형식이 빠졌습니다: ${missing.join(", ")}`);
  }
  return byExtension;
}

/**
 * Accumulates local files across several picks or drops so a user can fill
 * the required formats one at a time. Bytes are not read here; the caller
 * passes `files()` to `readLocalRuntimeFiles` once the set is complete.
 */
export function createLocalRuntimeSelection() {
  const byExtension = new Map();

  function add(files) {
    // Validate the whole batch first so a rejected batch changes nothing.
    const batch = scanLocalRuntimeFiles(files);
    const accepted = [];
    const replaced = [];
    for (const [extension, file] of batch.byExtension) {
      if (byExtension.has(extension)) {
        replaced.push(extension);
      }
      byExtension.set(extension, file);
      accepted.push(extension);
    }
    return { accepted, replaced, ignored: batch.ignored };
  }

  function snapshot() {
    const slots = LOCAL_RUNTIME_SLOTS.map((slot) => {
      const file = byExtension.get(slot.extension) ?? null;
      return {
        extension: slot.extension,
        key: slot.key,
        required: slot.required,
        file: file
          ? { name: String(file.name), path: localFilePath(file), size: Number(file.size) }
          : null,
      };
    });
    const missing = slots
      .filter((slot) => slot.required && !slot.file)
      .map((slot) => slot.extension);
    return { slots, missing, complete: missing.length === 0 };
  }

  return {
    add,
    snapshot,
    files: () => [...byExtension.values()],
    clear: () => byExtension.clear(),
  };
}

export function isSupportedLocalRuntimeFileName(name) {
  return SUPPORTED_EXTENSIONS.has(localFileExtension(name));
}

function scanLocalRuntimeFiles(files) {
  const byExtension = new Map();
  let ignored = 0;
  for (const file of files ?? []) {
    const extension = localFileExtension(file.name);
    if (!SUPPORTED_EXTENSIONS.has(extension)) {
      ignored += 1;
      continue;
    }
    if (byExtension.has(extension)) {
      const firstPath = localFilePath(byExtension.get(extension));
      const duplicatePath = localFilePath(file);
      throw new Error(
        `${extension} 파일은 하나만 선택해 주세요: ${firstPath}, ${duplicatePath}`,
      );
    }
    if (file.size <= 0 || file.size > MAX_LOCAL_FILE_SIZE) {
      throw new Error(`${extension} 파일 크기를 처리할 수 없습니다.`);
    }
    byExtension.set(extension, file);
  }
  return { byExtension, ignored };
}

function localFileExtension(name) {
  return String(name ?? "").toLowerCase().match(/\.[a-z0-9]+$/)?.[0] ?? "";
}

function localFilePath(file) {
  return String(file.localRelativePath || file.webkitRelativePath || file.name);
}

async function readLocalFile(file) {
  return new Uint8Array(await file.arrayBuffer());
}
