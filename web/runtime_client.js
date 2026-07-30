const RUNTIME_WORKER_PROTOCOL_VERSION = "runtime-worker-v2";
const RUNTIME_REQUEST_TIMEOUT_MS = 30_000;

export async function createCompatibilityWorkerRuntime({
  runtimeOptions,
  runtimeSeed,
  runtimeSeedSource,
  runtimeMode,
  instrumentationEnabled = runtimeMode === "debug",
  settings,
  renderDebugEnabled,
  frameStepBudget,
  requestTimeoutMs = RUNTIME_REQUEST_TIMEOUT_MS,
  onProgress = null,
}) {
  const MAX_CACHED_AUDIO_EVENTS = 50000;
  const worker = new Worker(
    new URL(`./runtime_worker.js?protocol=${RUNTIME_WORKER_PROTOCOL_VERSION}`, import.meta.url),
    { type: "module" },
  );
  let runtimeInstrumentationEnabled = Boolean(instrumentationEnabled);
  const requestTimeout = clampTimeout(requestTimeoutMs, RUNTIME_REQUEST_TIMEOUT_MS);
  let nextRequestId = 1;
  let frameHandler = null;
  let workerFailed = false;
  let pauseRevision = 0;
  const pending = new Map();
  const keyState = new Map();
  const cache = {
    frame: null,
    renderDebug: null,
    textOverlay: null,
    lastRun: null,
    state: {
      ok: false,
      frameCounter: 0,
      saveRevision: 0,
      tickCount: 0,
      executedSteps: 0,
      eip: 0,
      settings,
      runtimeSeed,
      runtimeSeedSource,
      runtimeMode,
      clockMode: "external",
      workerProtocolVersion: null,
      checkpointFingerprint: null,
      gameDataFingerprint: null,
      portableRecoverySchemaVersion: null,
    },
    saveStatus: null,
    saveSlots: [],
    audioEvents: [],
    lastError: null,
    lastSample: null,
    warnedAudioBacklog: false,
  };

  const ready = new Promise((resolve, reject) => {
    const cleanup = () => {
      clearTimeout(timeout);
      worker.removeEventListener("message", onReady);
      worker.removeEventListener("error", onError);
      worker.removeEventListener("messageerror", onMessageError);
    };
    const fail = (error) => {
      cleanup();
      worker.terminate();
      reject(error);
    };
    const timeout = setTimeout(
      () => fail(new Error("runtime worker init timed out")),
      120_000,
    );
    function onReady(event) {
      const message = event.data;
      if (message?.type === "ready") {
        cleanup();
        updateCache(message);
        resolve();
      } else if (message?.type === "error") {
        fail(new Error(message.error));
      }
    }
    function onError(event) {
      fail(event?.error ?? new Error(event?.message ?? "runtime worker failed during initialization"));
    }
    function onMessageError() {
      fail(new Error("runtime worker initialization message could not be decoded"));
    }
    worker.addEventListener("message", onReady);
    worker.addEventListener("error", onError);
    worker.addEventListener("messageerror", onMessageError);
  });

  worker.addEventListener("message", (event) => {
    const message = event.data;
    if (message?.type === "progress") {
      onProgress?.(message.progress);
      return;
    }
    if (message?.type === "response") {
      const request = pending.get(message.id);
      if (request) {
        pending.delete(message.id);
        clearTimeout(request.timeout);
        updateCache(message);
        if (message.error) {
          request.reject(new Error(message.error));
        } else {
          request.resolve(message.result);
        }
      }
      return;
    }
    if (message?.type === "frame" || message?.type === "state") {
      updateCache(message, { cacheAudioEvents: false });
      frameHandler?.(message);
      return;
    }
    if (message?.type === "error") {
      failRuntimeWorker(new Error(message.error));
    }
  });
  worker.addEventListener("error", (event) => {
    failRuntimeWorker(event?.error ?? new Error(event?.message ?? "runtime worker error"));
  });
  worker.addEventListener("messageerror", () => {
    failRuntimeWorker(new Error("runtime worker message could not be decoded"));
  });

  worker.postMessage({
    type: "init",
    runtimeOptions,
    runtimeSeed,
    runtimeSeedSource,
    runtimeMode,
    workerProtocolVersion: RUNTIME_WORKER_PROTOCOL_VERSION,
    instrumentationEnabled: runtimeInstrumentationEnabled,
    settings,
    renderDebugEnabled,
    frameStepBudget,
  });
  await ready;
  if (cache.state.workerProtocolVersion !== RUNTIME_WORKER_PROTOCOL_VERSION) {
    worker.terminate();
    throw new Error(
      `runtime worker protocol mismatch: expected ${RUNTIME_WORKER_PROTOCOL_VERSION}, got ${cache.state.workerProtocolVersion ?? "unknown"}`,
    );
  }

  function updateCache(message, { cacheAudioEvents = true } = {}) {
    if (message.state) {
      cache.state = { ...cache.state, ...message.state };
      if (typeof message.state.instrumentationEnabled === "boolean") {
        runtimeInstrumentationEnabled = message.state.instrumentationEnabled;
      }
      if (message.state.instrumentationEnabled === false) {
        cache.lastRun = null;
        cache.renderDebug = null;
      }
    }
    if (message.frame) {
      cache.frame = {
        width: message.frame.width,
        height: message.frame.height,
        frameCounter: message.frame.frameCounter,
        rgba: new Uint8ClampedArray(message.frame.rgba),
        indexed: null,
      };
    }
    if ("renderDebug" in message) {
      cache.renderDebug = message.renderDebug;
    }
    if ("textOverlay" in message) {
      cache.textOverlay = message.textOverlay;
    }
    if ("lastRun" in message) {
      cache.lastRun = message.lastRun;
    }
    if (message.saveStatus) {
      cache.saveStatus = message.saveStatus;
    }
    if (message.saveSlots) {
      cache.saveSlots = message.saveSlots;
    }
    if (cacheAudioEvents && Array.isArray(message.audioEvents) && message.audioEvents.length) {
      cache.audioEvents.push(...message.audioEvents);
      if (cache.audioEvents.length > MAX_CACHED_AUDIO_EVENTS) {
        const dropCount = cache.audioEvents.length - MAX_CACHED_AUDIO_EVENTS;
        cache.audioEvents.splice(0, dropCount);
        if (!cache.warnedAudioBacklog) {
          cache.warnedAudioBacklog = true;
          console.warn(`audio event backlog exceeded ${MAX_CACHED_AUDIO_EVENTS}; dropped ${dropCount} stale events`);
        }
      }
    }
    if (message.sample) {
      cache.lastSample = message.sample;
    }
  }

  function request(method, payload = {}, transfer = []) {
    if (workerFailed) {
      return Promise.reject(new Error(cache.lastError ?? "runtime worker is unavailable"));
    }
    const id = nextRequestId;
    nextRequestId += 1;
    return new Promise((resolve, reject) => {
      const timeout = setTimeout(() => {
        pending.delete(id);
        reject(new Error(`runtime worker request timed out: ${method}`));
      }, requestTimeout);
      pending.set(id, { resolve, reject, timeout });
      worker.postMessage({ type: "request", id, method, ...payload }, transfer);
    });
  }

  function failRuntimeWorker(error) {
    if (workerFailed) {
      return;
    }
    workerFailed = true;
    const normalized = error instanceof Error ? error : new Error(String(error));
    cache.lastError = normalized.message;
    cache.state = { ...cache.state, ok: false, workerFailed: true };
    for (const request of pending.values()) {
      clearTimeout(request.timeout);
      request.reject(normalized);
    }
    pending.clear();
    worker.terminate();
    frameHandler?.({
      type: "state",
      state: cache.state,
      error: normalized.message,
    });
    console.error(normalized);
  }

  return {
    isWorkerRuntime: true,
    dispose() {
      for (const request of pending.values()) {
        clearTimeout(request.timeout);
        request.reject(new Error("runtime worker disposed"));
      }
      pending.clear();
      workerFailed = true;
      frameHandler = null;
      worker.terminate();
    },
    start() {
      cache.state = { ...cache.state, paused: false, autoPausedReason: null };
      worker.postMessage({ type: "start" });
    },
    setFrameHandler(handler) {
      frameHandler = handler;
    },
    setPaused(paused, reason = "manual") {
      pauseRevision += 1;
      cache.state = {
        ...cache.state,
        paused: Boolean(paused),
        autoPausedReason: paused ? reason : null,
        pauseRevision,
      };
      worker.postMessage({
        type: "pause",
        paused: Boolean(paused),
        reason,
        pauseRevision,
      });
      return pauseRevision;
    },
    updateSettings(nextSettings, nextRenderDebugEnabled = renderDebugEnabled) {
      renderDebugEnabled = Boolean(nextRenderDebugEnabled);
      worker.postMessage({
        type: "settings",
        settings: nextSettings,
        renderDebugEnabled,
      });
    },
    runFrame() {
      return cache.state.runStatus ?? 0;
    },
    runSteps() {
      return cache.state.runStatus ?? 0;
    },
    advanceTime() {},
    seedTime() {},
    setWallClockTime() {},
    setAutoAdvanceMs() {},
    checkpointFingerprint() {
      return cache.state.checkpointFingerprint ?? null;
    },
    gameDataFingerprint() {
      return cache.state.gameDataFingerprint ?? null;
    },
    portableRecoverySchemaVersion() {
      return cache.state.portableRecoverySchemaVersion ?? null;
    },
    setKeyCode(code, down) {
      keyState.set(Number(code) >>> 0, Boolean(down));
      worker.postMessage({ type: "key", code: Number(code) >>> 0, down: Boolean(down) });
    },
    keyDown(code) {
      return keyState.get(Number(code) >>> 0) === true;
    },
    setRenderDebugEnabled(enabled) {
      renderDebugEnabled = Boolean(enabled);
      worker.postMessage({
        type: "settings",
        settings: cache.state.settings ?? settings,
        renderDebugEnabled,
      });
    },
    setApiCallLoggingEnabled(enabled) {
      return this.setInstrumentationEnabled(enabled);
    },
    setRuntimeDiagnosticsEnabled(enabled) {
      return this.setInstrumentationEnabled(enabled);
    },
    async setInstrumentationEnabled(enabled) {
      const requestedEnabled = Boolean(enabled);
      if (!requestedEnabled) {
        cache.lastRun = null;
        cache.renderDebug = null;
      }
      const result = await request("setInstrumentationEnabled", {
        enabled: requestedEnabled,
      });
      runtimeInstrumentationEnabled = Boolean(result?.instrumentationEnabled);
      return result;
    },
    frameCounter() {
      return cache.state.frameCounter ?? 0;
    },
    saveRevision() {
      return cache.state.saveRevision ?? 0;
    },
    executedSteps() {
      return cache.state.executedSteps ?? 0;
    },
    tickCount() {
      return cache.state.tickCount ?? 0;
    },
    eip() {
      const value = cache.lastRun?.eip ?? cache.state.eip ?? 0;
      if (typeof value === "number") {
        return value >>> 0;
      }
      return Number.parseInt(String(value).replace(/^0x/u, ""), 16) || 0;
    },
    registers() {
      return cache.lastRun?.registers ?? {};
    },
    stackU32() {
      return 0;
    },
    peekU8() {
      return 0;
    },
    peekU16() {
      return 0;
    },
    peekU32() {
      return 0;
    },
    frame() {
      return cache.frame;
    },
    renderDebug() {
      return cache.renderDebug;
    },
    textOverlay() {
      return cache.textOverlay;
    },
    drainAudioEvents() {
      return cache.audioEvents.splice(0);
    },
    resourceStats() {
      return request("resourceStats");
    },
    traceStart(label = "trace") {
      return request("traceStart", { label });
    },
    traceProbeStart(label = "probe") {
      return request("traceProbeStart", { label });
    },
    traceProbeStop() {
      return request("traceProbeStop");
    },
    traceValueProbeStart(config = {}) {
      return request("traceValueProbeStart", { config });
    },
    traceValueProbeStop() {
      return request("traceValueProbeStop");
    },
    traceStop() {
      return request("traceStop");
    },
    traceClear() {
      return request("traceClear");
    },
    traceExport() {
      return request("traceExport");
    },
    lastRun() {
      return cache.lastRun;
    },
    readVirtualFile(path) {
      return request("readVirtualFile", { path });
    },
    writeVirtualFile(path, bytes) {
      return request("writeVirtualFile", { path, bytes: Array.from(bytes ?? []) });
    },
    syncSaveFiles() {
      return request("syncSaveFiles");
    },
    saveSlots() {
      return cache.saveSlots ?? [];
    },
    async exportSaveSlotFile(slotNumber) {
      const result = await request("exportSaveSlotFile", { slotNumber });
      return result
        ? {
            ...result,
            bytes: new Uint8Array(result.bytes ?? []),
          }
        : result;
    },
    importSaveSlotFile(slotNumber, bytes) {
      return request("importSaveSlotFile", { slotNumber, bytes: Array.from(bytes ?? []) });
    },
    deleteSaveSlot(slotNumber) {
      return request("deleteSaveSlot", { slotNumber });
    },
    debugStateSave(name = "slot-1") {
      return request("debugStateSave", { name });
    },
    debugStateLoad(name = "slot-1") {
      return request("debugStateLoad", { name });
    },
    debugStateDelete(name = "slot-1") {
      return request("debugStateDelete", { name });
    },
    debugStateSlots() {
      return request("debugStateSlots");
    },
    debugCheckpointExport(label = "checkpoint") {
      return request("debugCheckpointExport", { label });
    },
    debugCheckpointImport(checkpoint) {
      return request("debugCheckpointImport", { checkpoint });
    },
    portableRecoveryExport(label = "recovery") {
      return request("portableRecoveryExport", { label });
    },
    portableRecoveryImport(checkpoint) {
      const bytes = checkpoint?.bytes;
      const transfer = bytes instanceof ArrayBuffer ? [bytes] : [];
      return request("portableRecoveryImport", { checkpoint }, transfer);
    },
    savePersistenceStatus() {
      return cache.saveStatus;
    },
    debugSnapshot(includeIndexed = false) {
      return request("snapshot", { includeIndexed });
    },
  };
}

function clampTimeout(value, fallback) {
  const parsed = Number(value);
  return Number.isFinite(parsed) ? Math.max(50, Math.min(120_000, Math.round(parsed))) : fallback;
}
