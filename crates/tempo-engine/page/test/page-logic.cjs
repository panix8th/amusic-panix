// Tests the engine page's command protocol in headless Chromium, with a fake
// WebView2 bridge and a stub MusicKit (no Apple, no DRM, no audio).
//
//   node crates/tempo-engine/page/test/page-logic.cjs      (needs Playwright + Chromium)

const path = require("path");
const fs = require("fs");
const { chromium } = require("playwright");

const PAGE_DIR = path.resolve(__dirname, "..");
const ORIGIN = "https://engine.tempo.example";
const failures = [];
const check = (name, cond, detail) => {
  console.log(`${cond ? "PASS" : "FAIL"}  ${name}${detail !== undefined ? `  ${JSON.stringify(detail)}` : ""}`);
  if (!cond) failures.push(name);
};

(async () => {
  const browser = await chromium.launch();
  const page = await browser.newPage();
  await page.route(`${ORIGIN}/**`, (route) => {
    const file = path.join(PAGE_DIR, new URL(route.request().url()).pathname);
    if (!file.startsWith(PAGE_DIR) || !fs.existsSync(file)) return route.fulfill({ status: 404, body: "" });
    const type = file.endsWith(".js") ? "text/javascript" : "text/html";
    return route.fulfill({ status: 200, contentType: type, body: fs.readFileSync(file) });
  });
  // Nothing else is reachable: this test never talks to Apple.
  await page.route(/^(?!https:\/\/engine\.tempo\.example\/).*/, (route) => route.abort());
  await page.addInitScript(() => {
    const listeners = [];
    window.__host = [];
    window.chrome = window.chrome || {};
    window.chrome.webview = {
      postMessage: (m) => window.__host.push(JSON.parse(JSON.stringify(m))),
      addEventListener: (type, fn) => type === "message" && listeners.push(fn),
    };
    window.__send = (msg) => listeners.forEach((fn) => fn({ data: msg }));

    // Stub MusicKit v3: enough surface for every command the page sends.
    const inst = {
      listeners: {},
      playbackState: 0,
      isPlaying: false,
      bitrate: 64,
      volume: 1,
      isAuthorized: false,
      musicUserToken: null,
      storefrontId: "de",
      currentPlaybackTime: 0,
      currentPlaybackDuration: 180,
      shuffleMode: 0,
      repeatMode: 0,
      nowPlayingItem: null,
      addEventListener(n, f) {
        (this.listeners[n] = this.listeners[n] || []).push(f);
      },
      fire(n, e) {
        (this.listeners[n] || []).forEach((f) => f(e));
      },
      async setQueue(d) {
        this.queueDesc = d;
        this.nowPlayingItem = {
          id: d.song || d.album,
          type: "songs",
          attributes: {
            name: "Song A",
            artistName: "Artist B",
            albumName: "Album C",
            durationInMillis: 180000,
            artwork: { url: "https://is1.mzstatic.com/x/{w}x{h}bb.jpg" },
          },
        };
        this.fire("nowPlayingItemDidChange", {});
      },
      async play() {
        this.isPlaying = true;
        this.playbackState = 2;
        this.fire("playbackStateDidChange", { state: 2 });
      },
      async pause() {
        this.isPlaying = false;
        this.playbackState = 3;
        this.fire("playbackStateDidChange", { state: 3 });
      },
      async skipToNextItem() {
        this.skipped = "next";
      },
      async skipToPreviousItem() {
        this.skipped = "prev";
      },
      async seekToTime(s) {
        this.currentPlaybackTime = s;
      },
      async authorize() {
        this.isAuthorized = true;
        this.musicUserToken = "mut-test";
        return "mut-test";
      },
      async unauthorize() {
        this.isAuthorized = false;
      },
    };
    window.__mk = inst;
    window.MusicKit = {
      version: "3.test",
      PlaybackBitrate: { HIGH: 256, STANDARD: 64 },
      PlaybackStates: { none: 0, loading: 1, playing: 2, paused: 3, stopped: 4 },
      PlayerRepeatMode: { none: 0, one: 1, all: 2 },
      Events: {},
      configure: async (cfg) => {
        window.__mkConfig = cfg;
        return inst;
      },
      getInstance: () => inst,
    };
  });
  await page.goto(`${ORIGIN}/engine.html`);

  let nextId = 1;
  const call = async (cmd, args = {}) => {
    const id = nextId++;
    await page.evaluate((m) => window.__send(m), { id, cmd, ...args });
    const handle = await page.waitForFunction(
      (id) => window.__host.find((m) => m.type === "reply" && m.id === id),
      id,
      { timeout: 10000 },
    );
    return handle.jsonValue();
  };
  const events = (name) => page.evaluate((n) => window.__host.filter((m) => m.type === "event" && m.name === n), name);
  const mk = (expr) => page.evaluate(expr);

  const ready = (await events("ready"))[0];
  check("ready event with the https origin", ready && ready.data.origin === ORIGIN && ready.data.secureContext === true);
  check("ping", (await call("ping")).data.pong === true);
  const unknown = await call("nope");
  check("unknown command is refused", unknown.ok === false && /unknown command/.test(unknown.error.message));
  const early = await call("play");
  check("player commands wait for init", early.ok === false && /not ready/.test(early.error.message));

  const init = await call("init", { developerToken: "dev.jwt.sig", appBuild: "0.1.0", volume: 0.5 });
  const cfg = await mk(() => window.__mkConfig);
  check("init configures MusicKit with the token and app name", init.ok && cfg.developerToken === "dev.jwt.sig" && cfg.app.name === "Tempo");
  check("init asks for the high bitrate (256)", init.data.bitrate === 256, init.data.bitrate);
  check("init applies the volume", (await mk(() => window.__mk.volume)) === 0.5);
  check("init reports not signed in", init.data.isAuthorized === false && init.data.musicUserToken === null);

  const q = await call("setQueue", { kind: "album", itemId: "1440", startPlaying: true });
  check("setQueue plays an album", q.ok && (await mk(() => window.__mk.queueDesc.album)) === "1440" && q.data.stateName === "playing");
  const np = (await events("nowPlaying")).pop();
  check("nowPlaying carries title, duration and artwork template", np.data.title === "Song A" && np.data.durationMs === 180000 && /\{w\}x\{h\}/.test(np.data.artworkUrl));
  check("state events name the state", (await events("state")).some((e) => e.data.name === "playing"));
  const badKind = await call("setQueue", { kind: "radio", itemId: "x" });
  const noItem = await call("setQueue", { kind: "song" });
  check("setQueue without an itemId is refused", noItem.ok === false && /itemId/.test(noItem.error.message));
  check("unknown queue kinds are refused", badKind.ok === false);

  check("toggle pauses", (await call("toggle")).data.stateName === "paused");
  check("toggle plays again", (await call("toggle")).data.stateName === "playing");
  await call("next");
  check("next skips", (await mk(() => window.__mk.skipped)) === "next");
  await call("prev");
  check("prev skips back", (await mk(() => window.__mk.skipped)) === "prev");
  await call("seek", { seconds: 42 });
  const time = (await events("time")).pop();
  check("seek moves and reports the time", (await mk(() => window.__mk.currentPlaybackTime)) === 42 && time.data.t === 42);
  check("volume is clamped to 0..1", (await call("volume", { value: 7 })).data.volume === 1);
  check("shuffle on", (await call("shuffle", { on: true })).data.shuffleMode === 1);
  check("repeat all", (await call("repeat", { mode: "all" })).data.repeatMode === 2);

  const show = await call("showSignin");
  const visible = await page.isVisible("#signin");
  check("showSignin shows the sign-in button", show.ok && visible);
  await page.click("#signin");
  await page.waitForFunction(() => window.__host.some((m) => m.name === "authorized"), null, { timeout: 5000 });
  const auth = (await events("authorized")).pop();
  check("clicking it signs in and hands over the token", auth.data.token === "mut-test" && !(await page.isVisible("#signin")));
  check("unauthorize signs out", (await call("unauthorize")).data.isAuthorized === false);

  const size = fs.statSync(path.join(PAGE_DIR, "engine.js")).size;
  check("engine.js stays small (< 20 KB)", size < 20000, size);

  await browser.close();
  console.log(failures.length ? `\n${failures.length} failed` : "\nall passed");
  process.exit(failures.length ? 1 : 0);
})().catch((e) => {
  console.error(e);
  process.exit(1);
});
