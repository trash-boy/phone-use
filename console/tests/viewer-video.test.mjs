import test from 'node:test';
import assert from 'node:assert/strict';
import { FramingParser, AckPacer, frameGeometry, pointSize, startVideo } from '../web/viewer-video.mjs';
import { startViewerLive } from '../web/viewer-live.mjs';
const turn = () => new Promise(resolve => setImmediate(resolve));
const message = (kind, value) => {
  const body = value instanceof Uint8Array ? value : new TextEncoder().encode(JSON.stringify(value));
  const bytes = new Uint8Array(body.length + 5); bytes[0] = kind;
  new DataView(bytes.buffer).setUint32(1, body.length); bytes.set(body, 5); return bytes;
};
const join = (...chunks) => Uint8Array.from(chunks.flatMap(c => [...c]));

test('framing survives every split in config, rotation and binary frame messages', () => {
  const bytes = join(message(0, { codec: 'avc1.640028', stream: 's', description: '0102' }), message(1, new Uint8Array([0, 255, 2])), message(3, { rotation: 90 }), message(2, new Uint8Array()));
  const expected = new FramingParser().push(bytes);
  for (let at = 0; at <= bytes.length; at++) {
    const p = new FramingParser();
    assert.deepEqual([...p.push(bytes.slice(0, at)), ...p.push(bytes.slice(at))], expected);
    assert.equal(p.buffer.length, 0);
  }
  const p = new FramingParser();
  assert.deepEqual([...bytes].flatMap(b => p.push(new Uint8Array([b]))), expected);
  assert.throws(() => new FramingParser().push(new Uint8Array([1, 255, 255, 255, 255])), /too large/);
});

test('ACK pacing caps in-flight reports, retries failures and preserves cumulative successes', async () => {
  const pending = [];
  const a = new AckPacer((stream, bytes) => new Promise(resolve => pending.push({ stream, bytes, resolve })));
  a.stream = 'stream'; a.received = 10;
  const first = a.tick(); await turn();
  assert.equal(a.tick(), undefined, 'same byte count not reported twice');
  a.received = 20; const second = a.tick(); await turn();
  a.received = 30; assert.equal(a.tick(), undefined, 'at most two in flight');
  pending[1].resolve({ ok: true }); await second;
  pending[0].resolve({ ok: false }); await first;
  assert.equal(a.acked, 20, 'failed older request does not roll progress back');
  const third = a.tick(); await turn();
  assert.deepEqual(pending.map(p => [p.stream, p.bytes]), [['stream', 10], ['stream', 20], ['stream', 30]]);
  pending[2].resolve({ ok: false }); await third;
  const retry = a.tick(); await turn();
  assert.equal(pending[3].bytes, 30, 'failed ACK retried without more incoming bytes');
  pending[3].resolve({ ok: true }); await retry;
  assert.equal(a.tick(), undefined);
  a.received = 40; a.stop(); assert.equal(a.tick(), undefined);
});

test('ACK rejected fetch retries the same received count', async () => {
  let calls = 0;
  const a = new AckPacer(async () => { if (++calls === 1) throw Error('network'); return { ok: true }; });
  a.stream = 's'; a.received = 42;
  await a.tick(); assert.equal(a.acked, 0);
  await a.tick(); assert.equal(a.acked, 42);
});

test('HEVC padding/rotation and point mapping match viewer geometry, including stale rotation refusal', () => {
  const display = { id: 'portrait', width: 440, height: 956, rotation: 90 };
  const g = frameGeometry(1328, 2896, { crop: true, size: { w: 440, h: 956 }, display });
  assert.deepEqual(g, { sw: 1320, sh: 2868, width: 2868, height: 1320, rotation: 90 });
  assert.deepEqual(pointSize(g.width, g.height, display, g.rotation), { width: 956, height: 440, id: 'portrait' });
  assert.equal(pointSize(g.width, g.height, display, 270), null);
  assert.equal(pointSize(1328, 2896, display, 90), null);
  assert.equal(pointSize(100, 200, null), null);
  assert.equal(frameGeometry(200, 100, { display }).rotation, 0, 'already oriented iPad WDA frame');
  assert.equal(frameGeometry(100, 200, { display }).rotation, 90, 'portrait WDA buffer in landscape');
});

function decoderHarness() {
  const configs = [], chunks = [], frames = [], requests = [], timers = new Map();
  let callbacks, tick, reader, ended = 0, closed = 0;
  class Decoder {
    static async isConfigSupported() { return { supported: true }; }
    constructor(c) { callbacks = c; this.state = 'unconfigured'; }
    configure(c) { configs.push(c); this.state = 'configured'; }
    decode(c) { chunks.push(c); }
    close() { this.state = 'closed'; closed++; }
  }
  const fetch = async (url, options) => {
    requests.push({ url, options });
    if (url === '/api/video/ack') return { ok: true };
    return { ok: true, body: new ReadableStream({ start(c) { reader = c; }, cancel() {} }) };
  };
  const p = startVideo({ url: '/video?udid=one', headers: { 'X-Ictl-Device': 'one' }, fetch,
    VideoDecoder: Decoder, EncodedVideoChunk: class { constructor(c) { Object.assign(this, c); } },
    setInterval(fn, ms) { assert.equal(ms, 100); tick = fn; timers.set(1, fn); return 1; }, clearInterval(id) { timers.delete(id); },
    onFrame(f) { frames.push(f); }, onEnd() { ended++; },
  });
  return { p, configs, chunks, frames, requests, timers, get callbacks() { return callbacks; }, get reader() { return reader; }, get ended() { return ended; }, get closed() { return closed; }, tick: () => tick() };
}

test('shared decoder handles H.264 config then Annex-B HEVC, closes frames and cancels ACKs on stop', async () => {
  const h = decoderHarness(); await turn();
  h.reader.enqueue(join(message(0, { codec: 'avc1.640028', description: '0102', stream: 's' }), message(1, new Uint8Array([1, 2]))));
  await turn();
  assert.deepEqual([...h.configs[0].description], [1, 2]);
  assert.equal(h.chunks[0].type, 'key'); assert.equal(h.chunks[0].timestamp, 40000);
  let closed = 0; h.callbacks.output({ close() { closed++; } });
  assert.equal(closed, 1);
  h.tick(); await turn();
  assert.equal(h.requests[1].url, '/api/video/ack');
  assert.equal(h.requests[1].options.headers['X-Ictl-Device'], 'one');
  assert.equal(h.requests[1].options.credentials, 'same-origin');
  assert.equal(JSON.parse(h.requests[1].options.body).bytes > 0, true);
  h.reader.enqueue(join(message(0, { codec: 'hvc1.1.6.L120.B0', annexb: true, stream: 's' }), message(2, new Uint8Array([3]))));
  await turn(); assert.equal('description' in h.configs[1], false); assert.equal(h.chunks[1].type, 'delta');
  h.p.stop(); assert.equal(h.closed, 1); assert.equal(h.timers.size, 0);
  assert.equal(h.requests[0].options.signal.aborted, true);
  h.callbacks.output({ close() { closed++; } });
  assert.equal(closed, 2); assert.equal(h.frames.length, 1, 'late frames closed without being shown');
  h.reader.close(); await turn(); assert.equal(h.ended, 0, 'intentional cancellation does not fall back');
});

test('decoder EOF falls back once and closes timer/decoder', async () => {
  const h = decoderHarness(); await turn();
  h.reader.enqueue(message(0, { codec: 'avc1.640028', description: '01' })); await turn();
  h.reader.close(); await turn();
  assert.equal(h.ended, 1);
  assert.equal(h.closed, 1); assert.equal(h.timers.size, 0);
});

function liveHarness({ codecs = true, deviceVideo = true, hostVideo = true, fetchVideo, storage = () => '1' } = {}) {
  let currentInfo = { udid: 'one', width: 100, height: 200, display: { id: 'view', width: 100, height: 200, rotation: 0 }, device_video: deviceVideo, video: hostVideo ? 'encoder' : null };
  const requests = [], images = [], frames = [], timers = new Map(), intervals = new Map(); let serial = 0, ended = 0;
  const env = {
    performance: { now: () => 0 }, localStorage: { getItem: storage },
    setTimeout(fn, ms) { const id = ++serial; timers.set(id, { fn, ms }); return id; }, clearTimeout(id) { timers.delete(id); },
    setInterval(fn) { const id = ++serial; intervals.set(id, fn); return id; }, clearInterval(id) { intervals.delete(id); },
    requestAnimationFrame() { return 1; }, cancelAnimationFrame() {},
    Image: class {
      constructor() { images.push(this); this.naturalWidth = 100; this.naturalHeight = 200; }
      set src(s) { this.source = s; }
      removeAttribute() { this.removed = true; }
    },
    VideoDecoder: codecs ? class { static async isConfigSupported() { return { supported: false }; } } : undefined,
    async fetch(url, options) {
      requests.push({ url, options });
      if (url.startsWith('/api/info')) return { ok: true, json: async () => currentInfo };
      return fetchVideo ? fetchVideo(url, options) : { ok: false, status: 404 };
    },
  };
  const canvas = { width: 0, height: 0, getContext() { return { drawImage() {} }; } };
  const stop = startViewerLive(canvas, 'one', f => frames.push(f), () => ended++, env);
  return { env, requests, images, frames, timers, intervals, stop, set info(v) { currentInfo = v; }, get info() { return currentInfo; }, get ended() { return ended; },
    async fire(ms) { const [id, t] = [...timers].find(([, t]) => t.ms === ms) ?? []; assert.ok(t, `timer ${ms}`); timers.delete(id); t.fn(); await turn(); },
  };
}

test('fallback order is device video → host H.264 → MJPEG → screenshot polling; all feeds pinned', async () => {
  const h = liveHarness(); await turn();
  assert.equal(h.requests.length, 3);
  assert.match(h.requests[1].url, /src=device/); assert.doesNotMatch(h.requests[2].url, /src=/);
  for (const r of h.requests) { assert.equal(r.options.headers['X-Ictl-Device'], 'one'); assert.equal(r.options.credentials, 'same-origin'); }
  for (const r of h.requests.slice(1)) { const u = new URL(r.url, 'https://viewer'); assert.equal(u.searchParams.get('udid'), 'one'); assert.equal(u.searchParams.get('low'), '1'); assert.ok(u.searchParams.get('feed')); }
  assert.match(h.images[0].source, /^\/stream\?udid=one&feed=/);
  assert.equal(h.intervals.size, 0, 'failed video leaves no ACK timers');
  h.images[0].onerror(); assert.equal(h.ended, 1); assert.equal(h.images[0].removed, true);
  assert.equal(h.timers.size, 0);
});

test('unsupported codecs and missing first frames fall back; no WebCodecs goes straight to MJPEG', async () => {
  const refused = liveHarness({ fetchVideo: async () => ({ ok: true, body: new ReadableStream({ start(c) { c.enqueue(message(0, { codec: 'hvc1.test', annexb: true })); } }) }) });
  await turn(); assert.equal(refused.images.length, 1); refused.stop();
  const stalled = liveHarness({ deviceVideo: false, fetchVideo: async () => new Promise(() => {}) });
  await turn(); await stalled.fire(9000); assert.equal(stalled.images.length, 1); assert.equal(stalled.requests[1].options.signal.aborted, true); stalled.stop();
  const noDecoder = liveHarness({ codecs: false }); await turn();
  assert.equal(noDecoder.requests.length, 1); assert.equal(noDecoder.images.length, 1); noDecoder.stop();
});

test('device switch aborts active stream and never opens a feed for the newly selected device', async () => {
  const h = liveHarness({ deviceVideo: false, fetchVideo: async () => new Promise(() => {}) }); await turn();
  h.info = { ...h.info, udid: 'two' }; await h.fire(1000);
  assert.equal(h.ended, 1); assert.equal(h.requests[1].options.signal.aborted, true);
  assert.equal(h.requests.some(r => r.url.includes('udid=two')), false); assert.equal(h.intervals.size, 0);
});

test('MJPEG rotates with measured geometry and falls back when viewer reports its feed closed', async () => {
  const h = liveHarness({ codecs: false }); await turn();
  h.images[0].onload(); assert.deepEqual(h.frames.at(-1).points, { width: 100, height: 200, id: 'view' });
  h.info = { ...h.info, feed_open: false }; await h.fire(1000);
  assert.equal(h.ended, 1); assert.equal(h.images[0].removed, true);
});

test('disposal while metadata fetch is pending prevents any late video/image connection', async () => {
  const h = liveHarness(); h.stop(); await turn();
  assert.equal(h.images.length, 0); assert.equal(h.requests.length, 1); assert.equal(h.requests[0].options.signal.aborted, true);
  assert.equal(h.ended, 0); assert.equal(h.timers.size, 0);
});


test('low-bandwidth preference is read on each new console feed and tolerates denied storage', async () => {
  for (const [storage, expected] of [[() => null, false], [() => '1', true], [() => { throw Error('denied'); }, false]]) {
    const h = liveHarness({ storage }); await turn();
    for (const request of h.requests.filter(r => r.url.startsWith('/video'))) {
      assert.equal(new URL(request.url, 'http://lan').searchParams.has('low'), expected);
    }
    h.stop();
  }
});
