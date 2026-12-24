import { createRuntimeAudio } from "./audio.js";
import { createGamepadInputController } from "./input_controller.js";
import { createInputReplayController } from "./replay_controller.js";
import { createRecoveryStore } from "./recovery_store.js?protocol=portable-recovery-v1";
import {
  clearReleaseApplicationCaches,
  ensureLatestRelease,
  registerReleaseServiceWorker,
} from "./release_update.js";
import { createNavigationGuard } from "./navigation_guard.js";
import { browserCodeToVirtualKey, createCompatibilityRuntime } from "./runtime.js?protocol=runtime-worker-v2";
import { createCompatibilityWorkerRuntime } from "./runtime_client.js?protocol=runtime-worker-v2";
import { buildStopDetail, decodeIndirectControlTransfer } from "./debug_triage.js";
import {
  createLocalRuntimeSelection,
  readLocalRuntimeFiles,
} from "./local_file_selection.js";
import { launcher } from "./launcher.js";

const screenPanel = document.getElementById("screen-panel");
const pauseOverlay = document.getElementById("pause-overlay");
const pauseTitle = document.getElementById("pause-title");
const pauseDetail = document.getElementById("pause-detail");
const pauseResumeButton = document.getElementById("pause-resume-button");
const pauseRestartButton = document.getElementById("pause-restart-button");
const canvas = document.getElementById("screen");
const context = canvas.getContext("2d");
const koreanDecoder = new TextDecoder("euc-kr");
const urlParams = new URLSearchParams(window.location.search);
const runtimeMode = detectRuntimeMode(window.location);
const debugRuntimeEnabled = runtimeMode === "debug";
const usageAnalytics = createLocalOnlyUsageObserver();
let runtimeInstrumentationEnabled = debugRuntimeEnabled;
let runtimeInstrumentationUpdateInFlight = false;
document.documentElement.dataset.runtimeMode = runtimeMode;
let startProgressPercent = 0;
setStartProgress({
  percent: 2,
  label: "최신 버전 확인 중",
  detail: "현재 배포 버전과 브라우저 실행 환경을 확인하고 있습니다.",
});
const releaseUpdateStatus = await ensureLatestRelease({ debug: debugRuntimeEnabled });
if (releaseUpdateStatus.status === "reloading") {
  await new Promise(() => {});
}
// The licence dialogs are reachable from the landing page, so bind them before
// the runtime exists.
setupLicenseModal();
scheduleEarlyReleaseCache();
const RUNTIME_SETTINGS_KEY = "windows-game-web-runtime-settings-v2";
const RUNTIME_SETTINGS_VERSION = 2;
const DEBUG_CHECKPOINT_DB_NAME = "windows-game-web-runtime-checkpoints";
const DEBUG_CHECKPOINT_DB_VERSION = 1;
const DEBUG_CHECKPOINT_STORE_NAME = "checkpoints";
const LOCAL_CHECKPOINT_ID = "local-checkpoint";
const AUTO_RECOVERY_INTERVAL_MS = debugRuntimeEnabled && urlParams.has("recoveryIntervalMs")
  ? clampInteger(urlParams.get("recoveryIntervalMs"), 1_000, 60_000, 10_000)
  : 10_000;
const AUTO_RECOVERY_FIRST_CAPTURE_DELAY_MS = Math.min(5_000, AUTO_RECOVERY_INTERVAL_MS);
const AUTO_RECOVERY_VALIDATION_MS = debugRuntimeEnabled && urlParams.has("recoveryValidationMs")
  ? clampInteger(urlParams.get("recoveryValidationMs"), 250, 10_000, 2_500)
  : 2_500;
const AUTO_RECOVERY_MAX_GENERATIONS = 6;
const AUTO_RECOVERY_INPUT_IDLE_MS = 1_800;
const AUTO_RECOVERY_DEFER_MS = 750;
const DEFAULT_RUNTIME_SETTINGS = Object.freeze({
  fieldFrameMs: 49,
  textOverlayMode: "auto",
  textOverlayFont: "gulim",
  textOverlayScale: 100,
  audioGainPercent: 100,
  bgmGainPercent: 100,
  sfxGainPercent: 100,
  autoRecovery: true,
  gamepadEnabled: true,
  gamepadAButton: 0,
  gamepadBButton: 1,
  gamepadXButton: 2,
  screenWakeLock: true,
  renderDebug: false,
});
const runtimeSettings = readInitialRuntimeSettings();
let renderDebugEnabled =
  debugRuntimeEnabled && (runtimeSettings.renderDebug || urlParams.has("debug"));
const testHooksEnabled = debugRuntimeEnabled && urlParams.has("testHooks");
const explicitRuntimeSeed = debugRuntimeEnabled ? parseRuntimeSeed(urlParams.get("seed")) : null;
const deterministicRuntime = debugRuntimeEnabled && ["1", "true", "yes"].includes(
  String(urlParams.get("deterministic") ?? "").toLowerCase(),
);
const runtimeSeed =
  explicitRuntimeSeed ?? (deterministicRuntime ? 0 : createRuntimeSeed());
const runtimeSeedSource =
  explicitRuntimeSeed === null ? (deterministicRuntime ? "deterministic" : "random") : "url";
const runtimeClockMode = "external";
const useWorkerRuntime =
  typeof Worker !== "undefined" && !testHooksEnabled && !urlParams.has("mainThreadRuntime");
const frameStepBudget = Math.max(
  1000,
  Math.min(
    1_000_000,
    Number(debugRuntimeEnabled ? urlParams.get("steps") : null) || 1_000_000,
  ),
);
let targetFrameMs = runtimeSettings.fieldFrameMs;

window.RUNTIME_INPUT_STATE = {
  keys: {},
  events: [],
};
const INPUT_EVENT_HISTORY_LIMIT = 2_000;
const activeInputSources = new Map();
const touchButtonCodeMap = {
  select: ["Enter", "KeyZ"],
  cancel: ["Escape", "KeyX"],
  skill: ["KeyC"],
};
const keyboardActionCodeMap = {
  KeyZ: ["Enter", "KeyZ"],
  KeyX: ["Escape", "KeyX"],
};
const joystickCodeMap = {
  left: "ArrowLeft",
  right: "ArrowRight",
  up: "ArrowUp",
  down: "ArrowDown",
};
const JOYSTICK_DEAD_ZONE_RATIO = 0.28;
const JOYSTICK_DIAGONAL_ENTER_RATIO = 0.62;
const JOYSTICK_DIAGONAL_EXIT_RATIO = 0.48;
window.RUNTIME_RENDER_STATUS = {
  ok: false,
  mode: "wasm-runtime",
  runtimeMode,
  clockMode: runtimeClockMode,
  reason: "loading",
  paused: true,
  autoPausedReason: "awaiting-start",
  staticFrameSwap: false,
  runtimeSeed,
  runtimeSeedSource,
  instrumentationEnabled: runtimeInstrumentationEnabled,
  executionProfile: runtimeInstrumentationEnabled ? "diagnostic" : "fast",
};
setStartProgress({
  percent: 3,
  label: "브라우저 환경 확인 중",
  detail: "모바일 브라우저에서 실행 가능한 기능을 확인하고 있습니다.",
});

const localFileSelection = await waitForLocalRuntimeFiles();
const runtimeOptions = {
  wasmUrl: "./windows_game_web_runtime.wasm",
  localAssets: localFileSelection.runtimeAssets,
};
let runtime = null;
try {
  setStartProgress({
    percent: 5,
    label: useWorkerRuntime ? "워커 런타임 준비 중" : "런타임 준비 중",
    detail: useWorkerRuntime
      ? "게임 실행을 백그라운드 스레드에서 준비하고 있습니다."
      : "게임 실행 환경을 현재 화면 스레드에서 준비하고 있습니다.",
  });
  runtime = await createConfiguredRuntime(setStartProgress);
} catch (error) {
  usageAnalytics.reportRuntimeError("preparation");
  showStartPreparationError(error);
  throw error;
}
setStartProgress({
  percent: 94,
  label: "화면 구성 중",
  detail: "조작 버튼, 세이브 패널, 설정 패널을 연결하고 있습니다.",
});

const recoveryStore = createRecoveryStore({
  gameDataFingerprint: runtime.gameDataFingerprint?.(),
  schemaVersion: runtime.portableRecoverySchemaVersion?.(),
  maxGenerations: AUTO_RECOVERY_MAX_GENERATIONS,
});
await recoveryStore.initialize();
let recoveryRecords = await recoveryStore.list().catch(() => []);

let paused = true;
let autoPausedReason = "awaiting-start";
let gameStarted = false;
let hiddenAutoPaused = false;
let lastPauseCommandRevision = 0;
let startGateRetryTimer = null;
let paintLoopStarted = false;
let lastRunStatus = 0;
let budgetStallCount = 0;
let lastReleaseSaveRefreshFrame = -1;
let lastRuntimeExitSignalFrame = null;
let lastRuntimeExitSignalAt = 0;
let runtimeRestarting = false;
let diagnosticCheckpointAvailable = false;
let recoveryCaptureTimer = null;
let recoveryCaptureInFlight = false;
let recoveryRestoreInFlight = false;
let recoveryPreviewUrls = [];
let lastRecoveryCandidateFrame = -1;
let lastRecoveryInteractionAt = performance.now();
let lastRecoveryCaptureDurationMs = null;
let recoveryInputGeneration = 0;
let lastCapturedRecoveryInputGeneration = -1;
let recoveryCapturesThisSession = 0;
let wakeLockSentinel = null;
let wakeLockRequest = null;
const statusHistory = [];
const supportIssues = [];
const navigationGuard = createNavigationGuard({
  shouldConfirm: () =>
    gameStarted &&
    !runtimeRestarting &&
    autoPausedReason !== "game-exited",
});

window.RUNTIME_STATUS_HISTORY = () => statusHistory.slice();
window.RUNTIME_CAPTURE = debugRuntimeEnabled ? captureDebugSnapshot : captureUserScreenshot;
attachRuntimeReferences();
window.RUNTIME_SAVE_STATUS = runtime.savePersistenceStatus?.();
const audio = createRuntimeAudio({
  soundFontBytes: localFileSelection.soundFont,
  userGain: runtimeSettings.audioGainPercent / 100,
  bgmGain: runtimeSettings.bgmGainPercent / 100,
  sfxGain: runtimeSettings.sfxGainPercent / 100,
});
window.RUNTIME_AUDIO = audio;
window.RUNTIME_AUDIO_STATUS = audio.snapshot();
updateSoundFontIndicator(window.RUNTIME_AUDIO_STATUS);
setupTouchControls();
setupGamepadButtonOptions();
const gamepadInput = createGamepadInputController({
  setCodes: (codes, down, source) => setInputCodes(codes, down, source),
  isActive: () => gameStarted && !paused && document.visibilityState === "visible",
  mapping: gamepadMappingFromSettings(),
  onStatus: updateGamepadStatus,
});
const inputReplay = debugRuntimeEnabled
  ? createInputReplayController({
      tickCount: () => runtime.tickCount(),
      frameCounter: () => runtime.frameCounter(),
      eip: () => runtime.eip(),
      sendInput: (code, down, source) => setInputCode(code, down, source),
      isPaused: () => paused,
      metadata: () => ({
        runtimeSeed,
        runtimeSeedSource,
        checkpointFingerprint: runtime.checkpointFingerprint?.() ?? null,
        gameDataFingerprint: runtime.gameDataFingerprint?.() ?? null,
        settings: { ...runtimeSettings },
      }),
      onState: updateReplayStatus,
    })
  : null;
setupReleasePanel();
setupFullscreenControl();
let soundFontReadyForStart = false;
setStartProgress({
  percent: 96,
  label: "사운드폰트 로드 중",
  detail: "BGM 재생에 사용할 MIDI 사운드폰트를 불러오고 검증하고 있습니다.",
});
try {
  soundFontReadyForStart = await preloadSoundFontForStart();
} catch (error) {
  console.warn("optional local soundfont disabled", error);
  setStartProgress({
    percent: 99,
    label: "기본 오디오 사용",
    detail: "선택한 사운드폰트를 사용할 수 없어 브라우저 기본 합성음으로 시작합니다.",
  });
}
setStartProgress({
  percent: 99,
  label: "시작 준비 완료 중",
  detail: "사용자 시작 입력을 기다릴 준비를 마무리하고 있습니다.",
});

if (debugRuntimeEnabled) {
  window.RUNTIME_TOGGLE_PAUSE = () => togglePause();
  window.RUNTIME_PAUSE = (reason = "manual") => setPaused(true, reason);
  window.RUNTIME_RESUME = () => setPaused(false, null);
  window.RUNTIME_RUNTIME_SETTINGS = () => ({ ...runtimeSettings });
  window.RUNTIME_GRAPHICS_DIAGNOSTICS = () =>
    graphicsDiagnostics(runtime.renderDebug(), runtime.textOverlay());
  window.RUNTIME_SAVE_STATE = (name = "slot-1") => runtime.debugStateSave(name);
  window.RUNTIME_LOAD_STATE = async (name = "slot-1") => {
    const loaded = await runtime.debugStateLoad(name);
    audio.handleEvents(runtime.drainAudioEvents());
    window.RUNTIME_AUDIO_STATUS = audio.snapshot();
    updateSoundFontIndicator(window.RUNTIME_AUDIO_STATUS);
    return loaded;
  };
  window.RUNTIME_DELETE_STATE = (name = "slot-1") => runtime.debugStateDelete(name);
  window.RUNTIME_STATE_SLOTS = () => runtime.debugStateSlots();
  window.RUNTIME_TRACE_START = async (label = "trace") => {
    await setRuntimeInstrumentationEnabled(true);
    return runtime.traceStart(label);
  };
  window.RUNTIME_TRACE_PROBE_START = async (label = "probe") => {
    await setRuntimeInstrumentationEnabled(true);
    return runtime.traceProbeStart(label);
  };
  window.RUNTIME_TRACE_PROBE_STOP = () => runtime.traceProbeStop();
  window.RUNTIME_TRACE_VALUE_PROBE_START = async (config = {}) => {
    await setRuntimeInstrumentationEnabled(true);
    return runtime.traceValueProbeStart(config);
  };
  window.RUNTIME_TRACE_VALUE_PROBE_STOP = () => runtime.traceValueProbeStop();
  window.RUNTIME_TRACE_STOP = () => runtime.traceStop();
  window.RUNTIME_TRACE_CLEAR = () => runtime.traceClear();
  window.RUNTIME_TRACE_EXPORT = (options = {}) => exportRuntimeTrace(options);
  window.RUNTIME_REPLAY_START = (label = "input-replay") => inputReplay.start(label);
  window.RUNTIME_REPLAY_STOP = () => inputReplay.stop();
  window.RUNTIME_REPLAY_EXPORT = () => exportInputReplay();
  window.RUNTIME_REPLAY_PLAY = (replay = null) => inputReplay.play(replay ?? inputReplay.status().replay);
}

function setStartProgress(progress = {}) {
  const nextPercent = Math.max(0, Math.min(100, Math.round(Number(progress.percent) || 0)));
  const previousPercent = startProgressPercent;
  const percent = progress.error ? nextPercent : Math.max(startProgressPercent, nextPercent);
  const updateText = Boolean(progress.error) || nextPercent >= previousPercent || percent >= 100;
  startProgressPercent = percent;
  const label = String(progress.label ?? "준비 중");
  const detail = String(progress.detail ?? "");
  if (updateText) {
    launcher.logProgress({ percent, label, detail, error: Boolean(progress.error) });
  }
  const progressRoot = document.getElementById("start-progress");
  const labelNode = document.getElementById("start-progress-label");
  const percentNode = document.getElementById("start-progress-percent");
  const track = document.getElementById("start-progress-track");
  const detailNode = document.getElementById("start-progress-detail");
  const button = document.getElementById("start-game-button");
  const fastButton = document.getElementById("start-fast-game-button");
  progressRoot?.classList.toggle("is-error", Boolean(progress.error));
  if (labelNode && updateText) {
    labelNode.textContent = label;
  }
  if (percentNode) {
    percentNode.textContent = progress.error ? "오류" : `${percent}%`;
  }
  if (track) {
    track.style.setProperty("--start-progress", `${percent}%`);
    track.setAttribute("aria-valuenow", String(percent));
  }
  if (detailNode && updateText) {
    detailNode.textContent = detail;
  }
  if (button?.disabled && !progress.error) {
    button.textContent = percent >= 100
      ? debugRuntimeEnabled
        ? "정밀 디버그"
        : "시작하기"
      : `준비 중 ${percent}%`;
  }
  if (fastButton?.disabled && !progress.error) {
    fastButton.textContent = percent >= 100 ? "고속 실행" : `준비 중 ${percent}%`;
  }
}

function showStartPreparationError(error) {
  const message = String(error?.message ?? error);
  const staleReleaseCsp = isStaleReleaseCspError(message);
  const networkFailure = /failed to fetch|networkerror|load failed|network/i.test(message);
  launcher.setStage("error");
  setStartProgress({
    percent: Math.max(startProgressPercent, 1),
    label: "준비 실패",
    detail: staleReleaseCsp
      ? "이전 배포 캐시가 감지되었습니다. 업데이트 적용을 누르면 최신 실행 환경으로 다시 시작합니다."
      : networkFailure
        ? `네트워크 상태를 확인한 뒤 다시 시도해 주세요. ${message}`
        : `런타임을 준비하지 못했습니다. 고른 파일이 호환 대상인지 확인한 뒤 다시 시도해 주세요. ${message}`,
    error: true,
  });
  const button = document.getElementById("start-game-button");
  const fastButton = document.getElementById("start-fast-game-button");
  if (fastButton) {
    fastButton.disabled = true;
  }
  if (button) {
    button.disabled = false;
    button.textContent = staleReleaseCsp ? "업데이트 적용" : "새로고침";
    button.dataset.startGateBound = "1";
    button.addEventListener(
      "click",
      () => {
        if (staleReleaseCsp) {
          void clearReleaseApplicationCacheAndReload(button);
          return;
        }
        window.location.reload();
      },
      { once: true },
    );
  }
  window.RUNTIME_RENDER_STATUS = {
    ...window.RUNTIME_RENDER_STATUS,
    ok: false,
    reason: "preparation-error",
    paused: true,
    autoPausedReason: "preparation-error",
    error: message,
  };
}

function isStaleReleaseCspError(message) {
  return !debugRuntimeEnabled &&
    /WebAssembly\.instantiate/i.test(message) &&
    /(Content Security Policy|script-src|unsafe-eval)/i.test(message);
}

async function clearReleaseApplicationCacheAndReload(button) {
  button.disabled = true;
  button.textContent = "업데이트 적용 중";
  setStartProgress({
    percent: Math.max(startProgressPercent, 1),
    label: "업데이트 적용 중",
    detail: "오래된 실행 파일 캐시를 정리하고 있습니다. 세이브와 자동 복구 데이터는 유지됩니다.",
  });
  try {
    await clearReleaseApplicationCaches({ unregister: true });
  } catch (error) {
    console.warn("release application cache reset failed", error);
  }
  const refreshUrl = new URL(window.location.href);
  refreshUrl.searchParams.set("release-refresh", String(Date.now()));
  window.location.replace(refreshUrl.toString());
}

async function createConfiguredRuntime(onProgress = null) {
  const nextRuntime = useWorkerRuntime
    ? await createCompatibilityWorkerRuntime({
        runtimeOptions,
        runtimeSeed,
        runtimeSeedSource,
        runtimeMode,
        instrumentationEnabled: runtimeInstrumentationEnabled,
        settings: runtimeSettings,
        renderDebugEnabled: runtimeInstrumentationEnabled && renderDebugEnabled,
        frameStepBudget,
        onProgress,
      })
    : await createCompatibilityRuntime({ ...runtimeOptions, onProgress });
  if (!nextRuntime.isWorkerRuntime) {
    nextRuntime.seedTime(runtimeSeed);
  }
  if (nextRuntime.setInstrumentationEnabled) {
    await Promise.resolve(
      nextRuntime.setInstrumentationEnabled(runtimeInstrumentationEnabled),
    );
  } else {
    nextRuntime.setApiCallLoggingEnabled?.(runtimeInstrumentationEnabled);
    nextRuntime.setRuntimeDiagnosticsEnabled?.(runtimeInstrumentationEnabled);
  }
  nextRuntime.setRenderDebugEnabled(runtimeInstrumentationEnabled && renderDebugEnabled);
  return nextRuntime;
}

function attachRuntimeReferences() {
  if (debugRuntimeEnabled) {
    window.RUNTIME_CAPTURE_DEBUG = captureDebugSnapshot;
    window.RUNTIME_EXPORT_DEBUG = exportDebugSnapshot;
    window.RUNTIME_RUNTIME = publicRuntime(runtime);
  }
  if (testHooksEnabled) {
    window.RUNTIME_DEBUG_RUNTIME = runtime;
    window.RUNTIME_DEBUG_TRIAGE = {
      buildStopDetail,
      decodeIndirectControlTransfer,
    };
  }
  window.RUNTIME_SAVE_STATUS = runtime.savePersistenceStatus?.();
}

function detectRuntimeMode(location) {
  const hostname = (location.hostname || "").toLowerCase();
  if (
    hostname === "localhost" ||
    hostname === "127.0.0.1" ||
    hostname === "[::1]" ||
    hostname === "::1" ||
    hostname.endsWith(".local") ||
    hostname === ""
  ) {
    return "debug";
  }
  return "release";
}

function publicRuntime(runtime) {
  return {
    isWorkerRuntime: runtime.isWorkerRuntime === true,
    runFrame: runtime.runFrame.bind(runtime),
    runSteps: runtime.runSteps.bind(runtime),
    advanceTime: runtime.advanceTime.bind(runtime),
    seedTime: runtime.seedTime.bind(runtime),
    setWallClockTime: runtime.setWallClockTime.bind(runtime),
    setAutoAdvanceMs: runtime.setAutoAdvanceMs.bind(runtime),
    checkpointFingerprint: runtime.checkpointFingerprint?.bind(runtime),
    gameDataFingerprint: runtime.gameDataFingerprint?.bind(runtime),
    portableRecoverySchemaVersion: runtime.portableRecoverySchemaVersion?.bind(runtime),
    setKeyCode: runtime.setKeyCode.bind(runtime),
    keyDown: runtime.keyDown.bind(runtime),
    setRenderDebugEnabled: runtime.setRenderDebugEnabled.bind(runtime),
    setInstrumentationEnabled: runtime.setInstrumentationEnabled?.bind(runtime),
    setRuntimeDiagnosticsEnabled: runtime.setRuntimeDiagnosticsEnabled?.bind(runtime),
    frameCounter: runtime.frameCounter.bind(runtime),
    saveRevision: runtime.saveRevision?.bind(runtime),
    executedSteps: runtime.executedSteps.bind(runtime),
    tickCount: runtime.tickCount.bind(runtime),
    eip: runtime.eip.bind(runtime),
    registers: runtime.registers.bind(runtime),
    stackU32: runtime.stackU32.bind(runtime),
    peekU8: runtime.peekU8.bind(runtime),
    peekU16: runtime.peekU16.bind(runtime),
    peekU32: runtime.peekU32.bind(runtime),
    frame: runtime.frame.bind(runtime),
    renderDebug: runtime.renderDebug.bind(runtime),
    textOverlay: runtime.textOverlay.bind(runtime),
    drainAudioEvents: runtime.drainAudioEvents.bind(runtime),
    resourceStats: runtime.resourceStats?.bind(runtime),
    traceStart: runtime.traceStart?.bind(runtime),
    traceProbeStart: runtime.traceProbeStart?.bind(runtime),
    traceProbeStop: runtime.traceProbeStop?.bind(runtime),
    traceValueProbeStart: runtime.traceValueProbeStart?.bind(runtime),
    traceValueProbeStop: runtime.traceValueProbeStop?.bind(runtime),
    traceStop: runtime.traceStop?.bind(runtime),
    traceClear: runtime.traceClear?.bind(runtime),
    traceExport: runtime.traceExport?.bind(runtime),
    lastRun: runtime.lastRun.bind(runtime),
    syncSaveFiles: runtime.syncSaveFiles.bind(runtime),
    saveSlots: runtime.saveSlots.bind(runtime),
    exportSaveSlotFile: runtime.exportSaveSlotFile.bind(runtime),
    importSaveSlotFile: runtime.importSaveSlotFile.bind(runtime),
    deleteSaveSlot: runtime.deleteSaveSlot.bind(runtime),
    debugStateSave: runtime.debugStateSave.bind(runtime),
    debugStateLoad: runtime.debugStateLoad.bind(runtime),
    debugStateDelete: runtime.debugStateDelete.bind(runtime),
    debugStateSlots: runtime.debugStateSlots.bind(runtime),
    debugCheckpointExport: runtime.debugCheckpointExport?.bind(runtime),
    debugCheckpointImport: runtime.debugCheckpointImport?.bind(runtime),
    portableRecoveryExport: runtime.portableRecoveryExport?.bind(runtime),
    portableRecoveryImport: runtime.portableRecoveryImport?.bind(runtime),
    savePersistenceStatus: runtime.savePersistenceStatus.bind(runtime),
  };
}

function parseRuntimeSeed(value) {
  if (value === null || value === "") {
    return null;
  }
  const number = Number(value);
  if (!Number.isFinite(number)) {
    return null;
  }
  return Math.trunc(number) >>> 0;
}

function createRuntimeSeed() {
  const randomWords = new Uint32Array(1);
  if (window.crypto?.getRandomValues) {
    window.crypto.getRandomValues(randomWords);
  } else {
    randomWords[0] = Math.floor(Math.random() * 0x1_0000_0000) >>> 0;
  }
  return (
    randomWords[0] ^
    (Date.now() >>> 0) ^
    (Math.floor(performance.now() * 1000) >>> 0)
  ) >>> 0;
}

function createLocalOnlyUsageObserver() {
  const noop = () => {};
  return {
    markRuntimeReady: noop,
    reportRuntimeError: noop,
    startSession: noop,
    setPlaying: noop,
    endSession: noop,
  };
}

function waitForLocalRuntimeFiles() {
  const fileInput = document.getElementById("runtime-files-input");
  const folderInput = document.getElementById("runtime-folder-input");
  if (!fileInput || !folderInput) {
    return Promise.reject(new Error("로컬 파일 또는 폴더 선택 입력을 찾을 수 없습니다."));
  }
  let game = null;
  let selection = null;
  let reading = false;
  launcher.setStage("select");
  launcher.setGameSelectionEnabled(true);
  setStartProgress({
    percent: 4,
    label: "게임 선택 대기 중",
    detail: "실행할 게임을 고르면 필요한 파일 형식을 안내합니다.",
  });
  // The visitor can come back and pick another game until the files are read.
  launcher.onGameChosen((chosen) => {
    if (reading) {
      return;
    }
    if (chosen.id !== game?.id) {
      game = chosen;
      selection = createLocalRuntimeSelection(game.files);
      launcher.showTarget(game);
      launcher.log(`대상 — ${game.title}`, "ok", " OK ");
    }
    launcher.renderSlots(selection.snapshot());
    launcher.setStage("mount");
    launcher.setPickersEnabled(true);
    launcher.setFileStatus(
      "waiting",
      "파일 여러 개 또는 파일이 든 폴더를 넣어 주세요. 한 번에 다 넣지 않아도 됩니다.",
    );
    setStartProgress({
      percent: 4,
      label: "로컬 파일 또는 폴더 선택 대기 중",
      detail: "필요한 파일은 서버로 보내지 않고 이 브라우저 탭 안에서만 읽습니다.",
    });
  });
  return new Promise((resolve) => {
    launcher.onFiles(async (files, sourceLabel, { truncated = false } = {}) => {
      if (reading || !selection) {
        return;
      }
      launcher.setFileStatus("waiting", `${sourceLabel}의 로컬 파일을 확인하고 있습니다.`);
      try {
        const added = selection.add(files);
        const snapshot = selection.snapshot();
        launcher.renderSlots(snapshot);
        if (!added.accepted.length) {
          launcher.setFileStatus(
            "error",
            truncated
              ? `${sourceLabel}이 너무 커서 일부만 살펴봤습니다. 게임 파일이 든 폴더를 직접 넣어 주세요.`
              : `${sourceLabel}에서 지원 형식(${formatLocalExtensions(game.files.map((file) => file.extension))})을 찾지 못했습니다.`,
          );
          return;
        }
        if (!snapshot.complete) {
          launcher.setFileStatus(
            "waiting",
            `${formatLocalExtensions(added.accepted)} 확인. 남은 필수 형식: ${formatLocalExtensions(snapshot.missing)}`,
          );
          return;
        }
        reading = true;
        launcher.setPickersEnabled(false);
        const loaded = await readLocalRuntimeFiles(selection.files());
        launcher.setFileStatus(
          "ready",
          loaded.soundFont
            ? "필수 파일과 SF2를 브라우저 메모리로 읽었습니다."
            : "필수 파일을 브라우저 메모리로 읽었습니다.",
        );
        launcher.setStage("boot");
        resolve(loaded);
      } catch (error) {
        reading = false;
        launcher.setPickersEnabled(true);
        launcher.setFileStatus("error", String(error?.message ?? error));
      }
    });
  });
}

function formatLocalExtensions(extensions) {
  return extensions.map((extension) => extension.slice(1).toUpperCase()).join(", ");
}

function scheduleEarlyReleaseCache() {
  // Warm the offline cache while the visitor is still choosing files so the
  // runtime boots from disk afterwards. Skipped on metered connections.
  if (releaseUpdateStatus.status !== "current" || navigator.connection?.saveData) {
    return;
  }
  const register = () => void registerReleaseServiceWorker({ debug: debugRuntimeEnabled });
  if (typeof window.requestIdleCallback === "function") {
    window.requestIdleCallback(register, { timeout: 4_000 });
  } else {
    window.setTimeout(register, 1_500);
  }
}

function sampleColors(rgba) {
  const seen = new Set();
  for (let index = 0; index < rgba.length; index += 4096) {
    seen.add((rgba[index] << 16) | (rgba[index + 1] << 8) | rgba[index + 2]);
    if (seen.size > 32) {
      break;
    }
  }
  return seen.size;
}

function drawRuntimeFrame(reason, runStatus) {
  const lastRun = runtimeInstrumentationEnabled ? runtime.lastRun() : null;
  const renderDebug =
    runtimeInstrumentationEnabled && renderDebugEnabled ? runtime.renderDebug() : null;
  const frame = runtime.frame();
  const textOverlay = runtime.textOverlay();
  window.RUNTIME_SAVE_STATUS = runtime.savePersistenceStatus?.();
  if (!frame) {
    window.RUNTIME_RENDER_STATUS = {
      ok: false,
      mode: "wasm-runtime",
      runtimeMode,
      clockMode: runtimeClockMode,
      reason,
      runStatus,
      lastRun,
      paused,
      autoPausedReason,
      staticFrameSwap: false,
      runtimeSeed,
      runtimeSeedSource,
      instrumentationEnabled: runtimeInstrumentationEnabled,
      executionProfile: runtimeInstrumentationEnabled ? "diagnostic" : "fast",
      frameCounter: runtime.frameCounter(),
      tickCount: runtime.tickCount(),
      executedSteps: runtime.executedSteps(),
      settings: { ...runtimeSettings },
      renderDebug,
      audio: window.RUNTIME_AUDIO_STATUS,
      save: window.RUNTIME_SAVE_STATUS,
    };
    return false;
  }

  if (canvas.width !== frame.width || canvas.height !== frame.height) {
    canvas.width = frame.width;
    canvas.height = frame.height;
  }
  context.putImageData(new ImageData(frame.rgba, frame.width, frame.height), 0, 0);
  drawTextOverlays(textOverlay, frame);
  window.RUNTIME_RENDER_STATUS = {
    ok: true,
    mode: "wasm-runtime",
    runtimeMode,
    clockMode: runtimeClockMode,
    reason,
    runStatus,
    lastRun,
    paused,
    autoPausedReason,
    staticFrameSwap: false,
    runtimeSeed,
    runtimeSeedSource,
    instrumentationEnabled: runtimeInstrumentationEnabled,
    executionProfile: runtimeInstrumentationEnabled ? "diagnostic" : "fast",
    width: frame.width,
    height: frame.height,
    frameCounter: frame.frameCounter,
    tickCount: runtime.tickCount(),
    executedSteps: runtime.executedSteps(),
    settings: { ...runtimeSettings },
    sampledColors: sampleColors(frame.rgba),
    renderDebug,
    audio: window.RUNTIME_AUDIO_STATUS,
    save: window.RUNTIME_SAVE_STATUS,
  };
  maybeRefreshReleaseSaveView(frame.frameCounter);
  return true;
}

function setPaused(nextPaused, reason) {
  if (!nextPaused && isTerminalPauseReason(autoPausedReason)) {
    updatePausePresentation();
    return paused;
  }
  paused = Boolean(nextPaused);
  autoPausedReason = nextPaused ? normalizeAutoPausedReason(reason) : null;
  if (autoPausedReason === "game-exited") {
    stopAutoRecoveryCapture();
    recoveryStore.markSessionClean();
    usageAnalytics.endSession("game_exit");
  } else {
    usageAnalytics.setPlaying(!paused);
  }
  navigationGuard.sync();
  if (runtime.isWorkerRuntime) {
    lastPauseCommandRevision = Number(
      runtime.setPaused(paused, autoPausedReason) ?? lastPauseCommandRevision,
    );
  } else if (!nextPaused) {
    resetRuntimeScheduler();
  }
  updatePausePresentation();
  syncAudioPauseState();
  if (paused) {
    gamepadInput?.releaseAll();
  }
  void syncWakeLock();
  drawRuntimeFrame(nextPaused ? "paused" : "runtime-resumed", lastRunStatus);
  return paused;
}

function togglePause() {
  if (paused && isTerminalPauseReason(autoPausedReason)) {
    updatePausePresentation();
    return paused;
  }
  return setPaused(!paused, paused ? null : "manual");
}

function updatePausePresentation() {
  const visible = gameStarted && paused;
  screenPanel?.classList.toggle("is-paused", visible);
  pauseOverlay?.setAttribute("aria-hidden", visible ? "false" : "true");
  const state = pausePresentationState();
  if (pauseTitle) {
    pauseTitle.textContent = state.title;
  }
  if (pauseDetail) {
    pauseDetail.textContent = state.detail;
  }
  if (pauseResumeButton) {
    pauseResumeButton.hidden = !state.resumeVisible;
    pauseResumeButton.disabled = state.busy;
  }
  if (pauseRestartButton) {
    pauseRestartButton.hidden = !state.restartVisible;
    pauseRestartButton.disabled = state.busy;
    pauseRestartButton.textContent = state.busy ? "처리 중" : "다시 시작";
  }
}

function pausePresentationState() {
  if (autoPausedReason === "game-exited") {
    return {
      title: "게임 종료",
      detail: "게임이 종료되었습니다. 다시 시작하면 처음 화면부터 실행합니다.",
      resumeVisible: false,
      restartVisible: true,
      busy: false,
    };
  }
  if (autoPausedReason === "restarting") {
    return {
      title: "재시작 중",
      detail: "런타임을 새로 준비하고 있습니다.",
      resumeVisible: false,
      restartVisible: true,
      busy: true,
    };
  }
  if (autoPausedReason === "hidden-tab") {
    return {
      title: "일시정지",
      detail: "탭이 다시 활성화되면 자동으로 재개합니다.",
      resumeVisible: true,
      restartVisible: true,
      busy: false,
    };
  }
  if (String(autoPausedReason ?? "").startsWith("runtime-stop-status") || autoPausedReason === "step-budget-stall") {
    return {
      title: "런타임 정지",
      detail: "재개할 수 있습니다. 같은 위치에서 다시 멈추면 다시 시작하세요.",
      resumeVisible: true,
      restartVisible: true,
      busy: false,
    };
  }
  return {
    title: "일시정지",
    detail: "F8 또는 재개를 누르면 계속합니다.",
    resumeVisible: true,
    restartVisible: true,
    busy: false,
  };
}

function isTerminalPauseReason(reason) {
  return reason === "game-exited" || reason === "restarting";
}

function normalizeAutoPausedReason(reason, state = null) {
  const text = String(reason ?? "");
  if (
    (text === "step-budget-stall" || text.startsWith("runtime-stop-status")) &&
    hasRecentRuntimeExitSignal(state)
  ) {
    return "game-exited";
  }
  return reason ?? null;
}

function hasRecentRuntimeExitSignal(state = null) {
  if (lastRuntimeExitSignalFrame === null) {
    return false;
  }
  const frameCounter = Number(state?.frameCounter ?? runtime.frameCounter?.() ?? 0);
  const frameDistance = Math.abs(frameCounter - lastRuntimeExitSignalFrame);
  const elapsedMs = performance.now() - lastRuntimeExitSignalAt;
  return frameDistance <= 4 || elapsedMs <= 2200;
}

function syncAudioPauseState() {
  const action = paused ? audio.pause?.bind(audio) : audio.resume?.bind(audio);
  if (!action || !gameStarted) {
    return;
  }
  action()
    .catch?.((error) => console.warn("audio pause state sync failed", error))
    ?.finally?.(() => {
      window.RUNTIME_AUDIO_STATUS = audio.snapshot();
      updateSoundFontIndicator(window.RUNTIME_AUDIO_STATUS);
    });
}

async function captureUserScreenshot() {
  const timestamp = new Date().toISOString().replace(/[:.]/g, "-");
  const pngBlob = await canvasPngBlob();
  if (!pngBlob) {
    throw new Error("현재 게임 화면을 캡처할 수 없습니다.");
  }
  downloadBlob(`runtime-screen-${timestamp}.png`, pngBlob);
  return { timestamp, byteLength: pngBlob.size };
}

async function exportSupportFile() {
  const button = document.getElementById("setting-support-export");
  if (button) {
    button.disabled = true;
    button.textContent = "지원 파일 생성 중";
  }
  try {
    const timestamp = new Date().toISOString();
    const [resourceStats, saveSlots] = await Promise.all([
      Promise.resolve(runtime.resourceStats?.()).catch(() => null),
      Promise.resolve(runtime.saveSlots?.()).catch(() => []),
    ]);
    const screenshotPngDataUrl = canvas.width && canvas.height
      ? canvas.toDataURL("image/png")
      : null;
    const renderStatus = window.RUNTIME_RENDER_STATUS ?? {};
    const supportFile = {
      schema: "runtime-support-v1",
      timestamp,
      page: `${window.location.origin}${window.location.pathname}`,
      environment: {
        userAgent: navigator.userAgent,
        language: navigator.language,
        platform: navigator.userAgentData?.platform ?? navigator.platform ?? null,
        viewport: {
          width: window.innerWidth,
          height: window.innerHeight,
          devicePixelRatio: window.devicePixelRatio,
        },
        hardwareConcurrency: navigator.hardwareConcurrency ?? null,
        deviceMemoryGiB: navigator.deviceMemory ?? null,
        visibility: document.visibilityState,
      },
      runtime: {
        mode: runtimeMode,
        worker: runtime.isWorkerRuntime === true,
        executionProfile: runtimeInstrumentationEnabled ? "diagnostic" : "fast",
        seedSource: runtimeSeedSource,
        frameCounter: runtime.frameCounter(),
        tickCount: runtime.tickCount(),
        executedSteps: runtime.executedSteps(),
        eip: hex(runtime.eip()),
        runStatus: renderStatus.runStatus ?? null,
        reason: renderStatus.reason ?? null,
        paused,
        autoPausedReason,
        checkpointFingerprint: runtime.checkpointFingerprint?.() ?? null,
        gameDataFingerprint: runtime.gameDataFingerprint?.() ?? null,
        resourceStats,
      },
      settings: { ...runtimeSettings },
      timing: summarizeRecentTiming(statusHistory),
      recentTiming: statusHistory.slice(-180).map(compactSupportTimingSample),
      audio: audio.snapshot(),
      saves: Array.from(saveSlots ?? []).map(compactSupportSaveSlot),
      recovery: window.RUNTIME_RECOVERY_STATUS ?? null,
      gamepad: window.RUNTIME_GAMEPAD_STATUS ?? null,
      pwa: window.RUNTIME_PWA_STATUS ?? null,
      recentIssues: supportIssues.slice(),
      screenshotPngDataUrl,
    };
    const fileTimestamp = timestamp.replace(/[:.]/g, "-");
    downloadBlob(
      `runtime-support-${fileTimestamp}.json`,
      new Blob([JSON.stringify(supportFile, null, 2)], { type: "application/json" }),
    );
    return supportFile;
  } finally {
    if (button) {
      button.disabled = false;
      button.textContent = "지원 파일 내보내기";
    }
  }
}

function compactSupportTimingSample(sample) {
  return {
    frameCounter: Number(sample?.frameCounter ?? sample?.frame ?? 0),
    tickCount: Number(sample?.tickCount ?? 0),
    stepDelta: Number(sample?.stepDelta ?? 0),
    tickDeltaMs: Number(sample?.tickDeltaMs ?? 0),
    runMs: Number(sample?.runMs ?? 0),
    drawMs: Number(sample?.drawMs ?? 0),
    audioMs: Number(sample?.audioMs ?? 0),
    reason: sample?.reason ?? null,
    runStatus: sample?.runStatus ?? sample?.status ?? null,
  };
}

function compactSupportSaveSlot(slot, index) {
  return {
    slotNumber: Number(slot?.slotNumber ?? slot?.slot_number ?? index + 1),
    occupied: Boolean(slot?.occupied ?? slot?.exists ?? Number(slot?.byteLength ?? slot?.size ?? 0) > 0),
    byteLength: Number(slot?.byteLength ?? slot?.byte_length ?? slot?.size ?? 0),
    savedAt: slot?.savedAt ?? slot?.saved_at ?? null,
  };
}

async function captureDebugSnapshot(options = {}) {
  const normalized = normalizeDebugOptions(options);
  const reason = normalized.label ? `manual-export:${normalized.label}` : "manual-export";
  setPaused(true, reason);
  return exportDebugSnapshot(normalized);
}

async function exportDebugSnapshot(options = {}) {
  const { download, label } = normalizeDebugOptions(options);
  const timestamp = new Date().toISOString().replace(/[:.]/g, "-");
  const workerSnapshot = runtime.debugSnapshot
    ? await runtime.debugSnapshot(true).catch((error) => {
        console.warn("worker debug snapshot failed", error);
        return null;
      })
    : null;
  const frame = workerSnapshot?.frame
    ? {
        ...workerSnapshot.frame,
        rgba: new Uint8ClampedArray(workerSnapshot.frame.rgba ?? []),
        indexed: workerSnapshot.frame.indexed
          ? new Uint8Array(workerSnapshot.frame.indexed)
          : null,
      }
    : runtime.frame({ includeIndexed: true });
  const registers = workerSnapshot?.registers ?? runtime.registers();
  const stack = workerSnapshot?.stack ?? stackSnapshot(registers.esp, 96);
  const renderDebug = workerSnapshot?.renderDebug ?? runtime.renderDebug();
  const lastRun = workerSnapshot?.lastRun ?? runtime.lastRun();
  const debugSnapshot =
    workerSnapshot?.debugSnapshot ??
    runtime.debugSnapshot?.() ??
    lastRun?.debug_snapshot ??
    window.RUNTIME_RENDER_STATUS?.lastRun?.debug_snapshot ??
    null;
  const textOverlay = workerSnapshot?.textOverlay ?? runtime.textOverlay();
  const graphics = graphicsDiagnostics(renderDebug, textOverlay);
  const audioSnapshot = window.RUNTIME_AUDIO_STATUS;
  const saveStatus = workerSnapshot?.saveStatus ?? window.RUNTIME_SAVE_STATUS;
  const recentStatus = statusHistory.slice(-1000);
  const triage = buildSnapshotTriage({
    status: window.RUNTIME_RENDER_STATUS,
    lastRun,
    debugSnapshot,
    renderDebug,
    audio: audioSnapshot,
    recentStatus,
    stack,
  });
  const snapshot = {
    schema: "windows-game-web-runtime-debug-v1",
    timestamp,
    label,
    location: window.location.href,
    paused,
    autoPausedReason,
    triage,
    status: window.RUNTIME_RENDER_STATUS,
    runtime: {
      seed: runtimeSeed,
      seedSource: runtimeSeedSource,
      frameCounter: runtime.frameCounter(),
      tickCount: runtime.tickCount(),
      executedSteps: runtime.executedSteps(),
      eip: hex(runtime.eip()),
      registers: mapHex(registers),
      stack,
      lastRun,
      input: window.RUNTIME_INPUT_STATE,
    },
    debug: compactDebugSnapshot(debugSnapshot),
    frame: frame
      ? {
          width: frame.width,
          height: frame.height,
          frameCounter: frame.frameCounter,
          indexedHash: frame.indexed ? hashBytes(frame.indexed) : null,
          rgbaSampleHash: hashSample(frame.rgba),
        }
      : null,
    renderDebug,
    textOverlay,
    graphics,
    audio: audioSnapshot,
    save: saveStatus,
    recentStatus,
  };

  if (download) {
    const labelSuffix = label ? `-${sanitizeFileSegment(label)}` : "";
    const baseName = `runtime-capture-${timestamp}${labelSuffix}`;
    downloadBlob(
      `${baseName}.json`,
      new Blob([JSON.stringify(snapshot, null, 2)], { type: "application/json" }),
    );
    const pngBlob = await canvasPngBlob();
    if (pngBlob) {
      downloadBlob(`${baseName}.png`, pngBlob);
    }
  }

  console.log("RUNTIME debug snapshot", snapshot);
  return snapshot;
}

async function exportRuntimeTrace(options = {}) {
  const { download, label } = normalizeTraceOptions(options);
  if (!runtime.traceExport) {
    throw new Error("runtime trace export is not available");
  }
  const trace = await runtime.traceExport();
  if (!trace) {
    throw new Error("runtime trace export is empty");
  }
  const timestamp = new Date().toISOString().replace(/[:.]/g, "-");
  const traceId = label || trace.manifest?.trace_id || "trace";
  const safeLabel = sanitizeFileSegment(traceId) || "trace";
  const baseName = `runtime-runtime-trace-${timestamp}-${safeLabel}`;
  const manifest = {
    ...(trace.manifest ?? {}),
    exported_at: timestamp,
    location: window.location.href,
  };

  if (download) {
    downloadBlob(
      `${baseName}.manifest.json`,
      new Blob([JSON.stringify(manifest, null, 2)], { type: "application/json" }),
    );
    downloadBlob(
      `${baseName}.jsonl`,
      new Blob([String(trace.jsonl ?? "")], { type: "application/x-ndjson" }),
    );
  }

  console.log("RUNTIME runtime trace exported", {
    manifest,
    eventCount: trace.events?.length ?? 0,
    jsonlBytes: String(trace.jsonl ?? "").length,
  });
  return { ...trace, manifest };
}

function normalizeDebugOptions(options) {
  if (typeof options === "string") {
    return { download: true, label: options };
  }
  return {
    download: options.download ?? true,
    label: String(options.label ?? "").trim(),
  };
}

function normalizeTraceOptions(options) {
  if (typeof options === "string") {
    return { download: true, label: options };
  }
  return {
    download: options.download ?? true,
    label: String(options.label ?? "").trim(),
  };
}

function buildSnapshotTriage({ status, lastRun, debugSnapshot, renderDebug, audio, recentStatus, stack }) {
  const stop = lastRun?.stop_triage ?? fallbackStopTriage(lastRun?.status ?? status?.runStatus);
  const stopDetail = buildStopDetail(lastRun?.stopped ?? status?.lastRun?.stopped ?? null, stack);
  const timing = summarizeRecentTiming(recentStatus);
  const apiEvidence = summarizeApiEvidence(renderDebug);
  const playingBuffers = (debugSnapshot?.sound_buffers ?? []).filter((buffer) => buffer.playing);
  const activeSoundSlots = (debugSnapshot?.sound_slots ?? []).filter((slot) => Number(slot.active) !== 0);
  const pendingMidiHeaders = (debugSnapshot?.midi_streams ?? [])
    .reduce((total, stream) => total + Number(stream.pending_count ?? 0), 0);
  const timerEnabled = Boolean(debugSnapshot?.timer_message_enabled);
  const messageQueueLen = Number(debugSnapshot?.message_queue_len ?? 0);
  const candidates = [];

  if (stop.category === "unsupported_opcode") {
    candidates.push("unsupported_opcode");
  }
  if (stop.category === "unsupported_api") {
    candidates.push("unsupported_api");
  }
  if (stop.category === "step_budget") {
    candidates.push("step_limit");
  }
  if (stop.category === "message_wait") {
    candidates.push("message_wait");
  }
  if (stop.category === "draw_wait") {
    candidates.push("draw_wait");
  }
  if (playingBuffers.length > 0 || activeSoundSlots.length > 0 || pendingMidiHeaders > 0 || Number(audio?.pendingEvents ?? 0) > 0) {
    candidates.push("audio_wait_candidate");
  }
  if (timerEnabled && (stop.category === "message_wait" || messageQueueLen === 0)) {
    candidates.push("timer_wait_candidate");
  }
  if (timing.maxRunMs >= 12 || timing.maxDrawMs >= 8 || timing.maxAudioMs >= 4) {
    candidates.push("pacing_spike_candidate");
  }
  if (apiEvidence.directSoundCalls > 0 || apiEvidence.winmmCalls > 0) {
    candidates.push("audio_api_evidence");
  }
  if (apiEvidence.timerCalls > 0 || apiEvidence.messageCalls > 0 || apiEvidence.getTickCountCalls > 0) {
    candidates.push("timer_message_api_evidence");
  }
  if (apiEvidence.directDrawCalls > 0 && (stop.category === "draw_wait" || timing.maxDrawMs >= 8)) {
    candidates.push("directdraw_evidence");
  }
  if (stopDetail.interpretation === "fs_absolute_store_opcode") {
    candidates.push("fs_absolute_store_opcode");
  }
  if (stopDetail.interpretation === "null_indirect_call_candidate") {
    candidates.push("null_indirect_call_candidate");
  }
  if (stopDetail.interpretation === "null_eip_or_return_path_candidate") {
    candidates.push("null_eip_or_return_path_candidate");
  }
  if (stopDetail.interpretation === "unmapped_memory_operand_candidate") {
    candidates.push("unmapped_memory_operand_candidate");
  }

  return {
    category: stop.category,
    waitKind: stop.wait_kind ?? null,
    fatal: Boolean(stop.fatal),
    needsBreakExport: Boolean(stop.needs_break_export),
    runStatus: Number(lastRun?.status ?? status?.runStatus ?? 0),
    eip: lastRun?.eip != null ? hex(lastRun.eip) : status?.lastRun?.eip ?? null,
    stopped: lastRun?.stopped ?? status?.lastRun?.stopped ?? null,
    stopDetail,
    candidates: [...new Set(candidates)],
    timing,
    apiEvidence,
    audioWait: {
      playingBuffers: playingBuffers.length,
      activeSoundSlots: activeSoundSlots.length,
      pendingMidiHeaders,
      pendingEvents: Number(audio?.pendingEvents ?? 0),
      contextState: audio?.state ?? null,
      lastEventType: audio?.lastEventType ?? null,
    },
    timerWait: {
      enabled: timerEnabled,
      handle: debugSnapshot?.timer_handle != null ? hex(debugSnapshot.timer_handle) : null,
      messageId: debugSnapshot?.timer_message_id != null ? hex(debugSnapshot.timer_message_id) : null,
      wparam: debugSnapshot?.timer_message_wparam != null ? hex(debugSnapshot.timer_message_wparam) : null,
      periodMs: debugSnapshot?.timer_period_ms ?? null,
      lastMessageTick: debugSnapshot?.last_timer_message_tick ?? null,
      queuedMessages: messageQueueLen,
    },
  };
}

function summarizeApiEvidence(renderDebug) {
  const calls = [
    ...(renderDebug?.recent_api_calls ?? []),
    ...(renderDebug?.recent_audio_api_calls ?? []),
  ];
  const evidence = {
    totalCalls: calls.length,
    directDrawCalls: 0,
    directSoundCalls: 0,
    winmmCalls: 0,
    timerCalls: 0,
    messageCalls: 0,
    getTickCountCalls: 0,
    topCalls: [],
    lastDirectDrawCall: null,
    lastAudioCall: null,
    lastTimerOrMessageCall: null,
  };
  const counts = new Map();
  for (const call of calls) {
    const dll = String(call.dll ?? "");
    const name = String(call.name ?? "");
    const key = `${dll}!${name}`;
    counts.set(key, (counts.get(key) ?? 0) + 1);
    const compact = {
      step: call.step ?? null,
      eip: call.eip != null ? hex(call.eip) : null,
      dll,
      name,
      detail: call.detail ?? null,
    };
    if (dll === "DDRAW-COM" || name.includes("DirectDraw")) {
      evidence.directDrawCalls += 1;
      evidence.lastDirectDrawCall = compact;
    }
    if (dll === "DSOUND-COM" || name.includes("DirectSound")) {
      evidence.directSoundCalls += 1;
      evidence.lastAudioCall = compact;
    }
    if (dll === "WINMM.dll" || name.startsWith("midi") || name.startsWith("time")) {
      evidence.winmmCalls += 1;
      evidence.lastAudioCall = compact;
    }
    if (name === "SetTimer" || name === "KillTimer" || name === "timeSetEvent" || name === "timeKillEvent") {
      evidence.timerCalls += 1;
      evidence.lastTimerOrMessageCall = compact;
    }
    if (name === "PeekMessageA" || name === "GetMessageA" || name === "DispatchMessageA") {
      evidence.messageCalls += 1;
      evidence.lastTimerOrMessageCall = compact;
    }
    if (name === "GetTickCount" || name === "timeGetTime") {
      evidence.getTickCountCalls += 1;
      evidence.lastTimerOrMessageCall = compact;
    }
  }
  evidence.topCalls = [...counts.entries()]
    .sort((left, right) => right[1] - left[1] || left[0].localeCompare(right[0]))
    .slice(0, 8)
    .map(([name, count]) => ({ name, count }));
  return evidence;
}

function fallbackStopTriage(runStatus) {
  switch (Number(runStatus)) {
    case 1:
      return { category: "frame_advanced", wait_kind: null, fatal: false, needs_break_export: false };
    case 3:
      return { category: "unsupported_opcode", wait_kind: null, fatal: true, needs_break_export: true };
    case 4:
      return { category: "unsupported_api", wait_kind: null, fatal: true, needs_break_export: true };
    case 5:
      return { category: "message_wait", wait_kind: "window_message_queue", fatal: false, needs_break_export: true };
    case 6:
      return { category: "draw_wait", wait_kind: "dirty_frame", fatal: false, needs_break_export: false };
    case 0:
    default:
      return { category: "step_budget", wait_kind: "cpu_step_budget", fatal: false, needs_break_export: true };
  }
}

function summarizeRecentTiming(recentStatus) {
  const samples = Array.isArray(recentStatus) ? recentStatus.slice(-120) : [];
  const summary = {
    samples: samples.length,
    maxRunMs: 0,
    maxDrawMs: 0,
    maxAudioMs: 0,
    maxTickDeltaMs: 0,
    maxStepDelta: 0,
    lastReason: samples.at(-1)?.reason ?? null,
  };
  for (const sample of samples) {
    summary.maxRunMs = Math.max(summary.maxRunMs, Number(sample.runMs ?? 0));
    summary.maxDrawMs = Math.max(summary.maxDrawMs, Number(sample.drawMs ?? 0));
    summary.maxAudioMs = Math.max(summary.maxAudioMs, Number(sample.audioMs ?? 0));
    summary.maxTickDeltaMs = Math.max(summary.maxTickDeltaMs, Number(sample.tickDeltaMs ?? 0));
    summary.maxStepDelta = Math.max(summary.maxStepDelta, Number(sample.stepDelta ?? 0));
  }
  summary.maxRunMs = Number(summary.maxRunMs.toFixed(3));
  summary.maxDrawMs = Number(summary.maxDrawMs.toFixed(3));
  summary.maxAudioMs = Number(summary.maxAudioMs.toFixed(3));
  summary.maxTickDeltaMs = Number(summary.maxTickDeltaMs.toFixed(3));
  return summary;
}

function sanitizeFileSegment(value) {
  return value
    .toLowerCase()
    .replace(/[^a-z0-9가-힣_-]+/gi, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 48);
}

function stackSnapshot(esp, depth) {
  const words = Array.from({ length: depth }, (_, index) => {
    const raw = runtime.stackU32(index);
    return {
      index,
      address: hex(esp + index * 4),
      value: hex(raw),
      kind: classifyAddress(raw),
    };
  });
  return {
    depth,
    words,
    callStackCandidates: words.filter(
      (word) => word.kind === "game-image" || word.kind === "scratch-or-com",
    ),
  };
}

function classifyAddress(value) {
  if (value >= 0x00400000 && value < 0x00600000) {
    return "game-image";
  }
  if (value >= 0x10000000 && value < 0x14000000) {
    return "scratch-or-com";
  }
  if (value >= 0x00100000 && value < 0x00200000) {
    return "stack";
  }
  return null;
}

function downloadBlob(fileName, blob) {
  const url = URL.createObjectURL(blob);
  const link = document.createElement("a");
  link.href = url;
  link.download = fileName;
  document.body.appendChild(link);
  link.click();
  link.remove();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

function canvasPngBlob() {
  return new Promise((resolve) => canvas.toBlob(resolve, "image/png"));
}

function compactDebugSnapshot(snapshot) {
  if (!snapshot) {
    return null;
  }
  return {
    inputHeldBits: snapshot.input_held_bits,
    inputPressedBits: snapshot.input_pressed_bits,
    inputPreviousBits: snapshot.input_previous_bits,
    messageQueueLen: snapshot.message_queue_len,
    timer: {
      enabled: snapshot.timer_message_enabled,
      handle: hex(snapshot.timer_handle),
      messageId: hex(snapshot.timer_message_id),
      wparam: hex(snapshot.timer_message_wparam),
      periodMs: snapshot.timer_period_ms,
      lastMessageTick: snapshot.last_timer_message_tick,
    },
    internalKeys: {
      return: snapshot.internal_return,
      escape: snapshot.internal_escape,
      space: snapshot.internal_space,
      z: snapshot.internal_z,
      x: snapshot.internal_x,
      c: snapshot.internal_c,
      shift: snapshot.internal_shift,
      control: snapshot.internal_control,
      left: snapshot.internal_left,
      right: snapshot.internal_right,
      up: snapshot.internal_up,
      down: snapshot.internal_down,
    },
    soundBuffers: (snapshot.sound_buffers ?? []).map((buffer) => ({
      object: hex(buffer.object),
      bytes: buffer.bytes,
      cursor: buffer.cursor,
      playing: buffer.playing,
      looping: buffer.looping,
      frequency: buffer.frequency,
      channels: buffer.channels,
      bitsPerSample: buffer.bits_per_sample,
      playStartedTick: buffer.play_started_tick,
      lastPlayFrame: buffer.last_play_frame,
      lastStopFrame: buffer.last_stop_frame,
    })),
    soundSlots: (snapshot.sound_slots ?? []).map((slot) => ({
      index: slot.index,
      object: hex(slot.object),
      active: slot.active,
      soundId: slot.sound_id,
      variant: slot.variant,
      sequence: slot.sequence,
    })),
    midiStreams: (snapshot.midi_streams ?? []).map((stream) => ({
      handle: hex(stream.handle),
      callback: hex(stream.callback),
      instance: hex(stream.instance),
      flags: hex(stream.flags),
      pendingCount: stream.pending_count,
      pendingHeaders: (stream.pending_headers ?? []).map((pending) => ({
        header: hex(pending.header),
        dueTick: pending.due_tick,
        queuedFrame: pending.queued_frame,
        durationMs: pending.duration_ms,
        byteLen: pending.byte_len,
        eventCount: pending.event_count,
        tickSpan: pending.tick_span,
      })),
      lastOutFrame: stream.last_out_frame,
      lastDoneFrame: stream.last_done_frame,
    })),
    memoryWatch: (snapshot.memory_watch ?? []).map((watch) => ({
      name: watch.name,
      va: hex(watch.va),
      u8: watch.u8_value,
      u16: watch.u16_value,
      u32: hex(watch.u32_value),
    })),
    scriptObjects: (snapshot.script_objects ?? []).map((object) => ({
      index: object.index,
      object: hex(object.object),
      flags: hex(object.flags),
      byte3: object.byte3,
      word14: object.word14,
      spriteState: hex(object.sprite_state),
      varPtr: hex(object.var_ptr),
      scriptPtr: hex(object.script_ptr),
      scriptBytes: object.script_bytes,
      waitCa: object.wait_ca,
      waitCc: object.wait_cc,
      fieldCe: hex(object.field_ce),
      fieldDa: hex(object.field_da),
    })),
  };
}

function recordStatusSample(reason, runStatus, beforeFrame, beforeSteps, timing = {}) {
  const debugSnapshot = window.RUNTIME_RENDER_STATUS?.lastRun?.debug_snapshot ?? null;
  statusHistory.push({
    time: Date.now(),
    reason,
    runStatus,
    frameCounter: runtime.frameCounter(),
    tickCount: runtime.tickCount(),
    executedSteps: runtime.executedSteps(),
    eip: hex(runtime.eip()),
    stepDelta: runtime.executedSteps() - beforeSteps,
    frameDelta: runtime.frameCounter() - beforeFrame,
    targetFrameMs,
    runtimeSeed,
    runtimeSeedSource,
    clockMode: runtimeClockMode,
    frameDebtMs: Number((timing.frameDebtMs ?? 0).toFixed(3)),
    virtualElapsedMs: Number((timing.virtualElapsedMs ?? 0).toFixed(3)),
    tickDeltaMs: Number((timing.tickDeltaMs ?? 0).toFixed(3)),
    cpuVirtualMs: Number((timing.cpuVirtualMs ?? 0).toFixed(3)),
    runMs: Number((timing.runMs ?? 0).toFixed(3)),
    audioMs: Number((timing.audioMs ?? 0).toFixed(3)),
    drawMs: Number((timing.drawMs ?? 0).toFixed(3)),
    debug: debugRuntimeEnabled ? compactDebugSnapshot(debugSnapshot) : null,
  });
  if (statusHistory.length > 1200) {
    statusHistory.splice(0, statusHistory.length - 1200);
  }
}

function hashBytes(bytes) {
  let hash = 0x811c9dc5;
  for (const byte of bytes) {
    hash ^= byte;
    hash = Math.imul(hash, 0x01000193) >>> 0;
  }
  return hex(hash);
}

function hashSample(bytes) {
  let hash = 0x811c9dc5;
  for (let index = 0; index < bytes.length; index += 4096) {
    hash ^= bytes[index];
    hash = Math.imul(hash, 0x01000193) >>> 0;
  }
  return hex(hash);
}

function mapHex(registers) {
  return Object.fromEntries(Object.entries(registers).map(([key, value]) => [key, hex(value)]));
}

function hex(value) {
  return `0x${(value >>> 0).toString(16).padStart(8, "0")}`;
}

function graphicsDiagnostics(renderDebug, textOverlay) {
  const displaySurfaceId = textOverlay?.display_surface ?? renderDebug?.display_surface ?? null;
  const displaySurface = renderDebug?.surfaces?.find((surface) => surface.object === displaySurfaceId) ?? null;
  const frameCounter = textOverlay?.frame_counter ?? renderDebug?.frame_counter ?? 0;
  const displayDraws = (textOverlay?.text_draws ?? []).filter(
    (draw) => draw.surface === displaySurfaceId,
  );
  const enrichedDraws = displayDraws.map((draw) => {
    const bounds = textDrawApproxBounds(draw);
    return {
      x: draw.x,
      y: draw.y,
      frameAge: Math.max(0, frameCounter - draw.frame_counter),
      fontHeight: draw.font_height,
      fontWidth: draw.font_width,
      text: decodeOverlayText(draw),
      bounds,
    };
  });
  const activeDraws = enrichedDraws.filter((draw) => draw.frameAge <= 12);
  const staleDraws = enrichedDraws.filter((draw) => draw.frameAge > 12);
  const offscreenDraws = activeDraws.filter((draw) => {
    if (!displaySurface) {
      return false;
    }
    return (
      draw.bounds.left < 0 ||
      draw.bounds.top < 0 ||
      draw.bounds.right > displaySurface.width ||
      draw.bounds.bottom > displaySurface.height
    );
  });
  const staleRightStatusDraws = staleDraws.filter(
    (draw) => draw.bounds.left >= 400 && draw.bounds.top >= 352,
  );
  const activeRightStatusDraws = activeDraws.filter(
    (draw) => draw.bounds.left >= 400 && draw.bounds.top >= 352,
  );
  const dialogueActive = activeDraws.some(
    (draw) => draw.bounds.top >= 240 && draw.bounds.top <= 330,
  );
  const chapterTitleActive = activeDraws.some(
    (draw) => draw.fontHeight >= 32 && draw.bounds.top >= 96 && draw.bounds.top < 320,
  );
  const recentApiCalls = renderDebug?.recent_api_calls ?? [];
  const ddrawCalls = recentApiCalls.filter((call) => call.dll === "DDRAW-COM");
  const sourceKeyPresentCalls = ddrawCalls.filter(
    (call) => /srcColorKey=(?!none)/.test(call.detail ?? ""),
  );
  const sourceKeyRequestedCalls = ddrawCalls.filter((call) => sourceColorKeyRequested(call));
  const requestedSourceKeyWithoutAppliedCalls = sourceKeyRequestedCalls.filter((call) =>
    /appliedColorKey=none/.test(call.detail ?? ""),
  );
  const sourceKeyPresentNotRequestedCalls = sourceKeyPresentCalls.filter(
    (call) => !sourceColorKeyRequested(call),
  );
  const smallSourceKeyPresentNotRequestedCalls = sourceKeyPresentNotRequestedCalls.filter(
    (call) => sourceRectArea(call) > 0 && sourceRectArea(call) <= 64 * 64,
  );
  const spriteSizedSourceKeyPresentNotRequestedCalls = sourceKeyPresentNotRequestedCalls.filter(
    (call) => sourceRectArea(call) > 32 * 32 && sourceRectArea(call) <= 96 * 96,
  );
  const bottomHudCopies = ddrawCalls.filter((call) =>
    /srcRect=0,352,416,480/.test(call.detail ?? ""),
  );
  const fullFrameCopies = ddrawCalls.filter(
    (call) => /srcRect=0,0,640,480/.test(call.detail ?? "") && /dstRect=0,0,640,480/.test(call.detail ?? ""),
  );
  const warnings = [];
  if (!displaySurface) {
    warnings.push("display-surface-missing");
  }
  const lowVarietyDisplay =
    displaySurface?.visible_indexed_unique != null && displaySurface.visible_indexed_unique <= 2;
  if (displaySurface?.visible_indexed_unique != null && displaySurface.visible_indexed_unique <= 1) {
    warnings.push("visible-indexed-low-variety");
  }
  const blackPaletteDisplay = displaySurface?.visible_palette_nonzero_indices === 0;
  if (lowVarietyDisplay && activeRightStatusDraws.length) {
    warnings.push("active-right-status-text-over-low-variety-frame");
  }
  if (blackPaletteDisplay && activeRightStatusDraws.length) {
    warnings.push("active-right-status-text-over-black-palette-frame");
  }
  if (staleRightStatusDraws.length) {
    warnings.push("stale-right-status-text");
  }
  if ((dialogueActive || chapterTitleActive) && staleRightStatusDraws.length) {
    warnings.push("scene-text-overlaps-stale-status");
  }
  if (offscreenDraws.length) {
    warnings.push("active-text-offscreen");
  }
  if (requestedSourceKeyWithoutAppliedCalls.length) {
    warnings.push("source-key-requested-without-applied-key");
  }
  if (spriteSizedSourceKeyPresentNotRequestedCalls.length) {
    warnings.push("sprite-sized-source-key-present-not-requested");
  }

  return {
    frameCounter,
    displaySurface: displaySurface
      ? {
          object: displaySurface.object,
          width: displaySurface.width,
          height: displaySurface.height,
          paletteHash: displaySurface.palette_hash ?? null,
          indexedHash: displaySurface.visible_indexed_hash ?? null,
          visibleIndexedUnique: displaySurface.visible_indexed_unique ?? null,
          visiblePaletteNonzero: displaySurface.visible_palette_nonzero_indices ?? null,
          visibleIndexedTop: displaySurface.visible_indexed_top?.slice(0, 8) ?? [],
        }
      : null,
    text: {
      displayDrawCount: displayDraws.length,
      activeDrawCount: activeDraws.length,
      staleDrawCount: staleDraws.length,
      activeRightStatusCount: activeRightStatusDraws.length,
      staleRightStatusCount: staleRightStatusDraws.length,
      offscreenCount: offscreenDraws.length,
      dialogueActive,
      chapterTitleActive,
      activeRightStatusSamples: activeRightStatusDraws.slice(0, 8),
      staleSamples: staleDraws.slice(0, 8),
      offscreenSamples: offscreenDraws.slice(0, 8),
    },
    blits: {
      recentDdrawCount: ddrawCalls.length,
      bltCount: ddrawCalls.filter((call) => call.name === "IDirectDrawSurface::Blt").length,
      bltFastCount: ddrawCalls.filter((call) => call.name === "IDirectDrawSurface::BltFast").length,
      keyedSourceCount: sourceKeyPresentCalls.length,
      sourceKeyPresentCount: sourceKeyPresentCalls.length,
      sourceKeyRequestedCount: sourceKeyRequestedCalls.length,
      sourceKeyPresentNotRequestedCount: sourceKeyPresentNotRequestedCalls.length,
      requestedSourceKeyWithoutAppliedCount: requestedSourceKeyWithoutAppliedCalls.length,
      smallSourceKeyPresentNotRequestedCount: smallSourceKeyPresentNotRequestedCalls.length,
      spriteSizedSourceKeyPresentNotRequestedCount: spriteSizedSourceKeyPresentNotRequestedCalls.length,
      unappliedSourceKeyCount: requestedSourceKeyWithoutAppliedCalls.length,
      bottomHudCopyCount: bottomHudCopies.length,
      fullFrameCopyCount: fullFrameCopies.length,
      requestedSourceKeyWithoutAppliedSamples: requestedSourceKeyWithoutAppliedCalls.slice(-6).map((call) => ({
        frameCounter: call.frame_counter,
        name: call.name,
        detail: call.detail,
      })),
      sourceKeyPresentNotRequestedSamples: sourceKeyPresentNotRequestedCalls.slice(-6).map((call) => ({
        frameCounter: call.frame_counter,
        name: call.name,
        detail: call.detail,
      })),
      spriteSizedSourceKeyPresentNotRequestedSamples: spriteSizedSourceKeyPresentNotRequestedCalls.slice(-6).map((call) => ({
        frameCounter: call.frame_counter,
        name: call.name,
        detail: call.detail,
      })),
    },
    warnings,
  };
}

function sourceColorKeyRequested(call) {
  const flags = ddrawCallFlags(call);
  if (call.name === "IDirectDrawSurface::BltFast") {
    return (flags & 0x00000001) !== 0;
  }
  return (flags & 0x00008000) !== 0 || (flags & 0x00010000) !== 0;
}

function ddrawCallFlags(call) {
  const match = /flags=0x([0-9a-f]+)/i.exec(call.detail ?? "");
  return match ? Number.parseInt(match[1], 16) >>> 0 : 0;
}

function sourceRectArea(call) {
  const match = /srcRect=(-?\d+),(-?\d+),(-?\d+),(-?\d+)/.exec(call.detail ?? "");
  if (!match) {
    return 0;
  }
  const left = Number(match[1]);
  const top = Number(match[2]);
  const right = Number(match[3]);
  const bottom = Number(match[4]);
  return Math.max(0, right - left) * Math.max(0, bottom - top);
}

function decodeOverlayText(draw) {
  return koreanDecoder.decode(new Uint8Array(draw.bytes ?? [])).replace(/\0/g, "");
}

function textDrawApproxBounds(draw) {
  const fontWidth = Math.max(1, Number(draw.font_width) || 8);
  const fontHeight = Math.max(1, Number(draw.font_height) || 16);
  const width = Math.max(1, (draw.bytes?.length ?? 0) * fontWidth);
  return {
    left: draw.x,
    top: draw.y,
    right: draw.x + width,
    bottom: draw.y + fontHeight,
  };
}

function isRightStatusTextDraw(draw) {
  const bounds = textDrawApproxBounds(draw);
  return bounds.left >= 416 && bounds.top >= 352 && bounds.top < 480;
}

function maxRenderedChannelInBounds(frame, bounds) {
  if (!frame?.rgba || !frame.width || !frame.height) {
    return null;
  }
  const left = Math.max(0, Math.min(frame.width, Math.floor(bounds.left)));
  const top = Math.max(0, Math.min(frame.height, Math.floor(bounds.top)));
  const right = Math.max(left, Math.min(frame.width, Math.ceil(bounds.right)));
  const bottom = Math.max(top, Math.min(frame.height, Math.ceil(bounds.bottom)));
  if (right <= left || bottom <= top) {
    return null;
  }
  const stepX = Math.max(1, Math.floor((right - left) / 8));
  const stepY = Math.max(1, Math.floor((bottom - top) / 4));
  let maxChannel = 0;
  for (let y = top; y < bottom; y += stepY) {
    for (let x = left; x < right; x += stepX) {
      const offset = (y * frame.width + x) * 4;
      maxChannel = Math.max(
        maxChannel,
        frame.rgba[offset] ?? 0,
        frame.rgba[offset + 1] ?? 0,
        frame.rgba[offset + 2] ?? 0,
      );
      if (maxChannel >= 72) {
        return maxChannel;
      }
    }
  }
  return maxChannel;
}

function textDrawFadeAlpha(draw, frame) {
  if (!isRightStatusTextDraw(draw)) {
    return 1;
  }
  const maxChannel = maxRenderedChannelInBounds(frame, textDrawApproxBounds(draw));
  if (maxChannel == null) {
    return 1;
  }
  if (maxChannel <= 2) {
    return 0;
  }
  return Math.min(1, maxChannel / 72);
}

function textOverlayPaletteAlpha(textOverlay) {
  const maxChannel = Number(textOverlay?.display_palette_max_channel);
  if (!Number.isFinite(maxChannel)) {
    return 1;
  }
  return Math.max(0, Math.min(1, maxChannel / 72));
}

function isChapterTitleTextDraw(draw) {
  const bounds = textDrawApproxBounds(draw);
  return Number(draw?.font_height) >= 32 && bounds.top >= 96 && bounds.top < 320;
}

function textDrawPaletteAlpha(draw, textOverlay) {
  // Chapter titles are GDI overlays intentionally shown over a black palette.
  return isChapterTitleTextDraw(draw) ? 1 : textOverlayPaletteAlpha(textOverlay);
}

function drawTextOverlays(textOverlay, frame) {
  if (runtimeSettings.textOverlayMode === "off") {
    return;
  }
  const draws = textOverlay?.text_draws ?? [];
  if (!draws.length) {
    return;
  }
  const displaySurface = textOverlay.display_surface;
  const displaySnapshot = textOverlay.surfaces?.find((surface) => surface.object === displaySurface);
  context.save();
  context.textBaseline = "top";
  for (const draw of draws) {
    if (draw.surface !== displaySurface) {
      continue;
    }
    if (textOverlay.frame_counter - draw.frame_counter > 12) {
      continue;
    }
    const text = koreanDecoder.decode(new Uint8Array(draw.bytes)).replace(/\0/g, "");
    if (!text) {
      continue;
    }
    const red = draw.colorref & 0xff;
    const green = (draw.colorref >> 8) & 0xff;
    const blue = (draw.colorref >> 16) & 0xff;
    const screenX = draw.x;
    const screenY = draw.y;
    if (
      displaySnapshot &&
      (screenY < 0 || screenY >= displaySnapshot.height || screenX >= displaySnapshot.width)
    ) {
      continue;
    }
    const fadeAlpha = textDrawFadeAlpha(draw, frame);
    const effectiveAlpha = fadeAlpha * textDrawPaletteAlpha(draw, textOverlay);
    if (runtimeSettings.textOverlayMode !== "force" && effectiveAlpha <= 0.02) {
      continue;
    }
    const overlayScale = runtimeSettings.textOverlayScale / 100;
    const fontHeight = Math.max(1, Math.min(112, Math.round((Number(draw.font_height) || 16) * overlayScale)));
    const fontWeight = Number(draw.font_weight) >= 600 ? 600 : 400;
    context.font = `${fontWeight} ${fontHeight}px ${textOverlayFontFamily()}`;
    context.globalAlpha = runtimeSettings.textOverlayMode === "force" ? 1 : effectiveAlpha;
    context.fillStyle = "rgba(0, 0, 0, 0.75)";
    context.fillText(text, screenX + 1, screenY + 1);
    context.fillStyle = `rgb(${red}, ${green}, ${blue})`;
    context.fillText(text, screenX, screenY);
  }
  context.restore();
}

function textOverlayFontFamily() {
  if (runtimeSettings.textOverlayFont === "batang") {
    return "BatangChe, Batang, 'Noto Serif KR', serif";
  }
  if (runtimeSettings.textOverlayFont === "malgun") {
    return "'Malgun Gothic', '맑은 고딕', GulimChe, sans-serif";
  }
  return "GulimChe, Gulim, 'Malgun Gothic', monospace";
}

if (debugRuntimeEnabled) {
  window.RUNTIME_TEXT_OVERLAY_DEBUG = {
    isRightStatusTextDraw,
    maxRenderedChannelInBounds,
    textDrawFadeAlpha,
    textOverlayPaletteAlpha,
    isChapterTitleTextDraw,
    textDrawPaletteAlpha,
  };
}

function setInputCode(code, down, source, event = null) {
  const keyCode = browserCodeToVirtualKey[code];
  if (!keyCode) {
    return;
  }
  event?.preventDefault?.();
  let sources = activeInputSources.get(code);
  const wasDown = Boolean(sources?.size);
  if (down) {
    if (!sources) {
      sources = new Set();
      activeInputSources.set(code, sources);
    }
    sources.add(source);
  } else if (sources) {
    sources.delete(source);
    if (sources.size === 0) {
      activeInputSources.delete(code);
      sources = null;
    }
  }
  const isDown = Boolean(sources?.size);
  window.RUNTIME_INPUT_STATE.keys[code] = {
    down: isDown,
    keyCode,
    sources: sources ? [...sources].sort() : [],
  };
  if (wasDown === isDown) {
    return;
  }
  lastRecoveryInteractionAt = performance.now();
  recoveryInputGeneration += 1;
  if (gameStarted && runtimeSettings.autoRecovery) {
    // Input permits a new generation, but it must not bypass the normal
    // recovery interval and serialize repeatedly between story prompts.
    scheduleAutoRecoveryCapture();
  }
  runtime.setKeyCode(keyCode, isDown);
  window.RUNTIME_INPUT_STATE.events.push({
    code,
    keyCode,
    down: isDown,
    source,
    runtimeKeyDown: runtime.keyDown(keyCode),
    frameCounter: runtime.frameCounter(),
    tickCount: runtime.tickCount(),
    executedSteps: runtime.executedSteps(),
  });
  inputReplay?.record({ code, down: isDown, source });
  if (window.RUNTIME_INPUT_STATE.events.length > INPUT_EVENT_HISTORY_LIMIT) {
    window.RUNTIME_INPUT_STATE.events.splice(
      0,
      window.RUNTIME_INPUT_STATE.events.length - INPUT_EVENT_HISTORY_LIMIT,
    );
  }
  if (isDown && gameStarted && !paused) {
    audio.resume().catch((error) => console.warn("audio resume failed", error));
  }
}

function recordInput(event, down) {
  if (down && isTextEntryTarget(event.target)) {
    return;
  }
  const codes = keyboardActionCodeMap[event.code] ?? [event.code];
  setInputCodes(codes, down, `keyboard:${event.code}`, event);
}

function isTextEntryTarget(target) {
  return target instanceof HTMLInputElement ||
    target instanceof HTMLTextAreaElement ||
    target instanceof HTMLSelectElement ||
    Boolean(target instanceof Element && target.closest("[contenteditable='true']"));
}

function setInputCodes(codes, down, source, event = null) {
  for (const code of codes) {
    setInputCode(code, down, source, event);
  }
}

if (debugRuntimeEnabled) {
  window.RUNTIME_TAP_INPUT = async (code = "KeyX", holdMs = 320) => {
    const requestedCodes = Array.isArray(code) ? code : [code];
    const mappedCodes = requestedCodes.flatMap((item) => keyboardActionCodeMap[item] ?? [item]);
    const source = `console:${requestedCodes.join("+")}`;
    setInputCodes(mappedCodes, true, source);
    await new Promise((resolve) => window.setTimeout(resolve, Math.max(40, Number(holdMs) || 320)));
    setInputCodes([...mappedCodes].reverse(), false, source);
    return {
      requestedCodes,
      mappedCodes,
      frameCounter: runtime.frameCounter(),
      executedSteps: runtime.executedSteps(),
      keys: { ...window.RUNTIME_INPUT_STATE.keys },
    };
  };
}

function releaseAllInputs() {
  for (const [code, sources] of [...activeInputSources.entries()]) {
    for (const source of [...sources]) {
      setInputCode(code, false, source);
    }
  }
}

function updateSoundFontIndicator(snapshot = window.RUNTIME_AUDIO_STATUS) {
  const indicator = document.getElementById("soundfont-indicator");
  if (!indicator) {
    return;
  }
  const status = snapshot?.soundFont?.status ?? "idle";
  const ready = status === "ready";
  const error = status === "error";
  indicator.classList.toggle("is-ready", ready);
  indicator.classList.toggle("is-error", error);
  indicator.classList.toggle("is-inactive", !ready && !error);
  const label =
    ready
      ? "사운드폰트 로드 완료"
      : error
        ? `사운드폰트 오류${snapshot?.soundFont?.error ? `: ${snapshot.soundFont.error}` : ""}`
        : status === "loading"
          ? "사운드폰트 로딩 중"
          : "사운드폰트 비활성화";
  indicator.setAttribute("aria-label", label);
  indicator.title = label;
}

function setupTouchControls() {
  const joystick = document.getElementById("joystick");
  const joystickThumb = document.getElementById("joystick-thumb");
  if (joystick && joystickThumb) {
    setupJoystickControl(joystick, joystickThumb);
  }
  for (const button of document.querySelectorAll("[data-virtual-button]")) {
    setupActionButton(button);
  }
}

function setupGamepadButtonOptions() {
  for (const id of [
    "setting-gamepad-a-button",
    "setting-gamepad-b-button",
    "setting-gamepad-x-button",
  ]) {
    const select = document.getElementById(id);
    if (!select || select.options.length > 0) {
      continue;
    }
    for (let index = 0; index < 16; index += 1) {
      const option = document.createElement("option");
      option.value = String(index);
      option.textContent = `버튼 ${index + 1}`;
      select.append(option);
    }
  }
}

function gamepadMappingFromSettings() {
  return {
    enabled: runtimeSettings.gamepadEnabled,
    aButton: runtimeSettings.gamepadAButton,
    bButton: runtimeSettings.gamepadBButton,
    xButton: runtimeSettings.gamepadXButton,
  };
}

function updateGamepadStatus(status) {
  window.RUNTIME_GAMEPAD_STATUS = status;
  const badge = document.getElementById("setting-gamepad-status");
  if (!badge) {
    return;
  }
  if (!status?.enabled) {
    badge.textContent = "꺼짐";
    badge.title = "게임패드 입력이 꺼져 있습니다.";
  } else if (!status?.available) {
    badge.textContent = "미지원";
    badge.title = "이 브라우저는 Gamepad API를 지원하지 않습니다.";
  } else if (status.connected) {
    badge.textContent = "연결됨";
    badge.title = status.id || "게임패드 연결됨";
  } else {
    badge.textContent = "연결 대기";
    badge.title = "버튼을 눌러 게임패드를 연결하세요.";
  }
}

function updateReplayStatus(status = inputReplay?.status?.()) {
  const badge = document.getElementById("diagnostic-replay-current");
  const recordButton = document.getElementById("diagnostic-replay-record");
  const exportButton = document.getElementById("diagnostic-replay-export");
  const playButton = document.getElementById("diagnostic-replay-play");
  if (badge) {
    badge.textContent = status?.playing
      ? "재생 중"
      : status?.recording
        ? `기록 중 ${status.eventCount}`
        : status?.hasReplay
          ? `${status.eventCount}개 기록`
          : "기록 없음";
  }
  if (recordButton) {
    recordButton.disabled = Boolean(status?.recording || status?.playing);
  }
  if (exportButton) {
    exportButton.disabled = !status?.recording;
  }
  if (playButton) {
    playButton.disabled = !status?.hasReplay || Boolean(status?.recording || status?.playing);
  }
}

function exportInputReplay() {
  if (!inputReplay) {
    throw new Error("입력 재현은 debug 모드에서만 사용할 수 있습니다.");
  }
  const replay = inputReplay.stop();
  if (!replay) {
    throw new Error("저장할 입력 기록이 없습니다.");
  }
  const timestamp = new Date().toISOString().replace(/[:.]/g, "-");
  downloadBlob(
    `runtime-input-replay-${timestamp}.json`,
    new Blob([JSON.stringify(replay, null, 2)], { type: "application/json" }),
  );
  return replay;
}

async function syncWakeLock() {
  const badge = document.getElementById("setting-wake-lock-status");
  const shouldHold = Boolean(
    runtimeSettings.screenWakeLock &&
      gameStarted &&
      !paused &&
      document.visibilityState === "visible",
  );
  if (!navigator.wakeLock?.request) {
    if (badge) {
      badge.textContent = "미지원";
      badge.title = "이 브라우저는 화면 Wake Lock을 지원하지 않습니다.";
    }
    return false;
  }
  if (!shouldHold) {
    if (wakeLockSentinel) {
      const sentinel = wakeLockSentinel;
      wakeLockSentinel = null;
      await sentinel.release().catch(() => null);
    }
    if (badge) {
      badge.textContent = runtimeSettings.screenWakeLock ? "대기" : "꺼짐";
      badge.title = runtimeSettings.screenWakeLock
        ? "게임이 시작되면 화면 꺼짐 방지를 활성화합니다."
        : "화면 꺼짐 방지가 꺼져 있습니다.";
    }
    return false;
  }
  if (wakeLockSentinel && !wakeLockSentinel.released) {
    if (badge) {
      badge.textContent = "유지 중";
      badge.title = "플레이 중 화면 꺼짐을 방지하고 있습니다.";
    }
    return true;
  }
  if (wakeLockRequest) {
    return wakeLockRequest;
  }
  wakeLockRequest = navigator.wakeLock.request("screen")
    .then((sentinel) => {
      wakeLockSentinel = sentinel;
      sentinel.addEventListener("release", () => {
        if (wakeLockSentinel === sentinel) {
          wakeLockSentinel = null;
        }
        if (badge) {
          badge.textContent = "대기";
          badge.title = "화면 꺼짐 방지가 운영체제에 의해 해제되었습니다.";
        }
      });
      if (badge) {
        badge.textContent = "유지 중";
        badge.title = "플레이 중 화면 꺼짐을 방지하고 있습니다.";
      }
      return true;
    })
    .catch((error) => {
      if (badge) {
        badge.textContent = "허용 안 됨";
        badge.title = String(error?.message ?? error);
      }
      return false;
    })
    .finally(() => {
      wakeLockRequest = null;
    });
  return wakeLockRequest;
}

function setupFullscreenControl() {
  const button = document.getElementById("fullscreen-toggle");
  const target = document.documentElement;
  if (!button || !target) {
    return;
  }

  const canRequestFullscreen = Boolean(
    target.requestFullscreen ||
      target.webkitRequestFullscreen ||
      target.msRequestFullscreen,
  );
  const fullscreenEnabled =
    document.fullscreenEnabled ??
    document.webkitFullscreenEnabled ??
    document.msFullscreenEnabled ??
    canRequestFullscreen;

  if (!canRequestFullscreen || !fullscreenEnabled) {
    button.hidden = true;
    return;
  }

  const fullscreenElement = () =>
    document.fullscreenElement ||
    document.webkitFullscreenElement ||
    document.msFullscreenElement ||
    null;
  const updateState = () => {
    const active = Boolean(fullscreenElement());
    const label = active ? "전체화면 종료" : "전체화면 보기";
    button.hidden = false;
    button.classList.toggle("is-active", active);
    button.setAttribute("aria-label", label);
    button.setAttribute("aria-pressed", active ? "true" : "false");
    button.title = label;
  };
  const requestFullscreen = async () => {
    if (target.requestFullscreen) {
      await target.requestFullscreen({ navigationUI: "hide" });
      return;
    }
    if (target.webkitRequestFullscreen) {
      target.webkitRequestFullscreen();
      return;
    }
    target.msRequestFullscreen?.();
  };
  const exitFullscreen = async () => {
    if (document.exitFullscreen) {
      await document.exitFullscreen();
      return;
    }
    if (document.webkitExitFullscreen) {
      document.webkitExitFullscreen();
      return;
    }
    document.msExitFullscreen?.();
  };

  button.addEventListener("click", async () => {
    try {
      if (fullscreenElement()) {
        await exitFullscreen();
      } else {
        await requestFullscreen();
      }
    } catch (error) {
      button.classList.add("is-error");
      window.setTimeout(() => button.classList.remove("is-error"), 900);
      console.warn("fullscreen request failed", error);
    } finally {
      updateState();
    }
  });

  document.addEventListener("fullscreenchange", updateState);
  document.addEventListener("webkitfullscreenchange", updateState);
  document.addEventListener("MSFullscreenChange", updateState);
  updateState();
}

function setupReleasePanel() {
  const panel = document.getElementById("release-panel");
  const toggle = document.getElementById("release-toggle");
  const close = document.getElementById("release-close");
  if (!panel || !toggle) {
    return;
  }

  const tabs = [...document.querySelectorAll("[data-release-tab]")];
  const sections = [...document.querySelectorAll("[data-release-section]")];
  let activeTabName = "notice";
  for (const element of document.querySelectorAll("[data-debug-only]")) {
    element.hidden = !debugRuntimeEnabled;
  }
  const setTab = (name) => {
    activeTabName = name;
    for (const tab of tabs) {
      const active = tab.dataset.releaseTab === name;
      tab.classList.toggle("is-active", active);
      tab.setAttribute("aria-selected", active ? "true" : "false");
    }
    for (const section of sections) {
      section.classList.toggle("is-active", section.dataset.releaseSection === name);
    }
    if (name === "saves") {
      updateReleaseSaveView();
    }
    if (name === "settings") {
      updateRuntimeSettingsView();
    }
    if (name === "recovery") {
      void updateRecoveryView();
    }
    if (name === "diagnostic") {
      updateRuntimeInstrumentationView();
      void updateDiagnosticCheckpointView();
    }
  };

  const setOpen = (open) => {
    panel.classList.toggle("is-open", open);
    toggle.setAttribute("aria-expanded", open ? "true" : "false");
    if (open) {
      updateReleaseSaveView();
      updateRuntimeSettingsView();
      void updateRecoveryView();
      if (debugRuntimeEnabled) {
        updateRuntimeInstrumentationView();
        void updateDiagnosticCheckpointView();
      }
    }
  };

  for (const tab of tabs) {
    tab.setAttribute("role", "tab");
    tab.setAttribute("aria-selected", tab.classList.contains("is-active") ? "true" : "false");
    tab.addEventListener("click", () => setTab(tab.dataset.releaseTab));
  }

  toggle.addEventListener("click", () => setOpen(!panel.classList.contains("is-open")));
  close?.addEventListener("click", () => setOpen(false));
  document.addEventListener("pointerdown", (event) => {
    if (!panel.classList.contains("is-open")) {
      return;
    }
    const licenseModal = document.getElementById("license-modal");
    if (licenseModal && !licenseModal.hidden && licenseModal.contains(event.target)) {
      return;
    }
    const recoveryModal = document.getElementById("recovery-modal");
    if (recoveryModal && !recoveryModal.hidden && recoveryModal.contains(event.target)) {
      return;
    }
    if (panel.contains(event.target) || toggle.contains(event.target)) {
      return;
    }
    setOpen(false);
  });
  window.RUNTIME_RELEASE_PANEL = {
    open: () => setOpen(true),
    close: () => setOpen(false),
    tab: setTab,
    refreshSaves: updateReleaseSaveView,
  };
  setupSaveTransferControls();
  setupReleaseSettings();
  setupRecoveryControls();
  if (isLocalDevelopmentHost(window.location)) {
    setOpen(true);
  }
}

function isLocalDevelopmentHost(location) {
  const hostname = (location.hostname || "").toLowerCase();
  return (
    hostname === "localhost" ||
    hostname === "127.0.0.1" ||
    hostname === "[::1]" ||
    hostname === "::1" ||
    hostname === ""
  );
}

function setupLicenseModal() {
  const modal = document.getElementById("license-modal");
  const title = document.getElementById("license-modal-title");
  const close = document.getElementById("license-modal-close");
  const details = [...document.querySelectorAll("[data-license-detail]")];
  if (!modal) {
    return;
  }
  const labels = {
    runtime: "런타임 / 웹 오디오 라이선스",
    soundfont: "사운드폰트 고지",
    rights: "권리 및 서비스 중단 안내",
  };
  const setOpen = (target = null) => {
    const open = Boolean(target);
    modal.hidden = !open;
    if (!open) {
      return;
    }
    if (title) {
      title.textContent = labels[target] ?? "라이선스 고지";
    }
    for (const detail of details) {
      detail.classList.toggle("is-active", detail.dataset.licenseDetail === target);
    }
    close?.focus();
  };
  for (const button of document.querySelectorAll("[data-license-target]")) {
    button.addEventListener("click", () => setOpen(button.dataset.licenseTarget));
  }
  close?.addEventListener("click", () => setOpen(null));
  modal.addEventListener("click", (event) => {
    if (event.target === modal) {
      setOpen(null);
    }
  });
  document.addEventListener("keydown", (event) => {
    if (event.key === "Escape" && !modal.hidden) {
      setOpen(null);
    }
  });
}

function setupSaveTransferControls() {
  const importInput = document.getElementById("save-import-input");
  const slotList = document.getElementById("save-slot-list");
  let pendingImportSlotNumber = null;

  importInput?.addEventListener("change", async () => {
    const file = importInput.files?.[0] ?? null;
    const slotNumber = pendingImportSlotNumber;
    pendingImportSlotNumber = null;
    importInput.value = "";
    if (!file || !slotNumber) {
      return;
    }
    await runSaveAction(async () => {
      const confirmed = window.confirm(
        `세이브 파일을 슬롯 ${slotNumber}에 불러옵니다. 적용하려면 게임을 새로고침해야 합니다.`,
      );
      if (!confirmed) {
        return;
      }
      const bytes = new Uint8Array(await file.arrayBuffer());
      const status = await runtime.importSaveSlotFile(slotNumber, bytes);
      updateReleaseSaveView();
      setSaveActionMessage(
        `슬롯 ${status.importedSlotNumber ?? slotNumber}에 세이브를 불러왔습니다. 게임을 새로고침해 다시 시작하세요.`,
      );
    });
  });

  slotList?.addEventListener("click", async (event) => {
    const button = event.target instanceof Element ? event.target.closest("button") : null;
    if (!button) {
      return;
    }
    const exportSlotNumber = Number(button.dataset.saveExportSlot);
    if (exportSlotNumber) {
      await runSaveAction(async () => {
        const result = await runtime.exportSaveSlotFile(exportSlotNumber);
        downloadBytesFile(result.filename, result.bytes, "application/octet-stream");
        setSaveActionMessage(`슬롯 ${result.slotNumber} 세이브 파일을 내보냈습니다.`);
      });
      return;
    }
    const importSlotNumber = Number(button.dataset.saveImportSlot);
    if (importSlotNumber) {
      pendingImportSlotNumber = importSlotNumber;
      importInput?.click();
      return;
    }
    const deleteSlotNumber = Number(button.dataset.saveDeleteSlot);
    if (!deleteSlotNumber) {
      return;
    }
    await runSaveAction(async () => {
      const confirmed = window.confirm(
        `슬롯 ${deleteSlotNumber} 세이브를 삭제합니다. 적용하려면 게임을 새로고침해야 합니다.`,
      );
      if (!confirmed) {
        return;
      }
      await runtime.deleteSaveSlot(deleteSlotNumber);
      updateReleaseSaveView();
      setSaveActionMessage(`슬롯 ${deleteSlotNumber} 세이브를 삭제했습니다. 게임을 새로고침해 다시 시작하세요.`);
    });
  });
}

async function runSaveAction(action) {
  setSaveActionMessage("");
  try {
    await action();
  } catch (error) {
    setSaveActionMessage(String(error?.message ?? error), "error");
  }
}

function setupReleaseSettings() {
  updateRuntimeSettingsView();
  updateRuntimeInstrumentationView();
  for (const control of document.querySelectorAll("[data-runtime-setting]")) {
    const eventName = control.type === "range" ? "input" : "change";
    control.addEventListener(eventName, () => {
      updateRuntimeSettingFromControl(control);
    });
  }
  document.getElementById("runtime-settings-reset")?.addEventListener("click", () => {
    Object.assign(runtimeSettings, { ...DEFAULT_RUNTIME_SETTINGS });
    applyRuntimeSettings({ persist: true, resetFrameSchedule: true });
    updateRuntimeSettingsView();
  });
  document.getElementById("setting-support-export")?.addEventListener("click", () => {
    void exportSupportFile();
  });
  document.getElementById("diagnostic-replay-record")?.addEventListener("click", () => {
    try {
      inputReplay?.start("runtime-panel");
      setDiagnosticActionMessage("입력 기록을 시작했습니다. 재현할 조작을 진행하세요.");
    } catch (error) {
      setDiagnosticActionMessage(String(error?.message ?? error), "error");
    }
  });
  document.getElementById("diagnostic-replay-export")?.addEventListener("click", () => {
    try {
      exportInputReplay();
      setDiagnosticActionMessage("입력 기록을 저장했습니다.");
    } catch (error) {
      setDiagnosticActionMessage(String(error?.message ?? error), "error");
    }
  });
  document.getElementById("diagnostic-replay-play")?.addEventListener("click", async () => {
    try {
      const result = await inputReplay?.play(inputReplay.status().replay);
      setDiagnosticActionMessage(`입력 ${result?.replayedEvents ?? 0}개를 재생했습니다.`);
    } catch (error) {
      setDiagnosticActionMessage(String(error?.message ?? error), "error");
    }
  });
  document.getElementById("diagnostic-runtime-profile-toggle")?.addEventListener("click", async () => {
    if (!debugRuntimeEnabled || runtimeInstrumentationUpdateInFlight) {
      return;
    }
    await setRuntimeInstrumentationEnabled(!runtimeInstrumentationEnabled, {
      showMessage: true,
    });
  });
  document.getElementById("diagnostic-checkpoint-save")?.addEventListener("click", async () => {
    if (!debugRuntimeEnabled) {
      return;
    }
    await saveLocalCheckpoint();
  });
  document.getElementById("diagnostic-checkpoint-restore")?.addEventListener("click", async () => {
    if (!debugRuntimeEnabled) {
      return;
    }
    await restoreLocalCheckpoint();
  });
  if (debugRuntimeEnabled) {
    void updateDiagnosticCheckpointView();
  }
}

function readInitialRuntimeSettings() {
  let stored = null;
  try {
    stored = JSON.parse(localStorage.getItem(RUNTIME_SETTINGS_KEY));
  } catch {
    stored = null;
  }
  if (stored && stored.settingsVersion !== RUNTIME_SETTINGS_VERSION) {
    stored = null;
  }
  if (stored && !urlParams.has("frameMs") && Number(stored.fieldFrameMs) === 48) {
    stored.fieldFrameMs = DEFAULT_RUNTIME_SETTINGS.fieldFrameMs;
  }
  return normalizeRuntimeSettings({
    ...stored,
    ...runtimeSettingsFromQuery(urlParams),
  });
}

function runtimeSettingsFromQuery(params) {
  const settings = {};
  if (params.has("frameMs")) {
    settings.fieldFrameMs = Number(params.get("frameMs"));
  }
  if (debugRuntimeEnabled && params.has("textOverlay")) {
    settings.textOverlayMode = params.get("textOverlay");
  }
  if (params.has("textOverlayFont")) {
    settings.textOverlayFont = params.get("textOverlayFont");
  }
  if (params.has("textOverlayScale")) {
    settings.textOverlayScale = Number(params.get("textOverlayScale"));
  }
  if (params.has("audioGain")) {
    settings.audioGainPercent = Number(params.get("audioGain"));
  }
  if (params.has("bgmGain")) {
    settings.bgmGainPercent = Number(params.get("bgmGain"));
  }
  if (params.has("sfxGain")) {
    settings.sfxGainPercent = Number(params.get("sfxGain"));
  }
  if (debugRuntimeEnabled && params.has("debug")) {
    settings.renderDebug = true;
  }
  return settings;
}

function normalizeRuntimeSettings(value) {
  const settings = { ...DEFAULT_RUNTIME_SETTINGS, ...(value ?? {}) };
  return {
    settingsVersion: RUNTIME_SETTINGS_VERSION,
    fieldFrameMs: clampInteger(settings.fieldFrameMs, 24, 72, DEFAULT_RUNTIME_SETTINGS.fieldFrameMs),
    textOverlayMode:
      debugRuntimeEnabled && ["auto", "off", "force"].includes(settings.textOverlayMode)
        ? settings.textOverlayMode
        : DEFAULT_RUNTIME_SETTINGS.textOverlayMode,
    textOverlayFont:
      ["gulim", "batang", "malgun"].includes(settings.textOverlayFont)
        ? settings.textOverlayFont
        : DEFAULT_RUNTIME_SETTINGS.textOverlayFont,
    textOverlayScale: clampInteger(
      settings.textOverlayScale,
      85,
      120,
      DEFAULT_RUNTIME_SETTINGS.textOverlayScale,
    ),
    audioGainPercent: clampInteger(
      settings.audioGainPercent,
      0,
      150,
      DEFAULT_RUNTIME_SETTINGS.audioGainPercent,
    ),
    bgmGainPercent: clampInteger(
      settings.bgmGainPercent,
      0,
      150,
      DEFAULT_RUNTIME_SETTINGS.bgmGainPercent,
    ),
    sfxGainPercent: clampInteger(
      settings.sfxGainPercent,
      0,
      150,
      DEFAULT_RUNTIME_SETTINGS.sfxGainPercent,
    ),
    autoRecovery: settings.autoRecovery !== false,
    gamepadEnabled: settings.gamepadEnabled !== false,
    gamepadAButton: clampInteger(settings.gamepadAButton, 0, 31, DEFAULT_RUNTIME_SETTINGS.gamepadAButton),
    gamepadBButton: clampInteger(settings.gamepadBButton, 0, 31, DEFAULT_RUNTIME_SETTINGS.gamepadBButton),
    gamepadXButton: clampInteger(settings.gamepadXButton, 0, 31, DEFAULT_RUNTIME_SETTINGS.gamepadXButton),
    screenWakeLock: settings.screenWakeLock !== false,
    renderDebug: debugRuntimeEnabled && Boolean(settings.renderDebug),
  };
}

function updateRuntimeSettingFromControl(control) {
  if (control.type === "radio" && !control.checked) {
    return;
  }
  const key = control.dataset.runtimeSetting;
  if (!key) {
    return;
  }
  const nextValue = control.type === "checkbox" ? control.checked : control.value;
  Object.assign(
    runtimeSettings,
    normalizeRuntimeSettings({
      ...runtimeSettings,
      [key]: nextValue,
    }),
  );
  applyRuntimeSettings({
    persist: true,
    resetFrameSchedule: key.includes("Frame"),
  });
  updateRuntimeSettingsView();
}

function applyRuntimeSettings({ persist = false, resetFrameSchedule = false } = {}) {
  const normalized = normalizeRuntimeSettings(runtimeSettings);
  Object.assign(runtimeSettings, normalized);
  targetFrameMs = runtimeSettings.fieldFrameMs;
  renderDebugEnabled =
    debugRuntimeEnabled && (runtimeSettings.renderDebug || urlParams.has("debug"));
  if (runtime.isWorkerRuntime) {
    runtime.updateSettings(
      runtimeSettings,
      runtimeInstrumentationEnabled && renderDebugEnabled,
    );
  } else {
    runtime.setRenderDebugEnabled(runtimeInstrumentationEnabled && renderDebugEnabled);
  }
  audio.setUserGain?.(runtimeSettings.audioGainPercent / 100);
  audio.setBgmGain?.(runtimeSettings.bgmGainPercent / 100);
  audio.setSfxGain?.(runtimeSettings.sfxGainPercent / 100);
  gamepadInput?.updateMapping(gamepadMappingFromSettings());
  void syncWakeLock();
  if (resetFrameSchedule) {
    resetRuntimeScheduler();
  }
  if (runtimeSettings.autoRecovery && gameStarted) {
    scheduleAutoRecoveryCapture();
  } else if (!runtimeSettings.autoRecovery) {
    stopAutoRecoveryCapture();
    recoveryStore.markSessionClean();
  }
  void updateRecoveryView();
  if (persist) {
    writeRuntimeSettings(runtimeSettings);
  }
}

function writeRuntimeSettings(settings) {
  try {
    localStorage.setItem(RUNTIME_SETTINGS_KEY, JSON.stringify(normalizeRuntimeSettings(settings)));
  } catch {
    // Runtime settings are recoverable; failing to persist should not interrupt play.
  }
}

function updateRuntimeSettingsView() {
  setControlValue("setting-field-frame-ms", runtimeSettings.fieldFrameMs);
  setControlValue("setting-audio-gain", runtimeSettings.audioGainPercent);
  setControlValue("setting-bgm-gain", runtimeSettings.bgmGainPercent);
  setControlValue("setting-sfx-gain", runtimeSettings.sfxGainPercent);
  setControlValue("setting-auto-recovery", runtimeSettings.autoRecovery);
  setControlValue("setting-gamepad-enabled", runtimeSettings.gamepadEnabled);
  setControlValue("setting-gamepad-a-button", runtimeSettings.gamepadAButton);
  setControlValue("setting-gamepad-b-button", runtimeSettings.gamepadBButton);
  setControlValue("setting-gamepad-x-button", runtimeSettings.gamepadXButton);
  setControlValue("setting-screen-wake-lock", runtimeSettings.screenWakeLock);
  setControlValue("setting-text-overlay-font", runtimeSettings.textOverlayFont);
  setControlValue("setting-text-overlay-scale", runtimeSettings.textOverlayScale);
  setOutputValue("setting-field-frame-ms-value", `${runtimeSettings.fieldFrameMs}ms`);
  setOutputValue("setting-audio-gain-value", `${runtimeSettings.audioGainPercent}%`);
  setOutputValue("setting-bgm-gain-value", `${runtimeSettings.bgmGainPercent}%`);
  setOutputValue("setting-sfx-gain-value", `${runtimeSettings.sfxGainPercent}%`);
  setOutputValue("setting-text-overlay-scale-value", `${runtimeSettings.textOverlayScale}%`);
}

function setControlValue(id, value) {
  const control = document.getElementById(id);
  if (!control) {
    return;
  }
  if (control.type === "checkbox") {
    control.checked = Boolean(value);
  } else {
    control.value = String(value);
  }
}

function setOutputValue(id, value) {
  const output = document.getElementById(id);
  if (output) {
    output.textContent = value;
  }
}

function clampInteger(value, min, max, fallback) {
  const number = Number(value);
  if (!Number.isFinite(number)) {
    return fallback;
  }
  return Math.max(min, Math.min(max, Math.round(number)));
}

function maybeRefreshReleaseSaveView(frameCounter) {
  const activeSaveSection = document.querySelector(
    '[data-release-section="saves"].is-active',
  );
  if (!activeSaveSection) {
    return;
  }
  const panel = document.getElementById("release-panel");
  const isFloatingOpen = panel?.classList.contains("is-open");
  const isDesktopPanel = window.matchMedia("(hover: hover) and (pointer: fine)").matches;
  if (!isFloatingOpen && !isDesktopPanel) {
    return;
  }
  if (frameCounter - lastReleaseSaveRefreshFrame < 60) {
    return;
  }
  lastReleaseSaveRefreshFrame = frameCounter;
  updateReleaseSaveView();
}

function updateReleaseSaveView() {
  const status = runtime.savePersistenceStatus?.() ?? {};
  const slots = runtime.saveSlots?.() ?? [];
  const slotList = document.getElementById("save-slot-list");
  const restartNotice = document.getElementById("save-restart-notice");
  if (!slotList) {
    return;
  }

  if (restartNotice) {
    restartNotice.hidden = !status.restartRequired;
  }
  slotList.replaceChildren();

  if (!slots.length) {
    const empty = document.createElement("p");
    empty.className = "save-empty";
    empty.textContent = "세이브 슬롯 정보를 읽을 수 없습니다.";
    slotList.append(empty);
    return;
  }

  for (const slot of slots) {
    const slotNumber = Number(slot.slotNumber ?? ((slot.slot ?? 0) + 1));
    const row = document.createElement("div");
    row.className = `save-slot-row${slot.present ? "" : " is-empty"}`;

    const index = document.createElement("span");
    index.className = "save-slot-index";
    index.textContent = String(slotNumber);

    const body = document.createElement("div");
    body.className = "save-slot-body";
    const name = document.createElement("div");
    name.className = "save-slot-name";
    name.textContent = `슬롯 ${slotNumber}`;
    const meta = document.createElement("div");
    meta.className = "save-slot-meta";
    meta.textContent = slot.present
      ? [formatBytes(slot.size), formatKstTimestamp(slot.updatedAt) ?? "현재 세션"]
          .filter(Boolean)
          .join(" · ")
      : "비어 있음";
    body.append(name, meta);

    const actions = document.createElement("div");
    actions.className = "save-slot-actions";
    if (slot.present) {
      actions.append(createSaveSlotButton("내보내기", "export", slotNumber));
      actions.append(createSaveSlotButton("삭제", "delete", slotNumber));
    } else {
      actions.append(createSaveSlotButton("불러오기", "import", slotNumber));
    }

    row.append(index, body, actions);
    slotList.append(row);
  }
}

function createSaveSlotButton(label, action, slotNumber) {
  const button = document.createElement("button");
  button.className = action === "delete" ? "save-delete-button" : "save-slot-action-button";
  button.type = "button";
  button.textContent = label;
  if (action === "export") {
    button.dataset.saveExportSlot = String(slotNumber);
  } else if (action === "import") {
    button.dataset.saveImportSlot = String(slotNumber);
  } else {
    button.dataset.saveDeleteSlot = String(slotNumber);
  }
  return button;
}

function setSaveActionMessage(text, type = "info") {
  const message = document.getElementById("save-action-message");
  if (!message) {
    return;
  }
  message.textContent = text;
  message.classList.toggle("is-visible", Boolean(text));
  message.classList.toggle("is-error", type === "error");
}

function setupRecoveryControls() {
  document.getElementById("start-recovery-button")?.addEventListener("click", () => {
    void openRecoveryModal();
  });
  const modal = document.getElementById("recovery-modal");
  document.getElementById("recovery-modal-close")?.addEventListener("click", closeRecoveryModal);
  modal?.addEventListener("click", (event) => {
    if (event.target === modal) {
      closeRecoveryModal();
    }
  });
  document.getElementById("recovery-list")?.addEventListener("click", async (event) => {
    const restoreButton = event.target.closest("[data-recovery-restore]");
    if (restoreButton) {
      const record = recoveryRecords.find((item) => item.id === restoreButton.dataset.recoveryRestore);
      if (record) {
        await restoreRecoveryRecord(record);
      }
      return;
    }
    const deleteButton = event.target.closest("[data-recovery-delete]");
    if (!deleteButton || recoveryRestoreInFlight) {
      return;
    }
    try {
      await recoveryStore.remove(deleteButton.dataset.recoveryDelete);
      await updateRecoveryView();
      renderRecoveryList();
    } catch (error) {
      setRecoveryActionMessage(String(error?.message ?? error), "error");
    }
  });
  document.addEventListener("keydown", (event) => {
    if (event.key === "Escape" && !document.getElementById("recovery-modal")?.hidden) {
      event.preventDefault();
      event.stopPropagation();
      closeRecoveryModal();
    }
  });
  void updateRecoveryView();
}

async function updateRecoveryView() {
  try {
    recoveryRecords = await recoveryStore.list();
  } catch (error) {
    recoveryRecords = [];
    console.warn("automatic recovery list failed", error);
  }
  const status = recoveryStore.status();
  const startButton = document.getElementById("start-recovery-button");
  if (startButton) {
    startButton.hidden = false;
    startButton.disabled = recoveryRecords.length === 0;
    startButton.classList.toggle(
      "is-interrupted",
      recoveryRecords.length > 0 && status.previousSessionInterrupted,
    );
    if (recoveryRecords.length > 0) {
      startButton.textContent = status.previousSessionInterrupted
        ? `이전 플레이 복구 (${recoveryRecords.length})`
        : `복구 지점 보기 (${recoveryRecords.length})`;
    } else if (!status.available) {
      startButton.textContent = "자동 복구를 사용할 수 없음";
    } else {
      startButton.textContent = runtimeSettings.autoRecovery
        ? "복구 지점 없음 · 플레이 후 자동 기록"
        : "자동 복구 꺼짐";
    }
  }
  window.RUNTIME_RECOVERY_STATUS = {
    ...status,
    enabled: runtimeSettings.autoRecovery,
    count: recoveryRecords.length,
    intervalMs: AUTO_RECOVERY_INTERVAL_MS,
    firstCaptureDelayMs: AUTO_RECOVERY_FIRST_CAPTURE_DELAY_MS,
    validationMs: AUTO_RECOVERY_VALIDATION_MS,
    inputIdleMs: AUTO_RECOVERY_INPUT_IDLE_MS,
    lastCaptureDurationMs: lastRecoveryCaptureDurationMs,
    inputGeneration: recoveryInputGeneration,
    capturedInputGeneration: lastCapturedRecoveryInputGeneration,
    capturesThisSession: recoveryCapturesThisSession,
  };
}

async function openRecoveryModal() {
  if (gameStarted) {
    return;
  }
  await updateRecoveryView();
  renderRecoveryList();
  const modal = document.getElementById("recovery-modal");
  if (modal) {
    modal.hidden = false;
    document.getElementById("recovery-modal-close")?.focus();
  }
}

function closeRecoveryModal() {
  const modal = document.getElementById("recovery-modal");
  if (modal) {
    modal.hidden = true;
  }
  revokeRecoveryPreviewUrls();
}

function renderRecoveryList() {
  const list = document.getElementById("recovery-list");
  if (!list) {
    return;
  }
  revokeRecoveryPreviewUrls();
  list.replaceChildren();
  if (!recoveryRecords.length) {
    const empty = document.createElement("p");
    empty.className = "recovery-empty";
    empty.textContent = "아직 사용할 수 있는 자동 복구 지점이 없습니다.";
    list.append(empty);
    return;
  }
  recoveryRecords.forEach((record, index) => list.append(createRecoveryCard(record, index)));
}

function createRecoveryCard(record, index) {
  const card = document.createElement("article");
  card.className = "recovery-card";
  if (record.screenshot instanceof Blob) {
    const image = document.createElement("img");
    const url = URL.createObjectURL(record.screenshot);
    recoveryPreviewUrls.push(url);
    image.className = "recovery-preview";
    image.src = url;
    image.alt = `${formatKstTimestamp(record.createdAt) ?? "복구 지점"} 게임 화면`;
    card.append(image);
  } else {
    const placeholder = document.createElement("div");
    placeholder.className = "recovery-preview-placeholder";
    placeholder.textContent = "화면 미리보기 없음";
    card.append(placeholder);
  }

  const body = document.createElement("div");
  body.className = "recovery-card-body";
  const titleRow = document.createElement("div");
  titleRow.className = "recovery-card-title-row";
  const title = document.createElement("span");
  title.className = "recovery-card-title";
  title.textContent = index === 0 ? "가장 최근 복구 지점" : `${index + 1}번째 복구 지점`;
  const relative = document.createElement("span");
  relative.className = "recovery-card-time";
  relative.textContent = formatRelativeRecoveryTime(record.createdAt);
  titleRow.append(title, relative);

  const time = document.createElement("div");
  time.className = "recovery-card-time";
  time.textContent = formatKstTimestamp(record.createdAt) ?? "저장 시각 확인 불가";

  const actions = document.createElement("div");
  actions.className = "recovery-card-actions";
  const restore = document.createElement("button");
  restore.className = "recovery-restore-button";
  restore.type = "button";
  restore.dataset.recoveryRestore = record.id;
  restore.textContent = "이 시점에서 시작";
  const remove = document.createElement("button");
  remove.className = "recovery-delete-button";
  remove.type = "button";
  remove.dataset.recoveryDelete = record.id;
  remove.setAttribute("aria-label", "이 복구 지점 삭제");
  remove.title = "삭제";
  remove.textContent = "×";
  actions.append(restore, remove);
  body.append(titleRow, time, actions);
  card.append(body);
  return card;
}

function revokeRecoveryPreviewUrls() {
  for (const url of recoveryPreviewUrls) {
    URL.revokeObjectURL(url);
  }
  recoveryPreviewUrls = [];
}

async function restoreRecoveryRecord(record) {
  if (recoveryRestoreInFlight || gameStarted) {
    return;
  }
  recoveryRestoreInFlight = true;
  closeRecoveryModal();
  setRecoveryActionMessage("선택한 시점으로 복구 중입니다...");
  try {
    const loadedRecord = record?.checkpoint?.bytes
      ? record
      : await recoveryStore.load(record.id);
    if (!loadedRecord?.checkpoint?.bytes) {
      throw new Error("선택한 자동 복구 데이터를 찾을 수 없습니다.");
    }
    await startGame(null, document.getElementById("start-gate"), {
      instrumentationEnabled: runtimeInstrumentationEnabled,
      recoveryRecord: loadedRecord,
    });
  } catch (error) {
    console.warn("automatic recovery restore failed", error);
    setRecoveryActionMessage(String(error?.message ?? error), "error");
    gameStarted = false;
    navigationGuard.sync();
    setupStartGate();
    await openRecoveryModal();
  } finally {
    recoveryRestoreInFlight = false;
    await updateRecoveryView();
  }
}

function resetAudioAfterRecovery(frameCounter) {
  audio.handleEvents([
    {
      type: "reset",
      reason: "automatic_recovery_restore",
      frame_counter: frameCounter ?? runtime.frameCounter(),
    },
  ]);
  pumpAudioEvents();
}

function setRecoveryActionMessage(text, type = "info") {
  const message = document.getElementById("recovery-action-message");
  if (!message) {
    return;
  }
  message.textContent = text;
  message.classList.toggle("is-visible", Boolean(text));
  message.classList.toggle("is-error", type === "error");
}

function formatRelativeRecoveryTime(value) {
  const timestamp = Date.parse(value);
  if (!Number.isFinite(timestamp)) {
    return "";
  }
  const seconds = Math.max(0, Math.round((Date.now() - timestamp) / 1000));
  if (seconds < 60) {
    return "방금 전";
  }
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) {
    return `${minutes}분 전`;
  }
  const hours = Math.floor(minutes / 60);
  return hours < 24 ? `${hours}시간 전` : `${Math.floor(hours / 24)}일 전`;
}

function scheduleAutoRecoveryCapture(
  delayMs = recoveryCapturesThisSession === 0
    ? AUTO_RECOVERY_FIRST_CAPTURE_DELAY_MS
    : AUTO_RECOVERY_INTERVAL_MS,
) {
  if (
    recoveryCaptureTimer !== null ||
    !runtimeSettings.autoRecovery ||
    !gameStarted ||
    recoveryInputGeneration === lastCapturedRecoveryInputGeneration
  ) {
    return;
  }
  recoveryCaptureTimer = window.setTimeout(async () => {
    recoveryCaptureTimer = null;
    let nextDelayMs = AUTO_RECOVERY_INTERVAL_MS;
    try {
      const captured = await captureAutomaticRecoveryCandidate();
      if (!captured) {
        nextDelayMs = automaticRecoveryRetryDelay();
      }
    } finally {
      scheduleAutoRecoveryCapture(nextDelayMs);
    }
  }, Math.max(250, delayMs));
}

function stopAutoRecoveryCapture() {
  if (recoveryCaptureTimer !== null) {
    clearTimeout(recoveryCaptureTimer);
    recoveryCaptureTimer = null;
  }
}

async function captureAutomaticRecoveryCandidate() {
  if (!canCaptureAutomaticRecovery()) {
    return false;
  }
  const startFrame = Number(runtime.frameCounter());
  const startSteps = Number(runtime.executedSteps());
  if (startFrame <= 0 || startFrame === lastRecoveryCandidateFrame) {
    return false;
  }
  recoveryCaptureInFlight = true;
  void updateRecoveryView();
  try {
    const screenshotPromise = createRecoveryScreenshotBlob();
    const checkpoint = await runtime.portableRecoveryExport("automatic-recovery");
    lastRecoveryCaptureDurationMs = Number(checkpoint.captureDurationMs ?? 0) || null;
    const screenshot = await screenshotPromise;
    const capturedFrame = Number(checkpoint.frameCounter ?? startFrame);
    const capturedSteps = Number(checkpoint.executedSteps ?? startSteps);
    lastRecoveryCandidateFrame = capturedFrame;
    await sleep(AUTO_RECOVERY_VALIDATION_MS);
    if (!canCaptureAutomaticRecovery()) {
      return false;
    }
    const validationFrame = Number(runtime.frameCounter());
    const validationSteps = Number(runtime.executedSteps());
    const frameDelta = Math.max(0, validationFrame - capturedFrame);
    const stepDelta = Math.max(0, validationSteps - capturedSteps);
    // Diagnostic execution can spend longer than the validation window
    // inside one rendered frame. VM progress still proves that this is
    // a live checkpoint rather than a terminal or paused state.
    if (frameDelta < 1 && stepDelta < 1_000) {
      return false;
    }
    await recoveryStore.save({
      checkpoint,
      screenshot,
      validation: {
        durationMs: AUTO_RECOVERY_VALIDATION_MS,
        captureDurationMs: lastRecoveryCaptureDurationMs,
        frameDelta,
        stepDelta,
      },
    });
    recoveryCapturesThisSession += 1;
    lastCapturedRecoveryInputGeneration = recoveryInputGeneration;
    await updateRecoveryView();
    return true;
  } catch (error) {
    console.warn("automatic recovery capture failed", error);
    setRecoveryActionMessage(`자동 복구 기록에 실패했습니다. ${String(error?.message ?? error)}`, "error");
    return false;
  } finally {
    recoveryCaptureInFlight = false;
    void updateRecoveryView();
  }
}

function canCaptureAutomaticRecovery() {
  return Boolean(
    runtimeSettings.autoRecovery &&
      gameStarted &&
      !paused &&
      activeInputSources.size === 0 &&
      recoveryInputGeneration !== lastCapturedRecoveryInputGeneration &&
      performance.now() - lastRecoveryInteractionAt >= AUTO_RECOVERY_INPUT_IDLE_MS &&
      !recoveryRestoreInFlight &&
      document.visibilityState === "visible" &&
      window.RUNTIME_RENDER_STATUS?.ok === true &&
      typeof runtime.portableRecoveryExport === "function",
  );
}

function automaticRecoveryRetryDelay() {
  const idleRemaining = Math.max(
    0,
    AUTO_RECOVERY_INPUT_IDLE_MS - (performance.now() - lastRecoveryInteractionAt),
  );
  return Math.min(
    AUTO_RECOVERY_INTERVAL_MS,
    Math.max(AUTO_RECOVERY_DEFER_MS, idleRemaining + 100),
  );
}

function createRecoveryScreenshotBlob() {
  if (!canvas.width || !canvas.height) {
    return Promise.resolve(null);
  }
  const preview = document.createElement("canvas");
  preview.width = 320;
  preview.height = 240;
  const previewContext = preview.getContext("2d", { alpha: false });
  previewContext.imageSmoothingEnabled = false;
  previewContext.fillStyle = "#000";
  previewContext.fillRect(0, 0, preview.width, preview.height);
  previewContext.drawImage(canvas, 0, 0, preview.width, preview.height);
  return new Promise((resolve) => {
    preview.toBlob((blob) => {
      if (blob) {
        resolve(blob);
        return;
      }
      preview.toBlob(resolve, "image/png");
    }, "image/webp", 0.78);
  });
}

function sleep(milliseconds) {
  return new Promise((resolve) => setTimeout(resolve, milliseconds));
}

function setDiagnosticActionMessage(text, type = "info") {
  const message = document.getElementById("diagnostic-action-message");
  if (!message) {
    return;
  }
  message.textContent = text;
  message.classList.toggle("is-visible", Boolean(text));
  message.classList.toggle("is-error", type === "error");
}

async function saveLocalCheckpoint() {
  setDiagnosticCheckpointBusy(true);
  setDiagnosticActionMessage("현재 런타임 상태를 저장 중입니다...");
  try {
    const checkpoint = await runtime.debugCheckpointExport?.("local-checkpoint");
    if (!checkpoint?.memory) {
      throw new Error("체크포인트를 만들 수 없습니다.");
    }
    const portableCheckpoint = await runtime.portableRecoveryExport?.("local-checkpoint");
    if (!portableCheckpoint?.bytes) {
      throw new Error("업데이트 호환 체크포인트를 만들 수 없습니다.");
    }
    const record = {
      id: LOCAL_CHECKPOINT_ID,
      format: checkpoint.format,
      checkpointCompatVersion: checkpoint.checkpointCompatVersion ?? null,
      runtimeFingerprint: checkpoint.runtimeFingerprint ?? currentCheckpointFingerprint(),
      runtimeComponents: checkpoint.runtimeComponents ?? null,
      createdAt: checkpoint.createdAt ?? new Date().toISOString(),
      frameCounter: checkpoint.frameCounter ?? runtime.frameCounter(),
      tickCount: checkpoint.tickCount ?? runtime.tickCount(),
      executedSteps: checkpoint.executedSteps ?? runtime.executedSteps(),
      memoryByteLength: checkpoint.memoryByteLength ?? checkpoint.memory.byteLength,
      portableFormat: portableCheckpoint.format,
      portableSchemaVersion: portableCheckpoint.schemaVersion,
      gameDataFingerprint: portableCheckpoint.gameDataFingerprint,
      portableByteLength: portableCheckpoint.byteLength ?? portableCheckpoint.bytes.byteLength,
      checkpoint,
      portableCheckpoint,
    };
    await putDebugCheckpointRecord(record);
    updateDiagnosticCheckpointDisplay(record);
    setDiagnosticActionMessage(
      `체크포인트를 저장했습니다. 프레임 ${record.frameCounter} · 업데이트 호환 ${formatBytes(record.portableByteLength)}`,
    );
  } catch (error) {
    setDiagnosticActionMessage(String(error?.message ?? error), "error");
  } finally {
    setDiagnosticCheckpointBusy(false);
  }
}

async function restoreLocalCheckpoint() {
  setDiagnosticCheckpointBusy(true);
  setDiagnosticActionMessage("체크포인트로 회귀 중입니다...");
  const shouldResume = gameStarted && !paused;
  try {
    const record = await readDebugCheckpointRecord();
    if (!record?.checkpoint && !record?.portableCheckpoint) {
      throw new Error("저장된 체크포인트가 없습니다.");
    }
    const compatibility = checkpointCompatibilityState(record);
    if (!compatibility.compatible) {
      throw new Error(compatibility.message);
    }
    releaseAllInputs();
    setPaused(true, "local-checkpoint-restore");
    const restored = compatibility.mode === "exact"
      ? await runtime.debugCheckpointImport?.(record.checkpoint)
      : await runtime.portableRecoveryImport?.(record.portableCheckpoint);
    audio.handleEvents([
      {
        type: "reset",
        reason: "local_checkpoint_restore",
        frame_counter: restored?.frameCounter ?? record.frameCounter ?? runtime.frameCounter(),
      },
    ]);
    pumpAudioEvents();
    resetRuntimeScheduler();
    drawRuntimeFrame("local-checkpoint-restore", lastRunStatus);
    setDiagnosticActionMessage(
      `체크포인트로 회귀했습니다${compatibility.mode === "portable" ? " (업데이트 호환 복원)" : ""}. 프레임 ${restored?.frameCounter ?? record.frameCounter ?? "-"}`,
    );
    if (shouldResume) {
      setPaused(false, null);
    }
  } catch (error) {
    setDiagnosticActionMessage(String(error?.message ?? error), "error");
  } finally {
    setDiagnosticCheckpointBusy(false);
  }
}

async function updateDiagnosticCheckpointView() {
  try {
    updateDiagnosticCheckpointDisplay(await readDebugCheckpointRecord());
  } catch (error) {
    updateDiagnosticCheckpointDisplay(null);
    console.warn("debug checkpoint read failed", error);
  }
}

function updateDiagnosticCheckpointDisplay(record) {
  const compatibility = checkpointCompatibilityState(record);
  diagnosticCheckpointAvailable = compatibility.compatible;
  const badge = document.getElementById("diagnostic-checkpoint-current");
  const restore = document.getElementById("diagnostic-checkpoint-restore");
  if (badge) {
    if (!record) {
      badge.textContent = "없음";
      badge.title = "";
    } else if (!compatibility.compatible) {
      badge.textContent = `호환 안 됨 · ${formatKstTimestamp(record.createdAt) ?? "이전 저장"}`;
      badge.title = compatibility.message;
    } else {
      const compatibilityLabel = compatibility.mode === "portable" ? "업데이트 호환" : "정밀";
      badge.textContent = `${compatibilityLabel} · ${formatKstTimestamp(record.createdAt) ?? "저장됨"} · F${record.frameCounter ?? "-"}`;
      badge.title = compatibility.mode === "portable"
        ? "런타임이 업데이트되어 portable 상태로 복원합니다."
        : `런타임 ${record.runtimeFingerprint ?? record.checkpoint?.runtimeFingerprint ?? ""}`;
    }
  }
  if (restore) {
    restore.disabled = !compatibility.compatible;
  }
}

function currentCheckpointFingerprint() {
  return runtime?.checkpointFingerprint?.() ?? null;
}

function currentGameDataFingerprint() {
  return runtime?.gameDataFingerprint?.() ?? null;
}

function currentPortableRecoverySchemaVersion() {
  return runtime?.portableRecoverySchemaVersion?.() ?? null;
}

function checkpointCompatibilityState(record) {
  if (!record) {
    return { compatible: false, message: "저장된 체크포인트가 없습니다." };
  }
  const current = currentCheckpointFingerprint();
  const stored = record.runtimeFingerprint ?? record.checkpoint?.runtimeFingerprint ?? null;
  if (stored && current && stored === current && record.checkpoint?.memory) {
    return { compatible: true, mode: "exact", message: "" };
  }
  const portable = record.portableCheckpoint;
  const currentGameData = currentGameDataFingerprint();
  const storedGameData = record.gameDataFingerprint ?? portable?.gameDataFingerprint ?? null;
  const currentSchema = currentPortableRecoverySchemaVersion();
  const storedSchema = Number(record.portableSchemaVersion ?? portable?.schemaVersion ?? 0);
  if (
    portable?.bytes &&
    currentGameData &&
    storedGameData === currentGameData &&
    currentSchema &&
    storedSchema === currentSchema
  ) {
    return { compatible: true, mode: "portable", message: "" };
  }
  if (!stored && !portable) {
    return {
      compatible: false,
      mode: null,
      message: "이 체크포인트는 버전 정보가 없어 회귀할 수 없습니다. 현재 버전에서 다시 저장하세요.",
    };
  }
  if (portable && storedGameData && currentGameData && storedGameData !== currentGameData) {
    return {
      compatible: false,
      mode: null,
      message: "게임 데이터가 변경된 체크포인트라 회귀할 수 없습니다.",
    };
  }
  return {
    compatible: false,
    mode: null,
    message: "호환 가능한 복구 상태가 없습니다. 현재 버전에서 체크포인트를 다시 저장하세요.",
  };
}

function setDiagnosticCheckpointBusy(busy) {
  for (const id of ["diagnostic-checkpoint-save", "diagnostic-checkpoint-restore"]) {
    const button = document.getElementById(id);
    if (button) {
      button.disabled = Boolean(busy) || (id === "diagnostic-checkpoint-restore" && !diagnosticCheckpointAvailable);
    }
  }
}

async function openDebugCheckpointDatabase() {
  return new Promise((resolve, reject) => {
    const request = indexedDB.open(DEBUG_CHECKPOINT_DB_NAME, DEBUG_CHECKPOINT_DB_VERSION);
    request.onupgradeneeded = () => {
      const db = request.result;
      if (!db.objectStoreNames.contains(DEBUG_CHECKPOINT_STORE_NAME)) {
        db.createObjectStore(DEBUG_CHECKPOINT_STORE_NAME, { keyPath: "id" });
      }
    };
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error);
    request.onblocked = () => reject(new Error("체크포인트 저장소가 다른 탭에 의해 차단되었습니다."));
  });
}

async function putDebugCheckpointRecord(record) {
  const db = await openDebugCheckpointDatabase();
  try {
    const transaction = db.transaction(DEBUG_CHECKPOINT_STORE_NAME, "readwrite");
    transaction.objectStore(DEBUG_CHECKPOINT_STORE_NAME).put(record);
    await idbTransactionDone(transaction);
  } finally {
    db.close();
  }
}

async function readDebugCheckpointRecord() {
  const db = await openDebugCheckpointDatabase();
  try {
    const transaction = db.transaction(DEBUG_CHECKPOINT_STORE_NAME, "readonly");
    const record = await idbRequest(transaction.objectStore(DEBUG_CHECKPOINT_STORE_NAME).get(LOCAL_CHECKPOINT_ID));
    await idbTransactionDone(transaction);
    return record ?? null;
  } finally {
    db.close();
  }
}

function idbRequest(request) {
  return new Promise((resolve, reject) => {
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error);
  });
}

function idbTransactionDone(transaction) {
  return new Promise((resolve, reject) => {
    transaction.oncomplete = () => resolve();
    transaction.onerror = () => reject(transaction.error);
    transaction.onabort = () => reject(transaction.error ?? new Error("IndexedDB transaction aborted"));
  });
}

function downloadBytesFile(filename, bytes, type) {
  const blob = new Blob([bytes], { type });
  const url = URL.createObjectURL(blob);
  try {
    const link = document.createElement("a");
    link.href = url;
    link.download = filename;
    link.click();
  } finally {
    setTimeout(() => URL.revokeObjectURL(url), 1000);
  }
}

function formatBytes(value) {
  const bytes = Math.max(0, Number(value) || 0);
  if (bytes < 1024) {
    return `${bytes} B`;
  }
  return `${(bytes / 1024).toFixed(1)} KB`;
}

function formatKstTimestamp(value) {
  if (!value) {
    return null;
  }
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) {
    return null;
  }
  return new Intl.DateTimeFormat("ko-KR", {
    timeZone: "Asia/Seoul",
    year: "2-digit",
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
  }).format(date);
}

function setupActionButton(button) {
  const buttonName = button.dataset.virtualButton;
  const codes = touchButtonCodeMap[buttonName];
  if (!codes?.length) {
    return;
  }
  const source = `touch:${buttonName}`;
  let pointerId = null;
  const press = (event) => {
    event.preventDefault();
    if (pointerId !== null) {
      return;
    }
    pointerId = event.pointerId;
    button.setPointerCapture?.(pointerId);
    button.classList.add("is-pressed");
    button.setAttribute("aria-pressed", "true");
    setInputCodes(codes, true, source, event);
  };
  const release = (event = null) => {
    if (event && pointerId !== null && event.pointerId !== pointerId) {
      return;
    }
    if (pointerId !== null) {
      try {
        button.releasePointerCapture?.(pointerId);
      } catch {
        // Pointer capture may already be gone after pointercancel/lostpointercapture.
      }
    }
    pointerId = null;
    button.classList.remove("is-pressed");
    button.setAttribute("aria-pressed", "false");
    setInputCodes(codes, false, source, event);
  };
  button.setAttribute("aria-pressed", "false");
  button.addEventListener("pointerdown", press);
  button.addEventListener("pointerup", release);
  button.addEventListener("pointercancel", release);
  button.addEventListener("lostpointercapture", () => release());
  button.addEventListener("contextmenu", (event) => event.preventDefault());
}

function setupJoystickControl(joystick, thumb) {
  let pointerId = null;
  let activeDirections = new Set();
  const source = "touch:joystick";

  const setDirections = (nextDirections, event = null) => {
    for (const [direction, code] of Object.entries(joystickCodeMap)) {
      const shouldPress = nextDirections.has(direction);
      const isPressed = activeDirections.has(direction);
      if (shouldPress !== isPressed) {
        setInputCode(code, shouldPress, source, event);
      }
    }
    activeDirections = nextDirections;
    joystick.dataset.direction = [...activeDirections].sort().join("-");
  };

  const update = (event) => {
    event.preventDefault();
    const rect = joystick.getBoundingClientRect();
    const centerX = rect.left + rect.width / 2;
    const centerY = rect.top + rect.height / 2;
    const dx = event.clientX - centerX;
    const dy = event.clientY - centerY;
    const radius = Math.min(rect.width, rect.height) / 2;
    const deadZone = Math.max(18, radius * JOYSTICK_DEAD_ZONE_RATIO);
    const distance = Math.hypot(dx, dy);
    const nextDirections = resolveJoystickDirections(dx, dy, deadZone, activeDirections);

    const maxThumb = radius * 0.46;
    const thumbScale = distance > maxThumb && distance > 0 ? maxThumb / distance : 1;
    thumb.style.setProperty("--stick-x", `${Math.round(dx * thumbScale)}px`);
    thumb.style.setProperty("--stick-y", `${Math.round(dy * thumbScale)}px`);
    setDirections(nextDirections, event);
  };

  const release = (event = null) => {
    if (event && pointerId !== null && event.pointerId !== pointerId) {
      return;
    }
    if (pointerId !== null) {
      try {
        joystick.releasePointerCapture?.(pointerId);
      } catch {
        // Pointer capture may already be gone after pointercancel/lostpointercapture.
      }
    }
    pointerId = null;
    joystick.classList.remove("is-active");
    thumb.style.setProperty("--stick-x", "0px");
    thumb.style.setProperty("--stick-y", "0px");
    setDirections(new Set(), event);
  };

  joystick.addEventListener("pointerdown", (event) => {
    event.preventDefault();
    if (pointerId !== null) {
      return;
    }
    pointerId = event.pointerId;
    joystick.setPointerCapture?.(pointerId);
    joystick.classList.add("is-active");
    update(event);
    if (gameStarted) {
      audio.resume().catch((error) => console.warn("audio resume failed", error));
    }
  });
  joystick.addEventListener("pointermove", (event) => {
    if (event.pointerId === pointerId) {
      update(event);
    }
  });
  joystick.addEventListener("pointerup", release);
  joystick.addEventListener("pointercancel", release);
  joystick.addEventListener("lostpointercapture", () => release());
  joystick.addEventListener("contextmenu", (event) => event.preventDefault());
}

function resolveJoystickDirections(dx, dy, deadZone, activeDirections = new Set()) {
  if (Math.hypot(dx, dy) < deadZone) {
    return new Set();
  }

  const horizontal = dx < 0 ? "left" : dx > 0 ? "right" : null;
  const vertical = dy < 0 ? "up" : dy > 0 ? "down" : null;
  const absX = Math.abs(dx);
  const absY = Math.abs(dy);
  const major = Math.max(absX, absY);
  const minor = Math.min(absX, absY);
  const wasSameDiagonal =
    horizontal !== null &&
    vertical !== null &&
    activeDirections.has(horizontal) &&
    activeDirections.has(vertical);
  const diagonalThreshold = wasSameDiagonal
    ? JOYSTICK_DIAGONAL_EXIT_RATIO
    : JOYSTICK_DIAGONAL_ENTER_RATIO;
  const directions = new Set();

  if (horizontal && vertical && major > 0 && minor / major >= diagonalThreshold) {
    directions.add(horizontal);
    directions.add(vertical);
    return directions;
  }

  if (absX > absY && horizontal) {
    directions.add(horizontal);
  } else if (vertical) {
    directions.add(vertical);
  } else if (horizontal) {
    directions.add(horizontal);
  }
  return directions;
}

function pumpAudioEvents(events = null) {
  const eventsFromRuntime = Array.isArray(events) ? events : runtime.drainAudioEvents();
  noteRuntimeAudioSignals(eventsFromRuntime);
  audio.handleEvents(eventsFromRuntime);
  window.RUNTIME_AUDIO_STATUS = audio.snapshot();
  updateSoundFontIndicator(window.RUNTIME_AUDIO_STATUS);
  return eventsFromRuntime.length;
}

function noteRuntimeAudioSignals(events = []) {
  for (const event of events) {
    if (event?.type === "reset" && event.reason === "midiStreamClose") {
      lastRuntimeExitSignalFrame = Number(event.frame_counter ?? runtime.frameCounter?.() ?? 0);
      lastRuntimeExitSignalAt = performance.now();
    }
  }
}

window.addEventListener("keydown", (event) => {
  if (gameStarted && event.code === "F8") {
    event.preventDefault();
    togglePause();
    return;
  }
  if (gameStarted && event.code === "F9") {
    event.preventDefault();
    const capture = debugRuntimeEnabled ? captureDebugSnapshot() : captureUserScreenshot();
    capture.catch((error) => console.error(error));
    return;
  }
  if (debugRuntimeEnabled && event.code === "F10") {
    event.preventDefault();
    captureDebugSnapshot({ label: "graphics-issue" }).catch((error) => console.error(error));
    return;
  }
  recordInput(event, true);
});
window.addEventListener("keyup", (event) => recordInput(event, false));
window.addEventListener("error", (event) => {
  noteSupportIssue("error", event.error ?? event.message, {
    file: event.filename || null,
    line: event.lineno || null,
    column: event.colno || null,
  });
});
window.addEventListener("unhandledrejection", (event) => {
  noteSupportIssue("unhandledrejection", event.reason);
});
window.addEventListener("pointerdown", () => {
  if (gameStarted && !paused) {
    audio.resume().catch((error) => console.warn("audio resume failed", error));
    void syncWakeLock();
  }
});
window.addEventListener("blur", releaseAllInputs);
window.addEventListener("visibilitychange", () => {
  if (document.visibilityState === "hidden") {
    releaseAllInputs();
    if (gameStarted && !paused) {
      hiddenAutoPaused = true;
      setPaused(true, "hidden-tab");
    }
    runtime.syncSaveFiles?.().catch((error) => console.warn("save sync failed", error));
  } else {
    resetRuntimeScheduler();
    if (hiddenAutoPaused && gameStarted && paused && autoPausedReason === "hidden-tab") {
      hiddenAutoPaused = false;
      setPaused(false, null);
    }
    void syncWakeLock();
  }
});
window.addEventListener("pagehide", (event) => {
  gamepadInput?.releaseAll();
  void wakeLockSentinel?.release?.().catch(() => null);
  runtime.syncSaveFiles?.().catch((error) => console.warn("save sync failed", error));
  if (event.persisted) {
    usageAnalytics.setPlaying(false);
  } else {
    usageAnalytics.endSession("pagehide", { terminal: true });
  }
});

function noteSupportIssue(type, value, detail = {}) {
  supportIssues.push({
    timestamp: new Date().toISOString(),
    type,
    message: String(value?.message ?? value ?? "unknown error").slice(0, 500),
    ...detail,
  });
  if (supportIssues.length > 20) {
    supportIssues.splice(0, supportIssues.length - 20);
  }
}

const CPU_STEPS_PER_VIRTUAL_MS_ESTIMATE = 6000;
const RUNTIME_LEAD_MARGIN_MS = 4;
let lastFrameCounter = runtime.frameCounter();
let lastPresentedFrameCounter = lastFrameCounter;
let lastRuntimeSliceAt = performance.now();
let nextRuntimeFrameAt = lastRuntimeSliceAt;
let runtimeTimer = null;
let runtimeRunning = false;
let estimatedCpuVirtualMs = Math.min(24, Math.max(6, targetFrameMs * 0.45));
let virtualClockErrorMs = 0;
let lastRuntimeReason = "loading";
let lastDrawMs = 0;
let dirtyFrameContinuationBudget = 0;

function resetRuntimeScheduler() {
  if (runtime.isWorkerRuntime) {
    lastFrameCounter = runtime.frameCounter();
    lastPresentedFrameCounter = lastFrameCounter;
    estimatedCpuVirtualMs = Math.min(24, Math.max(6, targetFrameMs * 0.45));
    virtualClockErrorMs = 0;
    dirtyFrameContinuationBudget = 0;
    return;
  }
  const now = performance.now();
  lastRuntimeSliceAt = now;
  nextRuntimeFrameAt = now;
  lastFrameCounter = runtime.frameCounter();
  lastPresentedFrameCounter = lastFrameCounter;
  estimatedCpuVirtualMs = Math.min(24, Math.max(6, targetFrameMs * 0.45));
  virtualClockErrorMs = 0;
  dirtyFrameContinuationBudget = 0;
  if (runtimeTimer !== null) {
    clearTimeout(runtimeTimer);
    runtimeTimer = null;
  }
  if (!paused) {
    scheduleRuntimeTick(0);
  }
}

function runtimeLeadMs() {
  return Math.min(
    Math.max(RUNTIME_LEAD_MARGIN_MS, targetFrameMs - 1),
    Math.max(RUNTIME_LEAD_MARGIN_MS, estimatedCpuVirtualMs + RUNTIME_LEAD_MARGIN_MS),
  );
}

function scheduleRuntimeTick(delayMs = null) {
  if (runtimeTimer !== null) {
    clearTimeout(runtimeTimer);
    runtimeTimer = null;
  }
  if (paused) {
    return;
  }
  const now = performance.now();
  const delay =
    delayMs === null
      ? Math.max(0, nextRuntimeFrameAt - runtimeLeadMs() - now)
      : Math.max(0, delayMs);
  runtimeTimer = setTimeout(runRuntimeTick, delay);
}

function unsignedDelta32(after, before) {
  return (Number(after) >>> 0) >= (Number(before) >>> 0)
    ? (Number(after) >>> 0) - (Number(before) >>> 0)
    : (0x1_0000_0000 - (Number(before) >>> 0)) + (Number(after) >>> 0);
}

function runtimeStopReason(runStatus, currentFrameCounter) {
  if (runStatus === 3) {
    return "runtime-unsupported-opcode";
  }
  if (runStatus === 4) {
    return "runtime-unsupported-api";
  }
  if (runStatus === 5) {
    return "runtime-message-wait";
  }
  if (isDirtyFrameStatus(runStatus)) {
    return "runtime-dirty-frame";
  }
  if (currentFrameCounter === lastFrameCounter) {
    return "runtime-step-budget";
  }
  return "runtime-frame";
}

function isDirtyFrameStatus(runStatus) {
  return runStatus === 6;
}

function runRuntimeTick() {
  runtimeTimer = null;
  if (paused || runtimeRunning) {
    return;
  }
  if (runtime.frameCounter() !== lastPresentedFrameCounter && dirtyFrameContinuationBudget <= 0) {
    scheduleRuntimeTick(Math.max(1, nextRuntimeFrameAt - performance.now()));
    return;
  }
  const now = performance.now();
  const runAt = nextRuntimeFrameAt - runtimeLeadMs();
  if (now + 0.5 < runAt) {
    scheduleRuntimeTick(runAt - now);
    return;
  }
  runtimeRunning = true;
  try {
    let runStatus = 0;
    const beforeFrame = runtime.frameCounter();
    const beforeSteps = runtime.executedSteps();
    const beforeTick = runtime.tickCount();
    const continuingDirtyFrame = dirtyFrameContinuationBudget > 0;
    if (continuingDirtyFrame) {
      dirtyFrameContinuationBudget -= 1;
    }
    const rawElapsedMs = Math.max(0, now - lastRuntimeSliceAt);
    const desiredTickDeltaMs = Math.max(1, targetFrameMs);
    const elapsedBudgetMs = continuingDirtyFrame
      ? Math.max(0, rawElapsedMs)
      : desiredTickDeltaMs;
    const predictedCpuMs = Math.min(
      Math.max(0, elapsedBudgetMs),
      Math.max(0, estimatedCpuVirtualMs + virtualClockErrorMs),
    );
    const minimumExternalAdvanceMs = continuingDirtyFrame
      ? 0
      // Positive clock error means the game already consumed too much virtual time.
      // Keep this correction; battle effects can slow down without it.
      : Math.max(0, desiredTickDeltaMs * 0.62 - Math.max(0, virtualClockErrorMs));
    const virtualElapsedMs = Math.max(
      minimumExternalAdvanceMs,
      Math.min(elapsedBudgetMs, elapsedBudgetMs - predictedCpuMs),
    );
    const runStartedAt = performance.now();
    runStatus = runtime.runFrame(frameStepBudget, virtualElapsedMs);
    lastRunStatus = runStatus;
    const runMs = performance.now() - runStartedAt;
    const audioStartedAt = performance.now();
    pumpAudioEvents();
    const audioMs = performance.now() - audioStartedAt;
    if (runStatus === 3 || runStatus === 4) {
      setPaused(true, `runtime-stop-status-${runStatus}`);
    }
    const currentFrameCounter = runtime.frameCounter();
    const frameDelta = currentFrameCounter - beforeFrame;
    const tickDeltaMs = unsignedDelta32(runtime.tickCount(), beforeTick);
    const cpuVirtualMs = Math.max(0, tickDeltaMs - virtualElapsedMs);
    const dirtyFrame = isDirtyFrameStatus(runStatus);
    const clockErrorTargetMs = continuingDirtyFrame ? rawElapsedMs : desiredTickDeltaMs;
    estimatedCpuVirtualMs = estimatedCpuVirtualMs * 0.82 + cpuVirtualMs * 0.18;
    virtualClockErrorMs = Math.max(
      -desiredTickDeltaMs,
      Math.min(desiredTickDeltaMs, virtualClockErrorMs + tickDeltaMs - clockErrorTargetMs),
    );
    dirtyFrameContinuationBudget =
      shouldContinueDirtyFrame(
        dirtyFrame,
        continuingDirtyFrame,
        cpuVirtualMs,
        runMs,
        desiredTickDeltaMs,
      ) ? 1 : 0;
    const reason = runtimeStopReason(runStatus, currentFrameCounter);
    lastRuntimeReason = reason;
    if (runStatus === 0 && currentFrameCounter === lastFrameCounter) {
      budgetStallCount += 1;
    } else {
      budgetStallCount = 0;
    }
    if (budgetStallCount >= 60) {
      setPaused(true, "step-budget-stall");
    }
    lastFrameCounter = currentFrameCounter;
    recordStatusSample(reason, runStatus, beforeFrame, beforeSteps, {
      frameDebtMs: rawElapsedMs,
      virtualElapsedMs,
      runMs,
      audioMs,
      drawMs: lastDrawMs,
      tickDeltaMs,
      cpuVirtualMs,
      virtualClockErrorMs,
      minimumExternalAdvanceMs,
      dirtyContinuation: continuingDirtyFrame,
    });
    lastRuntimeSliceAt = performance.now();
    if (!paused) {
      const delay = dirtyFrameContinuationBudget > 0
        ? 0
        : frameDelta > 0
          ? Math.max(1, nextRuntimeFrameAt - performance.now())
          : 0;
      scheduleRuntimeTick(delay);
    }
  } catch (error) {
    handleRuntimeError(error);
  } finally {
    runtimeRunning = false;
  }
}

function shouldContinueDirtyFrame(
  dirtyFrame,
  continuingDirtyFrame,
  cpuVirtualMs,
  runMs,
  desiredTickDeltaMs,
) {
  if (!dirtyFrame || continuingDirtyFrame) {
    return false;
  }
  // VM CPU time is deterministic across browsers. Wall-clock time only keeps
  // an overloaded host from starting work it cannot finish within one slice.
  return cpuVirtualMs < dirtyFrameContinuationBudgetMs(desiredTickDeltaMs)
    && runMs < desiredTickDeltaMs;
}

function dirtyFrameContinuationBudgetMs(desiredTickDeltaMs) {
  const defaultFrameMs = DEFAULT_RUNTIME_SETTINGS.fieldFrameMs;
  const slowerThanDefaultMs = Math.max(0, desiredTickDeltaMs - defaultFrameMs);
  return Math.max(0, defaultFrameMs * 0.55 - slowerThanDefaultMs * 2);
}

function handleWorkerRuntimeMessage(message) {
  noteRuntimeAudioSignals(message.audioEvents);
  if (message.state) {
    const wasPaused = paused;
    const previousReason = autoPausedReason;
    const incomingPaused = Boolean(message.state.paused);
    const incomingReason = normalizeAutoPausedReason(message.state.autoPausedReason, message.state);
    const incomingPauseRevision = Number(message.state.pauseRevision ?? 0);
    const stalePauseState =
      runtime.isWorkerRuntime && incomingPauseRevision < lastPauseCommandRevision;
    const keepLocalPause =
      paused &&
      !incomingPaused &&
      autoPausedReason !== null;
    if (!stalePauseState && !keepLocalPause) {
      paused = incomingPaused;
      autoPausedReason = incomingReason;
    }
    if (autoPausedReason === "game-exited") {
      stopAutoRecoveryCapture();
      recoveryStore.markSessionClean();
      usageAnalytics.endSession("game_exit");
    } else {
      usageAnalytics.setPlaying(!paused);
    }
    lastRunStatus = message.state.runStatus ?? lastRunStatus;
    if (wasPaused !== paused || previousReason !== autoPausedReason) {
      navigationGuard.sync();
      updatePausePresentation();
      syncAudioPauseState();
    }
  }
  pumpAudioEvents(message.audioEvents);
  if (message.type !== "frame") {
    return;
  }
  const drawStartedAt = performance.now();
  drawRuntimeFrame(message.state?.reason ?? message.sample?.reason ?? "runtime-frame", lastRunStatus);
  const drawMs = performance.now() - drawStartedAt;
  if (message.sample) {
    statusHistory.push({
      ...message.sample,
      drawMs: Number(drawMs.toFixed(3)),
      debug: debugRuntimeEnabled && runtimeInstrumentationEnabled
        ? compactDebugSnapshot(window.RUNTIME_RENDER_STATUS?.lastRun?.debug_snapshot ?? null)
        : null,
    });
    if (statusHistory.length > 1200) {
      statusHistory.splice(0, statusHistory.length - 1200);
    }
  }
}

function paintTick() {
  try {
    if (paused) {
      const now = performance.now();
      lastRuntimeSliceAt = now;
      nextRuntimeFrameAt = now;
      const drawStartedAt = performance.now();
      drawRuntimeFrame("paused", lastRunStatus);
      lastDrawMs = performance.now() - drawStartedAt;
    } else {
      const now = performance.now();
      const currentFrameCounter = runtime.frameCounter();
      const hasNewFrame = currentFrameCounter !== lastPresentedFrameCounter;
      if (hasNewFrame && now + 0.5 >= nextRuntimeFrameAt) {
        const drawStartedAt = performance.now();
        drawRuntimeFrame(lastRuntimeReason, lastRunStatus);
        lastDrawMs = performance.now() - drawStartedAt;
        lastPresentedFrameCounter = currentFrameCounter;
        nextRuntimeFrameAt = Math.max(
          nextRuntimeFrameAt + Math.max(1, targetFrameMs),
          performance.now(),
        );
        scheduleRuntimeTick();
      } else if (!hasNewFrame && window.RUNTIME_RENDER_STATUS?.ok !== true) {
        const drawStartedAt = performance.now();
        drawRuntimeFrame("frame-wait", lastRunStatus);
        lastDrawMs = performance.now() - drawStartedAt;
      }
    }
  } catch (error) {
    handleRuntimeError(error);
  } finally {
    requestAnimationFrame(paintTick);
  }
}

function handleRuntimeError(error) {
  usageAnalytics.reportRuntimeError("runtime");
  window.RUNTIME_RENDER_STATUS = {
    ok: false,
    mode: "wasm-runtime",
    runtimeMode,
    clockMode: runtimeClockMode,
    reason: "runtime-error",
    staticFrameSwap: false,
    error: String(error?.message ?? error),
    runtimeSeed,
    runtimeSeedSource,
    instrumentationEnabled: runtimeInstrumentationEnabled,
    executionProfile: runtimeInstrumentationEnabled ? "diagnostic" : "fast",
    frameCounter: runtime.frameCounter(),
    tickCount: runtime.tickCount(),
    executedSteps: runtime.executedSteps(),
    lastRun: runtimeInstrumentationEnabled ? runtime.lastRun?.() : null,
    paused,
    autoPausedReason,
  };
  console.error(error);
}

function setupPauseOverlayControls() {
  pauseResumeButton?.addEventListener("click", () => {
    if (paused && !isTerminalPauseReason(autoPausedReason)) {
      setPaused(false, null);
    }
  });
  pauseRestartButton?.addEventListener("click", () => {
    restartGame().catch((error) => handleRuntimeError(error));
  });
}

async function restartGame() {
  if (runtimeRestarting) {
    return;
  }
  runtimeRestarting = true;
  usageAnalytics.endSession("restart");
  navigationGuard.sync();
  releaseAllInputs();
  stopAutoRecoveryCapture();
  recoveryStore.markSessionClean();
  paused = true;
  autoPausedReason = "restarting";
  hiddenAutoPaused = false;
  updatePausePresentation();
  syncAudioPauseState();
  clearRuntimeTimer();
  try {
    await runtime.syncSaveFiles?.().catch((error) => console.warn("save sync failed", error));
    runtime.dispose?.();
    runtime = await createConfiguredRuntime();
    attachRuntimeReferences();
    attachRuntimeFrameHandler();
    resetRuntimeSessionForNewInstance();
    await startGame(null, null);
  } finally {
    runtimeRestarting = false;
    navigationGuard.sync();
    updatePausePresentation();
  }
}

function resetRuntimeSessionForNewInstance() {
  lastFrameCounter = runtime.frameCounter();
  lastPresentedFrameCounter = lastFrameCounter;
  lastRuntimeSliceAt = performance.now();
  nextRuntimeFrameAt = lastRuntimeSliceAt;
  estimatedCpuVirtualMs = Math.min(24, Math.max(6, targetFrameMs * 0.45));
  virtualClockErrorMs = 0;
  lastRuntimeReason = "runtime-restarted";
  lastDrawMs = 0;
  dirtyFrameContinuationBudget = 0;
  budgetStallCount = 0;
  lastRunStatus = 0;
  lastRuntimeExitSignalFrame = null;
  lastRuntimeExitSignalAt = 0;
  gameStarted = false;
  navigationGuard.sync();
  stopAutoRecoveryCapture();
  paused = true;
  autoPausedReason = "awaiting-restart";
  window.RUNTIME_RENDER_STATUS = {
    ...window.RUNTIME_RENDER_STATUS,
    ok: false,
    reason: "awaiting-restart",
    paused: true,
    autoPausedReason: "awaiting-restart",
    frameCounter: runtime.frameCounter(),
    tickCount: runtime.tickCount(),
    executedSteps: runtime.executedSteps(),
  };
}

function clearRuntimeTimer() {
  if (runtimeTimer !== null) {
    clearTimeout(runtimeTimer);
    runtimeTimer = null;
  }
  runtimeRunning = false;
}

function requestPersistentStorage() {
  // Ask the browser not to evict saves and recovery points under storage
  // pressure. Purely local; the answer only affects eviction policy.
  try {
    void navigator.storage?.persist?.()?.catch?.(() => false);
  } catch {
    // Unsupported or blocked: saves keep the default best-effort policy.
  }
}

function attachRuntimeFrameHandler() {
  if (runtime.isWorkerRuntime) {
    runtime.setFrameHandler(handleWorkerRuntimeMessage);
  }
}

function setupStartGate() {
  const gate = document.getElementById("start-gate");
  const button = document.getElementById("start-game-button");
  const fastButton = document.getElementById("start-fast-game-button");
  if (!button) {
    window.RUNTIME_RENDER_STATUS = {
      ...window.RUNTIME_RENDER_STATUS,
      reason: "awaiting-start-button",
      paused: true,
      autoPausedReason: "awaiting-start-button",
    };
    if (startGateRetryTimer === null) {
      startGateRetryTimer = window.setTimeout(() => {
        startGateRetryTimer = null;
        setupStartGate();
      }, 0);
    }
    return;
  }
  if (startGateRetryTimer !== null) {
    clearTimeout(startGateRetryTimer);
    startGateRetryTimer = null;
  }
  setStartProgress({
    percent: 100,
    label: "준비 완료",
    detail: debugRuntimeEnabled
      ? "고속 실행 또는 정밀 디버그를 선택하면 오디오 권한을 활성화하고 게임을 시작합니다."
      : "시작하기를 누르면 브라우저 오디오 권한을 활성화하고 게임을 시작합니다.",
  });
  launcher.setStage("ready");
  button.disabled = false;
  button.textContent = debugRuntimeEnabled ? "정밀 디버그" : "시작하기";
  if (fastButton && debugRuntimeEnabled) {
    fastButton.disabled = false;
    fastButton.textContent = "고속 실행";
  }
  const handleStartError = (error) => {
    gameStarted = false;
    navigationGuard.sync();
    button.disabled = false;
    button.textContent = debugRuntimeEnabled ? "정밀 디버그 재시도" : "다시 시도";
    if (fastButton && debugRuntimeEnabled) {
      fastButton.disabled = false;
      fastButton.textContent = "고속 실행 재시도";
    }
    handleRuntimeError(error);
  };
  if (button.dataset.startGateBound !== "1") {
    button.dataset.startGateBound = "1";
    button.addEventListener("click", () => {
      startGame(button, gate, { instrumentationEnabled: debugRuntimeEnabled }).catch(
        handleStartError,
      );
    });
  }
  if (fastButton && fastButton.dataset.startGateBound !== "1") {
    fastButton.dataset.startGateBound = "1";
    fastButton.addEventListener("click", () => {
      startGame(fastButton, gate, { instrumentationEnabled: false }).catch(
        handleStartError,
      );
    });
  }
  window.RUNTIME_RENDER_STATUS = {
    ...window.RUNTIME_RENDER_STATUS,
    reason: "awaiting-start",
    paused: true,
    autoPausedReason: "awaiting-start",
  };
}

async function startGame(
  button = null,
  gate = null,
  {
    instrumentationEnabled = runtimeInstrumentationEnabled,
    recoveryRecord = null,
  } = {},
) {
  if (gameStarted) {
    return;
  }
  gameStarted = true;
  for (const startButton of [
    document.getElementById("start-fast-game-button"),
    document.getElementById("start-game-button"),
  ]) {
    if (startButton) {
      startButton.disabled = true;
    }
  }
  if (button) {
    button.textContent = "실행 프로필 적용 중";
  }
  await setRuntimeInstrumentationEnabled(instrumentationEnabled);
  setStartProgress({
    percent: 100,
    label: "오디오 권한 활성화 중",
    detail: "브라우저 오디오 컨텍스트를 사용자 입력으로 시작하고 있습니다.",
  });
  await audio.resume();
  window.RUNTIME_AUDIO_STATUS = audio.snapshot();
  updateSoundFontIndicator(window.RUNTIME_AUDIO_STATUS);
  let restoredFrame = null;
  if (recoveryRecord?.checkpoint) {
    setStartProgress({
      percent: 100,
      label: "플레이 복구 중",
      detail: `${formatKstTimestamp(recoveryRecord.createdAt) ?? "선택한 시점"}의 게임 상태를 불러오고 있습니다.`,
    });
    const restored = await runtime.portableRecoveryImport(recoveryRecord.checkpoint);
    restoredFrame = Number(restored?.frameCounter ?? recoveryRecord.frameCounter ?? 0);
    resetAudioAfterRecovery(restoredFrame);
    resetRuntimeScheduler();
    drawRuntimeFrame("automatic-recovery-start", lastRunStatus);
    lastRecoveryCandidateFrame = restoredFrame;
  }
  setStartProgress({
    percent: 100,
    label: "게임 시작 중",
    detail: soundFontReadyForStart
      ? "런타임을 재개하고 첫 화면을 표시하고 있습니다."
      : "오디오 권한을 활성화한 뒤 런타임을 재개하고 있습니다.",
  });
  if (button) {
    button.textContent = "게임 시작 중";
  }
  gate?.classList.add("is-hidden");
  launcher.setStage("running");
  requestPersistentStorage();
  paused = false;
  autoPausedReason = null;
  updatePausePresentation();
  syncAudioPauseState();
  void syncWakeLock();
  if (runtime.isWorkerRuntime) {
    runtime.start();
  } else {
    resetRuntimeScheduler();
    startPaintLoop();
  }
  if (runtimeSettings.autoRecovery) {
    // Do not serialize the intro before the player has interacted. Each
    // later input generation may create one recovery point after idle.
    lastCapturedRecoveryInputGeneration = recoveryInputGeneration;
    recoveryCapturesThisSession = 0;
    recoveryStore.markSessionStarted({
      frameCounter: restoredFrame ?? runtime.frameCounter(),
      restoredFrom: recoveryRecord?.id ?? null,
    });
    scheduleAutoRecoveryCapture();
  } else {
    recoveryStore.markSessionClean();
  }
  usageAnalytics.startSession(
    recoveryRecord ? "recovery" : runtimeRestarting ? "restart" : "new",
  );
  navigationGuard.sync();
  if (recoveryRecord) {
    setRecoveryActionMessage(
      `${formatKstTimestamp(recoveryRecord.createdAt) ?? "선택한 시점"}에서 플레이를 계속합니다.`,
    );
  }
  void updateRecoveryView();
}

async function setRuntimeInstrumentationEnabled(
  enabled,
  { showMessage = false } = {},
) {
  const nextEnabled = debugRuntimeEnabled && Boolean(enabled);
  if (runtimeInstrumentationUpdateInFlight) {
    return runtimeInstrumentationEnabled;
  }
  runtimeInstrumentationUpdateInFlight = true;
  updateRuntimeInstrumentationView();
  try {
    if (!nextEnabled) {
      await Promise.resolve(runtime.traceStop?.()).catch(() => null);
      await Promise.resolve(runtime.traceProbeStop?.()).catch(() => null);
      await Promise.resolve(runtime.traceValueProbeStop?.()).catch(() => null);
    }
    let appliedEnabled = nextEnabled;
    if (runtime.setInstrumentationEnabled) {
      const result = await Promise.resolve(
        runtime.setInstrumentationEnabled(nextEnabled),
      );
      if (typeof result?.instrumentationEnabled === "boolean") {
        appliedEnabled = result.instrumentationEnabled;
      }
    } else {
      runtime.setApiCallLoggingEnabled?.(nextEnabled);
      runtime.setRuntimeDiagnosticsEnabled?.(nextEnabled);
    }
    if (appliedEnabled !== nextEnabled) {
      throw new Error(
        `실행 프로필 적용 불일치: 요청=${nextEnabled ? "diagnostic" : "fast"}, 적용=${appliedEnabled ? "diagnostic" : "fast"}`,
      );
    }
    runtimeInstrumentationEnabled = appliedEnabled;
    runtime.setRenderDebugEnabled?.(appliedEnabled && renderDebugEnabled);
    window.RUNTIME_RENDER_STATUS = {
      ...window.RUNTIME_RENDER_STATUS,
      instrumentationEnabled: appliedEnabled,
      executionProfile: appliedEnabled ? "diagnostic" : "fast",
    };
    if (showMessage) {
      setDiagnosticActionMessage(
        nextEnabled
          ? "정밀 진단을 켰습니다. 지금부터 상세 로그와 추적 데이터를 수집할 수 있습니다."
          : "고속 실행으로 전환했습니다. 로컬 진단 기능은 계속 사용할 수 있습니다.",
      );
    }
    return nextEnabled;
  } finally {
    runtimeInstrumentationUpdateInFlight = false;
    updateRuntimeInstrumentationView();
  }
}

function updateRuntimeInstrumentationView() {
  const badge = document.getElementById("diagnostic-runtime-profile-current");
  const button = document.getElementById("diagnostic-runtime-profile-toggle");
  if (badge) {
    badge.textContent = runtimeInstrumentationEnabled ? "정밀 진단" : "고속 실행";
  }
  if (button) {
    button.disabled = runtimeInstrumentationUpdateInFlight;
    button.textContent = runtimeInstrumentationUpdateInFlight
      ? "전환 중"
      : runtimeInstrumentationEnabled
        ? "고속 실행으로 전환"
        : "정밀 진단 켜기";
  }
}

async function preloadSoundFontForStart({ forceRetry = false } = {}) {
  if (window.RUNTIME_AUDIO_STATUS?.soundFont?.status === "disabled") {
    setStartProgress({
      percent: 99,
      label: "기본 오디오 준비 완료",
      detail: "선택적 사운드폰트 없이 브라우저 기본 합성음을 사용합니다.",
    });
    return false;
  }
  if (typeof audio.preloadSoundFontResource === "function") {
    await audio.preloadSoundFontResource();
    window.RUNTIME_AUDIO_STATUS = audio.snapshot();
    updateSoundFontIndicator(window.RUNTIME_AUDIO_STATUS);
  }
  if (forceRetry && typeof audio.retrySoundFont === "function") {
    await audio.retrySoundFont();
  } else {
    await audio.loadSoundFont();
  }
  window.RUNTIME_AUDIO_STATUS = audio.snapshot();
  updateSoundFontIndicator(window.RUNTIME_AUDIO_STATUS);
  const soundFont = window.RUNTIME_AUDIO_STATUS?.soundFont;
  if (soundFont?.status === "ready") {
    setStartProgress({
      percent: 99,
      label: "사운드폰트 준비 완료",
      detail: "사운드폰트와 오디오 워크렛 준비가 끝났습니다.",
    });
    return true;
  }
  if (soundFont?.error === "AudioWorklet is unavailable in this browser") {
    setStartProgress({
      percent: 99,
      label: "사운드폰트 파일 확인 완료",
      detail: "이 브라우저에서는 SoundFont 합성을 사용할 수 없어 기본 오디오로 시작합니다.",
    });
    return false;
  }
  throw new Error(soundFont?.error || "사운드폰트 준비에 실패했습니다.");
}

function startPaintLoop() {
  if (paintLoopStarted) {
    return;
  }
  paintLoopStarted = true;
  requestAnimationFrame(paintTick);
}

setupPauseOverlayControls();
attachRuntimeFrameHandler();
usageAnalytics.markRuntimeReady(soundFontReadyForStart ? "soundfont" : "audio-fallback");
setupStartGate();
void registerReleaseServiceWorker({ debug: debugRuntimeEnabled });
