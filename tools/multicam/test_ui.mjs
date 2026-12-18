import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
const require = createRequire(import.meta.url);
const { nearestCut, nudgeCut } = require('./desk-core.js');

const cuts = [[0, 0], [25, 1], [50, 2]];
assert.equal(nearestCut(cuts, 0), 1);
assert.equal(nearestCut(cuts, 24), 1);
assert.equal(nearestCut(cuts, 37), 1);
assert.equal(nearestCut(cuts, 38), 2);
assert.equal(nearestCut(cuts, 49), 2);
assert.equal(nearestCut([[0, 0]], 12), -1);

assert.deepEqual(nudgeCut(cuts, 1, 1, 100), [[0, 0], [26, 1], [50, 2]]);
assert.deepEqual(nudgeCut(cuts, 1, -1, 100), [[0, 0], [24, 1], [50, 2]]);
assert.equal(nudgeCut(cuts, 0, 1, 100), null);
assert.equal(nudgeCut([[0, 0], [25, 1], [49, 2]], 2, 1, 50), null);
assert.equal(nudgeCut([[0, 0], [45, 1], [46, 2]], 1, 1, 100), null);
assert.deepEqual(nudgeCut([[0, 0], [45, 1], [46, 2]], 1, -1, 100), [[0, 0], [44, 1], [46, 2]]);
assert.deepEqual(nudgeCut(cuts, 2, 1, 100), [[0, 0], [25, 1], [51, 2]]);
assert.equal(nudgeCut(cuts, 2, 1, 51), null);
console.log('multicam UI logic ok');