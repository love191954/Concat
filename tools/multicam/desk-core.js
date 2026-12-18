/* Pure multicamera editing helpers shared by the desk UI and Node tests. */
(function (root, factory) {
  if (typeof module === 'object' && module.exports) module.exports = factory();
  else root.MultiCore = factory();
})(typeof globalThis !== 'undefined' ? globalThis : this, function () {
  function nearestCut(cuts, frame) {
    if (!Array.isArray(cuts) || cuts.length < 2) return -1;
    let best = -1, distance = Infinity;
    for (let i = 1; i < cuts.length; i++) {
      const d = Math.abs(cuts[i][0] - frame);
      if (d < distance) { best = i; distance = d; }
    }
    return best;
  }

  function nudgeCut(cuts, index, delta, last) {
    if (!Array.isArray(cuts) || !Number.isInteger(index) || index < 1 || index >= cuts.length) return null;
    if (!Number.isInteger(delta) || delta === 0) return null;
    const frame = cuts[index][0];
    const low = cuts[index - 1][0] + 1;
    const high = (index + 1 < cuts.length ? cuts[index + 1][0] : last) - 1;
    const nextFrame = Math.min(high, Math.max(low, frame + delta));
    if (nextFrame === frame) return null;
    const next = cuts.map(c => [c[0], c[1]]);
    next[index][0] = nextFrame;
    return next;
  }

  return { nearestCut, nudgeCut };
});