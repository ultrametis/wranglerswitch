// Generates the wsw-gui icon set from code (no external tools):
//   assets/icon.ico      — 16/32/48/256 PNG entries, embedded into the .exe
//   assets/icon.png      — 256px preview
//   assets/icon_32.rgba  — raw 32x32 RGBA for iced's window::Icon at runtime
//
// Design: dark rounded square, white → arrow and ← orange arrow (account switch).

const fs = require('fs');
const path = require('path');
const zlib = require('zlib');

const OUT = path.join(__dirname, '..', 'assets');
fs.mkdirSync(OUT, { recursive: true });

// --- palette ---
const BG = [15, 23, 42, 255]; // slate-900
const WHITE = [226, 232, 240, 255]; // slate-200
const ORANGE = [246, 130, 31, 255]; // cloudflare orange

// --- geometry helpers (unit square coords) ---
function pointInTriangle(px, py, [x1, y1, x2, y2, x3, y3]) {
  const d1 = (px - x2) * (y1 - y2) - (x1 - x2) * (py - y2);
  const d2 = (px - x3) * (y2 - y3) - (x2 - x3) * (py - y3);
  const d3 = (px - x1) * (y3 - y1) - (x3 - x1) * (py - y1);
  const hasNeg = d1 < 0 || d2 < 0 || d3 < 0;
  const hasPos = d1 > 0 || d2 > 0 || d3 > 0;
  return !(hasNeg && hasPos);
}

const inRect = (px, py, x0, y0, x1, y1) => px >= x0 && px <= x1 && py >= y0 && py <= y1;

// right arrow (white): shaft + head
const arrowRight = (px, py) =>
  inRect(px, py, 0.24, 0.36, 0.64, 0.46) ||
  pointInTriangle(px, py, [0.64, 0.29, 0.64, 0.53, 0.78, 0.41]);
// left arrow (orange)
const arrowLeft = (px, py) =>
  inRect(px, py, 0.36, 0.54, 0.76, 0.64) ||
  pointInTriangle(px, py, [0.36, 0.47, 0.36, 0.71, 0.22, 0.59]);

function roundedRectCover(px, py) {
  // inset 0.04, corner radius 0.22
  const x0 = 0.04, y0 = 0.04, x1 = 0.96, y1 = 0.96, r = 0.22;
  const cx = Math.max(x0 + r, Math.min(px, x1 - r));
  const cy = Math.max(y0 + r, Math.min(py, y1 - r));
  const dx = px - cx, dy = py - cy;
  return dx * dx + dy * dy <= r * r || inRect(px, py, x0 + r, y0, x1 - r, y1) || inRect(px, py, x0, y0 + r, x1, y1 - r);
}

function sample(px, py) {
  if (!roundedRectCover(px, py)) return [0, 0, 0, 0];
  if (arrowRight(px, py)) return WHITE;
  if (arrowLeft(px, py)) return ORANGE;
  return BG;
}

function render(size) {
  const ss = size <= 48 ? 8 : 4;
  const rgba = Buffer.alloc(size * size * 4);
  for (let y = 0; y < size; y++) {
    for (let x = 0; x < size; x++) {
      let r = 0, g = 0, b = 0, a = 0;
      for (let sy = 0; sy < ss; sy++) {
        for (let sx = 0; sx < ss; sx++) {
          const px = (x + (sx + 0.5) / ss) / size;
          const py = (y + (sy + 0.5) / ss) / size;
          const [cr, cg, cb, ca] = sample(px, py);
          r += cr * ca; g += cg * ca; b += cb * ca; a += ca;
        }
      }
      const n = ss * ss;
      const i = (y * size + x) * 4;
      if (a === 0) { rgba[i] = rgba[i + 1] = rgba[i + 2] = rgba[i + 3] = 0; }
      else {
        rgba[i] = Math.round(r / a);
        rgba[i + 1] = Math.round(g / a);
        rgba[i + 2] = Math.round(b / a);
        rgba[i + 3] = Math.round(a / n);
      }
    }
  }
  return rgba;
}

// --- PNG encoder (RGBA8) ---
const CRC_TABLE = (() => {
  const t = new Int32Array(256);
  for (let n = 0; n < 256; n++) {
    let c = n;
    for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    t[n] = c;
  }
  return t;
})();
function crc32(buf) {
  let c = 0xffffffff;
  for (const b of buf) c = CRC_TABLE[(c ^ b) & 0xff] ^ (c >>> 8);
  return (c ^ 0xffffffff) >>> 0;
}
function chunk(type, data) {
  const len = Buffer.alloc(4);
  len.writeUInt32BE(data.length);
  const body = Buffer.concat([Buffer.from(type, 'ascii'), data]);
  const crc = Buffer.alloc(4);
  crc.writeUInt32BE(crc32(body));
  return Buffer.concat([len, body, crc]);
}
function encodePng(size, rgba) {
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(size, 0);
  ihdr.writeUInt32BE(size, 4);
  ihdr[8] = 8; // bit depth
  ihdr[9] = 6; // RGBA
  const stride = size * 4;
  const raw = Buffer.alloc((stride + 1) * size);
  for (let y = 0; y < size; y++) {
    raw[y * (stride + 1)] = 0; // filter: none
    rgba.copy(raw, y * (stride + 1) + 1, y * stride, (y + 1) * stride);
  }
  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    chunk('IHDR', ihdr),
    chunk('IDAT', zlib.deflateSync(raw, { level: 9 })),
    chunk('IEND', Buffer.alloc(0)),
  ]);
}

// --- ICO container with PNG entries (Vista+) ---
function encodeIco(entries) {
  // entry layout (16 bytes): width, height, colorCount, reserved, planes(2),
  // bitCount(2), bytesInResource(4), imageOffset(4)
  const header = Buffer.alloc(6);
  header.writeUInt16LE(1, 2); // type: icon
  header.writeUInt16LE(entries.length, 4);
  const dir = Buffer.alloc(16 * entries.length);
  let offset = 6 + 16 * entries.length;
  entries.forEach((e, i) => {
    const base = i * 16;
    dir[base] = e.size >= 256 ? 0 : e.size;
    dir[base + 1] = e.size >= 256 ? 0 : e.size;
    dir[base + 2] = 0; // color count
    dir[base + 3] = 0; // reserved
    dir.writeUInt16LE(1, base + 4); // color planes
    dir.writeUInt16LE(32, base + 6); // bits per pixel
    dir.writeUInt32LE(e.png.length, base + 8);
    dir.writeUInt32LE(offset, base + 12);
    offset += e.png.length;
  });
  return Buffer.concat([header, dir, ...entries.map((e) => e.png)]);
}

const sizes = [16, 32, 48, 256];
const pngs = new Map(sizes.map((s) => [s, encodePng(s, render(s))]));
fs.writeFileSync(path.join(OUT, 'icon.ico'), encodeIco(sizes.map((s) => ({ size: s, png: pngs.get(s) }))));
fs.writeFileSync(path.join(OUT, 'icon.png'), pngs.get(256));
fs.writeFileSync(path.join(OUT, 'icon_32.rgba'), render(32));
console.log('icons written to', OUT, fs.readdirSync(OUT).join(', '));
