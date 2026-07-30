const RECOVERY_RECORD_FORMAT = "runtime-auto-recovery-v1";
const RECOVERY_SESSION_KEY = "runtime-auto-recovery-active-v1";
const RECOVERY_STORAGE_PROTOCOL_VERSION = "recovery-storage-v1";
const RECOVERY_REQUEST_TIMEOUT_MS = 30_000;

export function createRecoveryStore({
  gameDataFingerprint,
  schemaVersion,
  maxGenerations = 6,
  localStorage = globalThis.localStorage,
  workerFactory = defaultWorkerFactory,
  requestTimeoutMs = RECOVERY_REQUEST_TIMEOUT_MS,
} = {}) {
  const compatibility = {
    gameDataFingerprint: String(gameDataFingerprint ?? ""),
    schemaVersion: Number(schemaVersion ?? 0),
  };
  const generationLimit = clampInteger(maxGenerations, 2, 12, 6);
  const requestTimeout = clampInteger(requestTimeoutMs, 50, 120_000, RECOVERY_REQUEST_TIMEOUT_MS);
  const state = {
    available: false,
    initialized: false,
    previousSessionInterrupted: false,
    count: 0,
    lastSavedAt: null,
    lastError: null,
  };
  const pending = new Map();
  let worker = null;
  let nextRequestId = 1;

  async function initialize() {
    if (state.initialized) {
      return status();
    }
    state.initialized = true;
    const sessionMarker = readSessionMarker(localStorage);
    state.previousSessionInterrupted = Boolean(
      sessionMarker &&
        String(sessionMarker.gameDataFingerprint ?? "") === compatibility.gameDataFingerprint &&
        Number(sessionMarker.schemaVersion ?? 0) === compatibility.schemaVersion,
    );
    if (!compatibility.gameDataFingerprint || !compatibility.schemaVersion) {
      state.lastError = "자동 복구 저장소를 사용할 수 없습니다.";
      return status();
    }
    try {
      worker = workerFactory();
      worker.addEventListener("message", handleWorkerMessage);
      worker.addEventListener("error", handleWorkerError);
      worker.addEventListener("messageerror", handleWorkerMessageError);
      const result = await request("init", {
        protocolVersion: RECOVERY_STORAGE_PROTOCOL_VERSION,
        compatibility,
        maxGenerations: generationLimit,
      });
      applyWorkerStatus(result?.status);
      state.available = true;
      state.lastError = null;
    } catch (error) {
      failWorker(error);
    }
    return status();
  }

  async function list() {
    if (!state.available || !worker) {
      return [];
    }
    const result = await request("list");
    return Array.isArray(result?.records) ? result.records : [];
  }

  async function load(id) {
    assertAvailable();
    const result = await request("load", { recordId: String(id) });
    const record = result?.record ?? null;
    if (record && !isRecoveryRecordCompatible(record, compatibility)) {
      throw new Error("현재 게임과 호환되지 않는 복구 체크포인트입니다.");
    }
    return record;
  }

  async function save({ checkpoint, screenshot = null, validation = null } = {}) {
    assertAvailable();
    if (!isPortableCheckpointCompatible(checkpoint, compatibility)) {
      throw new Error("현재 게임과 호환되지 않는 복구 체크포인트입니다.");
    }
    const createdAt = checkpoint.createdAt ?? new Date().toISOString();
    const record = {
      id: createRecordId(createdAt, checkpoint.frameCounter),
      format: RECOVERY_RECORD_FORMAT,
      createdAt,
      verifiedAt: new Date().toISOString(),
      frameCounter: Number(checkpoint.frameCounter ?? 0),
      tickCount: Number(checkpoint.tickCount ?? 0),
      executedSteps: Number(checkpoint.executedSteps ?? 0),
      byteLength: Number(checkpoint.byteLength ?? checkpoint.bytes?.byteLength ?? 0),
      gameDataFingerprint: checkpoint.gameDataFingerprint,
      schemaVersion: Number(checkpoint.schemaVersion),
      runtimeBuildFingerprint: checkpoint.runtimeBuildFingerprint ?? null,
      screenshot,
      screenshotType: screenshot?.type ?? null,
      validation: validation ? { ...validation } : null,
      checkpoint,
    };
    const result = await request("save", { record }, [checkpoint.bytes]);
    return result?.record ?? null;
  }

  async function remove(id) {
    if (!state.available || !worker) {
      return false;
    }
    await request("remove", { recordId: String(id) });
    return true;
  }

  async function clear() {
    if (!state.available || !worker) {
      return false;
    }
    await request("clear");
    return true;
  }

  function markSessionStarted(metadata = {}) {
    const marker = {
      sessionId: createRecordId(new Date().toISOString(), metadata.frameCounter ?? 0),
      startedAt: new Date().toISOString(),
      gameDataFingerprint: compatibility.gameDataFingerprint,
      schemaVersion: compatibility.schemaVersion,
      ...metadata,
    };
    writeSessionMarker(localStorage, marker);
    state.previousSessionInterrupted = false;
    return marker;
  }

  function markSessionClean() {
    try {
      localStorage?.removeItem(RECOVERY_SESSION_KEY);
    } catch {
      // Storage can be disabled independently from IndexedDB.
    }
    state.previousSessionInterrupted = false;
  }

  function status() {
    return { ...state, maxGenerations: generationLimit };
  }

  function close() {
    const error = new Error("자동 복구 저장 Worker가 종료되었습니다.");
    for (const request of pending.values()) {
      clearTimeout(request.timeout);
      request.reject(error);
    }
    pending.clear();
    worker?.terminate();
    worker = null;
    state.available = false;
  }

  function request(method, payload = {}, transfer = []) {
    if (!worker) {
      return Promise.reject(new Error("자동 복구 저장 Worker를 사용할 수 없습니다."));
    }
    const id = nextRequestId;
    nextRequestId += 1;
    return new Promise((resolve, reject) => {
      const timeout = setTimeout(() => {
        pending.delete(id);
        const error = new Error(`자동 복구 저장 요청 시간이 초과되었습니다: ${method}`);
        state.lastError = error.message;
        reject(error);
      }, requestTimeout);
      pending.set(id, { resolve, reject, timeout });
      worker.postMessage({ type: "request", id, method, ...payload }, transfer);
    });
  }

  function handleWorkerMessage(event) {
    const message = event.data;
    if (message?.type !== "response") {
      return;
    }
    const activeRequest = pending.get(message.id);
    if (!activeRequest) {
      return;
    }
    pending.delete(message.id);
    clearTimeout(activeRequest.timeout);
    applyWorkerStatus(message.status);
    if (message.error) {
      state.lastError = message.error;
      activeRequest.reject(new Error(message.error));
      return;
    }
    state.lastError = null;
    activeRequest.resolve(message.result);
  }

  function handleWorkerError(event) {
    failWorker(event?.error ?? new Error(event?.message ?? "자동 복구 저장 Worker 오류"));
  }

  function handleWorkerMessageError() {
    failWorker(new Error("자동 복구 저장 Worker 응답을 해석할 수 없습니다."));
  }

  function failWorker(error) {
    const normalized = error instanceof Error ? error : new Error(String(error));
    for (const activeRequest of pending.values()) {
      clearTimeout(activeRequest.timeout);
      activeRequest.reject(normalized);
    }
    pending.clear();
    worker?.terminate();
    worker = null;
    state.available = false;
    state.lastError = errorMessage(normalized);
  }

  function applyWorkerStatus(workerStatus) {
    if (!workerStatus) {
      return;
    }
    state.count = Number(workerStatus.count ?? state.count);
    state.lastSavedAt = workerStatus.lastSavedAt ?? null;
  }

  function assertAvailable() {
    if (!state.available || !worker) {
      throw new Error(state.lastError || "자동 복구 저장소를 사용할 수 없습니다.");
    }
  }

  return {
    initialize,
    list,
    load,
    save,
    remove,
    clear,
    markSessionStarted,
    markSessionClean,
    status,
    close,
  };
}

export function isRecoveryRecordCompatible(record, compatibility) {
  return Boolean(
    record &&
      record.format === RECOVERY_RECORD_FORMAT &&
      String(record.gameDataFingerprint ?? "") ===
        String(compatibility?.gameDataFingerprint ?? "") &&
      Number(record.schemaVersion ?? 0) === Number(compatibility?.schemaVersion ?? 0) &&
      isPortableCheckpointCompatible(record.checkpoint, compatibility),
  );
}

export function compareRecoveryRecordsNewestFirst(left, right) {
  return String(right?.createdAt ?? "").localeCompare(String(left?.createdAt ?? ""));
}

function isPortableCheckpointCompatible(checkpoint, compatibility) {
  return Boolean(
    checkpoint?.format === "runtime-portable-recovery-v1" &&
      checkpoint?.bytes instanceof ArrayBuffer &&
      checkpoint.bytes.byteLength > 0 &&
      String(checkpoint.gameDataFingerprint ?? "") ===
        String(compatibility?.gameDataFingerprint ?? "") &&
      Number(checkpoint.schemaVersion ?? 0) === Number(compatibility?.schemaVersion ?? 0),
  );
}

function defaultWorkerFactory() {
  if (typeof Worker !== "function") {
    throw new Error("이 브라우저는 자동 복구 저장 Worker를 지원하지 않습니다.");
  }
  return new Worker(
    new URL(`./recovery_storage_worker.js?protocol=${RECOVERY_STORAGE_PROTOCOL_VERSION}`, import.meta.url),
    { type: "module" },
  );
}

function readSessionMarker(localStorage) {
  try {
    return JSON.parse(localStorage?.getItem(RECOVERY_SESSION_KEY) ?? "null");
  } catch {
    return null;
  }
}

function writeSessionMarker(localStorage, marker) {
  try {
    localStorage?.setItem(RECOVERY_SESSION_KEY, JSON.stringify(marker));
  } catch {
    // Recovery checkpoints remain available even when localStorage is disabled.
  }
}

function createRecordId(createdAt, frameCounter) {
  const random = globalThis.crypto?.randomUUID?.() ?? Math.random().toString(36).slice(2);
  return `${createdAt}:${Number(frameCounter ?? 0)}:${random}`;
}

function errorMessage(error) {
  return String(error?.message ?? error ?? "알 수 없는 저장소 오류");
}

function clampInteger(value, min, max, fallback) {
  const number = Number(value);
  if (!Number.isFinite(number)) {
    return fallback;
  }
  return Math.max(min, Math.min(max, Math.round(number)));
}
