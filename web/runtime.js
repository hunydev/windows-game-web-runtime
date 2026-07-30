const textDecoder = new TextDecoder();
const textEncoder = new TextEncoder();

const SAVE_DB_NAME = "windows-game-web-runtime";
const SAVE_DB_VERSION = 2;
const SAVE_STORE_NAME = "files";
const SAVE_RECORD_FORMAT = "runtime-save-plaintext-v1";
const SAVE_SLOT_NUMBERS = [1, 2, 3, 4, 5, 6];
const SAVE_FILE_PATHS = SAVE_SLOT_NUMBERS.map((slot) => `SaveData\\savedat${slot}.dat`);
const DEBUG_CHECKPOINT_FORMAT = "runtime-wasm-memory-checkpoint-v1";
const PORTABLE_RECOVERY_FORMAT = "runtime-portable-recovery-v1";
const PORTABLE_RECOVERY_SCHEMA_VERSION = 1;
const RESOURCE_CACHE_NAME = "runtime-versioned-resources-v1";
const SAVE_SYNC_SCAN_INTERVAL_MS = 1000;

export const browserCodeToVirtualKey = {
  Enter: 0x0d,
  Space: 0x20,
  KeyZ: 0x5a,
  KeyX: 0x58,
  KeyC: 0x43,
  Escape: 0x1b,
  ArrowUp: 0x26,
  ArrowDown: 0x28,
  ArrowLeft: 0x25,
  ArrowRight: 0x27,
};

export async function createCompatibilityRuntime({
  wasmUrl,
  localAssets,
  onProgress = null,
}) {
  const progress = createRuntimeProgressReporter(onProgress);
  progress("runtime-start", "실행 환경 확인 중", 4, "브라우저 런타임을 준비하고 있습니다.");
  const [wasmBytes, assets] = await Promise.all([
    fetchBytes(wasmUrl, (transfer) => {
      progress(
        "wasm-download",
        "WASM 런타임 다운로드 중",
        8 + transferPercent(transfer, 14),
        transferDetail(transfer),
      );
    }, { reloadLocalUnversioned: true }),
    loadRuntimeAssets({ localAssets, onProgress: progress }),
  ]);
  const { exeBytes, fldBytes, pcmBytes, midBytes } = assets;
  const checkpointCompatibility = buildCheckpointCompatibility({
    wasmBytes,
    exeBytes,
    fldBytes,
    pcmBytes,
    midBytes,
  });

  progress("wasm-instantiate", "WASM 런타임 초기화 중", 68, "명령 실행 엔진을 생성하고 있습니다.");
  const module = await WebAssembly.instantiate(wasmBytes, {});
  const exports = module.instance.exports;
  if (!exports.memory) {
    throw new Error("WASM module did not export memory");
  }
  const recoverySchemaVersion = exports.runtime_portable_recovery_schema_version?.();
  if (
    recoverySchemaVersion != null &&
    recoverySchemaVersion !== checkpointCompatibility.portableRecoverySchemaVersion
  ) {
    throw new Error(
      `portable recovery schema mismatch: JS ${checkpointCompatibility.portableRecoverySchemaVersion}, WASM ${recoverySchemaVersion}`,
    );
  }

  progress("asset-mount", "게임 데이터 메모리 적재 중", 76, "실행 파일과 리소스를 가상 메모리에 올리고 있습니다.");
  const allocations = [
    writeBytes(exports, exeBytes),
    writeBytes(exports, fldBytes),
    writeBytes(exports, pcmBytes),
    writeBytes(exports, midBytes),
  ];
  try {
    const init = exports.runtime_init(
      allocations[0].ptr,
      allocations[0].len,
      allocations[1].ptr,
      allocations[1].len,
      allocations[2].ptr,
      allocations[2].len,
      allocations[3].ptr,
      allocations[3].len,
    );
    if (init !== 0) {
      throw new Error(readRuntimeError(exports));
    }
  } finally {
    for (const allocation of allocations) {
      exports.runtime_dealloc(allocation.ptr, allocation.len);
    }
  }

  progress("save-storage", "세이브 저장소 확인 중", 86, "브라우저 저장소와 세이브 슬롯을 연결하고 있습니다.");
  const savePersistence = await createSavePersistence(exports);
  progress("runtime-ready", "런타임 준비 완료", 92, "시작 버튼을 준비하고 있습니다.");
  let autoAdvanceMs = 0;
  let observedSaveRevision = (exports.runtime_save_revision?.() ?? 0) >>> 0;

  function scheduleSavePersistence({ force = false } = {}) {
    const revision = (exports.runtime_save_revision?.() ?? observedSaveRevision) >>> 0;
    const dirty = revision !== observedSaveRevision;
    observedSaveRevision = revision;
    return savePersistence.scheduleSync({ force: force || dirty });
  }

  function advanceTime(ms) {
    const millis = Math.max(0, Math.min(1000, Math.round(Number(ms) || 0)));
    if (millis === 0 || !exports.runtime_advance_time) {
      return;
    }
    const status = exports.runtime_advance_time(millis);
    if (status < 0) {
      throw new Error(readRuntimeError(exports));
    }
  }

  function seedTime(seed) {
    if (!exports.runtime_seed_time) {
      return;
    }
    const value = Number(seed) >>> 0;
    const status = exports.runtime_seed_time(value);
    if (status < 0) {
      throw new Error(readRuntimeError(exports));
    }
  }

  function setWallClockTime(epochMillis = Date.now()) {
    if (!exports.runtime_set_wall_clock_millis) {
      return;
    }
    const millis = Math.max(0, Math.floor(Number(epochMillis) || 0));
    const low = millis >>> 0;
    const high = Math.floor(millis / 0x1_0000_0000) >>> 0;
    const status = exports.runtime_set_wall_clock_millis(low, high);
    if (status < 0) {
      throw new Error(readRuntimeError(exports));
    }
  }

  return {
    runFrame(maxSteps = 120000, advanceMs = autoAdvanceMs) {
      setWallClockTime();
      advanceTime(advanceMs);
      const status = exports.runtime_run_frame(maxSteps);
      if (status < 0) {
        throw new Error(readRuntimeError(exports));
      }
      scheduleSavePersistence();
      return status;
    },

    runSteps(maxSteps) {
      setWallClockTime();
      const status = exports.runtime_run_steps(maxSteps);
      if (status < 0) {
        throw new Error(readRuntimeError(exports));
      }
      scheduleSavePersistence();
      return status;
    },

    setKeyCode(code, down) {
      const status = exports.runtime_set_key_code(code, down ? 1 : 0);
      if (status < 0) {
        throw new Error(readRuntimeError(exports));
      }
    },

    keyDown(code) {
      return exports.runtime_key_down(code) !== 0;
    },

    setRenderDebugEnabled(enabled) {
      exports.runtime_set_render_debug_enabled?.(enabled ? 1 : 0);
    },

    setApiCallLoggingEnabled(enabled) {
      exports.runtime_set_api_call_logging_enabled?.(enabled ? 1 : 0);
    },

    setRuntimeDiagnosticsEnabled(enabled) {
      exports.runtime_set_runtime_diagnostics_enabled?.(enabled ? 1 : 0);
    },

    setInstrumentationEnabled(enabled) {
      exports.runtime_set_api_call_logging_enabled?.(enabled ? 1 : 0);
      exports.runtime_set_runtime_diagnostics_enabled?.(enabled ? 1 : 0);
    },

    frameCounter() {
      return exports.runtime_frame_counter_low();
    },

    saveRevision() {
      return (exports.runtime_save_revision?.() ?? 0) >>> 0;
    },

    executedSteps() {
      return exports.runtime_executed_steps();
    },

    tickCount() {
      return (exports.runtime_tick_count?.() ?? 0) >>> 0;
    },

    advanceTime,

    seedTime,

    setWallClockTime,

    setAutoAdvanceMs(ms) {
      autoAdvanceMs = Math.max(0, Math.min(1000, Number(ms) || 0));
    },

    checkpointFingerprint() {
      return checkpointCompatibility.fingerprint;
    },

    checkpointCompatibility() {
      return {
        fingerprint: checkpointCompatibility.fingerprint,
        components: { ...checkpointCompatibility.components },
        gameDataFingerprint: checkpointCompatibility.gameDataFingerprint,
        gameDataComponents: { ...checkpointCompatibility.gameDataComponents },
        portableRecoverySchemaVersion: checkpointCompatibility.portableRecoverySchemaVersion,
      };
    },

    gameDataFingerprint() {
      return checkpointCompatibility.gameDataFingerprint;
    },

    portableRecoverySchemaVersion() {
      return checkpointCompatibility.portableRecoverySchemaVersion;
    },

    portableRecoveryCompatibility() {
      return {
        format: PORTABLE_RECOVERY_FORMAT,
        schemaVersion: checkpointCompatibility.portableRecoverySchemaVersion,
        gameDataFingerprint: checkpointCompatibility.gameDataFingerprint,
        gameDataComponents: { ...checkpointCompatibility.gameDataComponents },
      };
    },

    eip() {
      return exports.runtime_eip?.() ?? 0;
    },

    registers() {
      return {
        eax: exports.runtime_reg_eax?.() ?? 0,
        ebx: exports.runtime_reg_ebx?.() ?? 0,
        ecx: exports.runtime_reg_ecx?.() ?? 0,
        edx: exports.runtime_reg_edx?.() ?? 0,
        esi: exports.runtime_reg_esi?.() ?? 0,
        edi: exports.runtime_reg_edi?.() ?? 0,
        ebp: exports.runtime_reg_ebp?.() ?? 0,
        esp: exports.runtime_reg_esp?.() ?? 0,
        eip: exports.runtime_eip?.() ?? 0,
        eflags: exports.runtime_reg_eflags?.() ?? 0,
      };
    },

    stackU32(index) {
      return exports.runtime_stack_u32?.(index) ?? 0;
    },

    peekU8(va) {
      return exports.runtime_peek_u8?.(Number(va) >>> 0) ?? 0;
    },

    peekU16(va) {
      return exports.runtime_peek_u16?.(Number(va) >>> 0) ?? 0;
    },

    peekU32(va) {
      return exports.runtime_peek_u32?.(Number(va) >>> 0) ?? 0;
    },

    frame({ includeIndexed = false, copyRgba = false } = {}) {
      const width = exports.runtime_frame_width();
      const height = exports.runtime_frame_height();
      const ptr = exports.runtime_frame_rgba_ptr();
      const len = exports.runtime_frame_rgba_len();
      if (width === 0 || height === 0 || ptr === 0 || len === 0) {
        return null;
      }
      const rgbaView = new Uint8ClampedArray(exports.memory.buffer, ptr, len);
      const rgba = copyRgba ? rgbaView.slice() : rgbaView;
      let indexed = null;
      if (includeIndexed) {
        const indexedPtr = exports.runtime_frame_indexed_ptr?.() ?? 0;
        const indexedLen = exports.runtime_frame_indexed_len?.() ?? 0;
        indexed =
          indexedPtr && indexedLen
            ? new Uint8Array(exports.memory.buffer, indexedPtr, indexedLen).slice()
            : null;
      }
      return { width, height, rgba, indexed, frameCounter: exports.runtime_frame_counter_low() };
    },

    renderDebug() {
      if (!exports.runtime_render_debug_ptr || !exports.runtime_render_debug_len) {
        return null;
      }
      if (exports.runtime_capture_render_debug?.() < 0) {
        throw new Error(readRuntimeError(exports));
      }
      const ptr = exports.runtime_render_debug_ptr();
      const len = exports.runtime_render_debug_len();
      if (!ptr || !len) {
        return null;
      }
      const json = textDecoder.decode(new Uint8Array(exports.memory.buffer, ptr, len));
      return JSON.parse(json);
    },

    debugSnapshot() {
      if (!exports.runtime_debug_snapshot_ptr || !exports.runtime_debug_snapshot_len) {
        return null;
      }
      if (exports.runtime_capture_debug_snapshot?.() < 0) {
        throw new Error(readRuntimeError(exports));
      }
      const ptr = exports.runtime_debug_snapshot_ptr();
      const len = exports.runtime_debug_snapshot_len();
      if (!ptr || !len) {
        return null;
      }
      const json = textDecoder.decode(new Uint8Array(exports.memory.buffer, ptr, len));
      return JSON.parse(json);
    },

    resourceStats() {
      if (
        !exports.runtime_capture_resource_stats ||
        !exports.runtime_resource_stats_ptr ||
        !exports.runtime_resource_stats_len
      ) {
        return null;
      }
      if (exports.runtime_capture_resource_stats() < 0) {
        throw new Error(readRuntimeError(exports));
      }
      const ptr = exports.runtime_resource_stats_ptr();
      const len = exports.runtime_resource_stats_len();
      if (!ptr || !len) {
        return null;
      }
      const json = textDecoder.decode(new Uint8Array(exports.memory.buffer, ptr, len));
      return JSON.parse(json);
    },

    traceStart(label = "trace") {
      return traceStart(exports, label);
    },

    traceProbeStart(label = "probe") {
      return traceProbeStart(exports, label);
    },

    traceProbeStop() {
      return traceProbeStop(exports);
    },

    traceValueProbeStart(config = {}) {
      return traceValueProbeStart(exports, config);
    },

    traceValueProbeStop() {
      return traceValueProbeStop(exports);
    },

    traceStop() {
      return traceStop(exports);
    },

    traceClear() {
      return traceClear(exports);
    },

    traceExport() {
      return traceExport(exports);
    },

    textOverlay() {
      if (!exports.runtime_text_overlay_ptr || !exports.runtime_text_overlay_len) {
        return null;
      }
      const ptr = exports.runtime_text_overlay_ptr();
      const len = exports.runtime_text_overlay_len();
      if (!ptr || !len) {
        return null;
      }
      const json = textDecoder.decode(new Uint8Array(exports.memory.buffer, ptr, len));
      return JSON.parse(json);
    },

    drainAudioEvents() {
      if (
        !exports.runtime_drain_audio_events ||
        !exports.runtime_audio_events_ptr ||
        !exports.runtime_audio_events_len
      ) {
        return [];
      }
      const status = exports.runtime_drain_audio_events();
      if (status < 0) {
        throw new Error(readRuntimeError(exports));
      }
      const ptr = exports.runtime_audio_events_ptr();
      const len = exports.runtime_audio_events_len();
      if (!ptr || !len) {
        return [];
      }
      const json = textDecoder.decode(new Uint8Array(exports.memory.buffer, ptr, len));
      return JSON.parse(json);
    },

    lastRun() {
      if (!exports.runtime_last_run_ptr || !exports.runtime_last_run_len) {
        return null;
      }
      const ptr = exports.runtime_last_run_ptr();
      const len = exports.runtime_last_run_len();
      if (!ptr || !len) {
        return null;
      }
      const json = textDecoder.decode(new Uint8Array(exports.memory.buffer, ptr, len));
      return JSON.parse(json);
    },

    readVirtualFile(path) {
      return readVirtualFile(exports, path);
    },

    writeVirtualFile(path, bytes) {
      writeVirtualFile(exports, path, bytes);
      scheduleSavePersistence({ force: true });
    },

    async syncSaveFiles() {
      await savePersistence.flush();
      return savePersistence.status();
    },

    saveSlots() {
      return savePersistence.slotSummaries();
    },

    async exportSaveSlotFile(slotNumber) {
      return savePersistence.exportSlotFile(slotNumber);
    },

    async importSaveSlotFile(slotNumber, bytes) {
      return savePersistence.importSlotFile(slotNumber, bytes);
    },

    async deleteSaveSlot(slotNumber) {
      return savePersistence.deleteSlot(slotNumber);
    },

    debugStateSave(name = "slot-1") {
      return debugStateSave(exports, name);
    },

    debugStateLoad(name = "slot-1") {
      return debugStateLoad(exports, name);
    },

    debugStateDelete(name = "slot-1") {
      return debugStateDelete(exports, name);
    },

    debugStateSlots() {
      return debugStateSlots(exports);
    },

    debugCheckpointExport(label = "checkpoint") {
      return debugCheckpointExport(exports, label, checkpointCompatibility);
    },

    debugCheckpointImport(checkpoint) {
      return debugCheckpointImport(exports, checkpoint, checkpointCompatibility);
    },

    portableRecoveryExport(label = "recovery") {
      return portableRecoveryExport(exports, label, checkpointCompatibility);
    },

    portableRecoveryImport(checkpoint) {
      return portableRecoveryImport(exports, checkpoint, checkpointCompatibility);
    },

    savePersistenceStatus() {
      return savePersistence.status();
    },
  };
}

async function createSavePersistence(exports) {
  const state = {
    available: false,
    format: SAVE_RECORD_FORMAT,
    loaded: 0,
    saved: 0,
    imported: 0,
    deleted: 0,
    rejected: 0,
    pending: false,
    inFlight: false,
    restartRequired: false,
    lastSavedAt: null,
    lastError: null,
    paths: [...SAVE_FILE_PATHS],
  };
  const lastHashes = new Map();
  const saveRecordMetadata = new Map();
  let db = null;
  let currentFlush = Promise.resolve();
  let nextAllowedScanAt = 0;
  let forceSyncRequested = false;

  try {
    if (typeof indexedDB === "undefined") {
      throw new Error("IndexedDB is not available");
    }
    db = await openSaveDatabase();
    const records = await readSaveRecords(db);
    for (const record of records) {
      let decoded = null;
      try {
        decoded = decodeSaveRecord(record);
      } catch (error) {
        state.rejected += 1;
        state.lastError = String(error?.message ?? error);
        console.warn(`save record ignored: ${state.lastError}`);
      }
      if (!decoded) {
        continue;
      }
      const { path, bytes, plaintext } = decoded;
      writeVirtualFile(exports, path, bytes);
      saveRecordMetadata.set(path, {
        updatedAt: normalizeTimestamp(record.updatedAt),
        format: SAVE_RECORD_FORMAT,
        size: Number.isFinite(record.size) ? record.size : bytes.length,
      });
      if (plaintext) {
        lastHashes.set(path, hashUint8(bytes));
      }
      state.loaded += 1;
    }
    state.available = true;
    state.lastError = null;
  } catch (error) {
    state.available = false;
    state.lastError = String(error?.message ?? error);
    if (typeof indexedDB !== "undefined") {
      console.warn(`save persistence disabled: ${state.lastError}`);
    }
  }

  const persistence = {
    status() {
      return { ...state };
    },

    slotSummaries() {
      return SAVE_FILE_PATHS.map((path) => {
        const bytes = readVirtualFile(exports, path);
        const metadata = saveRecordMetadata.get(path) ?? null;
        const present = Boolean(bytes && bytes.length);
        return {
          slotNumber: saveSlotNumberFromPath(path),
          path,
          present,
          size: present ? bytes.length : (metadata?.size ?? 0),
          updatedAt: metadata?.updatedAt ?? null,
          format: metadata?.format ?? SAVE_RECORD_FORMAT,
        };
      });
    },

    async exportSlotFile(slotNumber) {
      const path = savePathForSlotNumber(slotNumber);
      const bytes = readVirtualFile(exports, path);
      if (!bytes?.length) {
        throw new Error(`슬롯 ${slotNumber}에 내보낼 세이브 데이터가 없습니다.`);
      }

      const createdAt = new Date().toISOString();
      return {
        filename: `savedat${slotNumber}.dat`,
        bytes,
        slotNumber,
        size: bytes.length,
        createdAt,
      };
    },

    async importSlotFile(slotNumber, sourceBytes) {
      assertSavePersistenceReady(db);
      const targetPath = savePathForSlotNumber(slotNumber);
      const bytes = normalizeStoredBytes(sourceBytes);
      if (!bytes?.length) {
        throw new Error("가져올 세이브 데이터가 없습니다.");
      }

      writeVirtualFile(exports, targetPath, bytes);
      const now = Date.now();
      const candidate = {
        path: targetPath,
        data: bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength),
        size: bytes.length,
        hash: hashUint8(bytes),
        updatedAt: now,
      };
      const records = encodeSaveRecords([candidate]);
      await writeSaveRecords(db, records);
      lastHashes.set(candidate.path, candidate.hash);
      saveRecordMetadata.set(candidate.path, {
        updatedAt: new Date(candidate.updatedAt).toISOString(),
        format: SAVE_RECORD_FORMAT,
        size: candidate.size,
      });
      state.imported += 1;
      state.restartRequired = true;
      state.lastError = null;
      return {
        ...this.status(),
        importedSlotCount: 1,
        importedSlotNumber: slotNumber,
      };
    },

    async deleteSlot(slotNumber) {
      assertSavePersistenceReady(db);
      const path = savePathForSlotNumber(slotNumber);
      deleteVirtualFile(exports, path);
      await deleteSaveRecord(db, path);
      lastHashes.delete(path);
      saveRecordMetadata.delete(path);
      state.deleted += 1;
      state.restartRequired = true;
      state.lastError = null;
      return { ...this.status(), deletedSlotNumber: slotNumber };
    },

    scheduleSync({ force = false } = {}) {
      if (!db) {
        return currentFlush;
      }
      if (force) {
        forceSyncRequested = true;
      }
      const now = Date.now();
      if (!force && !state.inFlight && now < nextAllowedScanAt) {
        return currentFlush;
      }
      if (state.inFlight) {
        state.pending = true;
        return currentFlush;
      }
      currentFlush = flushLoop().catch((error) => {
        state.lastError = String(error?.message ?? error);
        console.warn(`save persistence flush failed: ${state.lastError}`);
      });
      return currentFlush;
    },

    async flush() {
      await this.scheduleSync({ force: true });
      if (forceSyncRequested || state.pending || state.inFlight) {
        await currentFlush;
      }
      return this.status();
    },
  };

  async function flushLoop() {
    state.inFlight = true;
    try {
      do {
        const forceScan = forceSyncRequested;
        forceSyncRequested = false;
        state.pending = false;
        const now = Date.now();
        if (!forceScan && now < nextAllowedScanAt) {
          continue;
        }
        nextAllowedScanAt = now + SAVE_SYNC_SCAN_INTERVAL_MS;
        const candidates = collectChangedSaveFiles(exports, lastHashes);
        if (candidates.length) {
          const records = encodeSaveRecords(candidates);
          await writeSaveRecords(db, records);
          for (const candidate of candidates) {
            lastHashes.set(candidate.path, candidate.hash);
            saveRecordMetadata.set(candidate.path, {
              updatedAt: new Date(candidate.updatedAt).toISOString(),
              format: SAVE_RECORD_FORMAT,
              size: candidate.size,
            });
          }
          state.saved += candidates.length;
          state.lastSavedAt = new Date().toISOString();
          state.lastError = null;
        }
      } while (forceSyncRequested || state.pending);
    } finally {
      state.inFlight = false;
    }
  }

  return persistence;
}

function normalizeTimestamp(value) {
  if (!value) {
    return null;
  }
  const date = new Date(value);
  return Number.isNaN(date.getTime()) ? null : date.toISOString();
}

function assertSavePersistenceReady(db) {
  if (!db) {
    throw new Error("브라우저 저장소를 사용할 수 없습니다.");
  }
}

function collectChangedSaveFiles(exports, lastHashes) {
  const now = Date.now();
  const records = [];
  for (const path of SAVE_FILE_PATHS) {
    const bytes = readVirtualFile(exports, path);
    if (!bytes) {
      continue;
    }
    const hash = hashUint8(bytes);
    if (lastHashes.get(path) === hash) {
      continue;
    }
    records.push({
      path,
      data: bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength),
      size: bytes.length,
      hash,
      updatedAt: now,
    });
  }
  return records;
}

function encodeSaveRecords(candidates) {
  return candidates.map(encodeSaveRecord);
}

function encodeSaveRecord(candidate) {
  return {
    path: candidate.path,
    format: SAVE_RECORD_FORMAT,
    version: 1,
    data: copyArrayBuffer(candidate.data),
    size: candidate.size,
    updatedAt: candidate.updatedAt,
  };
}

function decodeSaveRecord(record) {
  const path = normalizeSavePath(record?.path);
  if (!path) {
    return null;
  }

  if (record?.format === SAVE_RECORD_FORMAT || record?.data) {
    const bytes = normalizeStoredBytes(record.data);
    if (!bytes) {
      throw new Error(`save record is malformed: ${path}`);
    }
    return { path, bytes, plaintext: true };
  }

  return null;
}

function readVirtualFile(exports, path) {
  if (
    !exports.runtime_virtual_file_len ||
    !exports.runtime_virtual_file_read ||
    !exports.runtime_alloc ||
    !exports.runtime_dealloc
  ) {
    return null;
  }
  const pathBytes = textEncoder.encode(path);
  const pathAllocation = writeBytes(exports, pathBytes);
  try {
    const len = exports.runtime_virtual_file_len(pathAllocation.ptr, pathAllocation.len);
    if (len < 0) {
      return null;
    }
    if (len === 0) {
      return new Uint8Array();
    }
    const outPtr = exports.runtime_alloc(len);
    try {
      const copied = exports.runtime_virtual_file_read(
        pathAllocation.ptr,
        pathAllocation.len,
        outPtr,
        len,
      );
      if (copied < 0) {
        throw new Error(readRuntimeError(exports));
      }
      return new Uint8Array(exports.memory.buffer, outPtr, copied).slice();
    } finally {
      exports.runtime_dealloc(outPtr, len);
    }
  } finally {
    exports.runtime_dealloc(pathAllocation.ptr, pathAllocation.len);
  }
}

function writeVirtualFile(exports, path, bytes) {
  if (!exports.runtime_virtual_file_write || !exports.runtime_alloc || !exports.runtime_dealloc) {
    throw new Error("WASM module does not expose virtual file writes");
  }
  const pathBytes = textEncoder.encode(path);
  const dataBytes = asUint8Array(bytes);
  const pathAllocation = writeBytes(exports, pathBytes);
  const dataAllocation = dataBytes.length ? writeBytes(exports, dataBytes) : { ptr: 0, len: 0 };
  try {
    const status = exports.runtime_virtual_file_write(
      pathAllocation.ptr,
      pathAllocation.len,
      dataAllocation.ptr,
      dataAllocation.len,
    );
    if (status < 0) {
      throw new Error(readRuntimeError(exports));
    }
  } finally {
    if (dataAllocation.len) {
      exports.runtime_dealloc(dataAllocation.ptr, dataAllocation.len);
    }
    exports.runtime_dealloc(pathAllocation.ptr, pathAllocation.len);
  }
}

function deleteVirtualFile(exports, path) {
  if (!exports.runtime_virtual_file_delete || !exports.runtime_alloc || !exports.runtime_dealloc) {
    throw new Error("WASM module does not expose virtual file deletes");
  }
  const pathBytes = textEncoder.encode(path);
  const pathAllocation = writeBytes(exports, pathBytes);
  try {
    const status = exports.runtime_virtual_file_delete(pathAllocation.ptr, pathAllocation.len);
    if (status < 0) {
      throw new Error(readRuntimeError(exports));
    }
    return status > 0;
  } finally {
    exports.runtime_dealloc(pathAllocation.ptr, pathAllocation.len);
  }
}

function debugStateSave(exports, name) {
  if (!exports.runtime_debug_state_save || !exports.runtime_alloc || !exports.runtime_dealloc) {
    throw new Error("WASM module does not expose debug state save");
  }
  const allocation = writeDebugStateName(exports, name);
  try {
    const status = exports.runtime_debug_state_save(allocation.ptr, allocation.len);
    if (status < 0) {
      throw new Error(readRuntimeError(exports));
    }
    return debugStateSlots(exports);
  } finally {
    exports.runtime_dealloc(allocation.ptr, allocation.len);
  }
}

function debugStateLoad(exports, name) {
  if (!exports.runtime_debug_state_load || !exports.runtime_alloc || !exports.runtime_dealloc) {
    throw new Error("WASM module does not expose debug state load");
  }
  const allocation = writeDebugStateName(exports, name);
  try {
    const status = exports.runtime_debug_state_load(allocation.ptr, allocation.len);
    if (status < 0) {
      throw new Error(readRuntimeError(exports));
    }
    return true;
  } finally {
    exports.runtime_dealloc(allocation.ptr, allocation.len);
  }
}

function debugStateDelete(exports, name) {
  if (!exports.runtime_debug_state_delete || !exports.runtime_alloc || !exports.runtime_dealloc) {
    throw new Error("WASM module does not expose debug state delete");
  }
  const allocation = writeDebugStateName(exports, name);
  try {
    const status = exports.runtime_debug_state_delete(allocation.ptr, allocation.len);
    if (status < 0) {
      throw new Error(readRuntimeError(exports));
    }
    return status > 0;
  } finally {
    exports.runtime_dealloc(allocation.ptr, allocation.len);
  }
}

function debugStateSlots(exports) {
  if (
    !exports.runtime_debug_state_slots_json ||
    !exports.runtime_debug_state_slots_ptr ||
    !exports.runtime_debug_state_slots_len
  ) {
    return [];
  }
  const status = exports.runtime_debug_state_slots_json();
  if (status < 0) {
    throw new Error(readRuntimeError(exports));
  }
  const ptr = exports.runtime_debug_state_slots_ptr();
  const len = exports.runtime_debug_state_slots_len();
  if (!ptr || !len) {
    return [];
  }
  return JSON.parse(textDecoder.decode(new Uint8Array(exports.memory.buffer, ptr, len)));
}

function debugCheckpointExport(exports, label = "checkpoint", checkpointCompatibility) {
  const memory = exports.memory?.buffer;
  if (!memory) {
    throw new Error("WASM module does not expose memory");
  }
  return {
    format: DEBUG_CHECKPOINT_FORMAT,
    checkpointCompatVersion: checkpointCompatibility?.components?.checkpointCompatVersion ?? null,
    runtimeFingerprint: checkpointCompatibility?.fingerprint ?? null,
    runtimeComponents: checkpointCompatibility?.components
      ? { ...checkpointCompatibility.components }
      : null,
    label: String(label || "checkpoint"),
    createdAt: new Date().toISOString(),
    memoryByteLength: memory.byteLength,
    frameCounter: exports.runtime_frame_counter_low?.() ?? 0,
    tickCount: exports.runtime_tick_count?.() ?? 0,
    executedSteps: exports.runtime_executed_steps?.() ?? 0,
    eip: exports.runtime_eip?.() ?? 0,
    memory: memory.slice(0),
  };
}

function debugCheckpointImport(exports, checkpoint, checkpointCompatibility) {
  const memoryBytes = normalizeStoredBytes(checkpoint?.memory ?? checkpoint);
  if (!memoryBytes?.byteLength) {
    throw new Error("복원할 체크포인트 데이터가 없습니다.");
  }
  if (checkpoint?.format && checkpoint.format !== DEBUG_CHECKPOINT_FORMAT) {
    throw new Error(`지원하지 않는 체크포인트 형식입니다: ${checkpoint.format}`);
  }
  const expectedFingerprint = checkpointCompatibility?.fingerprint ?? null;
  const actualFingerprint = checkpoint?.runtimeFingerprint ?? null;
  if (!actualFingerprint) {
    throw new Error("체크포인트에 런타임 버전 정보가 없어 회귀할 수 없습니다. 현재 버전에서 다시 저장하세요.");
  }
  if (expectedFingerprint && actualFingerprint !== expectedFingerprint) {
    throw new Error("다른 런타임 버전에서 저장된 체크포인트라 회귀할 수 없습니다. 현재 버전에서 다시 저장하세요.");
  }
  const pageSize = 65536;
  const requiredPages = Math.ceil(memoryBytes.byteLength / pageSize);
  const currentPages = exports.memory.buffer.byteLength / pageSize;
  if (requiredPages > currentPages) {
    exports.memory.grow(requiredPages - currentPages);
  }
  new Uint8Array(exports.memory.buffer, 0, memoryBytes.byteLength).set(memoryBytes);
  return {
    format: DEBUG_CHECKPOINT_FORMAT,
    runtimeFingerprint: actualFingerprint,
    restored: true,
    memoryByteLength: memoryBytes.byteLength,
    frameCounter: exports.runtime_frame_counter_low?.() ?? 0,
    tickCount: exports.runtime_tick_count?.() ?? 0,
    executedSteps: exports.runtime_executed_steps?.() ?? 0,
    eip: exports.runtime_eip?.() ?? 0,
  };
}

function portableRecoveryExport(exports, label = "recovery", checkpointCompatibility) {
  if (
    !exports.runtime_portable_recovery_export ||
    !exports.runtime_portable_recovery_ptr ||
    !exports.runtime_portable_recovery_len
  ) {
    throw new Error("WASM module does not expose portable recovery export");
  }
  const status = exports.runtime_portable_recovery_export();
  if (status < 0) {
    throw new Error(readRuntimeError(exports));
  }
  const ptr = exports.runtime_portable_recovery_ptr();
  const len = exports.runtime_portable_recovery_len();
  if (!ptr || !len || len !== status) {
    throw new Error("portable recovery checkpoint buffer is invalid");
  }
  const bytes = exports.memory.buffer.slice(ptr, ptr + len);
  return {
    format: PORTABLE_RECOVERY_FORMAT,
    schemaVersion: checkpointCompatibility.portableRecoverySchemaVersion,
    gameDataFingerprint: checkpointCompatibility.gameDataFingerprint,
    gameDataComponents: { ...checkpointCompatibility.gameDataComponents },
    runtimeBuildFingerprint: checkpointCompatibility.fingerprint,
    label: String(label || "recovery"),
    createdAt: new Date().toISOString(),
    byteLength: bytes.byteLength,
    frameCounter: exports.runtime_frame_counter_low?.() ?? 0,
    tickCount: exports.runtime_tick_count?.() ?? 0,
    executedSteps: exports.runtime_executed_steps?.() ?? 0,
    eip: exports.runtime_eip?.() ?? 0,
    bytes,
  };
}

function portableRecoveryImport(exports, checkpoint, checkpointCompatibility) {
  const bytes = normalizeStoredBytes(checkpoint?.bytes ?? checkpoint);
  if (!bytes?.byteLength) {
    throw new Error("복원할 portable 체크포인트 데이터가 없습니다.");
  }
  if (checkpoint?.format && checkpoint.format !== PORTABLE_RECOVERY_FORMAT) {
    throw new Error(`지원하지 않는 portable 체크포인트 형식입니다: ${checkpoint.format}`);
  }
  const expectedSchema = checkpointCompatibility.portableRecoverySchemaVersion;
  const actualSchema = Number(checkpoint?.schemaVersion ?? 0);
  if (!actualSchema || actualSchema !== expectedSchema) {
    throw new Error(
      `호환되지 않는 portable 체크포인트 스키마입니다: ${actualSchema || "없음"} / ${expectedSchema}`,
    );
  }
  const expectedGameData = checkpointCompatibility.gameDataFingerprint;
  const actualGameData = checkpoint?.gameDataFingerprint ?? null;
  if (!actualGameData || actualGameData !== expectedGameData) {
    throw new Error("게임 데이터 버전이 다른 체크포인트라 회귀할 수 없습니다.");
  }
  if (!exports.runtime_portable_recovery_import) {
    throw new Error("WASM module does not expose portable recovery import");
  }
  const allocation = writeBytes(exports, bytes);
  try {
    const status = exports.runtime_portable_recovery_import(allocation.ptr, allocation.len);
    if (status < 0) {
      throw new Error(readRuntimeError(exports));
    }
  } finally {
    exports.runtime_dealloc(allocation.ptr, allocation.len);
  }
  return {
    format: PORTABLE_RECOVERY_FORMAT,
    schemaVersion: actualSchema,
    gameDataFingerprint: actualGameData,
    restored: true,
    byteLength: bytes.byteLength,
    frameCounter: exports.runtime_frame_counter_low?.() ?? 0,
    tickCount: exports.runtime_tick_count?.() ?? 0,
    executedSteps: exports.runtime_executed_steps?.() ?? 0,
    eip: exports.runtime_eip?.() ?? 0,
  };
}

function buildCheckpointCompatibility({ wasmBytes, exeBytes, fldBytes, pcmBytes, midBytes }) {
  const gameDataComponents = {
    checkpointCompatVersion: `${PORTABLE_RECOVERY_FORMAT}:game-data-v1`,
    exe: hashUint8(exeBytes),
    fld: hashUint8(fldBytes),
    pcm: hashUint8(pcmBytes),
    mid: hashUint8(midBytes),
  };
  const components = {
    checkpointCompatVersion: `${DEBUG_CHECKPOINT_FORMAT}:runtime-assets-v2`,
    wasm: hashUint8(wasmBytes),
    exe: gameDataComponents.exe,
    fld: gameDataComponents.fld,
    pcm: gameDataComponents.pcm,
    mid: gameDataComponents.mid,
  };
  return {
    fingerprint: hashUint8(textEncoder.encode(JSON.stringify(components))),
    components,
    gameDataFingerprint: hashUint8(textEncoder.encode(JSON.stringify(gameDataComponents))),
    gameDataComponents,
    portableRecoverySchemaVersion: PORTABLE_RECOVERY_SCHEMA_VERSION,
  };
}

function traceStart(exports, label) {
  if (!exports.runtime_trace_start || !exports.runtime_alloc || !exports.runtime_dealloc) {
    throw new Error("WASM module does not expose runtime trace start");
  }
  const bytes = textEncoder.encode(String(label ?? "trace"));
  const allocation = bytes.length ? writeBytes(exports, bytes) : { ptr: 0, len: 0 };
  try {
    const status = exports.runtime_trace_start(allocation.ptr, allocation.len);
    if (status < 0) {
      throw new Error(readRuntimeError(exports));
    }
    return true;
  } finally {
    if (allocation.len) {
      exports.runtime_dealloc(allocation.ptr, allocation.len);
    }
  }
}

function traceProbeStart(exports, label) {
  if (!exports.runtime_trace_probe_start || !exports.runtime_alloc || !exports.runtime_dealloc) {
    throw new Error("WASM module does not expose runtime trace probe start");
  }
  const bytes = textEncoder.encode(String(label ?? "probe"));
  const allocation = bytes.length ? writeBytes(exports, bytes) : { ptr: 0, len: 0 };
  try {
    const status = exports.runtime_trace_probe_start(allocation.ptr, allocation.len);
    if (status < 0) {
      throw new Error(readRuntimeError(exports));
    }
    return true;
  } finally {
    if (allocation.len) {
      exports.runtime_dealloc(allocation.ptr, allocation.len);
    }
  }
}

function traceProbeStop(exports) {
  if (!exports.runtime_trace_probe_stop) {
    throw new Error("WASM module does not expose runtime trace probe stop");
  }
  const status = exports.runtime_trace_probe_stop();
  if (status < 0) {
    throw new Error(readRuntimeError(exports));
  }
  return true;
}

function traceValueProbeStart(exports, config) {
  if (
    !exports.runtime_trace_value_probe_start ||
    !exports.runtime_alloc ||
    !exports.runtime_dealloc
  ) {
    throw new Error("WASM module does not expose runtime trace value probe start");
  }
  const json = JSON.stringify(config ?? {});
  const bytes = textEncoder.encode(json);
  const allocation = bytes.length ? writeBytes(exports, bytes) : { ptr: 0, len: 0 };
  try {
    const status = exports.runtime_trace_value_probe_start(allocation.ptr, allocation.len);
    if (status < 0) {
      throw new Error(readRuntimeError(exports));
    }
    return true;
  } finally {
    if (allocation.len) {
      exports.runtime_dealloc(allocation.ptr, allocation.len);
    }
  }
}

function traceValueProbeStop(exports) {
  if (!exports.runtime_trace_value_probe_stop) {
    throw new Error("WASM module does not expose runtime trace value probe stop");
  }
  const status = exports.runtime_trace_value_probe_stop();
  if (status < 0) {
    throw new Error(readRuntimeError(exports));
  }
  return true;
}

function traceStop(exports) {
  if (!exports.runtime_trace_stop) {
    throw new Error("WASM module does not expose runtime trace stop");
  }
  const status = exports.runtime_trace_stop();
  if (status < 0) {
    throw new Error(readRuntimeError(exports));
  }
  return true;
}

function traceClear(exports) {
  if (!exports.runtime_trace_clear) {
    throw new Error("WASM module does not expose runtime trace clear");
  }
  const status = exports.runtime_trace_clear();
  if (status < 0) {
    throw new Error(readRuntimeError(exports));
  }
  return true;
}

function traceExport(exports) {
  if (
    !exports.runtime_capture_trace_export ||
    !exports.runtime_trace_export_ptr ||
    !exports.runtime_trace_export_len
  ) {
    throw new Error("WASM module does not expose runtime trace export");
  }
  const status = exports.runtime_capture_trace_export();
  if (status < 0) {
    throw new Error(readRuntimeError(exports));
  }
  const ptr = exports.runtime_trace_export_ptr();
  const len = exports.runtime_trace_export_len();
  if (!ptr || !len) {
    return null;
  }
  const json = textDecoder.decode(new Uint8Array(exports.memory.buffer, ptr, len));
  return JSON.parse(json);
}

function writeDebugStateName(exports, name) {
  const bytes = textEncoder.encode(String(name ?? "slot-1"));
  return bytes.length ? writeBytes(exports, bytes) : { ptr: 0, len: 0 };
}

function asUint8Array(bytes) {
  if (bytes instanceof Uint8Array) {
    return bytes;
  }
  if (bytes instanceof ArrayBuffer) {
    return new Uint8Array(bytes);
  }
  if (ArrayBuffer.isView(bytes)) {
    return new Uint8Array(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  }
  return Uint8Array.from(bytes ?? []);
}

function copyArrayBuffer(bytes) {
  const view = asUint8Array(bytes);
  return view.buffer.slice(view.byteOffset, view.byteOffset + view.byteLength);
}

async function openSaveDatabase() {
  return new Promise((resolve, reject) => {
    const request = indexedDB.open(SAVE_DB_NAME, SAVE_DB_VERSION);
    request.onupgradeneeded = () => {
      const db = request.result;
      if (!db.objectStoreNames.contains(SAVE_STORE_NAME)) {
        db.createObjectStore(SAVE_STORE_NAME, { keyPath: "path" });
      }
    };
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error);
    request.onblocked = () => reject(new Error("IndexedDB open is blocked by another tab"));
  });
}

async function readSaveRecords(db) {
  const transaction = db.transaction(SAVE_STORE_NAME, "readonly");
  const store = transaction.objectStore(SAVE_STORE_NAME);
  const records = await idbRequest(store.getAll());
  await idbTransactionDone(transaction);
  return records;
}

async function readSaveRecord(db, path) {
  const canonical = normalizeSavePath(path);
  if (!canonical) {
    return null;
  }
  const transaction = db.transaction(SAVE_STORE_NAME, "readonly");
  const store = transaction.objectStore(SAVE_STORE_NAME);
  const record = await idbRequest(store.get(canonical));
  await idbTransactionDone(transaction);
  return record ?? null;
}

async function writeSaveRecords(db, records) {
  const transaction = db.transaction(SAVE_STORE_NAME, "readwrite");
  const store = transaction.objectStore(SAVE_STORE_NAME);
  for (const record of records) {
    store.put(record);
  }
  await idbTransactionDone(transaction);
}

async function deleteSaveRecord(db, path) {
  const transaction = db.transaction(SAVE_STORE_NAME, "readwrite");
  const store = transaction.objectStore(SAVE_STORE_NAME);
  store.delete(path);
  await idbTransactionDone(transaction);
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

function normalizeStoredBytes(value) {
  if (value instanceof ArrayBuffer) {
    return new Uint8Array(value);
  }
  if (value instanceof Uint8Array) {
    return value;
  }
  if (ArrayBuffer.isView(value)) {
    return new Uint8Array(value.buffer, value.byteOffset, value.byteLength);
  }
  if (Array.isArray(value)) {
    return Uint8Array.from(value);
  }
  return null;
}

function normalizeSavePath(path) {
  const value = String(path ?? "").replace(/\//g, "\\").toLowerCase();
  const match = /(?:^|\\)savedat([1-6])\.dat$/.exec(value);
  return match ? savePathForSlotNumber(Number(match[1])) : null;
}

function savePathForSlotNumber(slotNumber) {
  const value = Number(slotNumber);
  if (!SAVE_SLOT_NUMBERS.includes(value)) {
    throw new Error(`지원하지 않는 세이브 슬롯입니다: ${slotNumber}`);
  }
  return `SaveData\\savedat${value}.dat`;
}

function saveSlotNumberFromPath(path) {
  const value = String(path ?? "").replace(/\//g, "\\").toLowerCase();
  const match = /(?:^|\\)savedat([1-6])\.dat$/.exec(value);
  return match ? Number(match[1]) : null;
}

function hashUint8(bytes) {
  let hash = 0x811c9dc5;
  for (const byte of bytes) {
    hash ^= byte;
    hash = Math.imul(hash, 0x01000193) >>> 0;
  }
  return `0x${hash.toString(16).padStart(8, "0")}`;
}

function createRuntimeProgressReporter(onProgress) {
  return (step, label, percent, detail = "") => {
    if (typeof onProgress !== "function") {
      return;
    }
    onProgress({
      step,
      label,
      percent: Math.max(0, Math.min(100, Math.round(Number(percent) || 0))),
      detail,
    });
  };
}

function transferPercent(transfer, span) {
  if (!transfer?.total || !Number.isFinite(transfer.percent)) {
    return Math.max(0, Math.round(span * 0.35));
  }
  return Math.max(0, Math.min(span, Math.round(span * transfer.percent)));
}

function transferDetail({ loaded = 0, total = 0, cached = false } = {}) {
  if (cached) {
    return `${formatBytes(loaded)} 로컬 캐시`;
  }
  if (total > 0) {
    return `${formatBytes(loaded)} / ${formatBytes(total)}`;
  }
  return `${formatBytes(loaded)} 수신`;
}

function formatBytes(value) {
  const bytes = Math.max(0, Number(value) || 0);
  if (bytes >= 1024 * 1024) {
    return `${(bytes / 1024 / 1024).toFixed(1)}MB`;
  }
  if (bytes >= 1024) {
    return `${Math.round(bytes / 1024)}KB`;
  }
  return `${Math.round(bytes)}B`;
}

async function fetchBytes(url, onProgress = null, options = {}) {
  const cacheRequest = persistentCacheRequest(url);
  if (cacheRequest) {
    const cached = await readPersistentCachedBytes(cacheRequest).catch(() => null);
    if (cached) {
      onProgress?.({ loaded: cached.byteLength, total: cached.byteLength, percent: 1, cached: true });
      return cached;
    }
  }

  const response = await fetch(url, fetchOptionsForBytes(url, options));
  if (!response.ok) {
    throw new Error(`failed to fetch ${url}: ${response.status} ${response.statusText}`);
  }
  const total = Number(response.headers.get("content-length")) || 0;
  if (!response.body?.getReader) {
    const bytes = new Uint8Array(await response.arrayBuffer());
    onProgress?.({ loaded: bytes.byteLength, total: total || bytes.byteLength, percent: 1 });
    if (cacheRequest) {
      queuePersistentCacheWrite(cacheRequest, bytes, response.headers);
    }
    return bytes;
  }

  const reader = response.body.getReader();
  const chunks = [];
  let loaded = 0;
  while (true) {
    const { value, done } = await reader.read();
    if (done) {
      break;
    }
    if (!value) {
      continue;
    }
    chunks.push(value);
    loaded += value.byteLength;
    onProgress?.({
      loaded,
      total,
      percent: total > 0 ? Math.min(1, loaded / total) : null,
    });
  }
  const bytes = new Uint8Array(loaded);
  let offset = 0;
  for (const chunk of chunks) {
    bytes.set(chunk, offset);
    offset += chunk.byteLength;
  }
  onProgress?.({ loaded, total: total || loaded, percent: 1 });
  if (cacheRequest) {
    queuePersistentCacheWrite(cacheRequest, bytes, response.headers);
  }
  return bytes;
}

function fetchOptionsForBytes(url, options) {
  if (!options?.reloadLocalUnversioned) {
    return undefined;
  }
  let absolute;
  try {
    absolute = new URL(url, globalThis.location?.href);
  } catch {
    return undefined;
  }
  const localHostnames = new Set(["localhost", "127.0.0.1", "[::1]", "::1"]);
  if (absolute.searchParams.has("v") || !localHostnames.has(absolute.hostname)) {
    return undefined;
  }
  return { cache: "reload" };
}

function persistentCacheRequest(url) {
  if (typeof caches === "undefined" || typeof Request === "undefined") {
    return null;
  }
  let absolute;
  try {
    absolute = new URL(url, globalThis.location?.href);
  } catch {
    return null;
  }
  if (!absolute.searchParams.has("v") || absolute.origin !== globalThis.location?.origin) {
    return null;
  }
  return new Request(absolute.href, { credentials: "same-origin" });
}

async function readPersistentCachedBytes(request) {
  const cache = await caches.open(RESOURCE_CACHE_NAME);
  const response = await cache.match(request);
  if (!response?.ok) {
    return null;
  }
  return new Uint8Array(await response.arrayBuffer());
}

async function writePersistentCachedBytes(request, bytes, headers) {
  const cache = await caches.open(RESOURCE_CACHE_NAME);
  await cache.put(request, new Response(bytes, { headers }));
  await trimPersistentCache(cache, request);
}

function queuePersistentCacheWrite(request, bytes, headers) {
  const write = () => {
    writePersistentCachedBytes(request, bytes, headers).catch(() => null);
  };
  if (typeof setTimeout === "function") {
    setTimeout(write, 0);
  } else {
    write();
  }
}

async function trimPersistentCache(cache, keepRequest) {
  const keep = new URL(keepRequest.url);
  for (const request of await cache.keys()) {
    const url = new URL(request.url);
    if (url.origin === keep.origin && url.pathname === keep.pathname && url.search !== keep.search) {
      await cache.delete(request);
    }
  }
}

function loadRuntimeAssets({ localAssets, onProgress = null }) {
  if (!localAssets || typeof localAssets !== "object") {
    throw new Error("로컬 실행 파일을 먼저 선택해 주세요.");
  }
  const exeBytes = requiredLocalBytes(localAssets.executable, "실행 파일");
  const fldBytes = requiredLocalBytes(localAssets.fieldData, "필드 데이터");
  const pcmBytes = requiredLocalBytes(localAssets.pcmData, "PCM 데이터");
  const midBytes = requiredLocalBytes(localAssets.midiData, "MIDI 데이터");
  if (exeBytes[0] !== 0x4d || exeBytes[1] !== 0x5a) {
    throw new Error("선택한 실행 파일은 지원되는 PE 형식이 아닙니다.");
  }
  onProgress?.(
    "local-assets-ready",
    "로컬 파일 확인 완료",
    63,
    "선택한 파일은 네트워크 전송 없이 브라우저 메모리에서만 읽었습니다.",
  );
  return { exeBytes, fldBytes, pcmBytes, midBytes };
}

function requiredLocalBytes(value, label) {
  const bytes = value instanceof Uint8Array
    ? value
    : value instanceof ArrayBuffer
      ? new Uint8Array(value)
      : null;
  if (!bytes?.byteLength) {
    throw new Error(`${label}이 비어 있거나 선택되지 않았습니다.`);
  }
  return bytes;
}

function writeBytes(exports, bytes) {
  const ptr = exports.runtime_alloc(bytes.length);
  new Uint8Array(exports.memory.buffer, ptr, bytes.length).set(bytes);
  return { ptr, len: bytes.length };
}

function readRuntimeError(exports) {
  const ptr = exports.runtime_error_ptr();
  const len = exports.runtime_error_len();
  if (!ptr || !len) {
    return "unknown runtime error";
  }
  return textDecoder.decode(new Uint8Array(exports.memory.buffer, ptr, len));
}
