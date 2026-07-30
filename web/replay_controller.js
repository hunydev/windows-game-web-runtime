const REPLAY_SCHEMA = "runtime-input-replay-v1";
const MAX_REPLAY_EVENTS = 20_000;

export function createInputReplayController({
  tickCount,
  frameCounter,
  eip,
  sendInput,
  isPaused = () => false,
  metadata = () => ({}),
  requestFrame = (callback) => globalThis.requestAnimationFrame(callback),
  onState = null,
} = {}) {
  for (const [name, value] of Object.entries({ tickCount, frameCounter, eip, sendInput })) {
    if (typeof value !== "function") {
      throw new TypeError(`${name} callback is required`);
    }
  }
  let recording = null;
  let lastReplay = null;
  let playing = false;

  function start(label = "input-replay") {
    if (playing) {
      throw new Error("입력 재현 중에는 새 기록을 시작할 수 없습니다.");
    }
    releaseReplayInputs(lastReplay);
    recording = {
      schema: REPLAY_SCHEMA,
      label: String(label || "input-replay"),
      createdAt: new Date().toISOString(),
      startTick: tickCount() >>> 0,
      startFrame: Number(frameCounter()),
      startEip: Number(eip()) >>> 0,
      metadata: { ...metadata() },
      events: [],
    };
    publish();
    return snapshot(recording);
  }

  function record({ code, down, source }) {
    if (!recording || playing || String(source ?? "").startsWith("replay:")) {
      return false;
    }
    if (recording.events.length >= MAX_REPLAY_EVENTS) {
      stop();
      throw new Error(`입력 재현 기록 한도 ${MAX_REPLAY_EVENTS}개를 초과했습니다.`);
    }
    recording.events.push({
      tickDelta: unsignedDelta32(tickCount(), recording.startTick),
      frameDelta: Math.max(0, Number(frameCounter()) - recording.startFrame),
      code: String(code),
      down: Boolean(down),
    });
    publish();
    return true;
  }

  function stop() {
    if (!recording) {
      return lastReplay ? snapshot(lastReplay) : null;
    }
    lastReplay = {
      ...recording,
      stoppedAt: new Date().toISOString(),
      endTick: tickCount() >>> 0,
      endFrame: Number(frameCounter()),
      endEip: Number(eip()) >>> 0,
    };
    recording = null;
    publish();
    return snapshot(lastReplay);
  }

  async function play(replay = lastReplay) {
    validateReplay(replay);
    if (playing) {
      throw new Error("이미 입력 재현을 실행 중입니다.");
    }
    if (isPaused()) {
      throw new Error("게임을 재개한 뒤 입력 재현을 실행하세요.");
    }
    playing = true;
    publish();
    const playbackStartTick = tickCount() >>> 0;
    let cursor = 0;
    try {
      while (cursor < replay.events.length) {
        if (isPaused()) {
          throw new Error("입력 재현 중 게임이 일시정지되었습니다.");
        }
        const elapsed = unsignedDelta32(tickCount(), playbackStartTick);
        while (
          cursor < replay.events.length &&
          Number(replay.events[cursor].tickDelta) <= elapsed
        ) {
          const event = replay.events[cursor];
          sendInput(event.code, Boolean(event.down), `replay:${replay.label}`);
          cursor += 1;
        }
        if (cursor < replay.events.length) {
          await nextFrame(requestFrame);
        }
      }
      return { replayedEvents: cursor, endFrame: Number(frameCounter()) };
    } finally {
      releaseReplayInputs(replay);
      playing = false;
      publish();
    }
  }

  function releaseReplayInputs(replay) {
    if (!replay?.events) {
      return;
    }
    const held = new Set();
    for (const event of replay.events) {
      if (event.down) held.add(event.code);
      else held.delete(event.code);
    }
    for (const code of held) {
      sendInput(code, false, `replay:${replay.label}`);
    }
  }

  function status() {
    return {
      recording: Boolean(recording),
      playing,
      eventCount: recording?.events.length ?? lastReplay?.events.length ?? 0,
      hasReplay: Boolean(lastReplay),
      replay: lastReplay ? snapshot(lastReplay) : null,
    };
  }

  function publish() {
    onState?.(status());
  }

  return { start, record, stop, play, status };
}

export function validateReplay(replay) {
  if (replay?.schema !== REPLAY_SCHEMA || !Array.isArray(replay.events)) {
    throw new Error("지원하지 않는 입력 재현 데이터입니다.");
  }
  let previousTick = 0;
  for (const event of replay.events) {
    const tick = Number(event?.tickDelta);
    if (!Number.isFinite(tick) || tick < previousTick || typeof event?.code !== "string") {
      throw new Error("입력 재현 이벤트 순서가 올바르지 않습니다.");
    }
    previousTick = tick;
  }
  return replay;
}

function unsignedDelta32(after, before) {
  return ((Number(after) >>> 0) - (Number(before) >>> 0)) >>> 0;
}

function snapshot(value) {
  return typeof structuredClone === "function"
    ? structuredClone(value)
    : JSON.parse(JSON.stringify(value));
}

function nextFrame(requestFrame) {
  return new Promise((resolve) => requestFrame(resolve));
}
