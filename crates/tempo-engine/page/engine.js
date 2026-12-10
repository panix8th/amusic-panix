"use strict";
// Tempo engine page. Plain TypeScript, no framework.
//
// Runs inside a hidden WebView2 and talks to Tempo through
// window.chrome.webview. It plays audio with MusicKit JS v3 and nothing else:
// every Apple Music API call is made by Tempo itself, in Rust.
//
// Hard rules honoured here:
// * No decryption, recording or export of audio.
// * The MSE hook below only counts byteLength of appended (still encrypted)
//   segments and reads the declared MIME type, so Tempo can show a verified
//   codec. It never touches the bytes.
const bridge = window.chrome?.webview;
const T0 = performance.now();
const now = () => Math.round(performance.now() - T0);
function emit(name, data = {}) {
    const msg = { type: "event", name, data, t: now() };
    if (bridge)
        bridge.postMessage(msg);
    else
        console.log("[engine]", msg);
}
function reply(id, ok, data, error) {
    bridge?.postMessage({ type: "reply", id, ok, data: data ?? null, error: error ?? null, t: now() });
}
function errInfo(e) {
    if (e && typeof e === "object") {
        const o = e;
        return {
            name: String(o.name ?? "Error"),
            message: String(o.message ?? o.description ?? e),
            code: o.errorCode ?? o.code ?? null,
        };
    }
    return { name: "Error", message: String(e), code: null };
}
const $ = (id) => document.getElementById(id);
function setStatus(text) {
    $("status").textContent = text;
}
// ---------------------------------------------------------------------------
// EME: remember which key system MusicKit really uses (for the info sheet).
// ---------------------------------------------------------------------------
let activeKeySystem = null;
const keySystemOfKeys = new WeakMap();
if (typeof MediaKeySystemAccess !== "undefined") {
    const originalCreate = MediaKeySystemAccess.prototype.createMediaKeys;
    MediaKeySystemAccess.prototype.createMediaKeys = async function () {
        const keys = await originalCreate.call(this);
        keySystemOfKeys.set(keys, this.keySystem);
        return keys;
    };
    const originalSetKeys = HTMLMediaElement.prototype.setMediaKeys;
    HTMLMediaElement.prototype.setMediaKeys = function (keys) {
        const ks = keys ? keySystemOfKeys.get(keys) ?? "unknown" : null;
        if (ks && ks !== activeKeySystem) {
            activeKeySystem = ks;
            emit("keySystem", { keySystem: ks });
        }
        return originalSetKeys.call(this, keys);
    };
}
// ---------------------------------------------------------------------------
// MSE: the declared codec of what MusicKit streams (never the bytes).
// ---------------------------------------------------------------------------
let streamMime = null;
if (typeof MediaSource !== "undefined") {
    const originalAdd = MediaSource.prototype.addSourceBuffer;
    MediaSource.prototype.addSourceBuffer = function (mime) {
        if (mime !== streamMime) {
            streamMime = mime;
            emit("codec", { mime });
        }
        return originalAdd.call(this, mime);
    };
}
// ---------------------------------------------------------------------------
// MusicKit
// ---------------------------------------------------------------------------
let music = null;
let stateNames = {};
let lastTimeEmit = 0;
function loadMusicKit(timeoutMs) {
    return new Promise((resolve, reject) => {
        if (window.MusicKit?.configure) {
            resolve();
            return;
        }
        const timer = setTimeout(() => reject(new Error("timed out loading MusicKit")), timeoutMs);
        document.addEventListener("musickitloaded", () => {
            clearTimeout(timer);
            resolve();
        }, { once: true });
        const s = document.createElement("script");
        // No data-web-components attribute: Tempo draws its own UI.
        s.src = "https://js-cdn.music.apple.com/musickit/v3/musickit.js";
        s.async = true;
        s.onerror = () => {
            clearTimeout(timer);
            reject(new Error("could not load MusicKit (offline?)"));
        };
        document.head.appendChild(s);
    });
}
function nowPlaying() {
    const item = music?.nowPlayingItem;
    if (!item)
        return null;
    const a = item.attributes ?? {};
    return {
        id: item.id ?? null,
        type: item.type ?? null,
        title: a.name ?? item.title ?? null,
        artist: a.artistName ?? item.artistName ?? null,
        album: a.albumName ?? item.albumName ?? null,
        durationMs: a.durationInMillis ?? null,
        artworkUrl: a.artwork?.url ?? item.artwork?.url ?? null,
        isPreview: item.isPreview ?? null,
    };
}
function emitTime() {
    emit("time", { t: music.currentPlaybackTime ?? 0, d: music.currentPlaybackDuration ?? 0 });
}
function attachMusicKitEvents() {
    const ev = MusicKit.Events ?? {};
    const on = (name, fn) => {
        if (name)
            music.addEventListener(name, fn);
    };
    on(ev.playbackStateDidChange ?? "playbackStateDidChange", (e) => {
        const state = e?.state ?? music.playbackState;
        emit("state", { state, name: stateNames[state] ?? String(state) });
        emitTime();
    });
    on(ev.nowPlayingItemDidChange ?? "nowPlayingItemDidChange", () => emit("nowPlaying", nowPlaying() ?? {}));
    on(ev.playbackTimeDidChange ?? "playbackTimeDidChange", () => {
        const t = performance.now();
        if (t - lastTimeEmit < 1000)
            return;
        lastTimeEmit = t;
        emitTime();
    });
    on(ev.mediaPlaybackError ?? "mediaPlaybackError", (e) => emit("error", { where: "playback", ...errInfo(e) }));
    on(ev.playbackBitrateDidChange ?? "playbackBitrateDidChange", () => emit("bitrate", { bitrate: music.bitrate }));
    on(ev.authorizationStatusDidChange ?? "authorizationStatusDidChange", () => emit("authStatus", { isAuthorized: !!music.isAuthorized }));
}
function engineStatus() {
    return {
        state: music?.playbackState ?? null,
        stateName: music ? stateNames[music.playbackState] ?? String(music.playbackState) : null,
        time: music?.currentPlaybackTime ?? null,
        duration: music?.currentPlaybackDuration ?? null,
        nowPlaying: nowPlaying(),
        volume: music?.volume ?? null,
        bitrate: music?.bitrate ?? null,
        isAuthorized: music ? !!music.isAuthorized : null,
        storefrontId: music?.storefrontId ?? null,
        keySystem: activeKeySystem,
        codec: streamMime,
    };
}
async function init(args) {
    setStatus("Loading MusicKit…");
    await loadMusicKit(args.timeoutMs ?? 30000);
    const config = {
        developerToken: args.developerToken,
        app: { name: "Tempo", build: args.appBuild ?? "0.1.0" },
    };
    if (MusicKit.PlaybackBitrate?.HIGH !== undefined)
        config.bitrate = MusicKit.PlaybackBitrate.HIGH;
    music = await MusicKit.configure(config);
    if (!music)
        music = MusicKit.getInstance();
    stateNames = {};
    for (const [k, v] of Object.entries(MusicKit.PlaybackStates ?? {})) {
        if (typeof v === "number")
            stateNames[v] = k;
    }
    try {
        if (MusicKit.PlaybackBitrate?.HIGH !== undefined && music.bitrate !== MusicKit.PlaybackBitrate.HIGH) {
            music.bitrate = MusicKit.PlaybackBitrate.HIGH;
        }
    }
    catch (e) {
        emit("log", { level: "warn", msg: `setting the bitrate failed: ${errInfo(e).message}` });
    }
    if (typeof args.volume === "number")
        music.volume = args.volume;
    attachMusicKitEvents();
    setStatus(music.isAuthorized ? "Signed in" : "Not signed in");
    return {
        version: MusicKit.version ?? null,
        isAuthorized: !!music.isAuthorized,
        musicUserToken: music.isAuthorized ? music.musicUserToken ?? null : null,
        storefrontId: music.storefrontId ?? null,
        bitrate: music.bitrate ?? null,
    };
}
async function authorize() {
    try {
        const token = await music.authorize();
        if (token) {
            setStatus("Signed in. You can close this window.");
            $("signin").hidden = true;
            emit("authorized", { token, storefrontId: music.storefrontId ?? null });
        }
        else {
            setStatus("Apple did not return a sign-in. Try again.");
            emit("authError", { name: "NoToken", message: "Apple did not return a Music User Token", code: null });
        }
    }
    catch (e) {
        const info = errInfo(e);
        setStatus(`Sign-in failed: ${info.message}`);
        emit("authError", info);
    }
}
function queueDescriptor(args) {
    const d = { startPlaying: args.startPlaying ?? true };
    switch (args.kind) {
        case "song":
        case "album":
        case "playlist":
        case "station":
            // "itemId", not "id": "id" is the command's own reply id.
            if (typeof args.itemId !== "string" || !args.itemId)
                throw new Error("setQueue needs an itemId");
            d[args.kind] = args.itemId;
            break;
        case "songs":
            d.songs = args.ids;
            break;
        default:
            throw new Error(`unknown queue kind ${args.kind}`);
    }
    return d;
}
// ---------------------------------------------------------------------------
// Commands from Tempo
// ---------------------------------------------------------------------------
function requireMusic() {
    if (!music)
        throw new Error("MusicKit is not ready yet");
}
async function handle(cmd, a) {
    switch (cmd) {
        case "ping":
            return { pong: true };
        case "init":
            return init(a);
        case "status":
            return engineStatus();
        case "showSignin": {
            requireMusic();
            const btn = $("signin");
            btn.hidden = false;
            // Runs inside the click: user activation for Apple's sign-in popup.
            btn.onclick = () => void authorize();
            btn.focus();
            setStatus("Sign in with your Apple ID to play full songs.");
            return { shown: true };
        }
        case "unauthorize":
            requireMusic();
            await music.unauthorize();
            return { isAuthorized: !!music.isAuthorized };
        case "setQueue":
            requireMusic();
            await music.setQueue(queueDescriptor(a));
            if (a.startPlaying ?? true)
                await music.play();
            return engineStatus();
        case "play":
            requireMusic();
            await music.play();
            return engineStatus();
        case "pause":
            requireMusic();
            await music.pause();
            return engineStatus();
        case "toggle":
            requireMusic();
            if (music.isPlaying)
                await music.pause();
            else
                await music.play();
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
            emitTime();
            return engineStatus();
        case "volume":
            requireMusic();
            music.volume = Math.max(0, Math.min(1, Number(a.value)));
            return { volume: music.volume };
        case "shuffle":
            requireMusic();
            music.shuffleMode = a.on ? 1 : 0;
            return { shuffleMode: music.shuffleMode };
        case "repeat": {
            requireMusic();
            const modes = MusicKit.PlayerRepeatMode ?? {};
            music.repeatMode = typeof a.mode === "string" && a.mode in modes ? modes[a.mode] : a.mode;
            return { repeatMode: music.repeatMode };
        }
        default:
            throw new Error(`unknown command ${cmd}`);
    }
}
bridge?.addEventListener("message", (e) => {
    const msg = e.data;
    if (!msg || typeof msg.cmd !== "string")
        return;
    const id = msg.id ?? -1;
    handle(msg.cmd, msg).then((data) => reply(id, true, data), (err) => reply(id, false, null, errInfo(err)));
});
window.addEventListener("error", (e) => emit("error", { where: "window", message: String(e.message) }));
window.addEventListener("unhandledrejection", (e) => emit("error", { where: "promise", ...errInfo(e.reason) }));
setStatus("Starting…");
emit("ready", { origin: location.origin, secureContext: window.isSecureContext });
