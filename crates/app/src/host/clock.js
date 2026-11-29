// The host page's playback clock.
//
// WebKit's requestAnimationFrame timestamps are callback times quantised to
// 1 ms, not vsync times, so they jitter by a few milliseconds. Adding the raw
// deltas would skip and hold frames. Instead the clock advances by whole
// refresh periods: the period is the mean of recent on-time intervals (a
// median would read 17 ms for a 16.67 ms refresh, because of the
// quantisation), late callbacks count as the refreshes they missed, and the
// time is resynced with the wall clock.
const PULL = 0.05;
globalThis.createClock = function createClock({ samples = 120 } = {}) {
  const intervals = [];
  let t = 0, speed = 1, last = null, anchorNow = 0, anchorT = 0;

  // The refresh period in ms, or null before two ticks.
  function period() {
    if (!intervals.length) return null;
    const sorted = [...intervals].sort((a, b) => a - b);
    const median = sorted[Math.floor(sorted.length / 2)];
    let sum = 0, n = 0;
    for (const x of intervals) if (x < median * 1.5) { sum += x; n++; }
    return sum / n;
  }

  return {
    get t() { return t; },
    get speed() { return speed; },
    get period() { return period(); },
    // Counts from `t0` at the next tick, which only anchors.
    reset(t0, s = speed) { t = t0; speed = s; last = null; },
    // The time at a frame callback's timestamp `now` (ms).
    advance(now) {
      if (last == null) { last = now; anchorNow = now; anchorT = t; return t; }
      const raw = now - last;
      last = now;
      if (!(raw > 0)) return t;
      intervals.push(raw);
      if (intervals.length > samples) intervals.shift();
      const p = period();
      t += Math.max(1, Math.round(raw / p)) * (p / 1000) * speed;
      // Early estimates are noisy, so the sum drifts from the wall clock a
      // little; pull it back gently, which keeps each step close to one
      // period. A gap the refresh count can't explain (a long stall, the
      // machine waking) jumps straight to the wall clock.
      const wall = anchorT + ((now - anchorNow) / 1000) * speed;
      const off = wall - t;
      if (Math.abs(off) > 3 * (p / 1000) * speed) { t = wall; anchorNow = now; anchorT = t; }
      else t += off * PULL;
      return t;
    },
  };
};
