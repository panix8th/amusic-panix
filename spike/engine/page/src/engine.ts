// Tempo Phase 0 engine page. Plain TypeScript, no framework.
//
// Runs inside a hidden WebView2 and talks to the Rust host through
// window.chrome.webview. It plays audio with MusicKit JS v3 and nothing else.
//
// Hard rules honoured here:
// * No decryption, recording or export of audio. The only audio-derived data
//   that leaves this page is aggregate level/FFT magnitudes from an
//   AnalyserNode, and only when the host asks for it.
// * The MSE hook below only counts byteLength of appended (still encrypted)
//   segments and reads the declared MIME type, so the quality chip can show a
//   verified codec. It never touches the bytes.
// * Key-system policy only chooses between DRM systems the runtime offers.

declare const MusicKit: any;

interface Bridge {
  postMessage(message: unknown): void;
  addEventListener(type: "message", listener: (e: MessageEvent) => void): void;
}

const bridge: Bridge | undefined = (window as any).chrome?.webview;
const T0 = performance.now();
const now = () => Math.round(performance.now() - T0);

function emit(name: string, data: unknown = {}): void {
  const msg = { type: "event", name, data, t: now() };
  if (bridge) bridge.postMessage(msg);
  else console.log("[engine]", msg);
}

function reply(id: number, ok: boolean, data?: unknown, error?: unknown): void {
  bridge?.postMessage({ type: "reply", id, ok, data: data ?? null, error: error ?? null, t: now() });
}

function errInfo(e: unknown): Record<string, unknown> {
  if (e && typeof e === "object") {
    const o = e as any;
    return {
      name: String(o.name ?? "Error"),
      message: String(o.message ?? o.description ?? e),
      code: o.errorCode ?? o.code ?? null,
    };
  }
  return { name: "Error", message: String(e), code: null };
}

const $ = (id: string) => document.getElementById(id) as HTMLElement;
function setStatus(text: string): void {
  $("status").textContent = text;
}

// ---------------------------------------------------------------------------
// EME hooks: record which key system MusicKit asks for and gets.
// ---------------------------------------------------------------------------

type KeySystemPolicy = "auto" | "widevine" | "playready";
let keySystemPolicy: KeySystemPolicy = "auto";
let activeKeySystem: string | null = null;
const emeLog: Record<string, unknown>[] = [];
const keySystemOfKeys = new WeakMap<MediaKeys, string>();
const originalRequestAccess = navigator.requestMediaKeySystemAccess?.bind(navigator);

function emeEvent(entry: Record<string, unknown>): void {
  entry.t = now();
  emeLog.push(entry);
  if (emeLog.length > 200) emeLog.shift();
  emit("eme", entry);
}

function summarizeConfigs(configs: MediaKeySystemConfiguration[]): unknown {
  return configs.map((c) => ({
    initDataTypes: c.initDataTypes,
    audio: (c.audioCapabilities ?? []).map((a) => `${a.contentType}|${a.robustness ?? ""}`),
    video: (c.videoCapabilities ?? []).length,
    persistentState: c.persistentState,
    distinctiveIdentifier: c.distinctiveIdentifier,
  }));
}

function policyAllows(keySystem: string): boolean {
  if (keySystemPolicy === "widevine") return keySystem.startsWith("com.widevine");
  if (keySystemPolicy === "playready") return keySystem.startsWith("com.microsoft.playready");
  return true;
}

if (originalRequestAccess) {
  navigator.requestMediaKeySystemAccess = async (keySystem: string, configs: MediaKeySystemConfiguration[]) => {
    if (!policyAllows(keySystem)) {
      emeEvent({ call: "request", keySystem, ok: false, reason: `policy:${keySystemPolicy}` });
      throw new DOMException(`key system ${keySystem} disabled by Tempo policy`, "NotSupportedError");
    }
    try {
      const access = await originalRequestAccess(keySystem, configs);
      const cfg = access.getConfiguration();
      emeEvent({
        call: "request",
        keySystem,
        ok: true,
        granted: access.keySystem,
        configs: summarizeConfigs(configs),
        audio: (cfg.audioCapabilities ?? []).map((a) => `${a.contentType}|${a.robustness ?? ""}`),
      });
      return access;
    } catch (e) {
      emeEvent({ call: "request", keySystem, ok: false, error: errInfo(e), configs: summarizeConfigs(configs) });
      throw e;
    }
  };
}

if (typeof MediaKeySystemAccess !== "undefined") {
  const originalCreate = MediaKeySystemAccess.prototype.createMediaKeys;
  MediaKeySystemAccess.prototype.createMediaKeys = async function (this: MediaKeySystemAccess) {
    const keys = await originalCreate.call(this);
    keySystemOfKeys.set(keys, this.keySystem);
    emeEvent({ call: "createMediaKeys", keySystem: this.keySystem });
    return keys;
  };
  const originalSetKeys = HTMLMediaElement.prototype.setMediaKeys;
  HTMLMediaElement.prototype.setMediaKeys = function (this: HTMLMediaElement, keys: MediaKeys | null) {
    const ks = keys ? keySystemOfKeys.get(keys) ?? "unknown" : null;
    if (ks) activeKeySystem = ks;
    emeEvent({ call: "setMediaKeys", keySystem: ks });
    return originalSetKeys.call(this, keys);
  };
  const originalGenerate = MediaKeySession.prototype.generateRequest;
  MediaKeySession.prototype.generateRequest = function (this: MediaKeySession, initDataType: string, initData: BufferSource) {
    emeEvent({ call: "generateRequest", initDataType, keySystem: activeKeySystem });
    return originalGenerate.call(this, initDataType, initData);
  };
}

// ---------------------------------------------------------------------------
// MSE hook: verified codec (declared MIME type) and appended byte counts.
// ---------------------------------------------------------------------------

interface SourceBufferStats {
  mime: string;
  appends: number;
  bytes: number;
  buffer: SourceBuffer;
}
const sourceBuffers: SourceBufferStats[] = [];

if (typeof MediaSource !== "undefined") {
  const originalAdd = MediaSource.prototype.addSourceBuffer;
  MediaSource.prototype.addSourceBuffer = function (this: MediaSource, mime: string) {
    const sb = originalAdd.call(this, mime);
    sourceBuffers.push({ mime, appends: 0, bytes: 0, buffer: sb });
    if (sourceBuffers.length > 16) sourceBuffers.shift();
    emit("mse", { event: "addSourceBuffer", mime });
    return sb;
  };
  const originalAppend = SourceBuffer.prototype.appendBuffer;
  SourceBuffer.prototype.appendBuffer = function (this: SourceBuffer, data: BufferSource) {
    const stats = sourceBuffers.find((s) => s.buffer === this);
    if (stats) {
      stats.appends += 1;
      stats.bytes += (data as ArrayBuffer | ArrayBufferView).byteLength ?? 0;
    }
    return originalAppend.call(this, data);
  };
}

function bufferedSeconds(sb: SourceBuffer): number {
  try {
    let total = 0;
    for (let i = 0; i < sb.buffered.length; i++) total += sb.buffered.end(i) - sb.buffered.start(i);
    return total;
  } catch {
    return 0;
  }
}

function mseStats(): unknown {
  return sourceBuffers.map((s) => {
    const seconds = bufferedSeconds(s.buffer);
    return {
      mime: s.mime,
      appends: s.appends,
      bytes: s.bytes,
      bufferedSeconds: Math.round(seconds * 10) / 10,
      // Only meaningful while the buffer holds what was appended (no eviction yet).
      approxKbps: seconds > 5 ? Math.round((s.bytes * 8) / seconds / 1000) : null,
    };
  });
}

// ---------------------------------------------------------------------------
// Media element capture (MusicKit creates its own <audio>).
// ---------------------------------------------------------------------------

const mediaElements: HTMLMediaElement[] = [];
let lastMedia: HTMLMediaElement | null = null;

function track(el: HTMLMediaElement): void {
  if (mediaElements.includes(el)) {
    lastMedia = el;
    return;
  }
  mediaElements.push(el);
  lastMedia = el;
  emit("media", { event: "element", tag: el.tagName.toLowerCase(), id: el.id || null, count: mediaElements.length });
  for (const type of ["playing", "pause", "waiting", "stalled", "ended", "error", "emptied"]) {
    el.addEventListener(type, () => {
      const err = el.error ? { code: el.error.code, message: el.error.message } : null;
      emit("media", { event: type, error: err, time: Math.round(el.currentTime) });
    });
  }
  if (webAudio && webAudio.autoAttach) routeElement(el);
}

const originalPlay = HTMLMediaElement.prototype.play;
HTMLMediaElement.prototype.play = function (this: HTMLMediaElement) {
  track(this);
  return originalPlay.call(this);
};

new MutationObserver((records) => {
  for (const r of records) {
    r.addedNodes.forEach((n) => {
      if (n instanceof HTMLMediaElement) track(n);
    });
  }
}).observe(document.documentElement, { childList: true, subtree: true });

// ---------------------------------------------------------------------------
// navigator.mediaSession: record what MusicKit publishes (SMTC duplicate test).
// ---------------------------------------------------------------------------

const mediaSessionHandlers = new Set<string>();
if ("mediaSession" in navigator) {
  const ms = navigator.mediaSession;
  const originalSetHandler = ms.setActionHandler.bind(ms);
  ms.setActionHandler = (action: MediaSessionAction, handler: MediaSessionActionHandler | null) => {
    if (handler) {
      mediaSessionHandlers.add(action);
      const wrapped: MediaSessionActionHandler = (details) => {
        emit("mediaSessionAction", { action });
        handler(details);
      };
      return originalSetHandler(action, wrapped);
    }
    mediaSessionHandlers.delete(action);
    return originalSetHandler(action, null);
  };
}

// ---------------------------------------------------------------------------
// MusicKit
// ---------------------------------------------------------------------------

let music: any = null;
let stateNames: Record<number, string> = {};
let lastTimeEmit = 0;

function loadMusicKit(timeoutMs: number): Promise<void> {
  return new Promise((resolve, reject) => {
    if ((window as any).MusicKit?.configure) {
      resolve();
      return;
    }
    const timer = setTimeout(() => reject(new Error("timed out waiting for musickitloaded")), timeoutMs);
    document.addEventListener(
      "musickitloaded",
      () => {
        clearTimeout(timer);
        resolve();
      },
      { once: true },
    );
    const s = document.createElement("script");
    // No data-web-components attribute: we do not want MusicKit's UI components.
    s.src = "https://js-cdn.music.apple.com/musickit/v3/musickit.js";
    s.async = true;
    s.onerror = () => {
      clearTimeout(timer);
      reject(new Error("failed to load musickit.js"));
    };
    document.head.appendChild(s);
  });
}

function nowPlaying(): Record<string, unknown> | null {
  const item = music?.nowPlayingItem;
  if (!item) return null;
  const a = item.attributes ?? {};
  return {
    id: item.id ?? null,
    type: item.type ?? null,
    title: a.name ?? item.title ?? null,
    artist: a.artistName ?? item.artistName ?? null,
    album: a.albumName ?? item.albumName ?? null,
    durationMs: a.durationInMillis ?? null,
    audioTraits: a.audioTraits ?? null,
    isPreview: item.isPreview ?? null,
  };
}

function attachMusicKitEvents(): void {
  const ev = MusicKit.Events ?? {};
  const on = (name: string | undefined, fn: (e: any) => void) => {
    if (name) music.addEventListener(name, fn);
  };
  on(ev.playbackStateDidChange ?? "playbackStateDidChange", (e: any) => {
    const state = e?.state ?? music.playbackState;
    emit("state", { state, name: stateNames[state] ?? String(state) });
  });
  on(ev.nowPlayingItemDidChange ?? "nowPlayingItemDidChange", () => {
    const np = nowPlaying();
    $("now").textContent = np ? `${np.title} · ${np.artist}` : "";
    emit("nowPlaying", np ?? {});
  });
  on(ev.playbackTimeDidChange ?? "playbackTimeDidChange", () => {
    const t = performance.now();
    if (t - lastTimeEmit < 1000) return;
    lastTimeEmit = t;
    emit("time", { t: Math.round(music.currentPlaybackTime ?? 0), d: Math.round(music.currentPlaybackDuration ?? 0) });
  });
  on(ev.mediaPlaybackError ?? "mediaPlaybackError", (e: any) => emit("error", { where: "mediaPlaybackError", ...errInfo(e) }));
  on(ev.playbackBitrateDidChange ?? "playbackBitrateDidChange", () => emit("bitrate", { bitrate: music.bitrate }));
  on(ev.authorizationStatusDidChange ?? "authorizationStatusDidChange", () =>
    emit("authStatus", { isAuthorized: !!music.isAuthorized }),
  );
}

function engineStatus(): Record<string, unknown> {
  const el = lastMedia;
  const perfMem = (performance as any).memory;
  return {
    state: music?.playbackState ?? null,
    stateName: music ? stateNames[music.playbackState] ?? String(music.playbackState) : null,
    time: music ? Math.round((music.currentPlaybackTime ?? 0) * 10) / 10 : null,
    duration: music ? Math.round(music.currentPlaybackDuration ?? 0) : null,
    nowPlaying: nowPlaying(),
    queueLength: music?.queue?.length ?? null,
    queuePosition: music?.queue?.position ?? null,
    volume: music?.volume ?? null,
    bitrate: music?.bitrate ?? null,
    isAuthorized: music ? !!music.isAuthorized : null,
    storefrontId: music?.storefrontId ?? null,
    activeKeySystem,
    mediaElements: mediaElements.length,
    media: el
      ? {
          paused: el.paused,
          readyState: el.readyState,
          currentTime: Math.round(el.currentTime * 10) / 10,
          muted: el.muted,
          volume: el.volume,
          sinkId: (el as any).sinkId ?? null,
          srcKind: el.src ? el.src.split(":")[0] : el.srcObject ? "srcObject" : "none",
        }
      : null,
    mse: mseStats(),
    audioContext: webAudio ? { state: webAudio.ctx.state, sampleRate: webAudio.ctx.sampleRate } : null,
    jsHeapMb: perfMem ? Math.round((perfMem.usedJSHeapSize / 1048576) * 10) / 10 : null,
    visibility: document.visibilityState,
  };
}

async function init(args: any): Promise<unknown> {
  if (args.keySystemPolicy) keySystemPolicy = args.keySystemPolicy;
  setStatus("Loading MusicKit…");
  const started = performance.now();
  await loadMusicKit(args.timeoutMs ?? 30000);
  emit("musickit", { phase: "loaded", ms: Math.round(performance.now() - started), version: MusicKit.version ?? null });
  const config: Record<string, unknown> = {
    developerToken: args.developerToken,
    app: { name: args.appName ?? "Tempo", build: args.appBuild ?? "0.0.0-phase0" },
  };
  if (MusicKit.PlaybackBitrate?.HIGH !== undefined) config.bitrate = MusicKit.PlaybackBitrate.HIGH;
  music = await MusicKit.configure(config);
  if (!music) music = MusicKit.getInstance();
  stateNames = {};
  for (const [k, v] of Object.entries(MusicKit.PlaybackStates ?? {})) {
    if (typeof v === "number") stateNames[v] = k;
  }
  // Ask for the high bitrate explicitly if the property exists; the host
  // reports what MusicKit says it uses, never an assumed value.
  try {
    if (MusicKit.PlaybackBitrate?.HIGH !== undefined && music.bitrate !== MusicKit.PlaybackBitrate.HIGH) {
      music.bitrate = MusicKit.PlaybackBitrate.HIGH;
    }
  } catch (e) {
    emit("log", { level: "warn", msg: `setting bitrate failed: ${errInfo(e).message}` });
  }
  attachMusicKitEvents();
  setStatus(music.isAuthorized ? "Ready (signed in)" : "Ready (not signed in)");
  return {
    version: MusicKit.version ?? null,
    isAuthorized: !!music.isAuthorized,
    musicUserToken: music.isAuthorized ? music.musicUserToken ?? null : null,
    storefrontId: music.storefrontId ?? null,
    storefrontCountryCode: music.storefrontCountryCode ?? null,
    bitrate: music.bitrate ?? null,
    playbackBitrates: MusicKit.PlaybackBitrate ?? null,
    previewOnly: music.previewOnly ?? null,
    configureMs: Math.round(performance.now() - started),
    features: {
      setQueue: typeof music.setQueue === "function",
      seekToTime: typeof music.seekToTime === "function",
      skipToNextItem: typeof music.skipToNextItem === "function",
      shuffleMode: "shuffleMode" in music,
      repeatMode: "repeatMode" in music,
      volume: "volume" in music,
      autoplayEnabled: "autoplayEnabled" in music,
    },
  };
}

async function authorize(): Promise<void> {
  emit("signin", { phase: "authorize-called" });
  try {
    const token = await music.authorize();
    setStatus(token ? "Signed in" : "Sign-in returned no token");
    emit("authorized", { token: token ?? null, storefrontId: music.storefrontId ?? null });
    $("signin").hidden = true;
  } catch (e) {
    setStatus(`Sign-in failed: ${errInfo(e).message}`);
    emit("authError", errInfo(e));
  }
}

function queueDescriptor(args: any): Record<string, unknown> {
  const d: Record<string, unknown> = { startPlaying: args.startPlaying ?? true };
  switch (args.kind) {
    case "song":
    case "album":
    case "playlist":
    case "station":
      d[args.kind] = args.id;
      break;
    case "songs":
      d.songs = args.ids;
      break;
    case "url":
      d.url = args.url;
      break;
    default:
      throw new Error(`unknown queue kind ${args.kind}`);
  }
  return d;
}

// ---------------------------------------------------------------------------
// Web Audio: 10-band EQ + preamp + analyser (only when the host asks).
// ---------------------------------------------------------------------------

const EQ_BANDS = [31, 62, 125, 250, 500, 1000, 2000, 4000, 8000, 16000];

interface WebAudioGraph {
  ctx: AudioContext;
  preamp: GainNode;
  bands: BiquadFilterNode[];
  analyser: AnalyserNode;
  routed: Set<HTMLMediaElement>;
  autoAttach: boolean;
}
let webAudio: WebAudioGraph | null = null;
let fftTimer: number | null = null;

function buildGraph(): WebAudioGraph {
  const ctx = new AudioContext({ latencyHint: "playback" });
  const preamp = ctx.createGain();
  const bands = EQ_BANDS.map((f) => {
    const b = ctx.createBiquadFilter();
    b.type = "peaking";
    b.frequency.value = f;
    b.Q.value = 1.0;
    b.gain.value = 0;
    return b;
  });
  const analyser = ctx.createAnalyser();
  analyser.fftSize = 2048;
  analyser.smoothingTimeConstant = 0.6;
  let node: AudioNode = preamp;
  for (const b of bands) {
    node.connect(b);
    node = b;
  }
  node.connect(analyser);
  analyser.connect(ctx.destination);
  return { ctx, preamp, bands, analyser, routed: new Set(), autoAttach: true };
}

function routeElement(el: HTMLMediaElement): boolean {
  if (!webAudio || webAudio.routed.has(el)) return false;
  const src = webAudio.ctx.createMediaElementSource(el);
  src.connect(webAudio.preamp);
  webAudio.routed.add(el);
  emit("webaudio", { event: "routed", elements: webAudio.routed.size });
  return true;
}

async function resumeContext(ctx: AudioContext, ms: number): Promise<string> {
  await Promise.race([ctx.resume().catch(() => undefined), new Promise((r) => setTimeout(r, ms))]);
  return ctx.state;
}

function analyserStats(analyser: AnalyserNode, ms: number): Promise<unknown> {
  return new Promise((resolve) => {
    const buf = new Float32Array(analyser.fftSize);
    // Share of spectral power above 2 kHz: objective evidence that a filter
    // in front of the analyser really changes the signal (EQ A/B test).
    const freq = new Float32Array(analyser.frequencyBinCount);
    const hfFrom = Math.ceil(2000 / (analyser.context.sampleRate / analyser.fftSize));
    let hfSum = 0;
    let hfSamples = 0;
    let samples = 0;
    let nonZero = 0;
    let maxAbs = 0;
    let rmsSum = 0;
    let maxRms = 0;
    const timer = setInterval(() => {
      analyser.getFloatTimeDomainData(buf);
      let sq = 0;
      let peak = 0;
      for (let i = 0; i < buf.length; i++) {
        const v = Math.abs(buf[i]);
        sq += v * v;
        if (v > peak) peak = v;
      }
      const rms = Math.sqrt(sq / buf.length);
      samples += 1;
      if (peak > 1e-4) nonZero += 1;
      if (peak > maxAbs) maxAbs = peak;
      if (rms > maxRms) maxRms = rms;
      rmsSum += rms;
      analyser.getFloatFrequencyData(freq);
      let total = 0;
      let hf = 0;
      for (let i = 1; i < freq.length; i++) {
        const p = Math.pow(10, freq[i] / 10);
        total += p;
        if (i >= hfFrom) hf += p;
      }
      if (total > 0 && Number.isFinite(total)) {
        hfSum += hf / total;
        hfSamples += 1;
      }
    }, 50);
    setTimeout(() => {
      clearInterval(timer);
      resolve({
        samples,
        nonZeroFraction: samples ? Math.round((nonZero / samples) * 1000) / 1000 : 0,
        maxAbs: Math.round(maxAbs * 10000) / 10000,
        maxRms: Math.round(maxRms * 10000) / 10000,
        meanRms: samples ? Math.round((rmsSum / samples) * 10000) / 10000 : 0,
        hfShare: hfSamples ? Math.round((hfSum / hfSamples) * 10000) / 10000 : null,
      });
    }, ms);
  });
}

/** Positive control: a generated, unencrypted tone through the same kind of graph (inaudible: gain 0). */
async function clearToneTest(): Promise<unknown> {
  const rate = 44100;
  const seconds = 3;
  const n = rate * seconds;
  const wav = new DataView(new ArrayBuffer(44 + n * 2));
  const str = (o: number, s: string) => [...s].forEach((c, i) => wav.setUint8(o + i, c.charCodeAt(0)));
  str(0, "RIFF");
  wav.setUint32(4, 36 + n * 2, true);
  str(8, "WAVEfmt ");
  wav.setUint32(16, 16, true);
  wav.setUint16(20, 1, true);
  wav.setUint16(22, 1, true);
  wav.setUint32(24, rate, true);
  wav.setUint32(28, rate * 2, true);
  wav.setUint16(32, 2, true);
  wav.setUint16(34, 16, true);
  str(36, "data");
  wav.setUint32(40, n * 2, true);
  for (let i = 0; i < n; i++) wav.setInt16(44 + i * 2, Math.round(Math.sin((2 * Math.PI * 1000 * i) / rate) * 12000), true);
  const url = URL.createObjectURL(new Blob([wav.buffer], { type: "audio/wav" }));
  const el = new Audio(url);
  const ctx = new AudioContext();
  const src = ctx.createMediaElementSource(el);
  const analyser = ctx.createAnalyser();
  const mute = ctx.createGain();
  mute.gain.value = 0;
  src.connect(analyser);
  analyser.connect(mute);
  mute.connect(ctx.destination);
  const ctxState = await resumeContext(ctx, 2000);
  let playError: unknown = null;
  try {
    await originalPlay.call(el);
  } catch (e) {
    playError = errInfo(e);
  }
  const stats = await analyserStats(analyser, 1500);
  el.pause();
  URL.revokeObjectURL(url);
  await ctx.close();
  return { contextState: ctxState, playError, stats };
}

function startFftStream(bins: number, fps: number, seconds: number): void {
  if (!webAudio) throw new Error("web audio graph not attached");
  const analyser = webAudio.analyser;
  analyser.fftSize = Math.max(32, Math.min(32768, bins * 2));
  const data = new Uint8Array(analyser.frequencyBinCount);
  const until = performance.now() + seconds * 1000;
  if (fftTimer !== null) clearInterval(fftTimer);
  let frames = 0;
  fftTimer = window.setInterval(() => {
    analyser.getByteFrequencyData(data);
    frames += 1;
    emit("fft", { seq: frames, bins: Array.from(data) });
    if (performance.now() >= until && fftTimer !== null) {
      clearInterval(fftTimer);
      fftTimer = null;
      emit("fftDone", { frames });
    }
  }, Math.max(5, Math.round(1000 / fps)));
}

// ---------------------------------------------------------------------------
// EME capability probe (independent of MusicKit).
// ---------------------------------------------------------------------------

const KEY_SYSTEMS = [
  "com.widevine.alpha",
  "com.microsoft.playready.recommendation",
  "com.microsoft.playready.recommendation.3000",
  "com.microsoft.playready",
  "com.apple.fps",
  "com.apple.fps.1_0",
  "org.w3.clearkey",
];
const ROBUSTNESS: Record<string, string[]> = {
  "com.widevine.alpha": ["", "SW_SECURE_CRYPTO", "SW_SECURE_DECODE", "HW_SECURE_CRYPTO", "HW_SECURE_DECODE", "HW_SECURE_ALL"],
  "com.microsoft.playready.recommendation": ["", "150", "2000", "3000"],
  "com.microsoft.playready.recommendation.3000": ["", "3000"],
};
const AUDIO_TYPES = [
  'audio/mp4; codecs="mp4a.40.2"',
  'audio/mp4; codecs="mp4a.40.5"',
  'audio/mp4; codecs="alac"',
  'audio/mp4; codecs="flac"',
  'audio/mp4; codecs="ec-3"',
  'audio/mp4; codecs="ac-3"',
  'audio/mp4; codecs="opus"',
];

async function tryAccess(keySystem: string, contentType: string, robustness: string): Promise<unknown> {
  if (!originalRequestAccess) return { ok: false, error: "EME unavailable" };
  try {
    const access = await originalRequestAccess(keySystem, [
      {
        initDataTypes: ["cenc", "keyids", "sinf", "skd"],
        audioCapabilities: [{ contentType, robustness }],
        distinctiveIdentifier: "optional",
        persistentState: "optional",
        sessionTypes: ["temporary"],
      },
    ]);
    const cfg = access.getConfiguration();
    return {
      ok: true,
      granted: access.keySystem,
      initDataTypes: cfg.initDataTypes,
      distinctiveIdentifier: cfg.distinctiveIdentifier,
      persistentState: cfg.persistentState,
    };
  } catch (e) {
    return { ok: false, error: errInfo(e).name };
  }
}

async function probeEme(): Promise<unknown> {
  const systems: Record<string, unknown> = {};
  for (const ks of KEY_SYSTEMS) {
    const base = await tryAccess(ks, AUDIO_TYPES[0], "");
    const entry: Record<string, unknown> = { aacLc: base };
    if ((base as any).ok) {
      const robust: Record<string, boolean> = {};
      for (const r of ROBUSTNESS[ks] ?? []) robust[r || "(empty)"] = !!((await tryAccess(ks, AUDIO_TYPES[0], r)) as any).ok;
      entry.robustness = robust;
      const codecs: Record<string, boolean> = {};
      for (const t of AUDIO_TYPES) codecs[t] = !!((await tryAccess(ks, t, "")) as any).ok;
      entry.codecs = codecs;
    }
    systems[ks] = entry;
  }
  const mse: Record<string, boolean> = {};
  const canPlay: Record<string, string> = {};
  for (const t of AUDIO_TYPES) {
    mse[t] = typeof MediaSource !== "undefined" && MediaSource.isTypeSupported(t);
    canPlay[t] = document.createElement("audio").canPlayType(t);
  }
  return {
    systems,
    mseTypeSupport: mse,
    canPlayType: canPlay,
    setSinkIdOnElement: "setSinkId" in HTMLMediaElement.prototype,
    setSinkIdOnAudioContext: typeof AudioContext !== "undefined" && "setSinkId" in AudioContext.prototype,
    mediaSession: "mediaSession" in navigator,
    secureContext: window.isSecureContext,
    userAgent: navigator.userAgent,
  };
}

// ---------------------------------------------------------------------------
// Output devices
// ---------------------------------------------------------------------------

async function sinkList(): Promise<unknown> {
  const devices = await navigator.mediaDevices.enumerateDevices();
  return devices
    .filter((d) => d.kind === "audiooutput")
    .map((d) => ({ deviceId: d.deviceId, label: d.label, groupId: d.groupId }));
}

async function sinkSet(deviceId: string, target: string): Promise<unknown> {
  if (target === "context") {
    if (!webAudio) throw new Error("web audio graph not attached");
    await (webAudio.ctx as any).setSinkId(deviceId);
    return { target, sinkId: (webAudio.ctx as any).sinkId ?? null };
  }
  const el = lastMedia;
  if (!el) throw new Error("no media element captured yet");
  await (el as any).setSinkId(deviceId);
  return { target, sinkId: (el as any).sinkId ?? null };
}

// ---------------------------------------------------------------------------
// Resource hosts (what the engine talks to; input for a future CSP).
// ---------------------------------------------------------------------------

function resourceHosts(): unknown {
  const hosts: Record<string, { count: number; initiators: string[] }> = {};
  for (const e of performance.getEntriesByType("resource") as PerformanceResourceTiming[]) {
    let host = "?";
    try {
      host = new URL(e.name).host;
    } catch {
      /* ignore */
    }
    const h = (hosts[host] ??= { count: 0, initiators: [] });
    h.count += 1;
    if (!h.initiators.includes(e.initiatorType)) h.initiators.push(e.initiatorType);
  }
  return hosts;
}

// ---------------------------------------------------------------------------
// Command dispatch
// ---------------------------------------------------------------------------

function requireMusic(): void {
  if (!music) throw new Error("MusicKit not configured; send init first");
}

async function handle(cmd: string, a: any): Promise<unknown> {
  switch (cmd) {
    case "ping":
      return { pong: true, visibility: document.visibilityState };
    case "probeEme":
      return probeEme();
    case "init":
      return init(a);
    case "status":
      return engineStatus();
    case "showSignin": {
      requireMusic();
      const btn = $("signin");
      btn.hidden = false;
      btn.onclick = () => void authorize(); // runs inside the click: user activation for the popup
      btn.focus();
      setStatus("Click the button to sign in");
      return { shown: true };
    }
    case "authorizeNow":
      requireMusic();
      void authorize(); // no user activation: tests popup handling without a click
      return { started: true };
    case "unauthorize":
      requireMusic();
      await music.unauthorize();
      return { isAuthorized: !!music.isAuthorized };
    case "setQueue": {
      requireMusic();
      const t = performance.now();
      await music.setQueue(queueDescriptor(a));
      return { ms: Math.round(performance.now() - t), queueLength: music.queue?.length ?? null };
    }
    case "play":
      requireMusic();
      await music.play();
      return engineStatus();
    case "pause":
      requireMusic();
      await music.pause();
      return engineStatus();
    case "stop":
      requireMusic();
      await music.stop();
      return engineStatus();
    case "next":
      requireMusic();
      await music.skipToNextItem();
      return engineStatus();
    case "prev":
      requireMusic();
      await music.skipToPreviousItem();
      return engineStatus();
    case "seek":
      requireMusic();
      await music.seekToTime(a.seconds);
      return engineStatus();
    case "volume":
      requireMusic();
      music.volume = a.value;
      return { volume: music.volume };
    case "repeat": {
      requireMusic();
      const modes = MusicKit.PlayerRepeatMode ?? {};
      music.repeatMode = typeof a.mode === "string" && a.mode in modes ? modes[a.mode] : a.mode;
      return { repeatMode: music.repeatMode };
    }
    case "mse":
      return mseStats();
    case "eme":
      return { activeKeySystem, policy: keySystemPolicy, log: emeLog };
    case "webaudioAttach": {
      if (!webAudio) webAudio = buildGraph();
      const ctxState = await resumeContext(webAudio.ctx, 3000);
      let routed = 0;
      for (const el of mediaElements) if (routeElement(el)) routed += 1;
      return {
        contextState: ctxState,
        sampleRate: webAudio.ctx.sampleRate,
        baseLatency: webAudio.ctx.baseLatency,
        routedNow: routed,
        routedTotal: webAudio.routed.size,
        mediaElements: mediaElements.length,
      };
    }
    case "eqSet": {
      if (!webAudio) throw new Error("web audio graph not attached");
      const gains: number[] = a.gains ?? [];
      webAudio.bands.forEach((b, i) => {
        b.type = "peaking";
        b.frequency.value = EQ_BANDS[i];
        b.Q.value = 1.0;
        b.gain.value = gains[i] ?? 0;
      });
      webAudio.preamp.gain.value = Math.pow(10, (a.preampDb ?? 0) / 20);
      return { gains: webAudio.bands.map((b) => b.gain.value), preamp: webAudio.preamp.gain.value };
    }
    case "eqTestFilter": {
      if (!webAudio) throw new Error("web audio graph not attached");
      const b = webAudio.bands[0];
      if (a.on) {
        b.type = "lowpass";
        b.frequency.value = a.freq ?? 300;
        b.Q.value = 0.707;
      } else {
        b.type = "peaking";
        b.frequency.value = EQ_BANDS[0];
        b.Q.value = 1.0;
        b.gain.value = 0;
      }
      return { type: b.type, freq: b.frequency.value };
    }
    case "analyserStats":
      if (!webAudio) throw new Error("web audio graph not attached");
      return analyserStats(webAudio.analyser, a.ms ?? 3000);
    case "analyserStream":
      startFftStream(a.bins ?? 64, a.fps ?? 30, a.seconds ?? 5);
      return { started: true };
    case "clearToneTest":
      return clearToneTest();
    case "sinkList":
      return sinkList();
    case "sinkSet":
      return sinkSet(a.deviceId ?? "", a.target ?? "element");
    case "mediaSession":
      return {
        supported: "mediaSession" in navigator,
        playbackState: (navigator as any).mediaSession?.playbackState ?? null,
        title: (navigator as any).mediaSession?.metadata?.title ?? null,
        handlers: [...mediaSessionHandlers],
      };
    case "resources":
      return resourceHosts();
    default:
      throw new Error(`unknown command ${cmd}`);
  }
}

bridge?.addEventListener("message", (e: MessageEvent) => {
  const msg = e.data as { id?: number; cmd?: string };
  if (!msg || typeof msg.cmd !== "string") return;
  const id = msg.id ?? -1;
  handle(msg.cmd, msg).then(
    (data) => reply(id, true, data),
    (err) => reply(id, false, null, errInfo(err)),
  );
});

window.addEventListener("error", (e) => emit("error", { where: "window", message: String(e.message) }));
window.addEventListener("unhandledrejection", (e) => emit("error", { where: "promise", ...errInfo(e.reason) }));
document.addEventListener("visibilitychange", () => emit("visibility", { state: document.visibilityState }));

setStatus("Engine page loaded");
emit("ready", {
  origin: location.origin,
  secureContext: window.isSecureContext,
  userAgent: navigator.userAgent,
  visibility: document.visibilityState,
  query: location.search,
});
