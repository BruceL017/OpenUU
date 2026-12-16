import test from "node:test";
import assert from "node:assert/strict";
import {
  CAS_PEAK,
  ENHANCE_LEVELS,
  computeRenderPlan,
  fitDeviceSize,
  normalizeEnhanceLevel,
  paintVideoSource,
} from "../public/web/enhance.js";

test("normalizeEnhanceLevel accepts valid modes and defaults to medium", () => {
  for (const lvl of ENHANCE_LEVELS) {
    assert.equal(normalizeEnhanceLevel(lvl), lvl);
  }
  assert.equal(normalizeEnhanceLevel(""), "medium");
  assert.equal(normalizeEnhanceLevel("invalid"), "medium");
  assert.equal(normalizeEnhanceLevel(null), "medium");
  assert.equal(CAS_PEAK.off, 0);
  assert.ok(CAS_PEAK.high < CAS_PEAK.medium && CAS_PEAK.medium < CAS_PEAK.low);
});

test("fitDeviceSize preserves aspect ratio at integer device pixels", () => {
  assert.deepEqual(fitDeviceSize(1280, 720, 2560, 1440), { w: 2560, h: 1440 });
  assert.deepEqual(fitDeviceSize(1280, 720, 2560, 1600), { w: 2560, h: 1440 });
  assert.deepEqual(fitDeviceSize(900, 600, 1800, 1200), { w: 1800, h: 1200 });
});

test("computeRenderPlan enables GPU Catmull-Rom + Luma-CAS on upscaling and 1:1, skips on downscale or off", () => {
  // 1280x720 WAN stream displayed in 1280x720 CSS box on 2x Retina (2560x1440 device pixels) -> upscale + sharpen
  const retinaUpscale = computeRenderPlan(1280, 720, 1280, 720, 2, "medium");
  assert.deepEqual(retinaUpscale, {
    w: 2560,
    h: 1440,
    enhance: true,
    upscaled: true,
    level: "medium",
  });

  // 1800x1200 2x Retina stream displayed in 900x600 CSS box on 2x Retina -> 1:1 Luma-CAS sharpen only (no upscale pass)
  const native1to1 = computeRenderPlan(1800, 1200, 900, 600, 2, "high");
  assert.deepEqual(native1to1, {
    w: 1800,
    h: 1200,
    enhance: true,
    upscaled: false,
    level: "high",
  });

  // 2560x1440 stream fit into smaller 960x540 CSS box on 1x display (960x540 device pixels) -> downscaling, skip enhance
  const downscaled = computeRenderPlan(2560, 1440, 960, 540, 1, "medium");
  assert.deepEqual(downscaled, {
    w: 2560,
    h: 1440,
    enhance: false,
    upscaled: false,
    level: "medium",
  });

  // Explicit off -> always keep source dimensions without GPU enhance
  const offPlan = computeRenderPlan(1280, 720, 1280, 720, 2, "off");
  assert.deepEqual(offPlan, {
    w: 1280,
    h: 720,
    enhance: false,
    upscaled: false,
    level: "off",
  });
});

test("paintVideoSource falls back cleanly to high-quality 2D canvas in non-WebGL2 environments", () => {
  const draws = [];
  const canvas = { width: 0, height: 0 };
  const ctx2d = {
    imageSmoothingEnabled: false,
    imageSmoothingQuality: "low",
    drawImage(src, x, y) {
      draws.push({ src, x, y, w: canvas.width, h: canvas.height });
    },
  };
  const fakeFrame = { displayWidth: 1280, displayHeight: 800 };

  const res = paintVideoSource(canvas, ctx2d, fakeFrame, {
    displayCssW: 1280,
    displayCssH: 800,
    dpr: 2,
    level: "medium",
  });

  assert.equal(res.enhanced, false);
  assert.equal(res.width, 1280);
  assert.equal(res.height, 800);
  assert.equal(canvas.width, 1280);
  assert.equal(canvas.height, 800);
  assert.equal(ctx2d.imageSmoothingEnabled, true);
  assert.equal(ctx2d.imageSmoothingQuality, "high");
  assert.equal(draws.length, 1);
  assert.equal(draws[0].src, fakeFrame);
});
