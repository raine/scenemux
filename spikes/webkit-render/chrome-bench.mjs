// Chrome capture cost per frame, without encoding: the same launch, seek and
// CDP capture as src/render.mjs, with k Chromes splitting the frames.
//   bun chrome-bench.mjs <scene.html> <start> <frames> <workers>
import { chromium } from 'playwright-core';
import { pathToFileURL } from 'node:url';

const [scene, start, frames, workers] = process.argv.slice(2);
const n = Number(frames), k = Number(workers);
const CLIP = { x: 0, y: 0, width: 1920, height: 1080, scale: 2 };

async function open() {
  const browser = await chromium.launch({ channel: 'chrome', args: ['--allow-file-access-from-files'] });
  const ctx = await browser.newContext({ viewport: { width: 1920, height: 1080 }, deviceScaleFactor: 2 });
  const page = await ctx.newPage();
  await page.goto(pathToFileURL(scene).href);
  await page.evaluate(() => window.ready);
  return { browser, page, cdp: await ctx.newCDPSession(page) };
}

const t0 = performance.now();
const ws = await Promise.all(Array.from({ length: k }, open));
const fps = (await ws[0].page.evaluate(() => window.FPS)) ?? 60;
const t1 = performance.now();
let seek = 0, cap = 0;
const per = Math.ceil(n / k);
await Promise.all(ws.map(async (w, j) => {
  for (let i = j * per; i < Math.min(n, (j + 1) * per); i++) {
    const a = performance.now();
    await w.page.evaluate((t) => window.seek(t), Number(start) + i / fps);
    const b = performance.now();
    await w.cdp.send('Page.captureScreenshot', { format: 'png', optimizeForSpeed: true, captureBeyondViewport: true, clip: CLIP });
    seek += b - a;
    cap += performance.now() - b;
  }
}));
const t2 = performance.now();
console.log(`chrome frames=${n} workers=${k} open=${(t1 - t0).toFixed(0)}ms capture=${(t2 - t1).toFixed(0)}ms (${((t2 - t1) / n).toFixed(1)} ms/frame wall) | per frame per worker: seek=${(seek / n).toFixed(1)} capture=${(cap / n).toFixed(1)}`);
await Promise.all(ws.map((w) => Promise.race([w.browser.close(), new Promise((r) => setTimeout(r, 5000))])));
process.exit(0);
