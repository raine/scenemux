#!/usr/bin/env bun
import { parseArgs } from 'node:util';
import { execFileSync } from 'node:child_process';
import { existsSync, realpathSync, cpSync, readdirSync } from 'node:fs';
import { resolve, dirname, join, relative } from 'node:path';

const USAGE = `scenemux: HTML scenes rendered as video

Usage:
  scenemux init [dir]                    Start a scene from the template
  scenemux serve [scene.html]            Preview with live reload and annotations
      --port <n>    (4173, or the next free port when it's taken)
      --root <dir>  Directory served (the git repository holding the scene,
                    or else the scene's directory)
  scenemux stills <scene.html> <t>...    Frames as out/still-<t>.png
  scenemux shot <scene.html> <t> <out.png> [x y w h]
                                          One frame with a region outlined
  scenemux video [scene.html]            Render out/<name>.mp4
      --name <name> --fps <n> --crf <n> (14) --width <px> (1920)
      --workers <n> (4) --start <s> --frames <n> --vf <ffmpeg filter chain>
  scenemux build [scene.html]            One HTML file with the player and
      -o <file>     the scene inlined (out/<scene>.html)
      --subset      Subset fonts to the characters used (needs uvx)
      --viewer      A watch-only player for sharing: no annotations

The scene path defaults to scene.html. Output goes to out/ beside the scene.
Set CHROME to a Chrome binary to use instead of the installed Chrome.`;

const [cmd, ...rest] = process.argv.slice(2);
const sceneArg = (p = 'scene.html') => {
  const file = resolve(p);
  if (!existsSync(file)) fail(`no scene at ${p}`);
  return file;
};
function fail(msg) { console.error(`scenemux: ${msg}`); process.exit(1); }
const num = (v) => (v === undefined ? undefined : Number(v));

function gitRoot(dir) {
  try { return execFileSync('git', ['-C', dir, 'rev-parse', '--show-toplevel'], { encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore'] }).trim(); } catch { return null; }
}

switch (cmd) {
  case 'serve': {
    const { values, positionals } = parseArgs({ args: rest, allowPositionals: true,
      options: { port: { type: 'string' }, root: { type: 'string' } } });
    // The real path, so a scene reached through a symlinked directory is
    // served from the repository it lives in.
    const scene = realpathSync(sceneArg(positionals[0]));
    const root = realpathSync(values.root ?? gitRoot(dirname(scene)) ?? dirname(scene));
    if (relative(root, scene).startsWith('..')) fail(`the scene is outside the root ${root}`);
    const { serve } = await import('../src/serve.mjs');
    serve({ root, scene, port: values.port ? Number(values.port) : undefined });
    break;
  }
  case 'stills': {
    const [scene, ...times] = rest;
    if (!times.length) fail('stills needs at least one time');
    const { stills } = await import('../src/render.mjs');
    for (const f of await stills(sceneArg(scene), times.map(Number))) console.log(f);
    process.exit(0);
  }
  case 'shot': {
    const [scene, t, out, ...region] = rest;
    if (!out) fail('shot needs <scene.html> <t> <out.png>');
    const [x, y, w = 0, h = 0] = region.map(Number);
    const { shot } = await import('../src/render.mjs');
    console.log(await shot(sceneArg(scene), Number(t), resolve(out), region.length ? { x, y, w, h } : null));
    process.exit(0);
  }
  case 'video': {
    const { values, positionals } = parseArgs({ args: rest, allowPositionals: true, options: Object.fromEntries(
      ['name', 'fps', 'crf', 'width', 'workers', 'start', 'frames', 'vf'].map((k) => [k, { type: 'string' }])) });
    const { video } = await import('../src/render.mjs');
    console.log(await video(sceneArg(positionals[0]), {
      name: values.name, vf: values.vf, fps: num(values.fps), crf: num(values.crf), width: num(values.width),
      workers: num(values.workers), start: num(values.start), frames: num(values.frames),
    }));
    process.exit(0);
  }
  case 'build': {
    const { values, positionals } = parseArgs({ args: rest, allowPositionals: true,
      options: { o: { type: 'string' }, subset: { type: 'boolean' }, viewer: { type: 'boolean' } } });
    const { build } = await import('../src/build.mjs');
    const { out, bytes } = build(sceneArg(positionals[0]), { out: values.o && resolve(values.o), subset: values.subset, viewer: values.viewer });
    console.log(`${out}: ${(bytes / 1e6).toFixed(1)} MB`);
    break;
  }
  case 'init': {
    const dir = resolve(rest[0] ?? '.');
    if (existsSync(join(dir, 'scene.html'))) fail(`${join(dir, 'scene.html')} already exists`);
    const template = join(import.meta.dirname, '..', 'template');
    cpSync(template, dir, { recursive: true, force: false, errorOnExist: false });
    for (const f of readdirSync(template)) console.log(join(dir, f));
    break;
  }
  case undefined: case '-h': case '--help': case 'help':
    console.log(USAGE);
    break;
  default:
    fail(`unknown command ${cmd}\n\n${USAGE}`);
}
