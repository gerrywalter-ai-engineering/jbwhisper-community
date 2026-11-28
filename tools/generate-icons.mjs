/**
 * Generates the application icon set from code.
 *
 * Run with `node tools/generate-icons.mjs`. Regenerating is deterministic, so
 * the committed binaries can always be reproduced and reviewed by editing the
 * drawing below rather than by opening an image editor.
 *
 * The mark: a dark rounded square with a five-bar waveform running teal to
 * violet — audio in, understanding out.
 */

import { deflateSync } from 'node:zlib';
import { mkdirSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const OUT_DIR = join(dirname(fileURLToPath(import.meta.url)), '..', 'src-tauri', 'icons');

// --- drawing -----------------------------------------------------------------

const BACKGROUND = [0x0b, 0x10, 0x20];
const BAR_START = [0x22, 0xd3, 0xee]; // teal
const BAR_END = [0xa7, 0x8b, 0xfa]; // violet

/** Signed distance to a rounded rectangle centred on the origin. */
function roundedRectDistance(px, py, halfW, halfH, radius) {
  const qx = Math.abs(px) - halfW + radius;
  const qy = Math.abs(py) - halfH + radius;
  const outside = Math.hypot(Math.max(qx, 0), Math.max(qy, 0));
  return Math.min(Math.max(qx, qy), 0) + outside - radius;
}

/** 1px antialiased coverage from a signed distance. */
function coverage(distance, scale) {
  return Math.min(1, Math.max(0, 0.5 - distance * scale));
}

function mix(a, b, t) {
  return [
    Math.round(a[0] + (b[0] - a[0]) * t),
    Math.round(a[1] + (b[1] - a[1]) * t),
    Math.round(a[2] + (b[2] - a[2]) * t),
  ];
}

/** Relative bar heights, as a fraction of the icon's height. */
const BARS = [0.28, 0.5, 0.72, 0.44, 0.34];

/**
 * Renders the icon at `size` into a flat RGBA byte array.
 */
function render(size) {
  const pixels = new Uint8Array(size * size * 4);
  const half = size / 2;
  // Antialias over roughly one device pixel regardless of size.
  const aa = 1;

  const bgHalf = size * 0.5;
  const bgRadius = size * 0.22;

  const barWidth = size * 0.088;
  const barGap = size * 0.052;
  const barRadius = barWidth / 2;
  const totalWidth = BARS.length * barWidth + (BARS.length - 1) * barGap;
  const firstBarCentre = -totalWidth / 2 + barWidth / 2;

  for (let y = 0; y < size; y += 1) {
    for (let x = 0; x < size; x += 1) {
      // Pixel centre in a coordinate system with the origin at the middle.
      const px = x + 0.5 - half;
      const py = y + 0.5 - half;

      let r = 0;
      let g = 0;
      let b = 0;
      let a = 0;

      const bgAlpha = coverage(roundedRectDistance(px, py, bgHalf, bgHalf, bgRadius), aa);
      if (bgAlpha > 0) {
        [r, g, b] = BACKGROUND;
        a = bgAlpha;
      }

      for (let i = 0; i < BARS.length; i += 1) {
        const centreX = firstBarCentre + i * (barWidth + barGap);
        const halfHeight = (BARS[i] * size) / 2;
        const barAlpha = coverage(
          roundedRectDistance(px - centreX, py, barWidth / 2, halfHeight, barRadius),
          aa,
        );
        if (barAlpha <= 0) continue;

        const colour = mix(BAR_START, BAR_END, i / (BARS.length - 1));
        // Source-over composite of the bar onto whatever is already there.
        const outA = barAlpha + a * (1 - barAlpha);
        if (outA > 0) {
          r = Math.round((colour[0] * barAlpha + r * a * (1 - barAlpha)) / outA);
          g = Math.round((colour[1] * barAlpha + g * a * (1 - barAlpha)) / outA);
          b = Math.round((colour[2] * barAlpha + b * a * (1 - barAlpha)) / outA);
          a = outA;
        }
      }

      const offset = (y * size + x) * 4;
      pixels[offset] = r;
      pixels[offset + 1] = g;
      pixels[offset + 2] = b;
      pixels[offset + 3] = Math.round(a * 255);
    }
  }

  return pixels;
}

// --- PNG ---------------------------------------------------------------------

const CRC_TABLE = (() => {
  const table = new Uint32Array(256);
  for (let n = 0; n < 256; n += 1) {
    let c = n;
    for (let k = 0; k < 8; k += 1) {
      c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    }
    table[n] = c >>> 0;
  }
  return table;
})();

function crc32(buffer) {
  let crc = 0xffffffff;
  for (const byte of buffer) {
    crc = CRC_TABLE[(crc ^ byte) & 0xff] ^ (crc >>> 8);
  }
  return (crc ^ 0xffffffff) >>> 0;
}

function pngChunk(type, data) {
  const length = Buffer.alloc(4);
  length.writeUInt32BE(data.length, 0);
  const body = Buffer.concat([Buffer.from(type, 'ascii'), data]);
  const crc = Buffer.alloc(4);
  crc.writeUInt32BE(crc32(body), 0);
  return Buffer.concat([length, body, crc]);
}

function encodePng(size, pixels) {
  const header = Buffer.alloc(13);
  header.writeUInt32BE(size, 0);
  header.writeUInt32BE(size, 4);
  header[8] = 8; // bit depth
  header[9] = 6; // colour type: RGBA
  header[10] = 0; // deflate
  header[11] = 0; // adaptive filtering
  header[12] = 0; // no interlace

  // One filter byte (0 = none) per scanline.
  const raw = Buffer.alloc(size * (size * 4 + 1));
  for (let y = 0; y < size; y += 1) {
    const rowStart = y * (size * 4 + 1);
    raw[rowStart] = 0;
    Buffer.from(pixels.buffer, y * size * 4, size * 4).copy(raw, rowStart + 1);
  }

  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    pngChunk('IHDR', header),
    pngChunk('IDAT', deflateSync(raw, { level: 9 })),
    pngChunk('IEND', Buffer.alloc(0)),
  ]);
}

// --- ICO ---------------------------------------------------------------------

/**
 * Encodes one icon directory entry as a 32-bit BMP (DIB) rather than an
 * embedded PNG: every Windows resource compiler understands the BMP form.
 */
function encodeDib(size, pixels) {
  const headerSize = 40;
  const xorStride = size * 4;
  // The AND mask is 1bpp with rows padded to a 4-byte boundary.
  const andStride = Math.ceil(size / 32) * 4;

  const header = Buffer.alloc(headerSize);
  header.writeUInt32LE(headerSize, 0);
  header.writeInt32LE(size, 4);
  header.writeInt32LE(size * 2, 8); // XOR + AND
  header.writeUInt16LE(1, 12); // planes
  header.writeUInt16LE(32, 14); // bits per pixel
  header.writeUInt32LE(0, 16); // BI_RGB
  header.writeUInt32LE(size * xorStride + size * andStride, 20);

  const xor = Buffer.alloc(size * xorStride);
  for (let y = 0; y < size; y += 1) {
    // DIBs are stored bottom-up.
    const sourceRow = (size - 1 - y) * size * 4;
    for (let x = 0; x < size; x += 1) {
      const from = sourceRow + x * 4;
      const to = y * xorStride + x * 4;
      xor[to] = pixels[from + 2]; // B
      xor[to + 1] = pixels[from + 1]; // G
      xor[to + 2] = pixels[from]; // R
      xor[to + 3] = pixels[from + 3]; // A
    }
  }

  // Fully transparent AND mask; the alpha channel above does the real work.
  const and = Buffer.alloc(size * andStride);

  return Buffer.concat([header, xor, and]);
}

function encodeIco(entries) {
  const header = Buffer.alloc(6);
  header.writeUInt16LE(0, 0); // reserved
  header.writeUInt16LE(1, 2); // type: icon
  header.writeUInt16LE(entries.length, 4);

  const directory = Buffer.alloc(entries.length * 16);
  let offset = header.length + directory.length;
  const bodies = [];

  entries.forEach((entry, index) => {
    const body = encodeDib(entry.size, entry.pixels);
    const at = index * 16;
    // 256 is encoded as 0.
    directory[at] = entry.size >= 256 ? 0 : entry.size;
    directory[at + 1] = entry.size >= 256 ? 0 : entry.size;
    directory[at + 2] = 0; // palette size
    directory[at + 3] = 0; // reserved
    directory.writeUInt16LE(1, at + 4); // planes
    directory.writeUInt16LE(32, at + 6); // bits per pixel
    directory.writeUInt32LE(body.length, at + 8);
    directory.writeUInt32LE(offset, at + 12);
    offset += body.length;
    bodies.push(body);
  });

  return Buffer.concat([header, directory, ...bodies]);
}

// --- output ------------------------------------------------------------------

mkdirSync(OUT_DIR, { recursive: true });

const cache = new Map();
const pixelsFor = (size) => {
  if (!cache.has(size)) cache.set(size, render(size));
  return cache.get(size);
};

const pngTargets = [
  ['32x32.png', 32],
  ['128x128.png', 128],
  ['128x128@2x.png', 256],
  ['icon.png', 512],
];

for (const [name, size] of pngTargets) {
  writeFileSync(join(OUT_DIR, name), encodePng(size, pixelsFor(size)));
  console.log(`wrote ${name} (${size}x${size})`);
}

const icoSizes = [16, 24, 32, 48, 64, 128, 256];
writeFileSync(
  join(OUT_DIR, 'icon.ico'),
  encodeIco(icoSizes.map((size) => ({ size, pixels: pixelsFor(size) }))),
);
console.log(`wrote icon.ico (${icoSizes.join(', ')})`);
