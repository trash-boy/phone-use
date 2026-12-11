// Shared by the bundled console and the native viewer's inline page (build.rs @include).
// Keep this file import-free: both entry points use exactly this parser/decoder/flow control.
(() => {
  class FramingParser {
    constructor() { this.buffer = new Uint8Array(); }
    push(value) {
      const joined = new Uint8Array(this.buffer.length + value.length);
      joined.set(this.buffer); joined.set(value, this.buffer.length);
      const messages = [];
      let at = 0;
      while (joined.length - at >= 5) {
        const size = new DataView(joined.buffer).getUint32(at + 1);
        if (size > 64 * 1024 * 1024) throw new Error('video message too large');
        if (joined.length - at < size + 5) break;
        messages.push({ kind: joined[at], body: joined.slice(at + 5, at + 5 + size) });
        at += size + 5;
      }
      this.buffer = joined.slice(at);
      return messages;
    }
  }

  // Cumulative received bytes, every 100 ms, at most two reports in flight. Only a
  // successful response advances acked; failed reports are retried on the next tick.
  class AckPacer {
    constructor(send) {
      this.send = send; this.stream = ''; this.received = 0;
      this.acked = 0; this.reported = 0; this.pending = 0; this.stopped = false;
    }
    tick() {
      if (this.stopped || !this.stream || this.received === this.acked || this.pending >= 2 || this.received === this.reported) return;
      const stream = this.stream, bytes = this.received;
      this.pending++; this.reported = bytes;
      return Promise.resolve().then(() => this.send(stream, bytes)).then(r => {
        if (r.ok) this.acked = Math.max(this.acked, bytes);
        else this.reported = this.acked;
      }, () => { this.reported = this.acked; }).finally(() => { this.pending--; });
    }
    stop() { this.stopped = true; }
  }

  function newFeedId() {
    return Array.from(crypto.getRandomValues(new Uint8Array(16)), x => x.toString(16).padStart(2, '0')).join('');
  }

  // Geometry copied from the old viewer: crop HEVC's padded portrait buffer, then
  // rotate it. WDA only needs turning when it still sends portrait-shaped frames.
  function frameGeometry(width, height, { crop = false, rotation = null, size, display } = {}) {
    if (crop && size) {
      const pw = Math.min(size.w, size.h), ph = Math.max(size.w, size.h), k = Math.round(width / pw) || 1;
      width = Math.min(width, Math.round(pw * k)); height = Math.min(height, Math.round(ph * k));
    }
    const r = crop ? (rotation ?? display?.rotation ?? 0)
      : ([90, 270].includes(display?.rotation) && width < height ? display.rotation : 0);
    const turned = r === 90 || r === 270;
    return { sw: width, sh: height, width: turned ? height : width, height: turned ? width : height, rotation: r };
  }
  function drawFrame(canvas, frame, geometry) {
    const { sw, sh, width, height, rotation } = geometry;
    if (canvas.width !== width || canvas.height !== height) { canvas.width = width; canvas.height = height; }
    const ctx = canvas.getContext('2d');
    if (rotation) {
      ctx.save(); ctx.translate(width / 2, height / 2); ctx.rotate(rotation * Math.PI / 180);
      ctx.drawImage(frame, 0, 0, sw, sh, -sw / 2, -sh / 2, sw, sh); ctx.restore();
    } else ctx.drawImage(frame, 0, 0, sw, sh, 0, 0, sw, sh);
  }
  // The frame may be in physical pixels; input is admitted only against measured
  // logical display points with the same aspect ratio and (native video) rotation.
  function pointSize(width, height, display, nativeRotation = null) {
    if (!display?.id || !(display.width > 0 && display.height > 0) || ![0, 90, 180, 270].includes(display.rotation)) return null;
    if (nativeRotation !== null && nativeRotation !== display.rotation) return null;
    const land = display.rotation === 90 || display.rotation === 270;
    const w = land ? display.height : display.width, h = land ? display.width : display.height;
    return Math.abs(width / height / (w / h) - 1) <= 0.01 ? { width: w, height: h, id: display.id } : null;
  }

  function startVideo({ url, headers = {}, fetch: request = globalThis.fetch, onFrame, onConfig = () => {}, onRotation = () => {}, onBytes = () => {}, onResponse = () => false, onEnd,
    VideoDecoder: Decoder = globalThis.VideoDecoder, EncodedVideoChunk: Chunk = globalThis.EncodedVideoChunk,
    setInterval: interval = globalThis.setInterval, clearInterval: clear = globalThis.clearInterval }) {
    const ctrl = new AbortController();
    let decoder, got = false, timestamp = 0;
    const ack = new AckPacer((stream, bytes) => request('/api/video/ack', {
      method: 'POST', credentials: 'same-origin', signal: ctrl.signal,
      headers: { ...headers, 'Content-Type': 'application/json' }, body: JSON.stringify({ stream, bytes }),
    }));
    const timer = interval(() => ack.tick(), 100);
    const stop = () => {
      ctrl.abort(); clear(timer); ack.stop();
      if (decoder && decoder.state !== 'closed') decoder.close();
    };
    const ended = (refused = false) => {
      if (ctrl.signal.aborted) return;
      stop(); onEnd({ got, refused });
    };
    (async () => {
      try {
        const response = await request(url, { signal: ctrl.signal, credentials: 'same-origin', headers });
        if (ctrl.signal.aborted) return;
        if (onResponse(response)) { stop(); return; }
        if (!response.ok || !response.body) return ended(response.status === 404);
        const reader = response.body.getReader(), parser = new FramingParser();
        try {
          for (;;) {
            const { value, done } = await reader.read();
            if (ctrl.signal.aborted) return;
            if (done) return ended();
            ack.received += value.length; onBytes(value.length);
            for (const { kind, body } of parser.push(value)) {
              if (ctrl.signal.aborted) return;
              if (kind === 0) {
                const c = JSON.parse(new TextDecoder().decode(body));
                const config = { codec: c.codec, optimizeForLatency: true };
                if (!c.annexb) config.description = Uint8Array.from(c.description.match(/../g) || [], h => parseInt(h, 16));
                let supported = false;
                try { supported = (await Decoder.isConfigSupported(config)).supported; } catch { /* unsupported */ }
                if (ctrl.signal.aborted) return;
                if (!supported) return ended(true);
                if (!decoder) decoder = new Decoder({ output: frame => {
                  try { if (!ctrl.signal.aborted) { got = true; onFrame(frame); } }
                  finally { frame.close(); }
                }, error: () => ended() });
                decoder.configure(config); ack.stream = c.stream || ''; onConfig(c);
              } else if (kind === 3) {
                try { onRotation(JSON.parse(new TextDecoder().decode(body))); } catch { /* ignore invalid orientation */ }
              } else if ((kind === 1 || kind === 2) && decoder?.state === 'configured') {
                decoder.decode(new Chunk({ type: kind === 1 ? 'key' : 'delta', timestamp: timestamp += 40000, data: body }));
              }
            }
          }
        } finally {
          await reader.cancel().catch(() => {});
          reader.releaseLock();
        }
      } catch { if (!ctrl.signal.aborted) ended(); }
    })();
    return { stop };
  }
  globalThis.IctlViewerVideo = { FramingParser, AckPacer, newFeedId, frameGeometry, drawFrame, pointSize, startVideo };
})();
