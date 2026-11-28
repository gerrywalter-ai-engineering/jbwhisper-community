#!/usr/bin/env node
/**
 * Draws JBWhisper's illustrations with an image model on OpenRouter, in the JobBlynt house style
 * (E:\jboerse\.claude\skills\jb-dialog-art): flat editorial vector, #f6f5f3 paper, #121211 ink, #d8d4cd grey, and
 * exactly one coral #e8543f on the thing the picture is about. Never any text in a picture.
 *
 *   node scripts/make-art.mjs                 # anything not drawn yet
 *   node scripts/make-art.mjs start keep      # just these
 *   node scripts/make-art.mjs --all --force   # draw everything again
 *
 * The key comes from OPENROUTER_API_KEY: the environment, .env.local or .env. The 1024px PNGs stay in
 * scripts/art-src (gitignored); what ships is a 640px WebP in src/assets/art.
 */
import fs from 'node:fs';
import path from 'node:path';
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const SRC = path.join(ROOT, 'scripts', 'art-src');
const OUT = path.join(ROOT, 'src', 'assets', 'art');
const MODELS = ['openai/gpt-image-2.5-flare', 'openai/gpt-5-image', 'google/gemini-3-pro-image', 'google/gemini-2.5-flash-image'];
const IMAGE_ENDPOINT = /gpt-image|dall-e|flux|stable-diffusion|imagen/i;

const STYLE = [
  'Editorial vector illustration, flat shapes with clean confident outlines and a light paper grain. No gradient meshes, no 3D render, no photograph.',
  'The background is one flat solid colour, #f6f5f3, edge to edge: no gradient, no vignette, no glow, no coloured backdrop, no shadow behind the frame.',
  'Outlines near-black #121211. Paper and secondary objects warm grey #d8d4cd. Exactly one accent, coral #e8543f, on the single thing the picture is about, and nowhere else.',
  'Square composition, the subject centred with generous empty space around it, still readable at 190 pixels wide.',
  'Dry, understated office humour — the joke is in what the objects are doing, never slapstick and never a mascot.',
  'CRITICAL: the image contains no writing of any kind. No letters, no words, no initials, no numbers, no logos, no labels, no watermarks, no speech bubbles.',
  'Where a document or screen would carry writing, draw plain horizontal grey bars standing in for lines of text — never anything a reader could spell out.',
  'No real people\'s faces; a person, if any, is small, simple and seen from behind or in silhouette.',
].join(' ');

// One idea per place, drawn from what that screen asks of somebody.
const SUBJECTS = {
  start: 'An open grey notebook ruled with plain horizontal grey bars lying on a desk, and a single thin coral ribbon rising out of its pages and curling gently into a small grey earbud resting beside a closed laptop — your own notes, whispered back to you.',
  browser: 'A small grey key standing upright in front of an open grey laptop whose screen shows only plain grey bars, a coral string tied from the key to the laptop — waiting for the other end to be picked up.',
  offline: 'A grey desk lamp and a grey laptop on a desk, the laptop\'s power cable lying a hand\'s width short of a coral wall socket — nearly connected.',
  interview: 'A tidy desk seen from above: a grey laptop open to a screen of plain grey rectangles, a glass of water, and a small coral earbud placed neatly beside the keyboard, ready.',
  keep: 'A grey cardboard archive box with its lid leaning against it, and one sheet of paper ruled with grey bars held above it with a coral paper clip, halfway between the box and the waste basket beside it.',
};

const args = process.argv.slice(2);
const force = args.includes('--force');
const all = args.includes('--all');
const picked = args.filter((a) => !a.startsWith('--'));

function key() {
  if (process.env.OPENROUTER_API_KEY) return process.env.OPENROUTER_API_KEY.trim();
  for (const f of ['.env.local', '.env']) {
    const p = path.join(ROOT, f);
    if (!fs.existsSync(p)) continue;
    const m = fs.readFileSync(p, 'utf8').match(/^OPENROUTER_API_KEY\s*=\s*"?([^"\r\n]+)"?/m);
    if (m) return m[1].trim();
  }
  return '';
}

async function post(url, apiKey, body, model) {
  const r = await fetch(url, {
    method: 'POST',
    headers: { Authorization: `Bearer ${apiKey}`, 'Content-Type': 'application/json', 'X-Title': 'JBWhisper art' },
    body: JSON.stringify(body),
    signal: AbortSignal.timeout(240000),
  });
  const text = await r.text();
  let data;
  try { data = JSON.parse(text); } catch { throw new Error(`${model}: ${r.status} ${text.slice(0, 200)}`); }
  if (data.error) throw new Error(`${model}: ${data.error.message || JSON.stringify(data.error).slice(0, 200)}`);
  return data;
}

async function bytesFrom(url) {
  if (url.startsWith('data:')) return Buffer.from(url.slice(url.indexOf(',') + 1), 'base64');
  const r = await fetch(url, { signal: AbortSignal.timeout(60000) });
  return Buffer.from(await r.arrayBuffer());
}

async function draw(subject, apiKey, model) {
  const prompt = `${subject}\n\n${STYLE}`;
  if (IMAGE_ENDPOINT.test(model)) {
    const data = await post('https://openrouter.ai/api/v1/images', apiKey, { model, prompt, size: '1024x1024' }, model);
    const first = data.data?.[0] || {};
    if (first.b64_json) return Buffer.from(first.b64_json, 'base64');
    if (first.url) return bytesFrom(first.url);
    throw new Error(`${model}: no image came back`);
  }
  const data = await post('https://openrouter.ai/api/v1/chat/completions', apiKey, {
    model, modalities: ['image', 'text'], messages: [{ role: 'user', content: prompt }],
  }, model);
  const msg = data.choices?.[0]?.message || {};
  const url = msg.images?.[0]?.image_url?.url || msg.images?.[0]?.url;
  if (!url) throw new Error(`${model}: no image came back`);
  return bytesFrom(url);
}

const apiKey = key();
if (!apiKey) { console.error('OPENROUTER_API_KEY is missing. Put it in .env or the environment.'); process.exit(1); }
fs.mkdirSync(SRC, { recursive: true });
fs.mkdirSync(OUT, { recursive: true });

const keys = picked.length ? picked : Object.keys(SUBJECTS);
let failed = 0;
await Promise.all(keys.map(async (k) => {
  const subject = SUBJECTS[k];
  if (!subject) { console.error(`  ${k}: no subject written`); failed++; return; }
  const file = path.join(SRC, `${k}.png`);
  if (fs.existsSync(file) && !force && !all) { console.log(`  ${k}: already drawn`); return; }
  let why = '';
  for (const model of MODELS) {
    try {
      const bytes = await draw(subject, apiKey, model);
      if (bytes.length < 4000) throw new Error('empty file');
      fs.writeFileSync(file, bytes);
      console.log(`  ${k}: ${(bytes.length / 1024).toFixed(0)} KB via ${model}`);
      return;
    } catch (e) { why = e.message; }
  }
  console.error(`  ${k}: ${why}`); failed++;
}));

const SHRINK = `
import glob, os, sys
from PIL import Image
PAPER = (0xF6, 0xF5, 0xF3)
for f in sorted(glob.glob(sys.argv[1] + "/*.png")):
    im = Image.open(f).convert("RGB")
    # The model never paints the paper exactly #f6f5f3, and a picture a shade
    # off the page reads as a grey square. Scale each channel so the picture's
    # own paper (its corners) lands on the page colour; ink stays ink.
    w, h = im.size
    corners = [im.getpixel(p) for p in ((4, 4), (w - 5, 4), (4, h - 5), (w - 5, h - 5))]
    bg = [sorted(c[i] for c in corners)[1] for i in range(3)]
    k = [PAPER[i] / max(bg[i], 1) for i in range(3)]
    im = Image.merge("RGB", [ch.point(lambda v, k=k[i]: min(255, round(v * k))) for i, ch in enumerate(im.split())])
    im.thumbnail((640, 640), Image.LANCZOS)
    out = os.path.join(sys.argv[2], os.path.basename(f)[:-4] + ".webp")
    im.save(out, "WEBP", quality=86, method=6)
    print("  %s  %d KB" % (os.path.basename(out), os.path.getsize(out) // 1024))
`;
for (const py of ['python', 'python3', 'py']) {
  try { console.log(execFileSync(py, ['-c', SHRINK, SRC, OUT], { encoding: 'utf8' }).trimEnd()); break; } catch { /* next */ }
}
console.log(`\n${failed} failed. Look at every picture before shipping.`);
process.exit(failed ? 1 : 0);
