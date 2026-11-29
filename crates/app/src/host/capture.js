// Injected by WebKit at document start into every scene frame, before the
// scene's own scripts, so errors raised while the scene loads are caught too.
// Each report carries the generation of the load it came from (the iframe's
// data-gen) and the host's current time.
(() => {
  if (window === window.top) return;
  const handler = window.webkit?.messageHandlers?.scenemux;
  if (!handler) return;
  const info = () => {
    try { return { t: parent.host?.t ?? null, gen: Number(frameElement?.dataset.gen ?? 0) }; } catch { return {}; }
  };
  // The first stack frame outside this script.
  const where = (stack) => {
    for (const l of String(stack ?? '').split('\n')) {
      const m = /@(.*):(\d+):(\d+)$/.exec(l.trim());
      if (m && m[1]) return { source: m[1], line: +m[2], col: +m[3] };
    }
    return {};
  };
  const send = (msg) => {
    try { handler.postMessage(JSON.stringify({ type: 'error', ...info(), ...msg })); } catch {}
  };
  addEventListener('error', (e) => {
    if (e.target !== window && e.target?.tagName) {
      send({ kind: 'resource', message: `failed to load <${e.target.tagName.toLowerCase()}> ${e.target.src ?? e.target.href ?? ''}` });
      return;
    }
    send({ kind: 'error', message: e.message, source: e.filename, line: e.lineno, col: e.colno });
  }, true);
  addEventListener('unhandledrejection', (e) => {
    const r = e.reason;
    send({ kind: 'unhandledrejection', message: String(r?.message ?? r), ...where(r?.stack) });
  });
  const original = console.error;
  console.error = function (...args) {
    // Drop this wrapper's own frame from the stack.
    const stack = String(new Error().stack ?? '').split('\n').slice(1).join('\n');
    send({ kind: 'console.error', message: args.map((a) => (a instanceof Error ? a.stack ?? a.message : typeof a === 'object' ? JSON.stringify(a) : String(a))).join(' '), ...where(stack) });
    return original.apply(this, args);
  };
})();
