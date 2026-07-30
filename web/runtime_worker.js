import { createCompatibilityRuntime } from "./runtime.js?protocol=runtime-worker-v2";

const RUNTIME_WORKER_PROTOCOL_VERSION = "runtime-worker-v2";

const DEFAULT_SETTINGS = Object.freeze({
  fieldFrameMs: 49,
});

let runtime = null;
let settings = { ...DEFAULT_SETTINGS };
let frameStepBudget = 1_000_000;
let renderDebugEnabled = false;
let runtimeMode = "release";
let instrumentationEnabled = false;
let runtimeSeed = 0;
let runtimeSeedSource = "random";
let paused = true;
let autoPausedReason = null;
let pauseRevision = 0;
let timer = null;
let running = false;
let lastFrameCounter = 0;
let lastSliceAt = performance.now();
let nextFrameAt = lastSliceAt;
let estimatedCpuVirtualMs = 20;
let virtualClockErrorMs = 0;
let lastRunStatus = 0;
let budgetStallCount = 0;
let dirtyFrameContinuationBudget = 0;
let lastPostedSaveFrame = -60;

self.addEventListener("message", (event) => {
  handleMessage(event.data).catch((error) => postError(error));
});

async function handleMessage(message) {
  switch (message?.type) {
    case "init":
      await initRuntime(message);
      return;
    case "start":
      paused = false;
      autoPausedReason = null;
      resetSchedule();
      scheduleTick(0);
      return;
    case "pause":
      pauseRevision = Math.max(pauseRevision, Number(message.pauseRevision) || 0);
      paused = Boolean(message.paused);
      autoPausedReason = paused ? message.reason ?? "manual" : null;
      if (paused) {
        clearTimer();
      } else {
        resetSchedule();
        scheduleTick(0);
      }
      postState("pause-state");
      return;
    case "settings":
      settings = normalizeSettings({ ...settings, ...(message.settings ?? {}) });
      renderDebugEnabled = Boolean(message.renderDebugEnabled);
      applySettingsToRuntime();
      resetSchedule();
      if (!paused) {
        scheduleTick(0);
      }
      return;
    case "instrumentation":
      instrumentationEnabled = runtimeMode === "debug" && Boolean(message.enabled);
      applyInstrumentationToRuntime();
      postState("instrumentation-changed");
      return;
    case "key":
      runtime?.setKeyCode(message.code, Boolean(message.down));
      return;
    case "request":
      await handleRequest(message);
      return;
    default:
      return;
  }
}

async function initRuntime(message) {
  if (message.workerProtocolVersion !== RUNTIME_WORKER_PROTOCOL_VERSION) {
    throw new Error(
      `runtime worker protocol mismatch: expected ${RUNTIME_WORKER_PROTOCOL_VERSION}, got ${message.workerProtocolVersion ?? "unknown"}`,
    );
  }
  settings = normalizeSettings(message.settings);
  frameStepBudget = Math.max(1000, Number(message.frameStepBudget) || 1_000_000);
  renderDebugEnabled = Boolean(message.renderDebugEnabled);
  runtimeMode = message.runtimeMode ?? runtimeMode;
  instrumentationEnabled =
    runtimeMode === "debug" && Boolean(message.instrumentationEnabled ?? true);
  runtimeSeed = Number(message.runtimeSeed ?? 0) >>> 0;
  runtimeSeedSource = message.runtimeSeedSource ?? runtimeSeedSource;
  postProgress("worker-start", "워커 런타임 시작 중", 6, "백그라운드 실행 스레드를 준비하고 있습니다.");
  runtime = await createCompatibilityRuntime({
    ...message.runtimeOptions,
    onProgress: (progress) => postProgress(progress),
  });
  runtime.seedTime(runtimeSeed);
  applyInstrumentationToRuntime();
  applySettingsToRuntime();
  lastFrameCounter = runtime.frameCounter();
  lastPostedSaveFrame = lastFrameCounter;
  resetSchedule();
  self.postMessage({
    type: "ready",
    state: stateSnapshot("ready"),
    saveStatus: runtime.savePersistenceStatus?.(),
    saveSlots: runtime.saveSlots?.(),
  });
}

function postProgress(stepOrProgress, label = "", percent = 0, detail = "") {
  const progress =
    typeof stepOrProgress === "object" && stepOrProgress !== null
      ? stepOrProgress
      : { step: stepOrProgress, label, percent, detail };
  self.postMessage({
    type: "progress",
    progress: {
      step: progress.step ?? "runtime-progress",
      label: progress.label ?? "",
      percent: Math.max(0, Math.min(100, Math.round(Number(progress.percent) || 0))),
      detail: progress.detail ?? "",
    },
  });
}

async function handleRequest(message) {
  const id = message.id;
  try {
    let result = null;
    let responseFrame = null;
    const transfer = [];
    switch (message.method) {
      case "setInstrumentationEnabled":
        instrumentationEnabled =
          runtimeMode === "debug" && Boolean(message.enabled);
        applyInstrumentationToRuntime();
        result = {
          instrumentationEnabled,
          executionProfile: instrumentationEnabled ? "diagnostic" : "fast",
        };
        break;
      case "syncSaveFiles":
        result = await runtime.syncSaveFiles();
        break;
      case "saveSlots":
        result = runtime.saveSlots();
        break;
      case "savePersistenceStatus":
        result = runtime.savePersistenceStatus();
        break;
      case "resourceStats":
        result = runtime.resourceStats?.() ?? null;
        break;
      case "traceStart":
        result = runtime.traceStart(message.label ?? "trace");
        break;
      case "traceProbeStart":
        result = runtime.traceProbeStart(message.label ?? "probe");
        break;
      case "traceProbeStop":
        result = runtime.traceProbeStop();
        break;
      case "traceValueProbeStart":
        result = runtime.traceValueProbeStart(message.config ?? {});
        break;
      case "traceValueProbeStop":
        result = runtime.traceValueProbeStop();
        break;
      case "traceStop":
        result = runtime.traceStop();
        break;
      case "traceClear":
        result = runtime.traceClear();
        break;
      case "traceExport":
        result = runtime.traceExport();
        break;
      case "exportSaveSlotFile":
        result = await runtime.exportSaveSlotFile(message.slotNumber);
        if (result?.bytes) {
          result = {
            ...result,
            bytes: Array.from(result.bytes),
          };
        }
        break;
      case "importSaveSlotFile":
        result = await runtime.importSaveSlotFile(message.slotNumber, new Uint8Array(message.bytes ?? []));
        break;
      case "deleteSaveSlot":
        result = await runtime.deleteSaveSlot(message.slotNumber);
        break;
      case "readVirtualFile":
        result = Array.from(runtime.readVirtualFile(message.path) ?? []);
        break;
      case "writeVirtualFile":
        runtime.writeVirtualFile(message.path, new Uint8Array(message.bytes ?? []));
        result = true;
        break;
      case "debugStateSave":
        result = runtime.debugStateSave(message.name);
        break;
      case "debugStateLoad":
        result = runtime.debugStateLoad(message.name);
        break;
      case "debugStateDelete":
        result = runtime.debugStateDelete(message.name);
        break;
      case "debugStateSlots":
        result = runtime.debugStateSlots();
        break;
      case "debugCheckpointExport":
        result = runtime.debugCheckpointExport(message.label ?? "checkpoint");
        if (result?.memory instanceof ArrayBuffer) {
          transfer.push(result.memory);
        }
        break;
      case "debugCheckpointImport":
        result = runtime.debugCheckpointImport(message.checkpoint);
        responseFrame = buildFramePayload(transfer);
        break;
      case "portableRecoveryExport": {
        const captureStartedAt = performance.now();
        result = runtime.portableRecoveryExport(message.label ?? "recovery");
        result.captureDurationMs = Number((performance.now() - captureStartedAt).toFixed(3));
        if (result?.bytes instanceof ArrayBuffer) {
          transfer.push(result.bytes);
        }
        break;
      }
      case "portableRecoveryImport":
        result = runtime.portableRecoveryImport(message.checkpoint);
        lastFrameCounter = runtime.frameCounter();
        lastPostedSaveFrame = lastFrameCounter;
        resetSchedule();
        responseFrame = buildFramePayload(transfer);
        break;
      case "snapshot":
        result = buildSnapshot(Boolean(message.includeIndexed));
        break;
      default:
        throw new Error(`unknown worker request: ${message.method}`);
    }
    self.postMessage({
      type: "response",
      id,
      result,
      state: runtime ? stateSnapshot("request-complete") : null,
      frame: responseFrame,
      audioEvents: runtime.drainAudioEvents?.() ?? [],
      saveStatus: runtime.savePersistenceStatus?.(),
      saveSlots: runtime.saveSlots?.(),
    }, transfer);
  } catch (error) {
    self.postMessage({
      type: "response",
      id,
      error: String(error?.message ?? error),
    });
  }
}

function runTick() {
  timer = null;
  if (!runtime || paused || running) {
    return;
  }
  running = true;
  try {
    const now = performance.now();
    const desiredTickDeltaMs = Math.max(1, Number(settings.fieldFrameMs) || DEFAULT_SETTINGS.fieldFrameMs);
    const continuingDirtyFrame = dirtyFrameContinuationBudget > 0;
    if (continuingDirtyFrame) {
      dirtyFrameContinuationBudget -= 1;
    }
    const beforeFrame = runtime.frameCounter();
    const beforeSteps = runtime.executedSteps();
    const beforeTick = runtime.tickCount();
    const rawElapsedMs = Math.max(0, now - lastSliceAt);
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
    let runStatus = 0;
    runStatus = runtime.runFrame(frameStepBudget, virtualElapsedMs);
    lastRunStatus = runStatus;
    if (runStatus === 3 || runStatus === 4) {
      paused = true;
      autoPausedReason = `runtime-stop-status-${runStatus}`;
    }
    const runMs = performance.now() - runStartedAt;
    const audioStartedAt = performance.now();
    const audioEvents = runtime.drainAudioEvents();
    const audioMs = performance.now() - audioStartedAt;
    const currentFrameCounter = runtime.frameCounter();
    const frameDelta = currentFrameCounter - beforeFrame;
    const tickDeltaMs = unsignedDelta32(runtime.tickCount(), beforeTick);
    const cpuVirtualMs = Math.max(0, tickDeltaMs - virtualElapsedMs);
    const dirtyFrame = isDirtyFrameStatus(runStatus);
    const clockErrorTargetMs = continuingDirtyFrame ? rawElapsedMs : desiredTickDeltaMs;
    estimatedCpuVirtualMs = estimatedCpuVirtualMs * 0.82 + cpuVirtualMs * 0.18;
    virtualClockErrorMs = clamp(
      virtualClockErrorMs + tickDeltaMs - clockErrorTargetMs,
      -desiredTickDeltaMs,
      desiredTickDeltaMs,
    );
    dirtyFrameContinuationBudget =
      shouldContinueDirtyFrame(
        dirtyFrame,
        continuingDirtyFrame,
        cpuVirtualMs,
        runMs,
        desiredTickDeltaMs,
      ) ? 1 : 0;
    const reason = runtimeStopReason(runStatus, currentFrameCounter, beforeFrame);
    if (runStatus === 0 && currentFrameCounter === lastFrameCounter) {
      budgetStallCount += 1;
    } else {
      budgetStallCount = 0;
    }
    if (budgetStallCount >= 60) {
      paused = true;
      autoPausedReason = "step-budget-stall";
    }
    lastFrameCounter = currentFrameCounter;
    const sample = {
      time: Date.now(),
      reason,
      runStatus,
      frameCounter: currentFrameCounter,
      tickCount: runtime.tickCount(),
      executedSteps: runtime.executedSteps(),
      eip: hex(runtime.eip()),
      stepDelta: runtime.executedSteps() - beforeSteps,
      frameDelta,
      targetFrameMs: desiredTickDeltaMs,
      runtimeSeed,
      runtimeSeedSource,
      clockMode: "external",
      frameDebtMs: rounded(rawElapsedMs),
      virtualElapsedMs: rounded(virtualElapsedMs),
      tickDeltaMs: rounded(tickDeltaMs),
      cpuVirtualMs: rounded(cpuVirtualMs),
      virtualClockErrorMs: rounded(virtualClockErrorMs),
      minimumExternalAdvanceMs: rounded(minimumExternalAdvanceMs),
      dirtyContinuation: continuingDirtyFrame,
      runMs: rounded(runMs),
      audioMs: rounded(audioMs),
      drawMs: 0,
    };

    if (currentFrameCounter !== beforeFrame || !self.__sentFirstFrame) {
      self.__sentFirstFrame = true;
      postFrame(reason, runStatus, sample, audioEvents);
      if (!continuingDirtyFrame) {
        nextFrameAt = Math.max(nextFrameAt + desiredTickDeltaMs, performance.now());
      }
    } else {
      postState(reason, runStatus, sample, audioEvents);
    }
    lastSliceAt = performance.now();
  } catch (error) {
    postError(error);
  } finally {
    running = false;
    if (!paused) {
      const delay = dirtyFrameContinuationBudget > 0
        ? 0
        : Math.max(0, nextFrameAt - performance.now());
      scheduleTick(delay);
    }
  }
}

function postFrame(reason, runStatus, sample, audioEvents) {
  const transfer = [];
  const framePayload = buildFramePayload(transfer);
  const message = {
    type: "frame",
    state: stateSnapshot(reason, runStatus),
    sample,
    frame: framePayload,
    textOverlay: runtime.textOverlay(),
    audioEvents,
    ...periodicSavePayload(),
  };
  if (renderDebugEnabled) {
    message.renderDebug = runtime.renderDebug();
  }
  if (runtimeMode === "debug" && instrumentationEnabled) {
    message.lastRun = runtime.lastRun();
  }
  self.postMessage(
    message,
    transfer,
  );
}

function buildFramePayload(transfer = []) {
  const frame = runtime.frame({ copyRgba: true });
  if (!frame) {
    return null;
  }
  const rgba = frame.rgba;
  transfer.push(rgba.buffer);
  return {
    width: frame.width,
    height: frame.height,
    frameCounter: frame.frameCounter,
    rgba,
  };
}

function postState(reason, runStatus = lastRunStatus, sample = null, audioEvents = []) {
  const message = {
    type: "state",
    state: stateSnapshot(reason, runStatus),
    sample,
    audioEvents,
  };
  if (runtimeMode === "debug" && instrumentationEnabled) {
    message.lastRun = runtime?.lastRun?.();
  }
  self.postMessage(message);
}

function periodicSavePayload() {
  const frameCounter = runtime?.frameCounter?.() ?? 0;
  if (frameCounter - lastPostedSaveFrame < 60) {
    return {};
  }
  lastPostedSaveFrame = frameCounter;
  return {
    saveStatus: runtime.savePersistenceStatus?.(),
    saveSlots: runtime.saveSlots?.(),
  };
}

function buildSnapshot(includeIndexed) {
  const frame = runtime.frame({ includeIndexed, copyRgba: true });
  return {
    state: stateSnapshot("snapshot", lastRunStatus),
    frame: frame
      ? {
          width: frame.width,
          height: frame.height,
          frameCounter: frame.frameCounter,
          rgba: Array.from(frame.rgba),
          indexed: frame.indexed ? Array.from(frame.indexed) : null,
        }
      : null,
    registers: runtime.registers(),
    stack: stackSnapshot(runtime.registers().esp, 96),
    debugSnapshot: runtime.debugSnapshot(),
    renderDebug: runtime.renderDebug(),
    textOverlay: runtime.textOverlay(),
    lastRun: runtime.lastRun(),
    saveStatus: runtime.savePersistenceStatus?.(),
    saveSlots: runtime.saveSlots?.(),
  };
}

function stackSnapshot(esp, depth) {
  const words = [];
  for (let index = 0; index < depth; index += 1) {
    const value = runtime.stackU32(index) >>> 0;
    words.push({
      index,
      address: hex((esp + index * 4) >>> 0),
      value: hex(value),
      kind: classifyAddress(value),
    });
  }
  return {
    depth,
    words,
    callStackCandidates: words.filter(
      (word) => word.kind === "game-image" || word.kind === "scratch-or-com",
    ),
  };
}

function classifyAddress(value) {
  if (value >= 0x0040_0000 && value < 0x0060_0000) {
    return "game-image";
  }
  if (value >= 0x1000_0000 && value < 0x1400_0000) {
    return "scratch-or-com";
  }
  if (value >= 0x0010_0000 && value < 0x0020_0000) {
    return "stack";
  }
  return null;
}

function stateSnapshot(reason, runStatus = lastRunStatus) {
  return {
    ok: runtime ? true : false,
    mode: "wasm-runtime",
    runtimeMode,
    instrumentationEnabled,
    executionProfile: instrumentationEnabled ? "diagnostic" : "fast",
    clockMode: "external",
    reason,
    runStatus,
    paused,
    autoPausedReason,
    pauseRevision,
    staticFrameSwap: false,
    runtimeSeed,
    runtimeSeedSource,
    workerProtocolVersion: RUNTIME_WORKER_PROTOCOL_VERSION,
    checkpointFingerprint: runtime?.checkpointFingerprint?.() ?? null,
    gameDataFingerprint: runtime?.gameDataFingerprint?.() ?? null,
    portableRecoverySchemaVersion:
      runtime?.portableRecoveryCompatibility?.().schemaVersion ?? null,
    frameCounter: runtime?.frameCounter?.() ?? 0,
    saveRevision: runtime?.saveRevision?.() ?? 0,
    tickCount: runtime?.tickCount?.() ?? 0,
    executedSteps: runtime?.executedSteps?.() ?? 0,
    settings: { ...settings },
  };
}

function scheduleTick(delayMs = 0) {
  clearTimer();
  timer = setTimeout(runTick, Math.max(0, delayMs));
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
  const defaultFrameMs = DEFAULT_SETTINGS.fieldFrameMs;
  const slowerThanDefaultMs = Math.max(0, desiredTickDeltaMs - defaultFrameMs);
  return Math.max(0, defaultFrameMs * 0.55 - slowerThanDefaultMs * 2);
}

function resetSchedule() {
  const now = performance.now();
  lastSliceAt = now;
  nextFrameAt = now;
  lastFrameCounter = runtime?.frameCounter?.() ?? 0;
  estimatedCpuVirtualMs = Math.min(24, Math.max(6, (Number(settings.fieldFrameMs) || DEFAULT_SETTINGS.fieldFrameMs) * 0.45));
  virtualClockErrorMs = 0;
  dirtyFrameContinuationBudget = 0;
}

function normalizeSettings(value) {
  const next = { ...DEFAULT_SETTINGS, ...(value ?? {}) };
  return {
    ...next,
    fieldFrameMs: Math.max(1, Number(next.fieldFrameMs) || DEFAULT_SETTINGS.fieldFrameMs),
  };
}

function applySettingsToRuntime() {
  runtime?.setRenderDebugEnabled(instrumentationEnabled && renderDebugEnabled);
}

function applyInstrumentationToRuntime() {
  runtime?.setApiCallLoggingEnabled(instrumentationEnabled);
  runtime?.setRuntimeDiagnosticsEnabled?.(instrumentationEnabled);
}

function clearTimer() {
  if (timer !== null) {
    clearTimeout(timer);
    timer = null;
  }
}

function runtimeStopReason(runStatus, currentFrameCounter, beforeFrame) {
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
  if (currentFrameCounter === beforeFrame) {
    return "runtime-step-budget";
  }
  return "runtime-frame";
}

function isDirtyFrameStatus(runStatus) {
  return runStatus === 6;
}

function postError(error) {
  self.postMessage({
    type: "error",
    error: String(error?.message ?? error),
  });
}

function unsignedDelta32(after, before) {
  const a = Number(after) >>> 0;
  const b = Number(before) >>> 0;
  return a >= b ? a - b : 0x1_0000_0000 - b + a;
}

function clamp(value, min, max) {
  return Math.max(min, Math.min(max, value));
}

function rounded(value) {
  return Number((Number(value) || 0).toFixed(3));
}

function hex(value) {
  return `0x${(Number(value) >>> 0).toString(16).padStart(8, "0")}`;
}
