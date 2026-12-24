import { execFileSync } from "node:child_process";
import { readFile, readdir, stat } from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const allowedCompatibilityFile = "docs/COMPATIBILITY.md";
// The launcher's game list names the same targets as the compatibility list.
// No other tracked or released file may.
const allowedCatalogFile = "web/game_catalog.js";
const allowedTitleFiles = new Set([
  allowedCompatibilityFile,
  allowedCatalogFile,
  "web/dist/game_catalog.js",
]);
const title = String.fromCodePoint(0xd658, 0xc138, 0xcde8, 0xd638, 0xc804);
const forbiddenTerms = [
  ["h", "w", "a", "n", "s", "e"].join(""),
  String.fromCodePoint(0xc544, 0xd0c0, 0xd638),
  String.fromCodePoint(0xb9b0, 0xc0f9),
  String.fromCodePoint(0xc2a4, 0xb9c8, 0xc288),
];
const forbiddenName = new RegExp(`(?:${forbiddenTerms.join("|")})`, "iu");
const forbiddenExtension = /\.(?:exe|dll|fld|wlk|mlk|sf2|mid|midi|wav|mp3|ogg|flac|bmp|gif|jpe?g|png|ico|hpack|zip|7z|rar)$/iu;
const networkUploadPattern = /\b(?:WebSocket|EventSource|XMLHttpRequest|FormData|sendBeacon)\b|method\s*:\s*["'](?:POST|PUT|PATCH)["']/u;
const modificationTerms = [
  ["set", "Disable", "Encounters"].join(""),
  ["set", "Ignore", "Field", "Collision"].join(""),
  ["set", "Block", "Scenarios"].join(""),
  ["set", "Stabilize", "Balance", "Training"].join(""),
  ["set", "Force", "Battle", "Skill", "Level", "Up"].join(""),
  ["set", "Force", "Battle", "Critical"].join(""),
  ["set", "Prevent", "Battle", "Critical"].join(""),
  ["force", "Field", "Encounter"].join(""),
  ["set", "Gold"].join(""),
  ["force", "Level", "Up"].join(""),
  ["set", "Character", "Entry", "Active"].join(""),
  ["heal", "Party", "Slot"].join(""),
  ["full", "Heal", "Party"].join(""),
  ["disable", "_field_", "encounters"].join(""),
  ["save", "Scum"].join(""),
  ["save", "-scum"].join(""),
  ["save", "_scum"].join(""),
];
const modificationPattern = new RegExp(`(?:${modificationTerms.join("|")})`, "u");
const failures = [];

const tracked = execFileSync("git", ["ls-files", "-z"], {
  cwd: root,
  encoding: "utf8",
}).split("\0").filter(Boolean);

for (const relative of tracked) {
  checkName(relative, "tracked");
  const bytes = await readFile(path.join(root, relative));
  checkMagic(relative, bytes);
  const text = decodeText(bytes);
  if (text === null) continue;
  checkText(relative, text);
}

const dist = path.join(root, "web", "dist");
if ((await stat(dist).catch(() => null))?.isDirectory()) {
  const requiredReleaseNotices = [
    "THIRD_PARTY_NOTICES.txt",
    "licenses/Apache-2.0.txt",
    "licenses/bincode-MIT.txt",
    "licenses/generic-array-MIT.txt",
    "licenses/memchr-Unlicense.txt",
    "licenses/unicode-ident-Unicode-3.0.txt",
    "licenses/zmij-MIT.txt",
  ];
  for (const relative of requiredReleaseNotices) {
    if (!(await stat(path.join(dist, relative)).catch(() => null))?.isFile()) {
      failures.push(`required third-party notice missing from release: ${relative}`);
    }
  }
  for (const file of await listFiles(dist)) {
    const relative = path.relative(dist, file).replaceAll(path.sep, "/");
    checkName(relative, "release");
    const bytes = await readFile(file);
    checkMagic(`web/dist/${relative}`, bytes);
    const text = decodeText(bytes);
    if (text !== null) checkText(`web/dist/${relative}`, text, { release: true });
  }
}

const titleLocations = [];
for (const relative of tracked) {
  const bytes = await readFile(path.join(root, relative));
  const text = decodeText(bytes);
  if (text?.includes(title)) titleLocations.push(relative);
}
if (
  !titleLocations.includes(allowedCompatibilityFile) ||
  titleLocations.some((relative) => !allowedTitleFiles.has(relative))
) {
  failures.push(`compatibility title must occur in ${allowedCompatibilityFile} and otherwise only in ${allowedCatalogFile}: ${titleLocations.join(", ") || "none"}`);
}

if (failures.length) {
  for (const failure of failures) console.error(`boundary audit: ${failure}`);
  process.exitCode = 1;
} else {
  console.log(`boundary audit ok: tracked=${tracked.length}, title_scope=${titleLocations.join(",")}`);
}

function checkName(relative, scope) {
  if (forbiddenExtension.test(relative)) failures.push(`${scope} prohibited payload: ${relative}`);
  if (forbiddenName.test(relative)) failures.push(`${scope} prohibited game-specific name: ${relative}`);
}

function checkMagic(relative, bytes) {
  if (bytes.length >= 2 && bytes[0] === 0x4d && bytes[1] === 0x5a) {
    failures.push(`PE executable signature found: ${relative}`);
  }
  if (
    bytes.length >= 12 &&
    bytes.subarray(0, 4).toString("ascii") === "RIFF" &&
    bytes.subarray(8, 12).toString("ascii") === "sfbk"
  ) {
    failures.push(`SoundFont signature found: ${relative}`);
  }
}

function checkText(relative, text, { release = false } = {}) {
  if (!allowedTitleFiles.has(relative) && text.includes(title)) {
    failures.push(`compatibility title outside list: ${relative}`);
  }
  if (forbiddenName.test(text)) failures.push(`prohibited game-specific name in ${relative}`);
  const thirdPartyCode = relative === "web/spessasynth_processor.min.js" ||
    relative === "web/dist/spessasynth_processor.min.js" ||
    relative.startsWith("web/dist/vendor/");
  const firstPartyRuntime = relative.startsWith("src/") ||
    (relative.startsWith("web/") && !thirdPartyCode);
  if (firstPartyRuntime && modificationPattern.test(text)) {
    failures.push(`game-state modification interface in ${relative}`);
  }
  if (relative.startsWith("web/") && !thirdPartyCode && networkUploadPattern.test(text)) {
    failures.push(`server-bound transport API in ${relative}`);
  }
  if (release && /soundfont.*https?:/iu.test(text)) {
    failures.push(`release references prohibited asset delivery in ${relative}`);
  }
}

function decodeText(bytes) {
  if (bytes.includes(0)) return null;
  return bytes.toString("utf8");
}

async function listFiles(directory) {
  const out = [];
  for (const entry of await readdir(directory, { withFileTypes: true })) {
    const full = path.join(directory, entry.name);
    if (entry.isDirectory()) out.push(...await listFiles(full));
    else if (entry.isFile()) out.push(full);
  }
  return out;
}
