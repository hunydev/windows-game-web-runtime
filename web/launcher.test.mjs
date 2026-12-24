import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";

import {
  ENVIRONMENT_CHECKS,
  evaluateEnvironment,
  formatByteSize,
  launcher,
} from "./launcher.js";

test("formats byte sizes for the launcher file list", () => {
  assert.equal(formatByteSize(0), "0 B");
  assert.equal(formatByteSize(1023), "1023 B");
  assert.equal(formatByteSize(1024), "1.0 KB");
  assert.equal(formatByteSize(612_352), "598 KB");
  assert.equal(formatByteSize(8 * 1024 * 1024), "8.0 MB");
  assert.equal(formatByteSize(3.5 * 1024 ** 3), "3.5 GB");
  assert.equal(formatByteSize(-1), "");
  assert.equal(formatByteSize(Number.NaN), "");
});

test("only WebAssembly blocks the runtime; other gaps degrade", () => {
  const bare = evaluateEnvironment({});
  assert.equal(bare.runnable, false);
  assert.equal(bare.results.find((result) => result.id === "wasm").state, "bad");
  assert.ok(bare.results.filter((result) => result.id !== "wasm").every((result) => result.state === "warn"));

  const minimal = evaluateEnvironment({ WebAssembly: { instantiate() {} } });
  assert.equal(minimal.runnable, true);
  assert.equal(minimal.requiredPassed, minimal.requiredTotal);
  assert.equal(minimal.optionalPassed, 0);
});

test("detects optional browser features and survives throwing probes", () => {
  const full = evaluateEnvironment({
    WebAssembly: { instantiate() {} },
    Worker: function Worker() {},
    indexedDB: {},
    AudioContext: function AudioContext() {},
    AudioWorkletNode: function AudioWorkletNode() {},
    HTMLInputElement: { prototype: { webkitdirectory: false } },
    isSecureContext: true,
    document: { fullscreenEnabled: true },
    navigator: {
      serviceWorker: {},
      getGamepads() {},
      wakeLock: {},
      maxTouchPoints: 5,
      storage: { persist() {} },
    },
  });
  assert.equal(full.optionalPassed, full.optionalTotal);
  assert.ok(full.results.every((result) => result.status === "사용 가능"));

  const hostile = evaluateEnvironment({
    WebAssembly: { instantiate() {} },
    get navigator() {
      throw new Error("blocked");
    },
  });
  assert.equal(hostile.runnable, true);
  assert.equal(hostile.results.find((result) => result.id === "gamepad").supported, false);

  const insecure = evaluateEnvironment({
    WebAssembly: { instantiate() {} },
    isSecureContext: false,
    navigator: { serviceWorker: {} },
  });
  assert.equal(insecure.results.find((result) => result.id === "offline").supported, false);
});

test("every environment check explains what happens without it", () => {
  const ids = new Set();
  for (const check of ENVIRONMENT_CHECKS) {
    assert.equal(ids.has(check.id), false, check.id);
    ids.add(check.id);
    assert.ok(check.name && check.description, check.id);
    assert.ok(check.required || check.missing, check.id);
  }
});

test("stays inert without a document", () => {
  assert.equal(launcher.buildId, "dev");
  assert.doesNotThrow(() => {
    launcher.setStage("boot");
    launcher.setPickersEnabled(true);
    launcher.setFileStatus("waiting", "x");
    launcher.renderSlots({ slots: [] });
    launcher.logProgress({ percent: 10, label: "x" });
    launcher.onFiles(() => {});
  });
});

test("the page provides every element the launcher drives", async () => {
  const html = await readFile(new URL("./index.html", import.meta.url), "utf8");
  for (const id of [
    "start-gate",
    "launcher",
    "runtime-dropzone",
    "runtime-slot-list",
    "local-file-status",
    "boot-console",
    "start-progress",
    "start-game-button",
    "start-recovery-button",
    "launcher-build",
    "env-list",
    "env-summary",
    "tray-clock",
  ]) {
    assert.match(html, new RegExp(`id="${id}"`, "u"), id);
  }
  for (const step of ["mount", "boot", "run"]) {
    assert.match(html, new RegExp(`data-step="${step}"`, "u"), step);
  }
  // The release CSP has no 'unsafe-inline' for styles.
  assert.doesNotMatch(html, /\sstyle="/u);
});
