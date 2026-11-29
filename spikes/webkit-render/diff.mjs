// Compares WebKit 2x stills with Chrome stills of the same times.
//   bun diff.mjs <chrome-dir> <webkit-dir> <out-dir> <t>...
// Chrome stills are out/still-<t>.png (1x, lanczos3 from 2x). WebKit stills
// are webkit-<t>.png at 2x and get the same downscale. Writes, per time,
// <out>/<t>.png: Chrome | WebKit | |difference| x4, and prints statistics.
import sharp from 'sharp';
import { mkdirSync } from 'node:fs';
import { join } from 'node:path';

const [chromeDir, webkitDir, outDir, ...times] = process.argv.slice(2);
mkdirSync(outDir, { recursive: true });
const W = 1920, H = 1080;
const raw = (img) => img.removeAlpha().raw().toBuffer();

console.log('t      mean   p99  max  >8(%)  >32(%)');
for (const t of times) {
  const a = await raw(sharp(join(chromeDir, `still-${t}.png`)));
  const wk = await sharp(join(webkitDir, `webkit-${t}.png`)).resize(W, H, { kernel: 'lanczos3' }).png().toBuffer();
  const b = await raw(sharp(wk));
  const d = Buffer.alloc(a.length);
  const per = new Uint8Array(W * H);
  let sum = 0;
  for (let i = 0; i < a.length; i++) {
    const v = Math.abs(a[i] - b[i]);
    d[i] = Math.min(255, v * 4);
    sum += v;
    const p = (i / 3) | 0;
    if (v > per[p]) per[p] = v;
  }
  const sorted = Uint8Array.from(per).sort();
  const over = (k) => ((100 * per.filter((v) => v > k).length) / per.length).toFixed(2);
  console.log(
    `${String(t).padEnd(6)} ${(sum / a.length).toFixed(3).padStart(5)} ${String(sorted[Math.floor(per.length * 0.99)]).padStart(5)} ${String(sorted[per.length - 1]).padStart(4)} ${over(8).padStart(6)} ${over(32).padStart(7)}`,
  );
  const diff = await sharp(d, { raw: { width: W, height: H, channels: 3 } }).png().toBuffer();
  await sharp({ create: { width: W * 3, height: H, channels: 3, background: '#000' } })
    .composite([
      { input: join(chromeDir, `still-${t}.png`), left: 0, top: 0 },
      { input: wk, left: W, top: 0 },
      { input: diff, left: 2 * W, top: 0 },
    ])
    .png()
    .toFile(join(outDir, `${t}.png`));
}
