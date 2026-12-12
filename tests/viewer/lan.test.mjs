import test from 'node:test';
import assert from 'node:assert/strict';
import { runInNewContext } from 'node:vm';
import { newFeedId } from '../../browser-control/web/viewer-video.mjs';

test('console feed IDs work on plain HTTP LAN without crypto.randomUUID', () => {
  const id = runInNewContext(`(${newFeedId.toString()})()`, {
    crypto: { getRandomValues: a => { a.fill(17); return a; } },
  });
  assert.match(id, /^[0-9a-f]{32}$/);
  assert.ok(id.length <= 80);
});
