// Renders a scene to stills, annotated shots and video.
//
// Speed: one Chrome per worker, CDP capture, one ffmpeg segment per worker,
// joined without re-encoding.
//
// Banding: frames are captured at 2x, downscaled at 16 bits per channel, and
// error-diffusion dithered to 8-bit 4:2:0, so dark background gradients keep
// their in-between shades as fine dither instead of rings. -tune grain and
// aq-mode=3 stop x264 from smoothing that dither away.
import { chromium } from 'playwright-core';
import sharp from 'sharp';
import { spawn, execFileSync } from 'node:child_process';
import { mkdirSync, writeFileSync, rmSync } from 'node:fs';
import { dirname, join, basename } from 'node:path';
import { pathToFileURL } from 'node:url';

const SCALE = 2;
const SIZE = { width: 1920, height: 1080 };
const CLIP = { x: 0, y: 0, ...SIZE, scale: SCALE };
const MARK = '#ff2d6f';

export const outDir = (scene) => join(dirname(scene), 'out');

async function openPage(scene) {
  // Separate browsers: contexts in one browser share the renderer and barely scale.
  const browser = await chromium.launch({
    ...(process.env.CHROME ? { executablePath: process.env.CHROME } : { channel: 'chrome' }),
    args: ['--allow-file-access-from-files'],
  });
  const ctx = await browser.newContext({ viewport: SIZE, deviceScaleFactor: SCALE });
  const page = await ctx.newPage();
  page.on('console', (m) => m.type() === 'error' && console.error('page:', m.text()));
  page.on('pageerror', (e) => console.error('pageerror:', e.message));
  await page.goto(pathToFileURL(scene).href);
  await page.evaluate(() => window.ready);
  const cdp = await ctx.newCDPSession(page);
  // captureBeyondViewport: otherwise CDP grabs the real headless window,
  // which is shorter than the viewport. clip.scale is relative to CSS px.
  const capture = async () => Buffer.from((await cdp.send('Page.captureScreenshot', {
    format: 'png', optimizeForSpeed: true, captureBeyondViewport: true, clip: CLIP,
  })).data, 'base64');
  const seek = (t) => page.evaluate((t) => window.seek(t), t);
  return { browser, page, capture, seek };
}

// Chrome sometimes never resolves close(); the frames are done by then.
const closeBrowser = (b) => Promise.race([b.close(), new Promise((r) => setTimeout(r, 5000))]);
const clamp = (v, lo, hi) => Math.min(hi, Math.max(lo, v));
const downscale = (buf) => sharp(buf).resize(SIZE.width, SIZE.height, { kernel: 'lanczos3' });

export async function stills(scene, times) {
  const w = await openPage(scene), out = outDir(scene), files = [];
  mkdirSync(out, { recursive: true });
  for (const t of times) {
    await w.seek(t);
    const file = join(out, `still-${t}.png`);
    await downscale(await w.capture()).toFile(file);
    files.push(file);
  }
  await closeBrowser(w.browser);
  return files;
}

// One frame with a region outlined, or a point circled when w and h are 0.
// Without a region, the plain frame. With crop, a region is cut out at the
// capture's 2x scale instead of outlined, so small text stays legible.
export async function shot(scene, t, out, rect, { crop = false } = {}) {
  const w = await openPage(scene);
  try {
    await w.seek(t);
    mkdirSync(dirname(out), { recursive: true });
    if (crop && rect && (rect.w || rect.h)) {
      const x = clamp(Math.round(rect.x), 0, SIZE.width - 1), y = clamp(Math.round(rect.y), 0, SIZE.height - 1);
      const width = clamp(Math.round(rect.w), 1, SIZE.width - x), height = clamp(Math.round(rect.h), 1, SIZE.height - y);
      await sharp(await w.capture()).extract({ left: x * SCALE, top: y * SCALE, width: width * SCALE, height: height * SCALE }).toFile(out);
      return out;
    }
    const mark = !rect ? '' : rect.w || rect.h
      ? `<rect x="${rect.x}" y="${rect.y}" width="${rect.w}" height="${rect.h}" rx="6" fill="none" stroke="${MARK}" stroke-width="5"/>`
      : `<circle cx="${rect.x}" cy="${rect.y}" r="22" fill="none" stroke="${MARK}" stroke-width="5"/>`;
    const svg = Buffer.from(`<svg xmlns="http://www.w3.org/2000/svg" width="${SIZE.width}" height="${SIZE.height}">${mark}</svg>`);
    await downscale(await w.capture()).composite([{ input: svg }]).toFile(out);
  } finally {
    await closeBrowser(w.browser);
  }
  return out;
}

// opts: { name, fps, crf, width, workers, start, frames, vf }
export async function video(scene, opts = {}) {
  const workers = await Promise.all(Array.from({ length: opts.workers ?? 4 }, () => openPage(scene)));
  const meta = await workers[0].page.evaluate(() => ({ duration: window.DURATION, fps: window.FPS }));
  const fps = opts.fps ?? meta.fps ?? 60;
  const start = opts.start ?? 0;
  const frames = opts.frames ?? Math.round((meta.duration - start) * fps);
  const per = Math.ceil(frames / workers.length);
  const dir = outDir(scene), name = opts.name ?? basename(scene).replace(/\.html?$/, '');
  mkdirSync(dir, { recursive: true });
  const vf = opts.vf ?? [
    'format=rgb48le',
    `scale=${opts.width ?? SIZE.width}:-2:flags=lanczos+accurate_rnd`,
    'scale=out_color_matrix=bt709:out_range=tv:flags=accurate_rnd+full_chroma_int:sws_dither=ed',
    'format=yuv420p',
  ].join(',');
  const encodeArgs = (out) => ['-loglevel', 'error', '-y', '-f', 'image2pipe', '-framerate', String(fps), '-i', '-',
    '-vf', vf, '-c:v', 'libx264', '-preset', 'slow', '-crf', String(opts.crf ?? 14), '-tune', 'grain',
    '-x264-params', 'aq-mode=3', '-pix_fmt', 'yuv420p',
    '-colorspace', 'bt709', '-color_primaries', 'bt709', '-color_trc', 'bt709', '-color_range', 'tv', out];
  const segs = workers.map((_, k) => join(dir, `.${name}-seg${k}.mp4`));
  let done = 0;
  await Promise.all(workers.map(async (w, k) => {
    const ff = spawn('ffmpeg', encodeArgs(segs[k]), { stdio: ['pipe', 'inherit', 'inherit'] });
    // Listen before writing: an encoder can exit before the last frame is
    // written, and a late listener would wait forever.
    const closed = new Promise((r) => ff.once('close', r));
    for (let i = k * per; i < Math.min(frames, (k + 1) * per); i++) {
      await w.seek(start + i / fps);
      const buf = await w.capture();
      if (!ff.stdin.write(buf)) await new Promise((r) => ff.stdin.once('drain', r));
      if (++done % 120 === 0) process.stdout.write(`${done}/${frames}\n`);
    }
    ff.stdin.end();
    const code = await closed;
    if (code !== 0) throw new Error(`ffmpeg segment ${k} exited with ${code}`);
  }));
  await Promise.all(workers.map((w) => closeBrowser(w.browser)));
  const list = join(dir, `.${name}-segs.txt`), out = join(dir, `${name}.mp4`);
  writeFileSync(list, segs.map((s) => `file '${basename(s)}'`).join('\n'));
  execFileSync('ffmpeg', ['-loglevel', 'error', '-y', '-f', 'concat', '-safe', '0', '-i', list, '-c', 'copy', '-movflags', '+faststart', out]);
  for (const f of [...segs, list]) rmSync(f);
  return out;
}
