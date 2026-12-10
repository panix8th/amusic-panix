// Sanity test of the engine page logic in headless Chromium with a fake
// WebView2 bridge. No MusicKit, no DRM: it checks the message protocol, the
// EME probe, and the Web Audio graph (EQ A/B + analyser + FFT feed) on an
// unencrypted test signal. The real checks run on Windows (spike-engine).
//
//   node spike/engine/page/test/page-logic.cjs      (needs Playwright + Chromium)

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
  const browser = await chromium.launch({ args: ["--autoplay-policy=no-user-gesture-required"] });
  const page = await browser.newPage();
  // Serve the page folder on the same https origin the WebView2 host maps.
  await page.route(`${ORIGIN}/**`, (route) => {
    const file = path.join(PAGE_DIR, new URL(route.request().url()).pathname);
    if (!file.startsWith(PAGE_DIR) || !fs.existsSync(file)) return route.fulfill({ status: 404, body: "" });
    const type = file.endsWith(".js") ? "text/javascript" : "text/html";
    return route.fulfill({ status: 200, contentType: type, body: fs.readFileSync(file) });
  });
  // Block everything else (MusicKit CDN etc.): this test never talks to Apple.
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
  });
  await page.goto(`${ORIGIN}/engine.html?test=1`);

  let nextId = 1;
  const call = async (cmd, args = {}, timeoutMs = 20000) => {
    const id = nextId++;
    await page.evaluate((m) => window.__send(m), { id, cmd, ...args });
    const handle = await page.waitForFunction(
      (id) => window.__host.find((m) => m.type === "reply" && m.id === id),
      id,
      { timeout: timeoutMs },
    );
    return handle.jsonValue();
  };
  const events = (name) => page.evaluate((n) => window.__host.filter((m) => m.type === "event" && m.name === n), name);

  const ready = (await events("ready"))[0];
  check("ready event with https origin and secure context", ready && ready.data.origin === ORIGIN && ready.data.secureContext === true, ready && ready.data.origin);

  const ping = await call("ping");
  check("ping reply", ping.ok && ping.data.pong === true);

  const unknown = await call("nope");
  check("unknown command replies ok:false", unknown.ok === false && /unknown command/.test(unknown.error.message));

  const needInit = await call("play");
  check("player command before init is rejected", needInit.ok === false, needInit.error && needInit.error.message);

  const eme = await call("probeEme", {}, 60000);
  const systems = eme.data.systems;
  check("EME probe covers all key systems", Object.keys(systems).length === 7, Object.keys(systems));
  check("ClearKey available in plain Chromium (probe logic works)", systems["org.w3.clearkey"].aacLc.ok === true);
  console.log("      key systems granted here:", Object.entries(systems).filter(([, v]) => v.aacLc.ok).map(([k]) => k));
  check("setSinkId detection present", typeof eme.data.setSinkIdOnElement === "boolean", eme.data.setSinkIdOnElement);

  const tone = await call("clearToneTest", {}, 30000);
  check("positive control: analyser sees a generated tone", tone.ok && tone.data.stats.nonZeroFraction > 0.5, tone.data);

  // Stand-in for MusicKit's <audio>: 100 Hz + 6 kHz, looped, unencrypted.
  await page.evaluate(() => {
    const rate = 44100, n = rate * 2;
    const dv = new DataView(new ArrayBuffer(44 + n * 2));
    const str = (o, s) => [...s].forEach((c, i) => dv.setUint8(o + i, c.charCodeAt(0)));
    str(0, "RIFF"); dv.setUint32(4, 36 + n * 2, true); str(8, "WAVEfmt "); dv.setUint32(16, 16, true);
    dv.setUint16(20, 1, true); dv.setUint16(22, 1, true); dv.setUint32(24, rate, true); dv.setUint32(28, rate * 2, true);
    dv.setUint16(32, 2, true); dv.setUint16(34, 16, true); str(36, "data"); dv.setUint32(40, n * 2, true);
    for (let i = 0; i < n; i++) {
      const t = i / rate;
      dv.setInt16(44 + i * 2, Math.round((Math.sin(2 * Math.PI * 100 * t) + Math.sin(2 * Math.PI * 6000 * t)) * 8000), true);
    }
    const a = new Audio(URL.createObjectURL(new Blob([dv.buffer], { type: "audio/wav" })));
    a.loop = true;
    window.__testAudio = a;
    return a.play();
  });
  const el = await events("media");
  check("play() hook captured the media element", el.some((e) => e.data.event === "element"));

  const attach = await call("webaudioAttach");
  check("Web Audio graph attached and routed", attach.ok && attach.data.routedTotal === 1 && attach.data.contextState === "running", attach.data);

  const flat = await call("analyserStats", { ms: 1500 });
  const eqOn = await call("eqTestFilter", { on: true, freq: 300 });
  await page.waitForTimeout(300);
  const low = await call("analyserStats", { ms: 1500 });
  await call("eqTestFilter", { on: false });
  check("analyser sees the routed element", flat.data.nonZeroFraction > 0.5, flat.data);
  check("low-pass 300 Hz removes the 6 kHz share (objective A/B)", eqOn.ok && low.data.hfShare < flat.data.hfShare * 0.3, { flat: flat.data.hfShare, lowpass: low.data.hfShare });

  const eq = await call("eqSet", { gains: [12, 10, 6, 0, 0, 0, 0, 0, 0, 0], preampDb: -6 });
  check("eqSet applies gains and preamp", eq.ok && eq.data.gains[0] === 12 && Math.abs(eq.data.preamp - 0.501) < 0.01, eq.data);
  await call("eqSet", { gains: [0, 0, 0, 0, 0, 0, 0, 0, 0, 0], preampDb: 0 });

  const t0 = Date.now();
  await call("analyserStream", { fps: 30, bins: 64, seconds: 2 });
  await page.waitForFunction(() => window.__host.some((m) => m.name === "fftDone"), null, { timeout: 10000 });
  const fft = await events("fft");
  const secs = (Date.now() - t0) / 1000;
  check("FFT feed delivers ~30 fps of 64 bins", fft.length >= 40 && fft.every((f) => f.data.bins.length === 64), { frames: fft.length, secs });
  check("FFT frames are non-zero", fft.filter((f) => f.data.bins.some((b) => b > 0)).length > fft.length / 2);

  const status = await call("status");
  check("status reports media element and running AudioContext", status.data.mediaElements === 1 && status.data.audioContext.state === "running", status.data.audioContext);

  const sinks = await call("sinkList");
  check("sinkList answers (device list may be empty headless)", sinks.ok && Array.isArray(sinks.data), sinks.ok ? sinks.data.length : sinks.error);

  const ms = await call("mediaSession");
  check("mediaSession command", ms.ok && ms.data.supported === true, ms.data);

  const res = await call("resources");
  check("resources lists the engine host", res.ok && Object.keys(res.data).includes("engine.tempo.example"), Object.keys(res.data));

  const size = fs.statSync(path.join(PAGE_DIR, "engine.js")).size;
  check("engine.js is small (< 64 KB)", size < 64 * 1024, size);

  await browser.close();
  console.log(failures.length ? `\n${failures.length} FAILED` : "\nall passed");
  process.exit(failures.length ? 1 : 0);
})().catch((e) => {
  console.error(e);
  process.exit(1);
});
