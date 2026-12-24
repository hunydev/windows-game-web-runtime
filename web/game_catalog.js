// Compatibility targets offered by the launcher.
//
// Besides docs/COMPATIBILITY.md this is the only file allowed to name a
// target (see scripts/audit-copyright-boundary.mjs). A name identifies what
// the runtime interoperates with; it implies no affiliation, endorsement or
// official distribution, and no asset of a target ships with this project.
//
// To list another target, append an entry. `available: false` shows it as
// upcoming without making it selectable. `files` drives the launcher's slot
// list and the accepted formats; the bytes are still read by
// local_file_selection.js, so a target with a different file set also needs
// a reader there.

export const GAME_STATUS_LABELS = Object.freeze({
  supported: "지원",
  experimental: "실험적 지원",
  planned: "준비 중",
});

export const GAME_CATALOG = deepFreeze([
  {
    id: "target-001",
    title: "환세취호전",
    platform: "Windows · x86 PE32",
    status: "experimental",
    available: true,
    files: [
      { extension: ".exe", key: "executable", role: "실행 파일", required: true },
      { extension: ".fld", key: "fieldData", role: "필드 데이터", required: true },
      { extension: ".wlk", key: "pcmData", role: "효과음 묶음", required: true },
      { extension: ".mlk", key: "midiData", role: "음악 묶음", required: true },
      { extension: ".sf2", key: "soundFont", role: "음색 파일", required: false },
    ],
    fileNote: "SF2는 선택 사항이며, 쓰려면 나머지보다 먼저 또는 함께 넣어 주세요.",
  },
]);

export function findGame(id, catalog = GAME_CATALOG) {
  return catalog.find((game) => game.id === id) ?? null;
}

export function selectableGames(catalog = GAME_CATALOG) {
  return catalog.filter((game) => game.available);
}

/**
 * The game to preselect: the one chosen last time if it can still be chosen,
 * otherwise the only selectable game. With several games and no earlier
 * choice nothing is preselected, so the visitor makes the choice.
 */
export function defaultGameId(rememberedId = null, catalog = GAME_CATALOG) {
  const selectable = selectableGames(catalog);
  if (selectable.some((game) => game.id === rememberedId)) {
    return rememberedId;
  }
  return selectable.length === 1 ? selectable[0].id : null;
}

export function gameStatusLabel(game) {
  if (!game?.available) {
    return GAME_STATUS_LABELS.planned;
  }
  return GAME_STATUS_LABELS[game.status] ?? GAME_STATUS_LABELS.experimental;
}

/** Upper-case format names without the dot, split by whether they are required. */
export function describeGameFormats(game) {
  const name = (file) => file.extension.slice(1).toUpperCase();
  const files = game?.files ?? [];
  return {
    required: files.filter((file) => file.required).map(name),
    optional: files.filter((file) => !file.required).map(name),
  };
}

function deepFreeze(value) {
  if (value && typeof value === "object" && !Object.isFrozen(value)) {
    for (const child of Object.values(value)) {
      deepFreeze(child);
    }
    Object.freeze(value);
  }
  return value;
}
