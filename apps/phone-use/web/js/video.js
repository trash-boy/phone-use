let firstFrameTimer = 0;
function feedError() {
  if (S.stream === 'error') return;
  cancelGestures(); ++feedEpoch;
  clearTimeout(firstFrameTimer); S.stream = 'error'; S.rtt = null;
  stopMjpegTurn(); stopVideo(); cv.hidden = true; live.style.visibility = 'hidden'; live.removeAttribute('src');
  marks.replaceChildren(); hoverDot = null; S.elements = []; S.elState = 'idle'; renderElements();
  applyZoom(); showStageNote(); renderFeed(); renderChips();
  const epoch = feedEpoch;
  retryTimer = setTimeout(async () => {
    await loadInfo();
    if (epoch === feedEpoch) connect();
  }, 3000);
}
function refreshFrame(reoriented = false) {
  if (S.mode !== 'live' || S.stream === 'error' || (V.on && !V.got) || !picW() || !picH()) return;
  if (S.stream === 'ok' && !reoriented && picW() === frameWidth && picH() === frameHeight) return;
  if (S.stream === 'ok') {
    cancelGestures(); marks.replaceChildren(); hoverDot = null; S.elements = []; S.elState = 'idle';
    loadInfo();
  }
  clearTimeout(firstFrameTimer);
  S.stream = 'ok'; stageMsg.hidden = true; picEl().style.visibility = '';
  frameWidth = picW(); frameHeight = picH();
  setRatio(frameWidth, frameHeight); syncMarksBox(); renderElements(); renderFeed(); renderChips();
}
/* MJPEG 帧是竖的而界面是横的：img 照常接收（透明），每个动画帧把它转正画到 canvas 上。iPhone 的截图带 EXIF 方向，
 * 浏览器显示 img 时已经按它转正（naturalWidth 已是横的），这里就不转；没有方向标记的帧才用得上 */
function mjpegTurn() {
  const sw = live.naturalWidth, sh = live.naturalHeight, r = wdaTurn(sw, sh);
  if (!r) { stopMjpegTurn(); return; }
  M.on = true; cv.width = sh; cv.height = sw; cv.hidden = false; live.style.opacity = '0';
  cancelAnimationFrame(M.raf);
  const draw = () => {
    if (!M.on) return;
    cvx.save(); cvx.translate(sh / 2, sw / 2); cvx.rotate(r * Math.PI / 180);
    cvx.drawImage(live, -sw / 2, -sh / 2, sw, sh); cvx.restore();
    M.raf = requestAnimationFrame(draw);
  };
  draw();
}
function stopMjpegTurn() {
  if (!M.on) return;
  M.on = false; cancelAnimationFrame(M.raf); live.style.opacity = '';
  if (!V.on) cv.hidden = true;
}
/* 画面流的编号。不用 crypto.randomUUID：它只在安全上下文（HTTPS 或 localhost）里有，从局域网地址（viewer --lan）打开时没有 */
function newFeedId() {
  return IctlViewerVideo.newFeedId();
}
function connect() {
  stopMjpegTurn();
  cancelGestures(); const epoch = ++feedEpoch;
  clearTimeout(firstFrameTimer); clearTimeout(retryTimer);
  stopVideo(); cv.hidden = true;
  feedId = newFeedId();
  S.stream = 'connecting'; frameWidth = frameHeight = 0;
  applyZoom();
  stageMsg.textContent = tr('正在连接画面…'); delete stageMsg.dataset.note; stageMsg.hidden = false;
  const next = live.cloneNode(false); next.removeAttribute('src'); next.hidden = false; next.style.visibility = 'hidden';
  live.replaceWith(next); live.removeAttribute('src'); live = next;
  if (!S.udid) { feedError(); return; }
  const q = 'udid=' + encodeURIComponent(S.udid) + '&feed=' + encodeURIComponent(feedId);
  const dev = S.deviceVideo && !V.noDevice;
  if ((dev || (S.video && !V.off)) && 'VideoDecoder' in window) {
    V.on = true; next.hidden = true; cv.style.visibility = 'hidden'; cv.hidden = false;
    startVideo(q, dev);
  } else {
    next.onload = () => { if (epoch === feedEpoch) { mjpegTurn(); refreshFrame(); } };
    next.onerror = () => { if (epoch === feedEpoch) feedError(); };
    next.src = '/stream?' + q;
  }
  firstFrameTimer = setTimeout(() => {
    if (epoch !== feedEpoch) return;
    if (V.on && !V.got) { giveUpVideo(dev, false); connect(); }
    else feedError();
  }, 9000);
  renderFeed(); renderChips();
}
/* ---------- H.264 画面：服务端用 ffmpeg 编码（硬件优先），这里用 WebCodecs 解码（浏览器自己选硬件）画到 canvas。
 * 消息：1 字节类型 + 4 字节长度 + 内容。0 是解码配置（JSON），1 关键帧，2 其他帧。
 * 这一页从没出过画面就失败（没有编码器、浏览器解不了）就改用 MJPEG，之后不再试 ---------- */
/* 放弃这一路画面，改用下一种。服务端说走不通（404：没有编码器、手机不支持）就不再试；只是第一帧迟迟不来
 * （viewer 或守护进程正在重启、编码器正在启动）的，过一阵再试：之前这样一次就永远停在 MJPEG。最多再试几次，
 * 真走不通的不会一直断画面 */
const VIDEO_RETRY_MS = [30000, 60000, 120000];
function giveUpVideo(dev, permanent) {
  // 每一路只有一个等着的重试：再放弃一次时换成新的，切换设备时清掉（info.js），不会过后冒出来重连一次
  const key = dev ? 'devTimer' : 'offTimer';
  clearTimeout(V[key]); V[key] = 0;
  if (dev) V.noDevice = true; else V.off = true;
  if (permanent) return;
  const n = dev ? (V.devRetries = (V.devRetries || 0) + 1) : (V.offRetries = (V.offRetries || 0) + 1);
  if (n > VIDEO_RETRY_MS.length) return;
  V[key] = setTimeout(() => {
    V[key] = 0;
    if (dev) V.noDevice = false; else V.off = false;
    // the host's H.264 only comes in when the phone's own video isn't used: that one, back already, isn't interrupted
    if (S.mode === 'live' && (dev || !(S.deviceVideo && !V.noDevice))) connect();
  }, VIDEO_RETRY_MS[n - 1]);
}
/* 一路画面结束了：出过画面就是断了，照常重连；没出过画面时，服务端或浏览器明确说不行（404、解不了这种编码，
 * `refused`）才不再试，只是断开（服务正在重启、网络抖了一下、解码出错）的过一阵再试，先用下一种 */
function videoEnded(dev, got, refused) {
  if (got) { feedError(); return; }
  giveUpVideo(dev, refused);
  connect();
}
function stopVideo() {
  V.player?.stop(); V.player = null;
  V.on = false; V.got = false; V.rate = null;
  V.device = false; V.crop = false; V.rot = null; V.frameRotation = null; V.bytes = 0; V.codecName = '';
}
function startVideo(q, dev) {
  V.player = IctlViewerVideo.startVideo({
    url: `/video?${q}${dev ? '&src=device' : ''}${lowBandwidthOn() ? '&low=1' : ''}`,
    headers: { 'X-Ictl-Lang': LANG, 'X-Ictl-Device': S.udid },
    onResponse: loggedOut,
    onFrame(f) {
      const g = IctlViewerVideo.frameGeometry(f.displayWidth, f.displayHeight,
        { crop: V.crop, rotation: V.rot, size: S.size, display: S.display });
      IctlViewerVideo.drawFrame(cv, f, g);
      const reoriented = V.frameRotation !== g.rotation;
      if (!V.got) { if (dev) V.devRetries = 0; else V.offRetries = 0; }
      V.frameRotation = g.rotation; V.got = true;
      refreshFrame(reoriented);
    },
    onConfig(c) {
      V.device = !!c.annexb; V.crop = !!c.annexb;
      V.codecName = /^(hvc|hev)/.test(c.codec) ? 'HEVC' : 'H.264'; V.label = c.encoder || '';
    },
    onRotation(i) { if (typeof i.rotation === 'number') V.rot = i.rotation; },
    onBytes(n) { V.bytes += n; },
    onEnd({ got, refused }) { stopVideo(); videoEnded(dev, got, refused); },
  });
}
/* Per-second throughput; acknowledgements live in the shared client. */
setInterval(() => { if (V.on) { V.rate = V.bytes; V.bytes = 0; renderFeed(); } }, 1000);
function renderFeed() {
  const dot = $('#feed-dot'), txt = $('#feed-text');
  dot.className = 'feed-dot';
  if (S.mode === 'demo') { txt.textContent = tr('演示画面 · 本地模拟'); return; }
  if (S.mode === 'detecting' || S.stream === 'connecting') { dot.classList.add('wait'); txt.textContent = tr('正在连接画面…'); return; }
  if (frame.hasAttribute('data-absent')) { dot.classList.add('wait'); txt.textContent = tr('等待设备连接'); return; }
  if (S.stream === 'error') { dot.classList.add('off'); txt.textContent = tr('画面断开 · 自动重试中'); return; }
  if (!dims()) { dot.classList.add('wait'); txt.textContent = tr('画面已连接 · 等待屏幕尺寸和方向，仅可观看'); return; }
  const route = S.dstatus?.route === 'hid' ? tr('HID 后备') : S.dstatus?.route === 'native' ? tr('原生') : 'WDA';
  const codec = V.on ? ` · ${V.codecName || 'H.264'}${V.label ? ` ${V.label}` : ''}${V.rate != null ? ` ${Math.round(V.rate / 1024)} KB/s` : ''}` : ' · MJPEG';
  const low = V.on && lowBandwidthOn() ? ` · ${tr('弱网模式')}` : '';
  txt.textContent = `${tr('实时画面')} · ${route}${codec}${low}${S.rtt != null ? ` · ${tr('操作往返')} ${S.rtt} ms` : ''}`;
}

/* ================================================================
 * 设备：状态、切换
 * ================================================================ */
