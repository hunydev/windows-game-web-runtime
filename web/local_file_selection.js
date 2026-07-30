const REQUIRED_EXTENSIONS = Object.freeze([".exe", ".fld", ".wlk", ".mlk"]);
const OPTIONAL_EXTENSIONS = Object.freeze([".sf2"]);
const SUPPORTED_EXTENSIONS = new Set([
  ...REQUIRED_EXTENSIONS,
  ...OPTIONAL_EXTENSIONS,
]);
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
  const byExtension = new Map();
  for (const file of files ?? []) {
    const extension = file.name.toLowerCase().match(/\.[a-z0-9]+$/)?.[0] ?? "";
    if (!SUPPORTED_EXTENSIONS.has(extension)) {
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
  const missing = REQUIRED_EXTENSIONS.filter(
    (extension) => !byExtension.has(extension),
  );
  if (missing.length) {
    throw new Error(`필수 형식이 빠졌습니다: ${missing.join(", ")}`);
  }
  return byExtension;
}

function localFilePath(file) {
  return String(file.webkitRelativePath || file.name);
}

async function readLocalFile(file) {
  return new Uint8Array(await file.arrayBuffer());
}
