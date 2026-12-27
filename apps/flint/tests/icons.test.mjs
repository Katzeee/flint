import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";

const asset = (name) => readFileSync(new URL("../" + name, import.meta.url));

// Flint stores a separate 8-bit RGBA PNG in each ICO slot.
function frames(file) {
  const ico = asset(file);
  assert.equal(ico.readUInt32LE(0), 0x00010000, file);
  const result = new Map();
  const count = ico.readUInt16LE(4);
  for (let i = 0; i < count; i++) {
    const entry = 6 + i * 16;
    const size = ico[entry] || 256;
    const length = ico.readUInt32LE(entry + 8);
    const start = ico.readUInt32LE(entry + 12);
    const png = ico.subarray(start, start + length);
    const label = file + " at " + size + " px";
    assert.equal(result.has(size), false, label);
    assert.equal(ico[entry + 1] || 256, size, label);
    assert.equal(ico.readUInt16LE(entry + 6), 32, label);
    assert.equal(png.length, length, label);
    assert.equal(png.toString("hex", 0, 8), "89504e470d0a1a0a", label);
    assert.equal(png.readUInt32BE(16), size, label);
    assert.equal(png.readUInt32BE(20), size, label);
    assert.equal(png.readUInt16BE(24), 0x0806, label);
    result.set(size, png);
  }
  return result;
}

test("Windows icon covers Flint's display scales and matches the window, tray and favicon", () => {
  const app = frames("src-tauri/icons/icon.ico");
  // Tauri recommends 32 px first. Preserve the extra fractional-DPI sizes used by Windows.
  assert.equal(app.keys().next().value, 32);
  for (const size of [16, 20, 24, 30, 32, 36, 40, 48, 60, 64, 72, 80, 96, 128, 256]) {
    assert.ok(app.has(size), "Missing " + size + " px app icon");
  }
  assert.deepEqual(asset("src-tauri/icons/icon.png"), app.get(256));
  assert.deepEqual(asset("src-tauri/icons/32x32.png"), app.get(32));
  const favicon = frames("public/favicon.ico");
  assert.ok(favicon.has(16) && favicon.has(32));
  for (const [size, png] of favicon) assert.deepEqual(png, app.get(size));
});
