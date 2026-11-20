// Builds one self-contained HTML file: the player with the scene inlined,
// along with the scene's local stylesheets, scripts and assets, so it opens
// from disk with no server.
import { execFileSync } from 'node:child_process';
import { readFileSync, writeFileSync, mkdtempSync, existsSync, mkdirSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, dirname, resolve, extname, basename } from 'node:path';
import { outDir } from './render.mjs';

const MIME = {
  png: 'image/png', jpg: 'image/jpeg', jpeg: 'image/jpeg', gif: 'image/gif', webp: 'image/webp', svg: 'image/svg+xml',
  ttf: 'font/ttf', otf: 'font/otf', woff: 'font/woff', woff2: 'font/woff2', mp3: 'audio/mpeg', wav: 'audio/wav',
};
const FONTS = new Set(['ttf', 'otf', 'woff', 'woff2']);
// A relative path to an asset, quoted or inside url().
const ASSET = new RegExp(`(?<=["'\`(])((?:\\.{1,2}/)?[\\w@%.~-]+(?:/[\\w@%.~-]+)*\\.(?:${Object.keys(MIME).join('|')}))(?=["'\`)?#])`, 'g');
const isLocal = (u) => !/^(?:[a-z]+:|\/\/|#)/i.test(u);

export function build(scene, { out, subset = false, viewer = false } = {}) {
  const base = dirname(scene);
  const tmp = mkdtempSync(join(tmpdir(), 'scenemux-'));
  const fonts = [];
  const unresolved = new Set();

  const dataUri = (file) => {
    const ext = extname(file).slice(1).toLowerCase();
    if (subset && FONTS.has(ext)) { const i = fonts.push(file) - 1; return `@@FONT${i}@@`; }
    return `data:${MIME[ext]};base64,${readFileSync(file).toString('base64')}`;
  };
  // Asset paths in text, resolved against dir.
  const inlineAssets = (text, dir) => text.replace(ASSET, (ref) => {
    const file = resolve(dir, decodeURIComponent(ref));
    if (existsSync(file)) return dataUri(file);
    unresolved.add(ref);
    return ref;
  });
  const read = (file) => readFileSync(file, 'utf8');
  const safeScript = (js) => js.replaceAll('</script', '<\\/script');

  let html = read(scene);
  // Stylesheets: their url()s resolve against the stylesheet's own directory.
  html = html.replace(/<link\b[^>]*\brel=["']?stylesheet["']?[^>]*>/gi, (tag) => {
    const href = tag.match(/\bhref=["']([^"']+)["']/i)?.[1];
    if (!href || !isLocal(href)) return tag;
    const file = resolve(base, href);
    return `<style>${inlineAssets(read(file), dirname(file))}</style>`;
  });
  // Scripts: asset paths in them are relative to the document, like at runtime.
  html = html.replace(/<script\b([^>]*)\bsrc=["']([^"']+)["']([^>]*)><\/script>/gi, (tag, a, src, b) =>
    isLocal(src) ? `<script${a}${b}>${safeScript(read(resolve(base, src)))}</script>` : tag);
  html = inlineAssets(html, base);
  if (unresolved.size) throw new Error(`asset references that don't resolve to files: ${[...unresolved].join(', ')}`);

  // Fonts are cut down to the characters the scene's source contains, plus
  // printable ASCII. Text the scene builds at runtime from other sources
  // won't be covered.
  fonts.forEach((file, i) => {
    const text = join(tmp, 'text.txt'), sub = join(tmp, `font${i}.woff2`);
    const chars = new Set(html + Array.from({ length: 95 }, (_, k) => String.fromCharCode(32 + k)).join(''));
    writeFileSync(text, [...chars].join(''));
    execFileSync('uvx', ['--from', 'fonttools', '--with', 'brotli', 'pyftsubset', file,
      `--text-file=${text}`, '--flavor=woff2', `--output-file=${sub}`], { stdio: 'inherit' });
    html = html.replaceAll(`@@FONT${i}@@`, `data:font/woff2;base64,${readFileSync(sub).toString('base64')}`);
  });
  rmSync(tmp, { recursive: true, force: true });

  const marker = '<script>\n// Plays any scene';
  // The viewer is the watch-only player: no annotations or frame stepping.
  let player = read(join(import.meta.dirname, viewer ? 'viewer.html' : 'player.html'));
  if (!player.includes(marker)) throw new Error(`${viewer ? 'viewer' : 'player'}.html: missing the script marker`);
  const title = html.match(/<title>([^<]*)<\/title>/i)?.[1];
  if (title) player = player.replace('<title>scenemux</title>', () => `<title>${title}</title>`);
  // The player reads it at load, so it goes before the player's script. Its
  // closing script tags are renamed so they don't end this one.
  const attr = (s) => s.replaceAll('&', '&amp;').replaceAll('"', '&quot;');
  player = player.replace(marker, () => `<script type="text/html" id="scene-src" data-path="${attr(basename(scene))}">${html.replaceAll('</script', '</scenemux-script')}</script>\n${marker}`);

  out ??= join(outDir(scene), basename(scene));
  mkdirSync(dirname(out), { recursive: true });
  writeFileSync(out, player);
  return { out, bytes: Buffer.byteLength(player) };
}
