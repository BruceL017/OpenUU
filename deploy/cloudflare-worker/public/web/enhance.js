// GPU Video Enhancer for OpenUU Web Client (Main Workbench, Document PiP, and Pop-Out Windows).
//
// Runs 100% on the local GPU via WebGL2 (zero extra network bandwidth, zero CPU readback):
// 1. Upscaling (when display device pixels > stream pixels): 9-tap bilinear 4x4 Catmull-Rom bicubic
//    interpolation clamped to the local 2x2 texel min/max neighborhood to eliminate ringing halos around text.
// 2. Sharpening (both upscaled and 1:1): AMD CAS-inspired Contrast-Adaptive Sharpening applied strictly to
//    BT.709 Luma (Y), leaving 4:2:0 subsampled chroma untouched so UI text never exhibits color fringing.
// 3. Automatic fallback: falls back cleanly to high-quality 2D canvas drawing if WebGL2 is unavailable or lost.

export const ENHANCE_LEVELS = ["off", "low", "medium", "high"];
export const ENHANCE_STORAGE_KEY = "openuu_web_enhance_v1";

/**
 * CAS peak weights tuned for compressed H.264/HEVC desktop UI content:
 * low ≈ 0.3x, medium ≈ 0.7x (default), high ≈ 1.3x.
 */
export const CAS_PEAK = {
  off: 0,
  low: -0.06,
  medium: -0.10,
  high: -0.14,
};

export function normalizeEnhanceLevel(raw) {
  return ENHANCE_LEVELS.includes(raw) ? raw : "medium";
}

/**
 * Fits `fw x fh` proportionally inside `maxW x maxH` device pixels, rounded to integer device pixels.
 */
export function fitDeviceSize(fw, fh, maxW, maxH) {
  if (!(fw > 0 && fh > 0) || !(maxW > 0 && maxH > 0)) {
    return { w: Math.max(1, Math.round(fw || 1)), h: Math.max(1, Math.round(fh || 1)) };
  }
  const scale = Math.min(maxW / fw, maxH / fh);
  return {
    w: Math.max(1, Math.round(fw * scale)),
    h: Math.max(1, Math.round(fh * scale)),
  };
}

/**
 * Determines target backing canvas dimensions (in physical device pixels) and whether GPU enhancement runs.
 * Skips enhancement when downscaling (`size.w < fw || size.h < fh`) so minified thumbnails are not over-sharpened.
 */
export function computeRenderPlan(fw, fh, displayCssW, displayCssH, dpr = 1, level = "medium") {
  const normLevel = normalizeEnhanceLevel(level);
  if (normLevel === "off" || !(fw > 0 && fh > 0)) {
    return { w: fw, h: fh, enhance: false, upscaled: false, level: normLevel };
  }
  const safeDpr = Number.isFinite(dpr) && dpr > 0 ? Math.min(4, dpr) : 1;
  const devW = displayCssW > 0 ? Math.round(displayCssW * safeDpr) : fw;
  const devH = displayCssH > 0 ? Math.round(displayCssH * safeDpr) : fh;
  const size = devW > 0 && devH > 0 ? fitDeviceSize(fw, fh, devW, devH) : { w: fw, h: fh };
  if (size.w < fw || size.h < fh) {
    return { w: fw, h: fh, enhance: false, upscaled: false, level: normLevel };
  }
  return {
    w: size.w,
    h: size.h,
    enhance: true,
    upscaled: size.w > fw || size.h > fh,
    level: normLevel,
  };
}

const VERTEX_SHADER = `#version 300 es
void main() {
  vec2 p = vec2(float((gl_VertexID << 1) & 2), float(gl_VertexID & 2));
  gl_Position = vec4(p * 2.0 - 1.0, 0.0, 1.0);
}`;

// Pass 1: 9-tap bilinear 4x4 Catmull-Rom upscale clamped to local 2x2 neighborhood min/max (anti-ringing)
const UPSCALE_SHADER = `#version 300 es
precision highp float;
uniform sampler2D src;
uniform vec2 srcSize;
uniform vec2 ratio;
out vec4 color;
void main() {
  vec2 pos = gl_FragCoord.xy * ratio;
  vec2 t1 = floor(pos - 0.5) + 0.5;
  vec2 f = pos - t1;
  vec2 w0 = f * (-0.5 + f * (1.0 - 0.5 * f));
  vec2 w1 = 1.0 + f * f * (-2.5 + 1.5 * f);
  vec2 w2 = f * (0.5 + f * (2.0 - 1.5 * f));
  vec2 w3 = f * f * (-0.5 + 0.5 * f);
  vec2 w12 = w1 + w2;
  vec2 t0 = (t1 - 1.0) / srcSize;
  vec2 t3 = (t1 + 2.0) / srcSize;
  vec2 t12 = (t1 + w2 / w12) / srcSize;
  vec3 c =
      (texture(src, vec2(t0.x, t0.y)).rgb * w0.x + texture(src, vec2(t12.x, t0.y)).rgb * w12.x
        + texture(src, vec2(t3.x, t0.y)).rgb * w3.x) * w0.y
    + (texture(src, vec2(t0.x, t12.y)).rgb * w0.x + texture(src, vec2(t12.x, t12.y)).rgb * w12.x
        + texture(src, vec2(t3.x, t12.y)).rgb * w3.x) * w12.y
    + (texture(src, vec2(t0.x, t3.y)).rgb * w0.x + texture(src, vec2(t12.x, t3.y)).rgb * w12.x
        + texture(src, vec2(t3.x, t3.y)).rgb * w3.x) * w3.y;
  ivec2 i = ivec2(floor(t1));
  ivec2 m = ivec2(srcSize) - 1;
  vec3 a = texelFetch(src, clamp(i, ivec2(0), m), 0).rgb;
  vec3 b = texelFetch(src, clamp(i + ivec2(1, 0), ivec2(0), m), 0).rgb;
  vec3 d = texelFetch(src, clamp(i + ivec2(0, 1), ivec2(0), m), 0).rgb;
  vec3 e = texelFetch(src, clamp(i + ivec2(1, 1), ivec2(0), m), 0).rgb;
  color = vec4(clamp(c, min(min(a, b), min(d, e)), max(max(a, b), max(d, e))), 1.0);
}`;

// Pass 2: Luma-only Contrast-Adaptive Sharpening (BT.709 Y) + Y-flip to match 2D canvas top-left origin
const SHARPEN_SHADER = `#version 300 es
precision highp float;
uniform sampler2D img;
uniform float peak;
out vec4 color;
const vec3 LUMA_BT709 = vec3(0.2126, 0.7152, 0.0722);
ivec2 maxCoord;
float sampleLuma(ivec2 p) {
  return dot(texelFetch(img, clamp(p, ivec2(0), maxCoord), 0).rgb, LUMA_BT709);
}
void main() {
  ivec2 size = textureSize(img, 0);
  maxCoord = size - 1;
  ivec2 p = ivec2(int(gl_FragCoord.x), size.y - 1 - int(gl_FragCoord.y));
  vec3 rgb = texelFetch(img, p, 0).rgb;
  float e = dot(rgb, LUMA_BT709);
  float a = sampleLuma(p + ivec2(-1, -1)), b = sampleLuma(p + ivec2(0, -1)), c = sampleLuma(p + ivec2(1, -1));
  float d = sampleLuma(p + ivec2(-1, 0)), f = sampleLuma(p + ivec2(1, 0));
  float g = sampleLuma(p + ivec2(-1, 1)), h = sampleLuma(p + ivec2(0, 1)), i = sampleLuma(p + ivec2(1, 1));
  float mn = min(min(min(d, e), min(f, b)), h);
  mn += min(mn, min(min(a, c), min(g, i)));
  float mx = max(max(max(d, e), max(f, b)), h);
  mx += max(mx, max(max(a, c), max(g, i)));
  float amp = sqrt(clamp(min(mn, 2.0 - mx) / max(mx, 1e-5), 0.0, 1.0));
  float w = amp * peak;
  float l = (e + w * (b + d + f + h)) / (1.0 + 4.0 * w);
  color = vec4(clamp(rgb + (l - e), 0.0, 1.0), 1.0);
}`;

function compileProgram(gl, fragmentSrc) {
  const prog = gl.createProgram();
  if (!prog) throw new Error("createProgram failed");
  for (const [type, src] of [
    [gl.VERTEX_SHADER, VERTEX_SHADER],
    [gl.FRAGMENT_SHADER, fragmentSrc],
  ]) {
    const sh = gl.createShader(type);
    if (!sh) throw new Error("createShader failed");
    gl.shaderSource(sh, src);
    gl.compileShader(sh);
    if (!gl.getShaderParameter(sh, gl.COMPILE_STATUS) && !gl.isContextLost()) {
      throw new Error(`shader compile error: ${gl.getShaderInfoLog(sh)}`);
    }
    gl.attachShader(prog, sh);
  }
  gl.linkProgram(prog);
  if (!gl.getProgramParameter(prog, gl.LINK_STATUS) && !gl.isContextLost()) {
    throw new Error(`program link error: ${gl.getProgramInfoLog(prog)}`);
  }
  return prog;
}

function createTexture(gl, filter) {
  const tex = gl.createTexture();
  if (!tex) throw new Error("createTexture failed");
  gl.bindTexture(gl.TEXTURE_2D, tex);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, filter);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, filter);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
  return tex;
}

function createScratchSurface() {
  if (typeof OffscreenCanvas === "function") {
    return new OffscreenCanvas(16, 16);
  }
  if (typeof document !== "undefined") {
    const c = document.createElement("canvas");
    c.width = 16;
    c.height = 16;
    return c;
  }
  throw new Error("no canvas surface available");
}

class WebGL2Enhancer {
  constructor() {
    this.canvas = createScratchSurface();
    const gl = this.canvas.getContext("webgl2", {
      alpha: false,
      antialias: false,
      depth: false,
      stencil: false,
      premultipliedAlpha: false,
      preserveDrawingBuffer: false,
    });
    if (!gl) throw new Error("WebGL2 unavailable");
    this.gl = gl;
    this.upscaleProg = compileProgram(gl, UPSCALE_SHADER);
    this.sharpenProg = compileProgram(gl, SHARPEN_SHADER);
    this.u = {
      src: gl.getUniformLocation(this.upscaleProg, "src"),
      srcSize: gl.getUniformLocation(this.upscaleProg, "srcSize"),
      ratio: gl.getUniformLocation(this.upscaleProg, "ratio"),
      img: gl.getUniformLocation(this.sharpenProg, "img"),
      peak: gl.getUniformLocation(this.sharpenProg, "peak"),
    };
    this.srcTex = createTexture(gl, gl.LINEAR);
    this.midTex = createTexture(gl, gl.NEAREST);
    this.fbo = gl.createFramebuffer();
    this.maxSize = Math.min(
      gl.getParameter(gl.MAX_TEXTURE_SIZE) || 4096,
      gl.getParameter(gl.MAX_RENDERBUFFER_SIZE) || 4096
    );
    this.midW = 0;
    this.midH = 0;
    gl.pixelStorei(gl.UNPACK_FLIP_Y_WEBGL, false);
    gl.pixelStorei(gl.UNPACK_PREMULTIPLY_ALPHA_WEBGL, false);
    gl.bindVertexArray(gl.createVertexArray());
  }

  get lost() {
    return this.gl.isContextLost();
  }

  render(frameSource, fw, fh, targetW, targetH, level) {
    const gl = this.gl;
    if (
      fw > this.maxSize ||
      fh > this.maxSize ||
      targetW > this.maxSize ||
      targetH > this.maxSize
    ) {
      return null;
    }
    if (this.canvas.width !== targetW || this.canvas.height !== targetH) {
      this.canvas.width = targetW;
      this.canvas.height = targetH;
    }
    gl.activeTexture(gl.TEXTURE0);
    gl.bindTexture(gl.TEXTURE_2D, this.srcTex);
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA8, gl.RGBA, gl.UNSIGNED_BYTE, frameSource);

    let passInput = this.srcTex;
    if (targetW !== fw || targetH !== fh) {
      if (this.midW !== targetW || this.midH !== targetH) {
        gl.bindTexture(gl.TEXTURE_2D, this.midTex);
        gl.texImage2D(
          gl.TEXTURE_2D,
          0,
          gl.RGBA8,
          targetW,
          targetH,
          0,
          gl.RGBA,
          gl.UNSIGNED_BYTE,
          null
        );
        gl.bindFramebuffer(gl.FRAMEBUFFER, this.fbo);
        gl.framebufferTexture2D(
          gl.FRAMEBUFFER,
          gl.COLOR_ATTACHMENT0,
          gl.TEXTURE_2D,
          this.midTex,
          0
        );
        this.midW = targetW;
        this.midH = targetH;
        gl.bindTexture(gl.TEXTURE_2D, this.srcTex);
      }
      gl.bindFramebuffer(gl.FRAMEBUFFER, this.fbo);
      gl.viewport(0, 0, targetW, targetH);
      gl.useProgram(this.upscaleProg);
      gl.uniform1i(this.u.src, 0);
      gl.uniform2f(this.u.srcSize, fw, fh);
      gl.uniform2f(this.u.ratio, fw / targetW, fh / targetH);
      gl.drawArrays(gl.TRIANGLES, 0, 3);
      passInput = this.midTex;
    }

    gl.bindFramebuffer(gl.FRAMEBUFFER, null);
    gl.viewport(0, 0, targetW, targetH);
    gl.bindTexture(gl.TEXTURE_2D, passInput);
    gl.useProgram(this.sharpenProg);
    gl.uniform1i(this.u.img, 0);
    gl.uniform1f(this.u.peak, CAS_PEAK[level] ?? CAS_PEAK.medium);
    gl.drawArrays(gl.TRIANGLES, 0, 3);
    if (gl.isContextLost()) throw new Error("WebGL2 context lost");
    return this.canvas;
  }
}

const MAX_WEBGL_FAILURES = 3;
let sharedEnhancer = null;
let enhancerFailures = 0;

function enhanceOnGpu(frameSource, fw, fh, targetW, targetH, level) {
  if (enhancerFailures >= MAX_WEBGL_FAILURES) return null;
  if (sharedEnhancer?.lost) sharedEnhancer = null;
  try {
    sharedEnhancer ??= new WebGL2Enhancer();
    const out = sharedEnhancer.render(frameSource, fw, fh, targetW, targetH, level);
    enhancerFailures = 0;
    return out;
  } catch (err) {
    sharedEnhancer = null;
    enhancerFailures += 1;
    if (enhancerFailures === 1) {
      console.warn("[OpenUU Enhance] WebGL2 unavailable, falling back to 2D canvas:", err);
    }
    return null;
  }
}

/**
 * Paints a decoded `VideoFrame` (or `ImageBitmap` / `HTMLCanvasElement`) onto `canvas` (`ctx2d`),
 * running GPU Catmull-Rom + Luma-CAS enhancement when enabled and appropriate.
 * Returns `{ enhanced: boolean, upscaled: boolean, width: number, height: number }`.
 */
export function paintVideoSource(
  canvas,
  ctx2d,
  frameSource,
  {
    fw = 0,
    fh = 0,
    displayCssW = 0,
    displayCssH = 0,
    dpr = typeof window !== "undefined" ? window.devicePixelRatio || 1 : 1,
    level = "medium",
  } = {}
) {
  const srcW = fw || frameSource?.displayWidth || frameSource?.codedWidth || frameSource?.width || 0;
  const srcH = fh || frameSource?.displayHeight || frameSource?.codedHeight || frameSource?.height || 0;
  if (!(srcW > 0 && srcH > 0) || !canvas || !ctx2d || !frameSource) {
    return { enhanced: false, upscaled: false, width: 0, height: 0 };
  }

  const plan = computeRenderPlan(srcW, srcH, displayCssW, displayCssH, dpr, level);
  if (plan.enhance) {
    const glSurface = enhanceOnGpu(frameSource, srcW, srcH, plan.w, plan.h, plan.level);
    if (glSurface) {
      try {
        if (canvas.width !== plan.w || canvas.height !== plan.h) {
          canvas.width = plan.w;
          canvas.height = plan.h;
        }
        ctx2d.drawImage(glSurface, 0, 0);
        return { enhanced: true, upscaled: plan.upscaled, width: plan.w, height: plan.h };
      } catch {
        enhancerFailures = MAX_WEBGL_FAILURES;
      }
    }
  }

  if (canvas.width !== srcW || canvas.height !== srcH) {
    canvas.width = srcW;
    canvas.height = srcH;
  }
  ctx2d.imageSmoothingEnabled = true;
  if ("imageSmoothingQuality" in ctx2d) {
    ctx2d.imageSmoothingQuality = "high";
  }
  ctx2d.drawImage(frameSource, 0, 0);
  return { enhanced: false, upscaled: false, width: srcW, height: srcH };
}
