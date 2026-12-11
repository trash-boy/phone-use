import './viewer-video.mjs';

const video = globalThis.IctlViewerVideo;

// Embedded local sessions only. This adapter owns all I/O for one immutable device
// and returns a synchronous disposer, including during an outstanding fetch/decode.
export function startViewerLive(canvas, deviceId, onFrame, onEnd, env = globalThis) {
  const ctrl = new AbortController();
  const headers = { 'X-Ictl-Device': deviceId };
  let info, player, image, raf, firstTimer, infoTimer, infoDeadline, mode = -1, turn = null, crop = false;
  let got = false, stopped = false, feed = '', lastFrame = 0;
  let choices = [];
  const frame = (source, native = false) => {
    if (stopped) return;
    const g = video.frameGeometry(source.displayWidth ?? source.naturalWidth, source.displayHeight ?? source.naturalHeight,
      { crop: native && crop, rotation: turn, size: info?.width > 0 && info?.height > 0 ? { w: info.width, h: info.height } : null, display: info?.display });
    video.drawFrame(canvas, source, g);
    got = true; lastFrame = env.performance.now(); env.clearTimeout(firstTimer);
    const points = video.pointSize(g.width, g.height, info?.display, native && crop ? g.rotation : null);
    onFrame({ width: g.width, height: g.height, points, mode: choices[mode] });
  };
  const clearFeed = () => {
    player?.stop(); player = null;
    env.clearTimeout(firstTimer); env.cancelAnimationFrame(raf);
    if (image) { image.onload = image.onerror = null; image.removeAttribute('src'); image = null; }
  };
  const stop = () => {
    if (stopped) return;
    stopped = true; ctrl.abort(); clearFeed(); env.clearTimeout(infoTimer); env.clearTimeout(infoDeadline);
  };
  const end = () => { if (!stopped) { stop(); onEnd(); } };
  const start = () => {
    clearFeed(); got = false; crop = false; turn = null;
    if (stopped) return;
    // Pixels from the previous feed remain visible until replacement, but cannot
    // authorize a gesture while a new decoder/image is connecting.
    onFrame({ width: 0, height: 0, points: null, mode: choices[mode] });
    const choice = choices[mode];
    if (!choice) return end(); // screenshot polling resumes in Rust
    feed = video.newFeedId();
    const q = new URLSearchParams({ udid: deviceId, feed });
    let low = false;
    try { low = env.localStorage?.getItem('ictl.lowBandwidth') === '1'; } catch { /* storage disabled */ }
    if (low) q.set('low', '1');
    const next = () => { if (!stopped) { mode++; start(); } };
    firstTimer = env.setTimeout(next, 9000);
    if (choice === 'mjpeg') {
      image = new env.Image();
      image.onerror = next;
      image.onload = () => {
        const draw = () => { if (stopped || !image) return; frame(image); raf = env.requestAnimationFrame(draw); };
        draw();
      };
      image.src = `/stream?${q}`; // img cannot carry headers; udid pins the daemon feed
    } else {
      if (choice === 'device') q.set('src', 'device');
      player = video.startVideo({ url: `/video?${q}`, headers, fetch: env.fetch.bind(env),
        VideoDecoder: env.VideoDecoder, EncodedVideoChunk: env.EncodedVideoChunk,
        setInterval: env.setInterval.bind(env), clearInterval: env.clearInterval.bind(env),
        onConfig(c) { crop = !!c.annexb; },
        onRotation(i) { if (typeof i.rotation === 'number') turn = i.rotation; },
        onFrame(f) { frame(f, true); }, onEnd: next,
      });
    }
  };
  const poll = async () => {
    infoDeadline = env.setTimeout(end, 9000);
    try {
      // feed_open detects an MJPEG response which closed after its first image;
      // browsers only deliver its first load event, even across later rotations.
      const q = new URLSearchParams(feed ? { feed } : {});
      const r = await env.fetch(`/api/info?${q}`, { credentials: 'same-origin', headers, signal: ctrl.signal });
      if (stopped) return;
      if (!r.ok) return end();
      const nextInfo = await r.json();
      if (stopped) return;
      env.clearTimeout(infoDeadline);
      if (nextInfo.udid?.toLowerCase() !== deviceId.toLowerCase()) return end();
      const previous = info; info = nextInfo;
      if (mode < 0) {
        choices = [ ...(env.VideoDecoder ? [ ...(info.device_video ? ['device'] : []), ...(info.video ? ['video'] : []) ] : []), 'mjpeg' ];
        mode = 0; start();
      } else if (previous?.display?.id !== info.display?.id) {
        // Reconnect even on a 180-degree turn: dimensions alone do not identify a view.
        start();
      } else if (got && (info.feed_open === false || (choices[mode] !== 'mjpeg' && env.performance.now() - lastFrame > 9000))) {
        mode++; start();
      }
    } catch { if (!stopped) return end(); }
    if (!stopped) infoTimer = env.setTimeout(poll, 1000);
  };
  void poll();
  return stop;
}

globalThis.IctlStartViewerLive = startViewerLive;
