const RECOVERY_DB_NAME = "runtime-auto-recovery";
const RECOVERY_DB_VERSION = 2;
const RECOVERY_STORE_NAME = "checkpoints";
const RECOVERY_METADATA_STORE_NAME = "metadata";
const RECOVERY_RECORD_FORMAT = "runtime-auto-recovery-v1";
const RECOVERY_STORAGE_PROTOCOL_VERSION = "recovery-storage-v1";

let database = null;
let compatibility = null;
let generationLimit = 6;
let operationQueue = Promise.resolve();

self.addEventListener("message", (event) => {
  const message = event.data;
  if (message?.type !== "request") {
    return;
  }
  operationQueue = operationQueue
    .then(() => handleRequest(message))
    .catch((error) => respondError(message.id, error));
});

async function handleRequest(message) {
  let result;
  const transfer = [];
  switch (message.method) {
    case "init":
      assertProtocol(message.protocolVersion);
      compatibility = normalizeCompatibility(message.compatibility);
      generationLimit = clampInteger(message.maxGenerations, 2, 12, 6);
      database = await openDatabase();
      database.onversionchange = () => {
        database?.close();
        database = null;
      };
      await migrateMetadata();
      await prune(generationLimit);
      result = { status: await storageStatus() };
      break;
    case "list":
      assertReady();
      result = { records: await listMetadata(), status: await storageStatus() };
      break;
    case "load": {
      assertReady();
      const record = await getRecord(String(message.recordId));
      if (record && !isRecoveryRecordCompatible(record)) {
        throw new Error("현재 게임과 호환되지 않는 복구 체크포인트입니다.");
      }
      if (record?.checkpoint?.bytes instanceof ArrayBuffer) {
        transfer.push(record.checkpoint.bytes);
      }
      result = { record, status: await storageStatus() };
      break;
    }
    case "save": {
      assertReady();
      const record = message.record;
      if (!isRecoveryRecordCompatible(record)) {
        throw new Error("현재 게임과 호환되지 않는 복구 체크포인트입니다.");
      }
      await saveRecord(record);
      result = { record: metadataFromRecord(record), status: await storageStatus() };
      break;
    }
    case "remove":
      assertReady();
      await removeRecord(String(message.recordId));
      result = { removed: true, status: await storageStatus() };
      break;
    case "clear":
      assertReady();
      await clearRecords();
      result = { cleared: true, status: await storageStatus() };
      break;
    default:
      throw new Error(`unknown recovery storage request: ${message.method}`);
  }
  const responseStatus = result?.status ?? (database ? await storageStatus() : null);
  self.postMessage({
    type: "response",
    id: message.id,
    result,
    status: responseStatus,
  }, transfer);
}

async function saveRecord(record) {
  await prune(generationLimit - 1);
  try {
    await putRecordAndMetadata(record);
  } catch (error) {
    if (!isQuotaError(error)) {
      throw error;
    }
    await prune(2);
    await putRecordAndMetadata(record);
  }
  await prune(generationLimit);
}

async function listMetadata() {
  const transaction = database.transaction(RECOVERY_METADATA_STORE_NAME, "readonly");
  const completed = transactionDone(transaction);
  const records = await requestValue(
    transaction.objectStore(RECOVERY_METADATA_STORE_NAME).getAll(),
  );
  await completed;
  return records
    .filter(isRecoveryMetadataCompatible)
    .sort(compareNewestFirst)
    .slice(0, generationLimit);
}

async function getRecord(id) {
  const transaction = database.transaction(RECOVERY_STORE_NAME, "readonly");
  const completed = transactionDone(transaction);
  const record = await requestValue(transaction.objectStore(RECOVERY_STORE_NAME).get(id));
  await completed;
  return record ?? null;
}

async function putRecordAndMetadata(record) {
  const transaction = database.transaction(
    [RECOVERY_STORE_NAME, RECOVERY_METADATA_STORE_NAME],
    "readwrite",
  );
  const completed = transactionDone(transaction);
  transaction.objectStore(RECOVERY_STORE_NAME).put(record);
  transaction.objectStore(RECOVERY_METADATA_STORE_NAME).put(metadataFromRecord(record));
  await completed;
}

async function removeRecord(id) {
  const transaction = database.transaction(
    [RECOVERY_STORE_NAME, RECOVERY_METADATA_STORE_NAME],
    "readwrite",
  );
  const completed = transactionDone(transaction);
  transaction.objectStore(RECOVERY_STORE_NAME).delete(id);
  transaction.objectStore(RECOVERY_METADATA_STORE_NAME).delete(id);
  await completed;
}

async function clearRecords() {
  const transaction = database.transaction(
    [RECOVERY_STORE_NAME, RECOVERY_METADATA_STORE_NAME],
    "readwrite",
  );
  const completed = transactionDone(transaction);
  transaction.objectStore(RECOVERY_STORE_NAME).clear();
  transaction.objectStore(RECOVERY_METADATA_STORE_NAME).clear();
  await completed;
}

async function prune(retainCount) {
  const records = await allMetadata();
  const compatible = records.filter(isRecoveryMetadataCompatible).sort(compareNewestFirst);
  const retainedIds = new Set(
    compatible.slice(0, Math.max(0, retainCount)).map((record) => record.id),
  );
  const removedIds = records
    .filter((record) => !retainedIds.has(record.id))
    .map((record) => record.id);
  if (!removedIds.length) {
    return;
  }
  const transaction = database.transaction(
    [RECOVERY_STORE_NAME, RECOVERY_METADATA_STORE_NAME],
    "readwrite",
  );
  const completed = transactionDone(transaction);
  const recordsStore = transaction.objectStore(RECOVERY_STORE_NAME);
  const metadataStore = transaction.objectStore(RECOVERY_METADATA_STORE_NAME);
  for (const id of removedIds) {
    recordsStore.delete(id);
    metadataStore.delete(id);
  }
  await completed;
}

async function migrateMetadata() {
  const metadata = await allMetadata();
  const knownIds = new Set(metadata.map((record) => record.id));
  const transaction = database.transaction(RECOVERY_STORE_NAME, "readonly");
  const completed = transactionDone(transaction);
  const records = await requestValue(transaction.objectStore(RECOVERY_STORE_NAME).getAll());
  await completed;
  const missing = records.filter((record) => !knownIds.has(record.id));
  if (!missing.length) {
    return;
  }
  const writeTransaction = database.transaction(RECOVERY_METADATA_STORE_NAME, "readwrite");
  const writeCompleted = transactionDone(writeTransaction);
  const store = writeTransaction.objectStore(RECOVERY_METADATA_STORE_NAME);
  for (const record of missing) {
    store.put(metadataFromRecord(record));
  }
  await writeCompleted;
}

async function allMetadata() {
  const transaction = database.transaction(RECOVERY_METADATA_STORE_NAME, "readonly");
  const completed = transactionDone(transaction);
  const records = await requestValue(
    transaction.objectStore(RECOVERY_METADATA_STORE_NAME).getAll(),
  );
  await completed;
  return records;
}

async function storageStatus() {
  const records = await listMetadata();
  return {
    available: Boolean(database),
    count: records.length,
    lastSavedAt: records[0]?.createdAt ?? null,
  };
}

function metadataFromRecord(record) {
  return {
    id: record.id,
    format: record.format,
    createdAt: record.createdAt,
    verifiedAt: record.verifiedAt,
    frameCounter: record.frameCounter,
    tickCount: record.tickCount,
    executedSteps: record.executedSteps,
    byteLength: record.byteLength,
    gameDataFingerprint: record.gameDataFingerprint,
    schemaVersion: record.schemaVersion,
    runtimeBuildFingerprint: record.runtimeBuildFingerprint,
    screenshot: record.screenshot ?? null,
    screenshotType: record.screenshotType ?? null,
    validation: record.validation ?? null,
  };
}

function isRecoveryMetadataCompatible(record) {
  return Boolean(
    record &&
      record.format === RECOVERY_RECORD_FORMAT &&
      String(record.gameDataFingerprint ?? "") === compatibility.gameDataFingerprint &&
      Number(record.schemaVersion ?? 0) === compatibility.schemaVersion,
  );
}

function isRecoveryRecordCompatible(record) {
  return Boolean(
    isRecoveryMetadataCompatible(record) &&
      record.checkpoint?.format === "runtime-portable-recovery-v1" &&
      record.checkpoint?.bytes instanceof ArrayBuffer &&
      record.checkpoint.bytes.byteLength > 0 &&
      String(record.checkpoint.gameDataFingerprint ?? "") === compatibility.gameDataFingerprint &&
      Number(record.checkpoint.schemaVersion ?? 0) === compatibility.schemaVersion,
  );
}

function openDatabase() {
  return new Promise((resolve, reject) => {
    const request = indexedDB.open(RECOVERY_DB_NAME, RECOVERY_DB_VERSION);
    request.onupgradeneeded = () => {
      const db = request.result;
      if (!db.objectStoreNames.contains(RECOVERY_STORE_NAME)) {
        const store = db.createObjectStore(RECOVERY_STORE_NAME, { keyPath: "id" });
        store.createIndex("createdAt", "createdAt", { unique: false });
      }
      if (!db.objectStoreNames.contains(RECOVERY_METADATA_STORE_NAME)) {
        const store = db.createObjectStore(RECOVERY_METADATA_STORE_NAME, { keyPath: "id" });
        store.createIndex("createdAt", "createdAt", { unique: false });
      }
    };
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error);
    request.onblocked = () => reject(new Error("자동 복구 저장소가 다른 탭에 의해 차단되었습니다."));
  });
}

function requestValue(request) {
  return new Promise((resolve, reject) => {
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error);
  });
}

function transactionDone(transaction) {
  return new Promise((resolve, reject) => {
    transaction.oncomplete = () => resolve();
    transaction.onerror = () => reject(transaction.error);
    transaction.onabort = () => reject(transaction.error);
  });
}

function normalizeCompatibility(value) {
  const normalized = {
    gameDataFingerprint: String(value?.gameDataFingerprint ?? ""),
    schemaVersion: Number(value?.schemaVersion ?? 0),
  };
  if (!normalized.gameDataFingerprint || !normalized.schemaVersion) {
    throw new Error("자동 복구 호환성 정보가 없습니다.");
  }
  return normalized;
}

function assertProtocol(value) {
  if (value !== RECOVERY_STORAGE_PROTOCOL_VERSION) {
    throw new Error(
      `recovery storage protocol mismatch: expected ${RECOVERY_STORAGE_PROTOCOL_VERSION}, got ${value ?? "unknown"}`,
    );
  }
}

function assertReady() {
  if (!database || !compatibility) {
    throw new Error("자동 복구 저장 Worker가 초기화되지 않았습니다.");
  }
}

function respondError(id, error) {
  self.postMessage({
    type: "response",
    id,
    error: String(error?.message ?? error),
    status: null,
  });
}

function compareNewestFirst(left, right) {
  return String(right?.createdAt ?? "").localeCompare(String(left?.createdAt ?? ""));
}

function isQuotaError(error) {
  return error?.name === "QuotaExceededError" || /quota/i.test(String(error?.message ?? error));
}

function clampInteger(value, min, max, fallback) {
  const number = Number(value);
  if (!Number.isFinite(number)) {
    return fallback;
  }
  return Math.max(min, Math.min(max, Math.round(number)));
}
