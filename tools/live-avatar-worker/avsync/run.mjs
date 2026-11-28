// A/V sync check with real GPT-Live audio. See README.md in this folder.
//
//   node run.mjs <captured.json> simli            (needs SIMLI_KEY in the environment)
//   node run.mjs <captured.json> worker ws://127.0.0.1:8765
//
// PLAYWRIGHT points at a playwright package (default: E:/jboerse/jboerse-apps/node_modules/playwright).
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { dirname, join } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const repo = join(here, '..', '..', '..');
const require = createRequire(join(repo, 'package.json'));
const [capturePath, provider = 'simli', workerUrl = 'ws://127.0.0.1:8765'] = process.argv.slice(2);
const capture = JSON.parse(readFileSync(capturePath, 'utf8'));

// 1. Bundle the harness with the app's own renderer code.
const esbuild = require('esbuild');
const out = join(here, 'out');
mkdirSync(out, { recursive: true });
await esbuild.build({
  entryPoints: [join(here, 'harness.ts')],
  bundle: true,
  format: 'iife',
  target: 'chrome120',
  outfile: join(out, 'harness.js'),
  logLevel: 'warning',
});
writeFileSync(
  join(out, 'index.html'),
  `<!doctype html><meta charset="utf-8"><body>
<script>window.__TAURI_INTERNALS__ = { invoke: async () => null, transformCallback: () => 0 };</script>
<script src="harness.js"></script></body>`,
);

// 2. A Simli session, created the way the backend does.
let session;
if (provider === 'simli') {
  const key = process.env.SIMLI_KEY;
  if (!key) throw new Error('SIMLI_KEY is not set');
  const headers = { 'x-simli-api-key': key, 'Content-Type': 'application/json' };
  const token = await fetch('https://api.simli.ai/compose/token', {
    method: 'POST',
    headers,
    body: JSON.stringify({
      faceId: '14c60d62-6ebf-424d-b626-1f4f91c33b04',
      handleSilence: true,
      maxSessionLength: 120,
      maxIdleTime: 30,
    }),
  });
  if (!token.ok) throw new Error(`Simli token ${token.status}`);
  const ice = await fetch('https://api.simli.ai/compose/ice', { headers });
  session = {
    sessionToken: (await token.json()).session_token,
    iceServers: ice.ok ? await ice.json() : [{ urls: ['stun:stun.l.google.com:19302'] }],
  };
}

// 3. Real Chromium, real WebRTC, real WebAudio.
const playwrightPath = process.env.PLAYWRIGHT ?? 'E:/jboerse/jboerse-apps/node_modules/playwright';
const { chromium } = createRequire(pathToFileURL(join(playwrightPath, 'package.json')))(playwrightPath);
// CHROME points at a Chromium build when the playwright package's own is not installed.
const browser = await chromium.launch({
  executablePath: process.env.CHROME || undefined,
  args: [
    '--autoplay-policy=no-user-gesture-required',
    // Hardware video decode and GPU canvas: software decoding in headless
    // Chromium drops Simli frames and makes the timing measurement noisy.
    '--ignore-gpu-blocklist',
    '--enable-gpu-rasterization',
    '--use-angle=d3d11',
    '--enable-features=VaapiVideoDecoder,D3D11VideoDecoder',
  ],
});
const page = await browser.newPage();
page.on('console', (message) => {
  if (message.type() === 'error') console.log('page error:', message.text().slice(0, 200));
});
await page.goto(pathToFileURL(join(out, 'index.html')).href);
const mouth =
  provider === 'simli'
    ? { x0: 0.41, x1: 0.59, y0: 0.47, y1: 0.58 } // Simli's default face: the lips, measured on its frame
    : process.env.MOUTH === 'face'
      ? { x0: 0.4, x1: 0.6, y0: 0.6, y1: 0.75 } // MuseTalk's 512 px face crop
      : { x0: 0.38, x1: 0.62, y0: 0.55, y1: 0.75 }; // the mock worker's drawn mouth
const result = await page.evaluate(
  (options) => window.runSync(options),
  { provider, chunks: capture.chunks, session, workerUrl, mouth, answers: Number(process.env.ANSWERS || 1) },
);
await browser.close();

const { series, snapshot, raw, jumpShots = [], ...summary } = result;
jumpShots.forEach((shot, i) => {
  for (const side of ['before', 'after']) {
    if (shot[side]) writeFileSync(join(out, `jump${i}-${shot.atMs}-${side}.jpg`), Buffer.from(shot[side].split(',')[1], 'base64'));
  }
});
writeFileSync(join(out, `${provider}-raw.json`), JSON.stringify(raw));
if (snapshot) writeFileSync(join(out, `${provider}-frame.jpg`), Buffer.from(snapshot.split(',')[1], 'base64'));
writeFileSync(join(out, `${provider}-series.json`), JSON.stringify(series));
console.log(JSON.stringify(summary, null, 2));
// The same offset in 3-second windows across the answer (Simli: voice
// against its lip-synced echo where the canvas showed it; worker: none).
const windows = [];
if (raw.echo.length) {
  const grid = (series, from, to) => {
    const out = [];
    let j = 0;
    for (let t = from; t < to; t += 10) {
      while (j + 1 < series.length && series[j + 1][0] < t) j += 1;
      out.push(series[j] ? series[j][1] : 0);
    }
    return out;
  };
  const norm = (v) => {
    const m = v.reduce((x, y) => x + y, 0) / v.length;
    const sd = Math.sqrt(v.reduce((x, y) => x + (y - m) ** 2, 0) / v.length) || 1;
    return v.map((x) => (x - m) / sd);
  };
  const first = raw.voice.find((x) => x[1] > 0.01)?.[0] ?? 0;
  const last = Math.max(...raw.voice.filter((x) => x[1] > 0.01).map((x) => x[0]));
  for (let from = first; from + 3000 <= last; from += 3000) {
    const v = norm(grid(raw.voice, from, from + 3000));
    const e = norm(grid(raw.echo, from, from + 3000));
    let best = [0, -9];
    for (let lag = -40; lag <= 40; lag += 1) {
      let sum = 0;
      let n = 0;
      for (let i = 0; i < e.length; i += 1) {
        const k = i + lag;
        if (k < 0 || k >= v.length) continue;
        sum += e[i] * v[k];
        n += 1;
      }
      if (sum / n > best[1]) best = [lag * 10, sum / n];
    }
    windows.push({ from: Math.round((from - first) / 1000), offsetMs: best[0], correlation: Number(best[1].toFixed(2)) });
  }
  for (const w of windows) {
    console.log(`  ${w.from}-${w.from + 3} s: voice ${w.offsetMs} ms against the face (corr ${w.correlation})`);
  }
}
const confident = windows.filter((w) => w.correlation >= 0.5);
const ok =
  summary.syncErrorMs !== null &&
  Math.abs(summary.syncErrorMs) <= 80 &&
  summary.correlation >= 0.3 &&
  confident.every((w) => Math.abs(w.offsetMs) <= 120);
console.log(
  ok
    ? `PASS: voice ${summary.syncErrorMs} ms against the face over the whole answer` +
        (windows.length ? `, ${confident.length}/${windows.length} windows measured, all within 120 ms` : '')
    : 'FAIL',
);
process.exit(ok ? 0 : 1);
