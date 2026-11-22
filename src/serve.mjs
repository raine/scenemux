// Live preview server: the player at /__player, the scene's files from the
// root directory, change events at /__events, and annotation screenshots at
// /__annotate.
import { createServer } from 'node:http';
import { watch, createReadStream, statSync, readdirSync, lstatSync, realpathSync } from 'node:fs';
import { resolve, relative, sep, extname, dirname, join } from 'node:path';
import { tmpdir } from 'node:os';
import { shot } from './render.mjs';

const MIME = {
  '.html': 'text/html; charset=utf-8', '.js': 'text/javascript', '.mjs': 'text/javascript', '.css': 'text/css',
  '.json': 'application/json', '.svg': 'image/svg+xml', '.png': 'image/png', '.jpg': 'image/jpeg', '.jpeg': 'image/jpeg',
  '.gif': 'image/gif', '.webp': 'image/webp', '.ttf': 'font/ttf', '.otf': 'font/otf', '.woff': 'font/woff', '.woff2': 'font/woff2',
  '.mp3': 'audio/mpeg', '.wav': 'audio/wav', '.mp4': 'video/mp4', '.webm': 'video/webm', '.md': 'text/markdown; charset=utf-8',
};
// Directories whose changes never affect a scene.
const SKIP = new Set(['node_modules', 'out', 'target', 'dist', 'build']);
const PLAYER = join(import.meta.dirname, 'player.html');
// Annotation screenshots are working material for one review, so they live in
// the system's temp directory rather than beside the scene.
const ANNOTATIONS = join(tmpdir(), 'scenemux', 'annotations');

const toUrl = (p) => p.split(sep).join('/');

export function serve({ root, scene, port }) {
  const clients = new Set();
  const inside = (p) => !relative(root, p).startsWith('..');

  // Symlinks in the same directory that resolve to this file, e.g. scene
  // variants that all point at one file.
  function aliases(file) {
    try {
      const abs = resolve(root, file), real = realpathSync(abs), dir = dirname(abs);
      return readdirSync(dir).map((n) => join(dir, n)).filter((p) => lstatSync(p).isSymbolicLink() && realpathSync(p) === real)
        .map((p) => toUrl(relative(root, p)));
    } catch { return []; }
  }
  let pending;
  const changed = new Set();
  watch(root, { recursive: true }, (_event, file) => {
    if (!file) return;
    const parts = file.split(sep);
    if (parts.some((p) => SKIP.has(p) || p.startsWith('.'))) return;
    changed.add(parts.join('/'));
    clearTimeout(pending);
    pending = setTimeout(() => {
      const files = [...changed].flatMap((f) => [f, ...aliases(f)]);
      changed.clear();
      const msg = `data: ${JSON.stringify({ files })}\n\n`;
      for (const res of clients) res.write(msg);
    }, 80);
  });

  // { scene, t, rect, id }: the region of that frame (or the frame with a
  // point circled, or the plain frame), written to ANNOTATIONS and served from /__annotations/.
  async function annotate(body) {
    const { scene, t, rect, id } = JSON.parse(body);
    const file = resolve(root, scene);
    if (!inside(file) || !/^[\w-]+$/.test(id)) return [403, { error: 'forbidden' }];
    const name = `${id}-t${Number(t).toFixed(2)}.png`, out = join(ANNOTATIONS, name);
    await shot(file, Number(t), out, rect, { crop: true });
    return [200, { path: out, url: `/__annotations/${name}` }];
  }

  const server = createServer(async (req, res) => {
    const url = new URL(req.url, 'http://localhost');
    const json = (code, data) => { res.writeHead(code, { 'content-type': 'application/json' }); res.end(JSON.stringify(data)); };
    if (url.pathname === '/') {
      res.writeHead(302, { location: `/__player?scene=${encodeURIComponent('/' + toUrl(relative(root, scene)))}` });
      return res.end();
    }
    if (url.pathname === '/__info') return json(200, { annotations: ANNOTATIONS });
    if (url.pathname.startsWith('/__annotations/')) {
      const name = url.pathname.slice('/__annotations/'.length);
      if (!/^[\w.-]+\.png$/.test(name)) { res.writeHead(404); return res.end('not found'); }
      const file = join(ANNOTATIONS, name);
      if (!statSync(file, { throwIfNoEntry: false })?.isFile()) { res.writeHead(404); return res.end('not found'); }
      res.writeHead(200, { 'content-type': 'image/png', 'cache-control': 'no-cache' });
      return createReadStream(file).pipe(res);
    }
    if (url.pathname === '/favicon.ico') { res.writeHead(204); return res.end(); }
    if (url.pathname === '/__player') {
      res.writeHead(200, { 'content-type': MIME['.html'], 'cache-control': 'no-cache' });
      return createReadStream(PLAYER).pipe(res);
    }
    if (url.pathname === '/__events') {
      res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-cache' });
      res.write(': connected\n\n');
      clients.add(res);
      req.on('close', () => clients.delete(res));
      return;
    }
    if (url.pathname === '/__annotate' && req.method === 'POST') {
      let body = '';
      for await (const chunk of req) body += chunk;
      try { return json(...await annotate(body)); } catch (e) { return json(500, { error: String(e.message ?? e) }); }
    }
    const path = resolve(root, '.' + decodeURIComponent(url.pathname));
    if (!inside(path)) { res.writeHead(403); return res.end('forbidden'); }
    let stat;
    try { stat = statSync(path); } catch {}
    if (!stat?.isFile()) { res.writeHead(404); return res.end('not found'); }
    // no-cache, not no-store: no-store keeps Chrome from reusing decoded
    // images within a page, so a re-created <img> blanks until it reloads.
    res.writeHead(200, { 'content-type': MIME[extname(path).toLowerCase()] ?? 'application/octet-stream', 'cache-control': 'no-cache' });
    createReadStream(path).pipe(res);
  });
  // Without an explicit port, the first free one from 4173 up, so several
  // scenes can be served at once. An explicit port that's taken is an error.
  const auto = port == null;
  let at = port ?? 4173;
  server.on('error', (e) => {
    if (auto && e.code === 'EADDRINUSE' && at < 4173 + 50) return server.listen(++at);
    console.error(`scenemux: ${e.code === 'EADDRINUSE' ? `port ${at} is in use; pick another with --port` : e.message}`);
    process.exit(1);
  });
  server.on('listening', () => {
    console.log(`scenemux: http://localhost:${at}/`);
    console.log(`  root  ${root}`);
    console.log(`  scene ${relative(root, scene)}`);
  });
  server.listen(at);
}
