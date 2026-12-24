import { collectDroppedRuntimeFiles } from "./local_file_drop.js";

// Landing page and launcher window. Everything here is presentation: it never
// touches the runtime, never reads file bytes and never talks to the network.

const STAGE_STEPS = Object.freeze({
  check: { mount: "current", boot: "todo", run: "todo" },
  mount: { mount: "current", boot: "todo", run: "todo" },
  boot: { mount: "done", boot: "current", run: "todo" },
  ready: { mount: "done", boot: "done", run: "current" },
  running: { mount: "done", boot: "done", run: "done" },
});
const BOOT_CONSOLE_MAX_LINES = 80;

export const ENVIRONMENT_CHECKS = Object.freeze([
  {
    id: "wasm",
    name: "WebAssembly",
    description: "런타임 코어를 실행합니다.",
    required: true,
    probe: (env) => typeof env.WebAssembly?.instantiate === "function",
  },
  {
    id: "worker",
    name: "Web Worker",
    description: "화면이 멈추지 않게 백그라운드 스레드에서 실행합니다.",
    probe: (env) => typeof env.Worker === "function",
    missing: "화면 스레드에서 실행",
  },
  {
    id: "storage",
    name: "IndexedDB",
    description: "세이브와 자동 복구 기록을 이 브라우저에 보관합니다.",
    probe: (env) => Boolean(env.indexedDB),
    missing: "세이브가 유지되지 않음",
  },
  {
    id: "audio",
    name: "Web Audio",
    description: "효과음과 배경음을 재생합니다.",
    probe: (env) => Boolean(env.AudioContext || env.webkitAudioContext),
    missing: "소리 없이 실행",
  },
  {
    id: "worklet",
    name: "AudioWorklet",
    description: "직접 고른 SF2 음색으로 MIDI를 합성합니다.",
    probe: (env) => Boolean(env.AudioWorkletNode),
    missing: "기본 합성음 사용",
  },
  {
    id: "offline",
    name: "오프라인 캐시",
    description: "한 번 연 뒤에는 네트워크 없이도 런타임을 불러옵니다.",
    probe: (env) => Boolean(env.navigator?.serviceWorker) && env.isSecureContext !== false,
    missing: "접속할 때마다 내려받음",
  },
  {
    id: "folder",
    name: "폴더 선택",
    description: "게임 폴더를 통째로 고르거나 끌어다 놓습니다.",
    probe: (env) => "webkitdirectory" in (env.HTMLInputElement?.prototype ?? {}),
    missing: "파일을 직접 선택",
  },
  {
    id: "gamepad",
    name: "게임패드",
    description: "표준 매핑 패드의 D-pad와 스틱, A/B/X를 받습니다.",
    probe: (env) => typeof env.navigator?.getGamepads === "function",
    missing: "키보드·터치 사용",
  },
  {
    id: "fullscreen",
    name: "전체화면",
    description: "화면을 꽉 채워 실행합니다.",
    probe: (env) => {
      const doc = env.document;
      return Boolean(doc?.fullscreenEnabled ?? doc?.webkitFullscreenEnabled);
    },
    missing: "창 안에서 실행",
  },
  {
    id: "persist",
    name: "저장소 보호",
    description: "저장 공간이 부족해도 세이브가 먼저 지워지지 않게 요청합니다.",
    probe: (env) => typeof env.navigator?.storage?.persist === "function",
    missing: "브라우저 재량에 따름",
  },
  {
    id: "touch",
    name: "터치 입력",
    description: "화면에 가상 스틱과 A/B/X 버튼을 띄웁니다.",
    probe: (env) => Number(env.navigator?.maxTouchPoints) > 0,
    missing: "이 기기에는 없음",
  },
  {
    id: "wakelock",
    name: "화면 꺼짐 방지",
    description: "플레이 중 화면이 자동으로 꺼지지 않게 합니다.",
    probe: (env) => Boolean(env.navigator?.wakeLock),
    missing: "기기 설정을 따름",
  },
]);

export function evaluateEnvironment(env = globalThis) {
  const results = ENVIRONMENT_CHECKS.map((check) => {
    let supported = false;
    try {
      supported = Boolean(check.probe(env));
    } catch {
      supported = false;
    }
    return {
      id: check.id,
      name: check.name,
      description: check.description,
      required: Boolean(check.required),
      supported,
      state: supported ? "ok" : check.required ? "bad" : "warn",
      status: supported ? "사용 가능" : check.required ? "지원하지 않음" : check.missing,
    };
  });
  const required = results.filter((result) => result.required);
  const optional = results.filter((result) => !result.required);
  return {
    results,
    runnable: required.every((result) => result.supported),
    requiredPassed: required.filter((result) => result.supported).length,
    requiredTotal: required.length,
    optionalPassed: optional.filter((result) => result.supported).length,
    optionalTotal: optional.length,
  };
}

export function formatByteSize(bytes) {
  const value = Number(bytes);
  if (!Number.isFinite(value) || value < 0) {
    return "";
  }
  if (value < 1024) {
    return `${value} B`;
  }
  const units = ["KB", "MB", "GB", "TB"];
  let scaled = value / 1024;
  let unit = 0;
  while (scaled >= 1024 && unit < units.length - 1) {
    scaled /= 1024;
    unit += 1;
  }
  return `${scaled >= 100 ? Math.round(scaled) : scaled.toFixed(1)} ${units[unit]}`;
}

export const launcher = createLauncher(globalThis.document);

function createLauncher(doc) {
  const root = doc?.getElementById?.("launcher") ?? null;
  const gate = doc?.getElementById?.("start-gate") ?? null;
  const fileInput = doc?.getElementById?.("runtime-files-input") ?? null;
  const folderInput = doc?.getElementById?.("runtime-folder-input") ?? null;
  const status = doc?.getElementById?.("local-file-status") ?? null;
  const consoleNode = doc?.getElementById?.("boot-console") ?? null;
  const pickButtons = root ? [...root.querySelectorAll("[data-pick]")] : [];
  const buildId = readBuildId(doc);

  let stage = "check";
  let pickersEnabled = false;
  let filesHandler = null;
  let lastProgressLabel = null;
  let clockTimer = null;

  function setStage(nextStage) {
    if (!root) {
      return;
    }
    const steps = STAGE_STEPS[nextStage] ?? null;
    for (const item of root.querySelectorAll("[data-step]")) {
      if (steps) {
        item.dataset.state = steps[item.dataset.step] ?? "todo";
      } else if (item.dataset.state === "current") {
        item.dataset.state = "error";
      }
    }
    stage = nextStage;
    root.dataset.stage = nextStage;
    if (nextStage === "running") {
      stopClock();
    } else if (nextStage === "ready" || nextStage === "error") {
      // On short viewports the action button sits below the fold once the
      // boot console appears; bring it back without moving a visible one.
      doc.getElementById("start-game-button")?.scrollIntoView?.({ block: "nearest" });
    }
  }

  function setPickersEnabled(enabled) {
    pickersEnabled = Boolean(enabled);
    for (const control of [fileInput, folderInput, ...pickButtons]) {
      if (control) {
        control.disabled = !pickersEnabled;
      }
    }
    if (!pickersEnabled) {
      root?.classList.remove("is-drop-target");
    }
  }

  function setFileStatus(state, text) {
    if (!status) {
      return;
    }
    status.dataset.state = state;
    status.textContent = text;
  }

  function renderSlots(snapshot) {
    if (!root) {
      return;
    }
    for (const slot of snapshot?.slots ?? []) {
      const row = root.querySelector(`[data-slot="${slot.extension}"]`);
      const label = row?.querySelector("[data-slot-file]");
      if (!row || !label) {
        continue;
      }
      if (slot.file) {
        row.dataset.state = "filled";
        label.textContent = `${slot.file.name} · ${formatByteSize(slot.file.size)}`;
        label.title = slot.file.path;
      } else {
        row.dataset.state = "empty";
        label.textContent = slot.required ? "필수" : "선택";
        label.removeAttribute("title");
      }
    }
  }

  function log(text, kind = "info", tag = null) {
    if (!consoleNode || !doc) {
      return;
    }
    const line = doc.createElement("div");
    line.className = `boot-line is-${kind}`;
    if (tag) {
      const tagNode = doc.createElement("span");
      tagNode.className = "boot-tag";
      tagNode.textContent = `[${tag}] `;
      line.append(tagNode);
    }
    line.append(String(text));
    consoleNode.append(line);
    while (consoleNode.childElementCount > BOOT_CONSOLE_MAX_LINES) {
      consoleNode.firstElementChild.remove();
    }
    consoleNode.scrollTop = consoleNode.scrollHeight;
  }

  function logProgress({ percent = 0, label = "", detail = "", error = false } = {}) {
    if (error) {
      log(detail ? `${label} — ${detail}` : label, "error", "FAIL");
      lastProgressLabel = null;
      return;
    }
    if (!label || label === lastProgressLabel) {
      return;
    }
    lastProgressLabel = label;
    if (percent >= 100) {
      log(label, "ok", " OK ");
      return;
    }
    log(label, "info", `${String(Math.round(percent)).padStart(3, " ")}%`);
  }

  function onFiles(handler) {
    filesHandler = handler;
  }

  function emitFiles(files, sourceLabel, meta = {}) {
    if (!pickersEnabled || !filesHandler) {
      return;
    }
    root?.scrollIntoView?.({ block: "nearest" });
    void filesHandler(files, sourceLabel, meta);
  }

  function bindPickers() {
    for (const button of pickButtons) {
      button.addEventListener("click", () => {
        doc.getElementById(button.dataset.pick)?.click();
      });
    }
    for (const input of [fileInput, folderInput]) {
      input?.addEventListener("change", () => {
        const files = [...(input.files ?? [])];
        input.value = "";
        emitFiles(files, input === folderInput ? "폴더" : "선택 항목");
      });
    }
  }

  function bindDropTarget() {
    if (!gate || !root) {
      return;
    }
    const view = doc.defaultView;
    const carriesFiles = (event) =>
      [...(event.dataTransfer?.types ?? [])].includes("Files");
    let depth = 0;

    // A file dropped outside the launcher must never navigate the tab away.
    for (const type of ["dragover", "drop"]) {
      view?.addEventListener(type, (event) => {
        if (carriesFiles(event)) {
          event.preventDefault();
        }
      });
    }
    gate.addEventListener("dragenter", (event) => {
      if (!carriesFiles(event)) {
        return;
      }
      depth += 1;
      if (pickersEnabled) {
        root.classList.add("is-drop-target");
      }
    });
    gate.addEventListener("dragover", (event) => {
      if (carriesFiles(event) && event.dataTransfer) {
        event.dataTransfer.dropEffect = pickersEnabled ? "copy" : "none";
      }
    });
    gate.addEventListener("dragleave", (event) => {
      if (!carriesFiles(event)) {
        return;
      }
      depth = Math.max(0, depth - 1);
      if (depth === 0) {
        root.classList.remove("is-drop-target");
      }
    });
    gate.addEventListener("drop", (event) => {
      if (!carriesFiles(event)) {
        return;
      }
      event.preventDefault();
      depth = 0;
      root.classList.remove("is-drop-target");
      if (!pickersEnabled) {
        return;
      }
      setFileStatus("waiting", "끌어다 놓은 항목에서 지원 형식을 찾고 있습니다.");
      collectDroppedRuntimeFiles(event.dataTransfer)
        .then(({ files, truncated }) => {
          emitFiles(files, "끌어다 놓은 항목", { truncated });
        })
        .catch((error) => {
          setFileStatus("error", `끌어다 놓은 항목을 읽지 못했습니다. ${String(error?.message ?? error)}`);
        });
    });
  }

  function startClock() {
    const clock = doc?.getElementById?.("tray-clock");
    if (!clock) {
      return;
    }
    const tick = () => {
      const now = new Date();
      clock.dateTime = now.toISOString();
      clock.textContent =
        `${String(now.getHours()).padStart(2, "0")}:${String(now.getMinutes()).padStart(2, "0")}`;
    };
    tick();
    clockTimer = globalThis.setInterval(tick, 15_000);
  }

  function stopClock() {
    if (clockTimer !== null) {
      globalThis.clearInterval(clockTimer);
      clockTimer = null;
    }
  }

  function renderEnvironment() {
    const report = evaluateEnvironment(doc.defaultView ?? globalThis);
    const list = doc.getElementById("env-list");
    if (list) {
      list.replaceChildren(...report.results.map((result) => environmentItem(doc, result)));
    }
    const summary = doc.getElementById("env-summary");
    if (summary) {
      summary.textContent = report.runnable
        ? `필수 ${report.requiredPassed}/${report.requiredTotal} 통과 · 선택 기능 ${report.optionalPassed}/${report.optionalTotal} 사용 가능. 이 브라우저에서 실행할 수 있습니다.`
        : "이 브라우저는 WebAssembly를 지원하지 않아 런타임을 실행할 수 없습니다. 최신 브라우저에서 다시 열어 주세요.";
    }
    log(`Windows Game Web Runtime · build ${buildId}`, "head");
    for (const result of report.results) {
      if (result.supported) {
        log(result.name, "ok", " OK ");
      } else {
        log(`${result.name} — ${result.status}`, result.required ? "error" : "warn", result.required ? "FAIL" : "SKIP");
      }
    }
    void describeStorage(doc, list);
    return report;
  }

  if (root && doc) {
    try {
      const buildNode = doc.getElementById("launcher-build");
      if (buildNode) {
        buildNode.textContent = `build ${buildId}`;
      }
      setStage("check");
      bindPickers();
      bindDropTarget();
      startClock();
      renderEnvironment();
    } catch (error) {
      console.warn("launcher presentation setup failed", error);
    }
  }

  return {
    buildId,
    stage: () => stage,
    setStage,
    setPickersEnabled,
    setFileStatus,
    renderSlots,
    log,
    logProgress,
    onFiles,
  };
}

function environmentItem(doc, result) {
  const item = doc.createElement("li");
  item.className = "env-item";
  item.dataset.env = result.id;
  item.dataset.state = result.state;

  const led = doc.createElement("span");
  led.className = "env-led";
  led.setAttribute("aria-hidden", "true");

  const body = doc.createElement("div");
  const name = doc.createElement("div");
  name.className = "env-name";
  name.textContent = result.name;
  if (result.required) {
    const badge = doc.createElement("span");
    badge.className = "env-required";
    badge.textContent = "필수";
    name.append(badge);
  }
  const description = doc.createElement("p");
  description.className = "env-desc";
  description.textContent = result.description;
  body.append(name, description);

  const status = doc.createElement("span");
  status.className = "env-status";
  status.textContent = result.status;

  item.append(led, body, status);
  return item;
}

async function describeStorage(doc, list) {
  const storage = doc.defaultView?.navigator?.storage;
  const status = list?.querySelector('[data-env="storage"] .env-status');
  if (!status || !storage?.estimate || list.querySelector('[data-env="storage"]').dataset.state !== "ok") {
    return;
  }
  try {
    const { quota, usage } = await storage.estimate();
    const free = Number(quota) - Number(usage ?? 0);
    if (Number.isFinite(free) && free > 0) {
      status.textContent = `여유 ${formatByteSize(free)}`;
    }
  } catch {
    // The estimate is informational only.
  }
}

function readBuildId(doc) {
  const value = doc?.querySelector?.('meta[name="runtime-release"]')?.content ?? "";
  return /^[a-f0-9]{12}$/.test(value) ? value : "dev";
}
