const DEFAULT_MAPPING = Object.freeze({
  enabled: true,
  aButton: 0,
  bButton: 1,
  xButton: 2,
});

const ACTION_CODES = Object.freeze({
  a: ["Enter", "KeyZ"],
  b: ["Escape", "KeyX"],
  x: ["KeyC"],
});

export function createGamepadInputController({
  setCodes,
  isActive = () => true,
  getGamepads = () => globalThis.navigator?.getGamepads?.() ?? [],
  requestFrame = (callback) => globalThis.requestAnimationFrame(callback),
  cancelFrame = (handle) => globalThis.cancelAnimationFrame(handle),
  onStatus = null,
  mapping = DEFAULT_MAPPING,
} = {}) {
  if (typeof setCodes !== "function") {
    throw new TypeError("setCodes callback is required");
  }

  let settings = normalizeMapping(mapping);
  let frameHandle = null;
  let disposed = false;
  let activePadIndex = null;
  let lastStatusKey = "";
  const activeSources = new Map();

  function start() {
    if (disposed || frameHandle !== null) {
      return;
    }
    frameHandle = requestFrame(poll);
  }

  function poll() {
    frameHandle = null;
    pollOnce();
    if (!disposed) {
      frameHandle = requestFrame(poll);
    }
  }

  function pollOnce() {
    if (disposed || !settings.enabled || !isActive()) {
      releaseAll();
      publishStatus(null);
      return status(null);
    }
    const gamepad = firstConnectedGamepad(getGamepads());
    if (!gamepad) {
      releaseAll();
      activePadIndex = null;
      publishStatus(null);
      return status(null);
    }
    if (activePadIndex !== gamepad.index) {
      releaseAll();
      activePadIndex = gamepad.index;
    }

    const desired = desiredInputs(gamepad, settings);
    syncSource("left", ["ArrowLeft"], desired.has("left"));
    syncSource("right", ["ArrowRight"], desired.has("right"));
    syncSource("up", ["ArrowUp"], desired.has("up"));
    syncSource("down", ["ArrowDown"], desired.has("down"));
    syncSource("a", ACTION_CODES.a, desired.has("a"));
    syncSource("b", ACTION_CODES.b, desired.has("b"));
    syncSource("x", ACTION_CODES.x, desired.has("x"));
    publishStatus(gamepad);
    return status(gamepad);
  }

  function syncSource(name, codes, down) {
    const source = `gamepad:${name}`;
    const wasDown = activeSources.get(source) === true;
    if (wasDown === down) {
      return;
    }
    activeSources.set(source, down);
    if (!down) {
      activeSources.delete(source);
    }
    setCodes(codes, down, source);
  }

  function releaseAll() {
    for (const source of [...activeSources.keys()]) {
      const name = source.slice("gamepad:".length);
      const codes = ACTION_CODES[name] ?? [`Arrow${capitalize(name)}`];
      setCodes(codes, false, source);
    }
    activeSources.clear();
  }

  function updateMapping(nextMapping) {
    releaseAll();
    settings = normalizeMapping({ ...settings, ...(nextMapping ?? {}) });
    return { ...settings };
  }

  function dispose() {
    disposed = true;
    releaseAll();
    if (frameHandle !== null) {
      cancelFrame(frameHandle);
      frameHandle = null;
    }
  }

  function status(gamepad = connectedGamepadByIndex(getGamepads(), activePadIndex)) {
    return {
      available: typeof globalThis.navigator?.getGamepads === "function",
      enabled: settings.enabled,
      connected: Boolean(gamepad?.connected),
      index: gamepad?.connected ? Number(gamepad.index) : null,
      id: gamepad?.connected ? String(gamepad.id ?? "게임패드") : null,
      mapping: { ...settings },
    };
  }

  function publishStatus(gamepad) {
    const next = status(gamepad);
    const key = JSON.stringify(next);
    if (key === lastStatusKey) {
      return;
    }
    lastStatusKey = key;
    onStatus?.(next);
  }

  start();
  return { pollOnce, updateMapping, releaseAll, status, dispose };
}

export function desiredInputs(gamepad, mapping = DEFAULT_MAPPING) {
  const settings = normalizeMapping(mapping);
  const desired = new Set();
  const horizontal = finiteAxis(gamepad?.axes?.[0]);
  const vertical = finiteAxis(gamepad?.axes?.[1]);
  const directions = analogDirections(horizontal, vertical);
  for (const direction of directions) {
    desired.add(direction);
  }
  if (buttonPressed(gamepad, 14)) desired.add("left");
  if (buttonPressed(gamepad, 15)) desired.add("right");
  if (buttonPressed(gamepad, 12)) desired.add("up");
  if (buttonPressed(gamepad, 13)) desired.add("down");
  if (buttonPressed(gamepad, settings.aButton)) desired.add("a");
  if (buttonPressed(gamepad, settings.bButton)) desired.add("b");
  if (buttonPressed(gamepad, settings.xButton)) desired.add("x");
  return desired;
}

export function analogDirections(horizontal, vertical) {
  const x = Math.abs(horizontal) >= 0.42 ? horizontal : 0;
  const y = Math.abs(vertical) >= 0.42 ? vertical : 0;
  if (x === 0 && y === 0) {
    return [];
  }
  const absX = Math.abs(x);
  const absY = Math.abs(y);
  const dominant = Math.max(absX, absY);
  const minor = Math.min(absX, absY);
  const diagonal = dominant > 0 && minor / dominant >= 0.64;
  const result = [];
  if ((diagonal || absX > absY) && x !== 0) {
    result.push(x < 0 ? "left" : "right");
  }
  if ((diagonal || absY >= absX) && y !== 0) {
    result.push(y < 0 ? "up" : "down");
  }
  return result;
}

function buttonPressed(gamepad, index) {
  const button = gamepad?.buttons?.[index];
  return Boolean(button && (button.pressed || Number(button.value) >= 0.5));
}

function firstConnectedGamepad(gamepads) {
  return Array.from(gamepads ?? []).find((gamepad) => gamepad?.connected) ?? null;
}

function connectedGamepadByIndex(gamepads, index) {
  if (index === null) {
    return null;
  }
  return Array.from(gamepads ?? []).find(
    (gamepad) => gamepad?.connected && Number(gamepad.index) === Number(index),
  ) ?? null;
}

function normalizeMapping(value) {
  return {
    enabled: value?.enabled !== false,
    aButton: clampButtonIndex(value?.aButton, DEFAULT_MAPPING.aButton),
    bButton: clampButtonIndex(value?.bButton, DEFAULT_MAPPING.bButton),
    xButton: clampButtonIndex(value?.xButton, DEFAULT_MAPPING.xButton),
  };
}

function clampButtonIndex(value, fallback) {
  const number = Number.parseInt(value, 10);
  return Number.isFinite(number) ? Math.max(0, Math.min(31, number)) : fallback;
}

function finiteAxis(value) {
  return Number.isFinite(Number(value)) ? Math.max(-1, Math.min(1, Number(value))) : 0;
}

function capitalize(value) {
  return `${value.slice(0, 1).toUpperCase()}${value.slice(1)}`;
}
