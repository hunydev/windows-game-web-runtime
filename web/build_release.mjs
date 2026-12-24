import { createHash } from "node:crypto";
import { copyFile, mkdir, readFile, readdir, rm, stat, writeFile } from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const dist = path.join(here, "dist");
const firstPartyFiles = [
  "main.js",
  "runtime.js",
  "runtime_client.js",
  "runtime_worker.js",
  "input_controller.js",
  "replay_controller.js",
  "recovery_store.js",
  "recovery_storage_worker.js",
  "release_update.js",
  "navigation_guard.js",
  "audio.js",
  "debug_triage.js",
  "local_file_selection.js",
  "local_file_drop.js",
  "launcher.js",
  "game_catalog.js",
];
const staticFiles = [
  "index.html",
  "styles.css",
  "manifest.webmanifest",
  "favicon.svg",
  "windows_game_web_runtime.wasm",
  "spessasynth_processor.min.js",
];
const vendorFiles = [
  ["node_modules/spessasynth_core/dist/index.js", "vendor/spessasynth_core/index.js"],
  ["node_modules/spessasynth_lib/dist/index.js", "vendor/spessasynth_lib/index.js"],
];
const noticeFile = "third_party/THIRD_PARTY_NOTICES.txt";
const projectLicenseFile = "../LICENSE";
const licenseFiles = [
  ["node_modules/spessasynth_core/LICENSE", "licenses/Apache-2.0.txt"],
  ["third_party/licenses/bincode-MIT.txt", "licenses/bincode-MIT.txt"],
  ["third_party/licenses/generic-array-MIT.txt", "licenses/generic-array-MIT.txt"],
  ["third_party/licenses/memchr-Unlicense.txt", "licenses/memchr-Unlicense.txt"],
  ["third_party/licenses/unicode-ident-Unicode-3.0.txt", "licenses/unicode-ident-Unicode-3.0.txt"],
  ["third_party/licenses/zmij-MIT.txt", "licenses/zmij-MIT.txt"],
];

for (const name of [...firstPartyFiles, ...staticFiles, "service_worker.js"]) {
  await assertFile(path.join(here, name), `release input missing: ${name}`);
}
for (const [name] of vendorFiles) {
  await assertFile(path.join(here, name), `third-party runtime input missing: ${name}`);
}
for (const [name] of licenseFiles) {
  await assertFile(path.join(here, name), `third-party license input missing: ${name}`);
}
await assertFile(path.join(here, noticeFile), `third-party notice input missing: ${noticeFile}`);
await assertFile(path.join(here, projectLicenseFile), "project license missing");

const buildId = await computeBuildId();
await rm(dist, { recursive: true, force: true });
await mkdir(dist, { recursive: true });

for (const name of firstPartyFiles) {
  const source = (await readFile(path.join(here, name), "utf8"))
    .replaceAll("__RUNTIME_RELEASE_BUILD_ID__", buildId);
  await writeText(name, source);
}
for (const name of staticFiles.filter((name) => name !== "index.html")) {
  await copyFile(path.join(here, name), path.join(dist, name));
}
for (const [sourceName, targetName] of vendorFiles) {
  const source = await readFile(path.join(here, sourceName), "utf8");
  await writeText(targetName, source.replace(/\n?\/\/# sourceMappingURL=.*\s*$/u, "\n"));
}
for (const [sourceName, targetName] of licenseFiles) {
  await copyReleaseFile(sourceName, targetName);
}
await copyReleaseFile(noticeFile, "THIRD_PARTY_NOTICES.txt");
await copyReleaseFile(projectLicenseFile, "LICENSE");

const sourceHtml = await readFile(path.join(here, "index.html"), "utf8");
const releaseHtml = sourceHtml
  .replace(
    '"spessasynth_core": "./node_modules/spessasynth_core/dist/index.js"',
    '"spessasynth_core": "./vendor/spessasynth_core/index.js"',
  )
  .replace(
    '"spessasynth_lib": "./node_modules/spessasynth_lib/dist/index.js"',
    '"spessasynth_lib": "./vendor/spessasynth_lib/index.js"',
  )
  .replace(
    '<meta name="runtime-release" content="development">',
    `<meta name="runtime-release" content="${buildId}">`,
  );
const inlineScriptHashes = [...releaseHtml.matchAll(/<script\b(?![^>]*\bsrc=)[^>]*>([\s\S]*?)<\/script>/giu)]
  .map((match) => `'sha256-${createHash("sha256").update(match[1], "utf8").digest("base64")}'`)
  .join(" ");
await writeText("index.html", releaseHtml);

const precacheUrls = [
  "./index.html",
  "./styles.css",
  "./manifest.webmanifest",
  "./favicon.svg",
  "./windows_game_web_runtime.wasm",
  "./spessasynth_processor.min.js",
  ...firstPartyFiles.map((name) => `./${name}`),
  ...vendorFiles.map(([, name]) => `./${name}`),
];
const serviceWorker = (await readFile(path.join(here, "service_worker.js"), "utf8"))
  .replaceAll("__RUNTIME_BUILD_ID__", buildId)
  .replace("/* @__RUNTIME_PRECACHE_URLS__ */ []", JSON.stringify(precacheUrls));
await writeText("service-worker.js", serviceWorker);

await writeText("release-version.json", `${JSON.stringify({ buildId })}\n`);
await writeText(
  "_headers",
  [
    "/*",
    "  X-Content-Type-Options: nosniff",
    "  X-Frame-Options: DENY",
    "  Referrer-Policy: no-referrer",
    "  Permissions-Policy: camera=(), microphone=(), geolocation=(), payment=(), usb=()",
    `  Content-Security-Policy: default-src 'self'; script-src 'self' 'wasm-unsafe-eval' ${inlineScriptHashes}; style-src 'self'; img-src 'self' data: blob:; connect-src 'self'; worker-src 'self' blob:; object-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'`,
    "",
    "/index.html",
    "  Cache-Control: no-cache",
    "",
    "/release-version.json",
    "  Cache-Control: no-store",
    "",
    "/service-worker.js",
    "  Cache-Control: no-store",
    "",
    "/*.wasm",
    "  Content-Type: application/wasm",
    "",
    "/*.svg",
    "  Content-Type: image/svg+xml",
    "",
  ].join("\n"),
);
await writeText("robots.txt", "User-agent: *\nDisallow: /\n");

const files = await listFiles(dist);
for (const file of files) {
  if (/\.(?:exe|dll|fld|wlk|mlk|sf2|mid|midi|wav|mp3|ogg|flac|bmp|gif|jpe?g|png|ico|hpack|zip|7z|rar)$/iu.test(file)) {
    throw new Error(`prohibited release payload: ${path.relative(dist, file)}`);
  }
}
console.log(`release build ok: files=${files.length}, build=${buildId}`);

async function writeText(name, text) {
  const target = path.join(dist, name);
  await mkdir(path.dirname(target), { recursive: true });
  await writeFile(target, text);
}

async function copyReleaseFile(sourceName, targetName) {
  const target = path.join(dist, targetName);
  await mkdir(path.dirname(target), { recursive: true });
  await copyFile(path.join(here, sourceName), target);
}

async function assertFile(file, message) {
  const info = await stat(file).catch(() => null);
  if (!info?.isFile()) throw new Error(message);
}

async function computeBuildId() {
  const hash = createHash("sha256");
  const names = [
    ...firstPartyFiles,
    ...staticFiles,
    "service_worker.js",
    noticeFile,
    projectLicenseFile,
    ...vendorFiles.map(([name]) => name),
    ...licenseFiles.map(([name]) => name),
  ].sort();
  for (const name of names) {
    hash.update(name);
    hash.update("\0");
    hash.update(await readFile(path.join(here, name)));
    hash.update("\0");
  }
  return hash.digest("hex").slice(0, 12);
}

async function listFiles(root) {
  const out = [];
  await walk(root);
  return out.sort();

  async function walk(directory) {
    for (const entry of await readdir(directory, { withFileTypes: true })) {
      const full = path.join(directory, entry.name);
      if (entry.isDirectory()) await walk(full);
      else if (entry.isFile()) out.push(full);
    }
  }
}
