import { WorkletSynthesizer } from "spessasynth_lib";

const DEFAULT_GAME_MIDI_GAIN = 0.22;
const DEFAULT_PCM_OUTPUT_GAIN = 0.22;

export function createRuntimeAudio(options) {
  return new RuntimeAudio(options);
}

class RuntimeAudio {
  constructor({
    soundFontBytes = null,
    processorUrl = "./spessasynth_processor.min.js",
    userGain = 1,
    bgmGain = 1,
    sfxGain = 1,
  } = {}) {
    this.context = null;
    this.masterGain = null;
    this.bgmGainNode = null;
    this.sfxGainNode = null;
    this.processorUrl = processorUrl;
    this.userGain = clampFinite(userGain, 0, 1.5, 1);
    this.userBgmGain = clampFinite(bgmGain, 0, 1.5, 1);
    this.userSfxGain = clampFinite(sfxGain, 0, 1.5, 1);
    this.currentGameGain = DEFAULT_GAME_MIDI_GAIN;
    this.synth = null;
    this.soundFontBuffer = copyArrayBuffer(soundFontBytes);
    this.soundFontStatus = this.soundFontBuffer ? "idle" : "disabled";
    this.soundFontError = null;
    this.soundFontPromise = null;
    this.soundFontRetryAt = 0;
    this.soundFontRetryCount = 0;
    this.pending = [];
    this.pendingHead = 0;
    this.pendingGeneration = 0;
    this.activeNotes = new Map();
    this.activePcmSources = new Map();
    this.pcmBuffers = new Map();
    this.programs = new Uint8Array(16);
    this.bankMsb = new Uint8Array(16);
    this.bankLsb = new Uint8Array(16);
    this.channelVolumes = new Float32Array(16);
    this.channelVolumes.fill(1);
    this.channelPans = new Float32Array(16);
    this.tempo = 500000;
    this.division = 120;
    this.sequenceStartTime = 0;
    this.sequenceStarted = false;
    this.lastTick = 0;
    this.lastSeconds = 0;
    this.streamStartTime = 0;
    this.streamTimelineStarted = false;
    this.lastStreamMs = 0;
    this.externalPaused = false;
    this.paused = false;
    this.warnedNoAudio = false;
    this.nextOrder = 0;
    this.stats = {
      receivedEvents: 0,
      scheduledEvents: 0,
      pcmEvents: 0,
      pcmBufferEvents: 0,
      pcmStopEvents: 0,
      pcmDisposeEvents: 0,
      resetCount: 0,
      droppedEvents: 0,
      soundFontNotes: 0,
      oscillatorNotes: 0,
      lastEventType: null,
    };
    this.timer = setInterval(() => this.scheduleDueEvents(), 40);
  }

  preloadSoundFontResource() {
    if (!this.soundFontBuffer) {
      this.soundFontStatus = "disabled";
      return Promise.resolve(null);
    }
    assertValidResourceBuffer(this.soundFontBuffer, "soundfont", "local");
    return Promise.resolve(this.soundFontBuffer);
  }

  loadSoundFont({ forceRetry = false } = {}) {
    if (this.soundFontPromise || !this.soundFontBuffer) {
      if (!this.soundFontBuffer) {
        this.soundFontStatus = "disabled";
      }
      return this.soundFontPromise ?? Promise.resolve(null);
    }
    if (!forceRetry && this.soundFontStatus === "error" && Date.now() < this.soundFontRetryAt) {
      return Promise.resolve(null);
    }
    const context = this.ensureContext();
    if (!context?.audioWorklet) {
      this.soundFontStatus = "error";
      this.soundFontError = "AudioWorklet is unavailable in this browser";
      return Promise.resolve(null);
    }
    this.soundFontStatus = "loading";
    this.soundFontError = null;
    let candidateSynth = null;
    this.soundFontPromise = Promise.all([
      this.preloadSoundFontResource(),
      context.audioWorklet.addModule(this.processorUrl),
    ])
      .then(async ([soundFontBuffer]) => {
        candidateSynth = new WorkletSynthesizer(context, {
          eventsEnabled: false,
        });
        candidateSynth.connect(this.bgmGainNode);
        candidateSynth.setLogLevel(false, false, false);
        await candidateSynth.soundBankManager.addSoundBank(soundFontBuffer, "main");
        await candidateSynth.isReady;
        candidateSynth.midiChannels[9]?.setDrums(true);
        this.synth = candidateSynth;
        this.soundFontRetryAt = 0;
        this.soundFontRetryCount = 0;
        this.soundFontStatus = "ready";
        this.soundFontError = null;
        return candidateSynth;
      })
      .catch((error) => {
        try {
          candidateSynth?.destroy();
        } catch {
          // A partially initialized worklet may already have terminated itself.
        }
        this.synth = null;
        this.soundFontStatus = "error";
        this.soundFontError = String(error?.message ?? error);
        this.soundFontRetryCount += 1;
        this.soundFontRetryAt = Date.now() + Math.min(30_000, 1000 * 2 ** (this.soundFontRetryCount - 1));
        this.soundFontPromise = null;
        console.warn(`soundfont disabled: ${this.soundFontError}`);
        return null;
      });
    return this.soundFontPromise;
  }

  retrySoundFont() {
    this.soundFontRetryAt = 0;
    return this.loadSoundFont({ forceRetry: true });
  }

  resume() {
    const context = this.ensureContext();
    if (!context) {
      return Promise.resolve(false);
    }
    this.externalPaused = false;
    this.paused = false;
    if (context.state === "running") {
      return Promise.resolve(true);
    }
    return context.resume().then(() => true, () => false);
  }

  pause() {
    this.externalPaused = true;
    this.paused = true;
    if (!this.context || this.context.state !== "running") {
      return Promise.resolve(true);
    }
    return this.context.suspend().then(() => true, () => false);
  }

  handleEvents(events) {
    if (!Array.isArray(events) || events.length === 0) {
      return;
    }
    this.ensureContext();
    this.stats.receivedEvents += events.length;
    const pendingStart = this.pending.length;
    const pendingGeneration = this.pendingGeneration;
    for (const event of events) {
      this.handleEvent(event);
    }
    this.mergePendingFrom(pendingGeneration === this.pendingGeneration ? pendingStart : 0);
    this.scheduleDueEvents();
  }

  snapshot() {
    return {
      available: Boolean(this.context),
      state: this.context?.state ?? "uninitialized",
      receivedEvents: this.stats.receivedEvents,
      scheduledEvents: this.stats.scheduledEvents,
      pcmEvents: this.stats.pcmEvents,
      pcmBufferEvents: this.stats.pcmBufferEvents,
      pcmStopEvents: this.stats.pcmStopEvents,
      pcmDisposeEvents: this.stats.pcmDisposeEvents,
      resetCount: this.stats.resetCount,
      droppedEvents: this.stats.droppedEvents,
      soundFontNotes: this.stats.soundFontNotes,
      oscillatorNotes: this.stats.oscillatorNotes,
      pendingEvents: Math.max(0, this.pending.length - this.pendingHead),
      activeNotes: this.activeNotes.size + (this.synth?.voiceCount ?? 0),
      activePcm: this.activePcmSources.size,
      cachedPcmBuffers: this.pcmBuffers.size,
      tempo: this.tempo,
      division: this.division,
      paused: this.paused,
      lastEventType: this.stats.lastEventType,
      soundFont: {
        source: this.soundFontBuffer ? "local-file" : "oscillator-fallback",
        status: this.soundFontStatus,
        presets: this.synth?.presetList.length ?? 0,
        voices: this.synth?.voiceCount ?? 0,
        error: this.soundFontError,
        retryAt: this.soundFontRetryAt || null,
        retryCount: this.soundFontRetryCount,
      },
      output: {
        gain: this.userGain,
        masterGain: this.userGain,
        bgmGain: this.userBgmGain,
        sfxGain: this.userSfxGain,
        gameGain: this.currentGameGain,
        effectiveBgmGain: this.currentGameGain * this.userBgmGain,
        effectiveSfxGain: DEFAULT_PCM_OUTPUT_GAIN * this.userSfxGain,
      },
    };
  }

  ensureContext() {
    if (this.context) {
      return this.context;
    }
    const AudioContextClass = window.AudioContext || window.webkitAudioContext;
    if (!AudioContextClass) {
      if (!this.warnedNoAudio) {
        console.warn("Web Audio API is unavailable in this browser");
        this.warnedNoAudio = true;
      }
      return null;
    }
    this.context = new AudioContextClass();
    this.masterGain = this.context.createGain();
    this.bgmGainNode = this.context.createGain();
    this.sfxGainNode = this.context.createGain();
    this.masterGain.gain.value = this.userGain;
    this.bgmGainNode.gain.value = this.currentGameGain * this.userBgmGain;
    this.sfxGainNode.gain.value = DEFAULT_PCM_OUTPUT_GAIN * this.userSfxGain;
    this.bgmGainNode.connect(this.masterGain);
    this.sfxGainNode.connect(this.masterGain);
    this.masterGain.connect(this.context.destination);
    return this.context;
  }

  handleEvent(event) {
    this.stats.lastEventType = event.type;
    if (event.type === "reset") {
      this.resetSequence(event.reason);
      return;
    }
    if (event.type === "stream") {
      this.handleStreamEvent(event.action);
      return;
    }
    if (event.type === "volume") {
      this.setMidiVolume(event.left, event.right);
      return;
    }
    if (event.type === "tempo") {
      const eventTime = this.timeForEvent(event);
      this.tempo = clamp(event.microseconds_per_quarter || 500000, 10000, 2000000);
      this.pending.push({ time: eventTime, order: this.nextOrder++, event });
      return;
    }
    if (event.type === "midi") {
      const eventTime = this.timeForEvent(event);
      this.pending.push({ time: eventTime, order: this.nextOrder++, event });
      return;
    }
    if (event.type === "pcm") {
      this.playPcm(event);
      return;
    }
    if (event.type === "pcm_buffer") {
      this.uploadPcmBuffer(event);
      return;
    }
    if (event.type === "pcm_stop") {
      this.stopPcm(event.object, this.context?.currentTime ?? 0);
      return;
    }
    if (event.type === "pcm_dispose") {
      this.disposePcmBuffer(event.object);
      return;
    }
    this.stats.droppedEvents += 1;
  }

  handleStreamEvent(action) {
    if (action === "pause") {
      this.paused = true;
      this.stopAll(this.context?.currentTime ?? 0);
      return;
    }
    if (action === "restart") {
      this.paused = this.externalPaused;
      if (!this.externalPaused) {
        this.resume();
      }
    }
  }

  setMidiVolume(left, right) {
    const context = this.ensureContext();
    if (!context || !this.bgmGainNode) {
      return;
    }
    const normalized = clamp(((left + right) / 2) / 65535, 0, 1);
    this.currentGameGain = 0.05 + normalized * 0.28;
    this.bgmGainNode.gain.setTargetAtTime(
      this.currentGameGain * this.userBgmGain,
      context.currentTime,
      0.03,
    );
  }

  setMasterVolume(left, right) {
    this.setMidiVolume(left, right);
  }

  setUserGain(value) {
    this.userGain = clampFinite(value, 0, 1.5, 1);
    if (this.context && this.masterGain) {
      this.masterGain.gain.setTargetAtTime(
        this.userGain,
        this.context.currentTime,
        0.03,
      );
    }
  }

  setBgmGain(value) {
    this.userBgmGain = clampFinite(value, 0, 1.5, 1);
    if (this.context && this.bgmGainNode) {
      this.bgmGainNode.gain.setTargetAtTime(
        this.currentGameGain * this.userBgmGain,
        this.context.currentTime,
        0.03,
      );
    }
  }

  setSfxGain(value) {
    this.userSfxGain = clampFinite(value, 0, 1.5, 1);
    if (this.context && this.sfxGainNode) {
      this.sfxGainNode.gain.setTargetAtTime(
        DEFAULT_PCM_OUTPUT_GAIN * this.userSfxGain,
        this.context.currentTime,
        0.03,
      );
    }
  }

  resetSequence(reason = null) {
    this.pending.length = 0;
    this.pendingHead = 0;
    this.pendingGeneration += 1;
    this.stopAll(this.context?.currentTime ?? 0);
    if (reason === "debug_state_load" || reason === "portable_recovery_import") {
      this.pcmBuffers.clear();
    }
    this.synth?.reset();
    this.programs.fill(0);
    this.bankMsb.fill(0);
    this.bankLsb.fill(0);
    this.channelVolumes.fill(1);
    this.channelPans.fill(0);
    this.tempo = 500000;
    this.division = 120;
    this.sequenceStartTime = 0;
    this.sequenceStarted = false;
    this.lastTick = 0;
    this.lastSeconds = 0;
    this.streamStartTime = 0;
    this.streamTimelineStarted = false;
    this.lastStreamMs = 0;
    this.paused = this.externalPaused;
    this.stats.resetCount += 1;
  }

  timeForEvent(event) {
    const streamMs = Number(event.stream_time_ms);
    if (Number.isFinite(streamMs) && streamMs >= 0) {
      return this.timeForStreamMs(streamMs);
    }
    return this.timeForTick(event.tick, event.division);
  }

  timeForStreamMs(rawMs) {
    const context = this.ensureContext();
    const streamMs = Math.max(0, Number(rawMs) || 0);
    if (!this.streamTimelineStarted || streamMs + 1 < this.lastStreamMs) {
      this.streamTimelineStarted = true;
      this.streamStartTime = (context?.currentTime ?? 0) + 0.12;
    }
    this.lastStreamMs = streamMs;
    return this.streamStartTime + streamMs / 1000;
  }

  timeForTick(rawTick, rawDivision) {
    const context = this.ensureContext();
    const tick = Number(rawTick) >>> 0;
    const division = Number(rawDivision) >>> 0;
    if (division > 0) {
      this.division = division;
    }
    if (!this.sequenceStarted || tick < this.lastTick) {
      this.sequenceStarted = true;
      this.sequenceStartTime = (context?.currentTime ?? 0) + 0.12;
      this.lastTick = 0;
      this.lastSeconds = 0;
    }
    const deltaTicks = Math.max(0, tick - this.lastTick);
    this.lastSeconds += (deltaTicks * this.tempo) / 1000000 / Math.max(1, this.division);
    this.lastTick = tick;
    return this.sequenceStartTime + this.lastSeconds;
  }

  scheduleDueEvents() {
    const context = this.context;
    if (!context || this.paused) {
      return;
    }
    const limit = context.currentTime + 0.35;
    while (this.pendingHead < this.pending.length && this.pending[this.pendingHead].time <= limit) {
      const item = this.pending[this.pendingHead];
      this.pendingHead += 1;
      this.scheduleEvent(item.event, Math.max(item.time, context.currentTime + 0.005));
    }
    this.compactPendingIfNeeded();
  }

  mergePendingFrom(start) {
    const incomingStart = Math.max(0, Math.min(start, this.pending.length));
    if (incomingStart >= this.pending.length) {
      this.compactPendingIfNeeded();
      return;
    }
    const existing = this.pending.slice(this.pendingHead, incomingStart);
    const incoming = this.pending.slice(incomingStart).sort(comparePendingEvent);
    this.pending = mergeSortedPending(existing, incoming);
    this.pendingHead = 0;
  }

  compactPendingIfNeeded() {
    if (this.pendingHead === 0) {
      return;
    }
    if (this.pendingHead >= this.pending.length) {
      this.pending.length = 0;
      this.pendingHead = 0;
      return;
    }
    if (this.pendingHead >= 512 && this.pendingHead * 2 >= this.pending.length) {
      this.pending = this.pending.slice(this.pendingHead);
      this.pendingHead = 0;
    }
  }

  scheduleEvent(event, time) {
    if (event.type === "tempo") {
      this.stats.scheduledEvents += 1;
      return;
    }
    if (event.type !== "midi") {
      return;
    }
    const statusClass = event.status & 0xf0;
    const channel = event.channel & 0x0f;
    if (statusClass === 0x80 || (statusClass === 0x90 && event.data2 === 0)) {
      if (!this.scheduleSynthMidi(event, time)) {
        this.noteOff(channel, event.data1, time);
      }
    } else if (statusClass === 0x90) {
      if (!this.scheduleSynthMidi(event, time)) {
        this.noteOn(channel, event.data1, event.data2, time);
      }
    } else if (statusClass === 0xb0) {
      this.scheduleSynthMidi(event, time);
      this.controlChange(channel, event.data1, event.data2, time);
    } else if (statusClass === 0xc0) {
      this.scheduleSynthMidi(event, time);
      this.programs[channel] = event.data1 & 0x7f;
    } else if (statusClass === 0xd0 || statusClass === 0xe0 || statusClass === 0xa0) {
      this.scheduleSynthMidi(event, time);
    }
    this.stats.scheduledEvents += 1;
  }

  scheduleSynthMidi(event, time) {
    const synth = this.synth;
    if (!synth || this.soundFontStatus !== "ready") {
      this.loadSoundFont();
      return false;
    }
    const statusClass = event.status & 0xf0;
    const message =
      statusClass === 0xc0 || statusClass === 0xd0
        ? [event.status, event.data1 & 0x7f]
        : [event.status, event.data1 & 0x7f, event.data2 & 0x7f];
    synth.sendMessage(message, 0, { time });
    if (statusClass === 0x90 && event.data2 > 0) {
      this.stats.soundFontNotes += 1;
    }
    return true;
  }

  uploadPcmBuffer(event) {
    const context = this.ensureContext();
    if (!context || !this.sfxGainNode || !Array.isArray(event.data) || event.data.length === 0) {
      return;
    }
    const channels = clamp(Number(event.channels) || 1, 1, 2);
    const sourceChannels = Math.max(1, Number(event.channels) || 1);
    const bits = Number(event.bits_per_sample) || 8;
    const bytesPerSample = bits === 16 ? 2 : 1;
    const blockAlign = Math.max(1, sourceChannels * bytesPerSample);
    const frameCount = Math.floor(event.data.length / blockAlign);
    if (frameCount <= 0) {
      this.stats.droppedEvents += 1;
      return;
    }

    const bytes = Uint8Array.from(event.data);
    const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    const audioBuffer = context.createBuffer(channels, frameCount, Math.max(1, event.sample_rate || 22050));
    for (let channel = 0; channel < channels; channel += 1) {
      const output = audioBuffer.getChannelData(channel);
      const sourceChannel = Math.min(channel, sourceChannels - 1);
      for (let frame = 0; frame < frameCount; frame += 1) {
        const offset = frame * blockAlign + sourceChannel * bytesPerSample;
        output[frame] = bits === 16 ? view.getInt16(offset, true) / 32768 : (bytes[offset] - 128) / 128;
      }
    }

    const object = Number(event.object) >>> 0;
    if (object === 0) {
      this.stats.droppedEvents += 1;
      return;
    }
    this.pcmBuffers.set(object, {
      revision: Number(event.revision) >>> 0,
      audioBuffer,
      blockAlign,
      sampleRate: audioBuffer.sampleRate,
      byteLength: bytes.byteLength,
    });
    this.stats.pcmBufferEvents += 1;
  }

  playPcm(event) {
    const context = this.ensureContext();
    if (!context || !this.sfxGainNode) {
      return;
    }
    const object = Number(event.object) >>> 0;
    const cached = this.pcmBuffers.get(object);
    if (!cached || cached.revision !== (Number(event.revision) >>> 0)) {
      this.stats.droppedEvents += 1;
      return;
    }

    const source = context.createBufferSource();
    source.buffer = cached.audioBuffer;
    source.loop = Boolean(event.looped);
    const gain = context.createGain();
    gain.gain.value = directSoundVolumeToGain(event.volume);
    source.connect(gain);
    const panValue = clamp((Number(event.pan) || 0) / 10000, -1, 1);
    if (context.createStereoPanner) {
      const pan = context.createStereoPanner();
      pan.pan.value = panValue;
      gain.connect(pan);
      pan.connect(this.sfxGainNode);
    } else {
      gain.connect(this.sfxGainNode);
    }
    if (object !== 0) {
      this.stopPcm(object, context.currentTime);
    }
    const entry = { source, gain };
    if (object !== 0) {
      this.activePcmSources.set(object, entry);
      source.addEventListener(
        "ended",
        () => {
          if (this.activePcmSources.get(object) === entry) {
            this.activePcmSources.delete(object);
          }
        },
        { once: true },
      );
    }
    const cursorFrames = Math.floor(Math.max(0, Number(event.cursor) || 0) / cached.blockAlign);
    const maxOffset = Math.max(0, cached.audioBuffer.duration - 1 / cached.sampleRate);
    const startOffset = Math.min(maxOffset, cursorFrames / cached.sampleRate);
    source.start(context.currentTime + 0.005, startOffset);
    this.stats.pcmEvents += 1;
    this.stats.scheduledEvents += 1;
  }

  disposePcmBuffer(object) {
    const id = Number(object) >>> 0;
    this.stopPcm(id, this.context?.currentTime ?? 0);
    this.pcmBuffers.delete(id);
    this.stats.pcmDisposeEvents += 1;
  }

  stopPcm(object, time) {
    const id = Number(object) >>> 0;
    const stopAt = Math.max(0, time);
    if (id === 0) {
      for (const key of [...this.activePcmSources.keys()]) {
        this.stopPcm(key, stopAt);
      }
      return;
    }
    const entry = this.activePcmSources.get(id);
    if (!entry) {
      return;
    }
    this.activePcmSources.delete(id);
    try {
      entry.gain?.gain?.cancelScheduledValues(stopAt);
      entry.gain?.gain?.setTargetAtTime(0.0001, stopAt, 0.01);
    } catch {
      // Some browsers reject automation after the node is already stopped.
    }
    try {
      entry.source.stop(stopAt + 0.03);
    } catch {
      // Already stopped sources can throw in some browsers.
    }
    this.stats.pcmStopEvents += 1;
  }

  noteOn(channel, note, velocity, time) {
    const context = this.ensureContext();
    if (!context || !this.bgmGainNode) {
      return;
    }
    this.noteOff(channel, note, time);
    this.playOscillatorNote(channel, note, velocity, time);
  }

  playOscillatorNote(channel, note, velocity, time) {
    const context = this.context;
    if (!context) {
      return;
    }
    const oscillator = context.createOscillator();
    const gain = context.createGain();
    oscillator.type = waveformForProgram(this.programs[channel]);
    oscillator.frequency.setValueAtTime(noteToFrequency(note), time);
    const level = Math.pow(clamp(velocity / 127, 0, 1), 1.5) * this.channelVolumes[channel] * 0.18;
    gain.gain.setValueAtTime(0.0001, Math.max(0, time - 0.001));
    gain.gain.exponentialRampToValueAtTime(Math.max(0.0001, level), time + 0.012);
    oscillator.connect(gain);
    gain.connect(this.bgmGainNode);
    oscillator.start(time);
    this.activeNotes.set(noteKey(channel, note), {
      voices: [{ source: oscillator, gain, releaseSeconds: 0.24 }],
    });
    this.stats.oscillatorNotes += 1;
  }

  noteOff(channel, note, time) {
    const key = noteKey(channel, note);
    const active = this.activeNotes.get(key);
    if (!active) {
      return;
    }
    const releaseAt = Math.max(0, time);
    for (const voice of active.voices) {
      const releaseSeconds = clamp(voice.releaseSeconds || 0.08, 0.02, 6);
      voice.gain.gain.cancelScheduledValues(releaseAt);
      voice.gain.gain.setTargetAtTime(0.0001, releaseAt, Math.max(0.01, releaseSeconds / 3));
      try {
        voice.source.stop(releaseAt + releaseSeconds + 0.05);
      } catch {
        // Already stopped sources can throw in some browsers.
      }
    }
    this.activeNotes.delete(key);
  }

  removeEndedVoice(key, voice) {
    const active = this.activeNotes.get(key);
    if (!active) {
      return;
    }
    const index = active.voices.indexOf(voice);
    if (index >= 0) {
      active.voices.splice(index, 1);
    }
    if (active.voices.length === 0) {
      this.activeNotes.delete(key);
    }
  }

  controlChange(channel, controller, value, time) {
    if (controller === 0) {
      this.bankMsb[channel] = value & 0x7f;
      return;
    }
    if (controller === 32) {
      this.bankLsb[channel] = value & 0x7f;
      return;
    }
    if (controller === 7) {
      this.channelVolumes[channel] = clamp(value / 100, 0, 1.27);
      return;
    }
    if (controller === 10) {
      this.channelPans[channel] = clamp((value - 64) / 63, -1, 1);
      return;
    }
    if (controller === 120 || controller === 123) {
      for (const key of [...this.activeNotes.keys()]) {
        if (key.startsWith(`${channel}:`)) {
          const note = Number(key.slice(key.indexOf(":") + 1));
          this.noteOff(channel, note, time);
        }
      }
    }
  }

  stopAll(time) {
    this.synth?.stopAll(true);
    this.stopPcm(0, time);
    const stopAt = Math.max(0, time);
    for (const key of [...this.activeNotes.keys()]) {
      const [channel, note] = key.split(":").map(Number);
      this.noteOff(channel, note, stopAt);
    }
  }
}

function assertValidResourceBuffer(buffer, label, source) {
  if (label !== "soundfont") {
    return;
  }
  const bytes = new Uint8Array(buffer);
  const riff = ascii(bytes, 0, 4);
  const type = ascii(bytes, 8, 4);
  if (bytes.byteLength < 12 || !["RIFF", "RIFS"].includes(riff) || type !== "sfbk") {
    throw new Error(`invalid ${source} soundfont: expected RIFF/RIFS sfbk header, got ${describeSoundFontHeader(bytes)}`);
  }
}

function describeSoundFontHeader(bytes) {
  if (!bytes.byteLength) {
    return "empty response";
  }
  const preview = ascii(bytes, 0, Math.min(12, bytes.byteLength));
  const hex = [...bytes.slice(0, Math.min(12, bytes.byteLength))]
    .map((byte) => byte.toString(16).padStart(2, "0"))
    .join(" ");
  return `"${preview}" (${hex})`;
}

function ascii(bytes, offset, length) {
  let out = "";
  for (let index = 0; index < length && offset + index < bytes.byteLength; index += 1) {
    const byte = bytes[offset + index];
    out += byte >= 0x20 && byte <= 0x7e ? String.fromCharCode(byte) : ".";
  }
  return out;
}

function copyArrayBuffer(value) {
  if (value instanceof ArrayBuffer) {
    return value.slice(0);
  }
  if (ArrayBuffer.isView(value)) {
    return value.buffer.slice(value.byteOffset, value.byteOffset + value.byteLength);
  }
  return null;
}

function noteKey(channel, note) {
  return `${channel}:${note}`;
}

function comparePendingEvent(a, b) {
  return a.time - b.time || a.order - b.order;
}

function mergeSortedPending(left, right) {
  if (left.length === 0) {
    return right;
  }
  if (right.length === 0) {
    return left;
  }
  const merged = [];
  let leftIndex = 0;
  let rightIndex = 0;
  while (leftIndex < left.length && rightIndex < right.length) {
    if (comparePendingEvent(left[leftIndex], right[rightIndex]) <= 0) {
      merged.push(left[leftIndex]);
      leftIndex += 1;
    } else {
      merged.push(right[rightIndex]);
      rightIndex += 1;
    }
  }
  while (leftIndex < left.length) {
    merged.push(left[leftIndex]);
    leftIndex += 1;
  }
  while (rightIndex < right.length) {
    merged.push(right[rightIndex]);
    rightIndex += 1;
  }
  return merged;
}

function noteToFrequency(note) {
  return 440 * 2 ** ((note - 69) / 12);
}

function waveformForProgram(program) {
  if (program >= 16 && program <= 23) {
    return "triangle";
  }
  if (program >= 24 && program <= 39) {
    return "sawtooth";
  }
  if (program >= 40 && program <= 55) {
    return "sawtooth";
  }
  if (program >= 56 && program <= 63) {
    return "square";
  }
  if (program >= 80 && program <= 95) {
    return "square";
  }
  return "sine";
}

function clamp(value, min, max) {
  return Math.max(min, Math.min(max, value));
}

function clampFinite(value, min, max, fallback) {
  const number = Number(value);
  return Number.isFinite(number) ? clamp(number, min, max) : fallback;
}

function directSoundVolumeToGain(volume) {
  const clamped = clamp(Number(volume) || 0, -10000, 0);
  return 10 ** (clamped / 2000);
}
