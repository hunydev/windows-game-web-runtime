const RELEASE_BUILD_ID = "__RUNTIME_RELEASE_BUILD_ID__";
const RELEASE_VERSION_PATH = "./release-version.json";
const SERVICE_WORKER_PATH = "./service-worker.js";
const RELEASE_CACHE_PREFIX = "windows-game-web-runtime-";
const UPDATE_ATTEMPT_KEY = "runtime-release-update-attempt-v1";
const RELEASE_CHECK_TIMEOUT_MS = 4_000;

export async function ensureLatestRelease(options = {}) {
  const environment = releaseEnvironment(options);
  const currentBuildId = options.buildId ?? RELEASE_BUILD_ID;
  if (
    options.debug ||
    environment.location?.protocol !== "https:" ||
    !environment.serviceWorker
  ) {
    return updateStatus(environment, {
      status: "skipped",
      currentBuildId,
      latestBuildId: null,
      registered: false,
    });
  }

  let latestBuildId = null;
  let versionError = null;
  try {
    latestBuildId = await fetchLatestBuildId(
      environment,
      options.checkTimeoutMs ?? RELEASE_CHECK_TIMEOUT_MS,
    );
  } catch (error) {
    versionError = String(error?.message ?? error);
  }

  if (latestBuildId && latestBuildId !== currentBuildId) {
    const previousAttempt = safeStorageGet(environment.sessionStorage, UPDATE_ATTEMPT_KEY);
    if (previousAttempt === latestBuildId) {
      return updateStatus(environment, {
        status: "update-retry-blocked",
        currentBuildId,
        latestBuildId,
        registered: false,
        error: "latest release did not load after cache refresh",
      });
    }

    safeStorageSet(environment.sessionStorage, UPDATE_ATTEMPT_KEY, latestBuildId);
    await clearReleaseApplicationCaches({
      cachesObject: environment.caches,
      latestBuildId,
    });
    const refreshUrl = new URL(environment.location.href);
    refreshUrl.searchParams.set("release", latestBuildId);
    const status = updateStatus(environment, {
      status: "reloading",
      currentBuildId,
      latestBuildId,
      registered: false,
    });
    environment.location.replace(refreshUrl.toString());
    return status;
  }

  safeStorageRemove(environment.sessionStorage, UPDATE_ATTEMPT_KEY);
  return updateStatus(environment, {
    status: latestBuildId ? "current" : "offline-current",
    currentBuildId,
    latestBuildId,
    registered: false,
    error: versionError,
  });
}

export async function registerReleaseServiceWorker(options = {}) {
  const environment = releaseEnvironment(options);
  const currentBuildId = options.buildId ?? RELEASE_BUILD_ID;
  if (
    options.debug ||
    environment.location?.protocol !== "https:" ||
    !environment.serviceWorker
  ) {
    return updateStatus(environment, {
      status: "registration-skipped",
      currentBuildId,
      registered: false,
    });
  }

  try {
    const registration = await environment.serviceWorker.register(SERVICE_WORKER_PATH, {
      scope: "./",
      updateViaCache: "none",
    });
    Promise.resolve(registration.update?.()).catch((error) => {
      updateStatus(environment, {
        status: "registration-update-failed",
        currentBuildId,
        registered: true,
        scope: registration.scope ?? null,
        error: String(error?.message ?? error),
      });
    });
    return updateStatus(environment, {
      status: "registered",
      currentBuildId,
      registered: true,
      scope: registration.scope ?? null,
    });
  } catch (error) {
    return updateStatus(environment, {
      status: "registration-failed",
      currentBuildId,
      registered: false,
      error: String(error?.message ?? error),
    });
  }
}

export async function clearReleaseApplicationCaches(options = {}) {
  const environment = releaseEnvironment(options);
  if (options.unregister && environment.serviceWorker?.getRegistrations) {
    const registrations = await environment.serviceWorker.getRegistrations();
    await Promise.all(registrations.map((registration) => registration.unregister()));
  }
  if (!environment.caches?.keys) {
    return [];
  }

  const keepReleaseCache = options.latestBuildId
    ? `${RELEASE_CACHE_PREFIX}${options.latestBuildId}`
    : null;
  const cacheNames = await environment.caches.keys();
  const staleNames = cacheNames.filter((name) =>
    name.startsWith(RELEASE_CACHE_PREFIX) && name !== keepReleaseCache
  );
  await Promise.all(staleNames.map((name) => environment.caches.delete(name)));
  return staleNames;
}

async function fetchLatestBuildId(environment, timeoutMs) {
  const url = new URL(RELEASE_VERSION_PATH, environment.location.href);
  url.searchParams.set("check", String(environment.now()));
  const response = await withTimeout(
    environment.fetch(url.toString(), { cache: "no-store" }),
    timeoutMs,
    environment,
  );
  if (!response.ok) {
    throw new Error(`release version request failed: ${response.status}`);
  }
  const payload = await response.json();
  const buildId = String(payload?.buildId ?? "").toLowerCase();
  if (!/^[a-f0-9]{12}$/.test(buildId)) {
    throw new Error("release version response is invalid");
  }
  return buildId;
}

async function withTimeout(promise, timeoutMs, environment) {
  const delay = Math.max(1, Number(timeoutMs) || RELEASE_CHECK_TIMEOUT_MS);
  let timer = null;
  try {
    return await Promise.race([
      promise,
      new Promise((_, reject) => {
        timer = environment.setTimeout(
          () => reject(new Error("release version request timed out")),
          delay,
        );
      }),
    ]);
  } finally {
    if (timer !== null) {
      environment.clearTimeout(timer);
    }
  }
}

function releaseEnvironment(options) {
  const windowObject = options.windowObject ?? globalThis.window;
  const navigatorObject = options.navigatorObject ?? globalThis.navigator;
  return {
    window: windowObject,
    location: options.locationObject ?? windowObject?.location ?? globalThis.location,
    serviceWorker: options.serviceWorker ?? navigatorObject?.serviceWorker,
    caches: options.cachesObject ?? globalThis.caches,
    sessionStorage: options.sessionStorageObject ?? windowObject?.sessionStorage,
    fetch: options.fetchImpl ?? globalThis.fetch?.bind(globalThis),
    now: options.now ?? Date.now,
    setTimeout: options.setTimeoutImpl ?? globalThis.setTimeout?.bind(globalThis),
    clearTimeout: options.clearTimeoutImpl ?? globalThis.clearTimeout?.bind(globalThis),
  };
}

function updateStatus(environment, status) {
  const value = {
    available: Boolean(environment.serviceWorker),
    ...status,
  };
  if (environment.window) {
    environment.window.RUNTIME_PWA_STATUS = value;
  }
  return value;
}

function safeStorageGet(storage, key) {
  try {
    return storage?.getItem?.(key) ?? null;
  } catch {
    return null;
  }
}

function safeStorageSet(storage, key, value) {
  try {
    storage?.setItem?.(key, value);
  } catch {
    // Private browsing can reject session storage without blocking startup.
  }
}

function safeStorageRemove(storage, key) {
  try {
    storage?.removeItem?.(key);
  } catch {
    // Private browsing can reject session storage without blocking startup.
  }
}
