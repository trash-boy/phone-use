// DOM-only reading/focus adapter. No device commands, text, pixels or authority enter storage.
export const NEAR_BOTTOM = 64;
const LIMIT = 100 * 1024;
export function anchorTarget(saved, ids) {
  if (!saved) return null;
  const id = [saved.id, ...(saved.before || [])].find(id => ids.includes(id));
  return id ? { id, offset: saved.offset } : null;
}
function clean(value) {
  const out = {v:1, tab:['task','mcp','device'].includes(value.tab) ? value.tab : 'task', expanded:value.expanded === true, connected:value.connected === true, anchors:Object.create(null)};
  for (const [key,a] of Object.entries(value.anchors || {}).slice(-80)) {
    if (key.length > 512 || typeof a.id !== 'string' || a.id.length > 256 || !Number.isFinite(a.offset) || Math.abs(a.offset)>100000) throw Error('invalid anchor');
    out.anchors[key] = {id:a.id, offset:a.offset, before:(a.before || []).filter(x => typeof x === 'string' && x.length<=256).slice(0,20), follow:a.follow === true};
  }
  return out;
}
export function readState(storage, key) {
  try { const raw=storage.getItem(key); if (!raw || new TextEncoder().encode(raw).length>LIMIT) return null; const v=JSON.parse(raw); return v.v===1 ? clean(v) : null; } catch { return null; }
}
export function writeState(storage, key, value) {
  try { const raw=JSON.stringify(clean(value)); if (new TextEncoder().encode(raw).length>LIMIT) return false; storage.setItem(key,raw); return true; } catch { return false; }
}
let root, storage, scope='', state, generation=0, timer, observer;
const lists = new Map();
function persist() {
  if (!scope || !state) return;
  const saved=writeState(storage,scope,state);
  for (const node of lists.keys()) node.dataset.readingSaved=String(saved);
}
function schedule() { if (!timer) timer=setTimeout(() => { timer=null; persist(); },200); }
function rows(node) { return [...node.querySelectorAll('[data-item-key]')].filter(n => n.closest('[data-reading-key]')===node && n.getClientRects().length); }
function capture(node, info) {
  const items=rows(node), top=node.getBoundingClientRect().top+node.clientTop;
  // A long operations card can itself start off-screen. Anchor its visible
  // step, so growth earlier inside that same card cannot move the reader.
  const index=items.findIndex(n => n.getBoundingClientRect().bottom>top &&
    !items.some(child => child!==n && n.contains(child) && child.getBoundingClientRect().bottom>top));
  if (index<0) return;
  const item=items[index];
  info.anchor={id:item.dataset.itemKey,offset:item.getBoundingClientRect().top-top,before:items.slice(Math.max(0,index-20),index).reverse().map(n=>n.dataset.itemKey),follow:info.follow};
  if (state) {
    state.anchors[info.key]=info.anchor;
    const keys=Object.keys(state.anchors);
    for (const key of keys.slice(0,Math.max(0,keys.length-80))) delete state.anchors[key];
  }
  schedule();
}
function update(node, info) {
  if (!node.clientHeight || !scope) return;
  const items=rows(node), ids=items.map(n=>n.dataset.itemKey);
  if (!ids.length) return; // Wait for actual items, not a skeleton.
  let saved=info.pending || info.anchor;
  let target=anchorTarget(saved,ids);
  if (info.pending && !target) {
    // Rendered contents belong to a different history. Use the safe default,
    // never a raw scrollTop from a previous task.
    info.pending=null; info.anchor=null; saved=null; target=null;
    node.dataset.readingRestored='unavailable';
  }
  const top=node.getBoundingClientRect().top+node.clientTop;
  if (saved?.follow || !saved) node.scrollTop=node.dataset.readingDirection==='newest'?0:node.scrollHeight;
  else if (target) {
    const item=items.find(n=>n.dataset.itemKey===target.id);
    node.scrollTop+=item.getBoundingClientRect().top-top-target.offset;
  }
  if (info.pending && target) { info.follow=saved.follow; info.pending=null; node.dataset.readingRestored='true'; }
  const added=ids.filter(id=>!info.ids.has(id)).length;
  if (!info.follow && info.ids.size && added) info.unread+=added;
  info.ids=new Set(ids);
  node.dataset.readingFollow=String(info.follow);
  info.notice.textContent=info.unread ? `新增${info.unread}条` : '';
  info.notice.hidden=!info.unread;
  capture(node,info);
}
function scan() {
  for (const [node,info] of lists) if (!node.isConnected || node.dataset.readingKey!==info.key) { info.resize.disconnect(); info.mutations.disconnect(); info.notice.remove(); node.removeEventListener('scroll',info.scroll); lists.delete(node); }
  for (const node of root.querySelectorAll('[data-reading-key]')) {
    if (!node.dataset.readingKey || lists.has(node)) continue;
    const notice=document.createElement('button'); notice.className='reading-new button secondary small'; notice.hidden=true; notice.type='button'; notice.setAttribute('aria-live','polite'); node.after(notice);
    const info={key:node.dataset.readingKey,anchor:null,pending:state?.anchors[node.dataset.readingKey],ids:new Set(),follow:true,unread:0,notice};
    info.scroll=() => {
      // Do not replace a pending refresh anchor with a skeleton's scroll event.
      if (info.pending) return;
      info.follow=node.dataset.readingDirection==='newest' ? node.scrollTop<NEAR_BOTTOM : node.scrollHeight-node.scrollTop-node.clientHeight<NEAR_BOTTOM;
      if (info.follow) { info.unread=0; notice.hidden=true; }
      node.dataset.readingFollow=String(info.follow); node.dataset.readingSaved='false'; capture(node,info);
    };
    notice.onclick=() => { info.follow=true; info.unread=0; info.pending=null; node.scrollTop=node.dataset.readingDirection==='newest'?0:node.scrollHeight; info.scroll(); };
    info.resize=new ResizeObserver(() => update(node,info)); info.resize.observe(node);
    // Observe rows as well as the container: late images and expanded details can grow above the anchor.
    const observed=new Set();
    const watch=() => { const current=new Set(rows(node)); for (const row of observed) if (!current.has(row)) { info.resize.unobserve(row); observed.delete(row); } for (const row of current) if (!observed.has(row)) { info.resize.observe(row); observed.add(row); } update(node,info); };
    info.mutations=new MutationObserver(watch); info.mutations.observe(node,{childList:true,subtree:true,characterData:true});
    node.addEventListener('scroll',info.scroll,{passive:true}); lists.set(node,info); watch();
  }
}
export function startContinuity() {
  root=document.getElementById('root'); if (!root || observer) return;
  try { storage=sessionStorage; } catch { storage=null; }
  observer=new MutationObserver(scan); observer.observe(root,{childList:true,subtree:true,attributes:true,attributeFilter:['data-reading-key']});
  root.addEventListener('click',e => {
    if (!state) return;
    const tab=e.target.closest('[role="tab"]'); if (tab) { state.tab=tab.id.replace('tab-',''); schedule(); }
    if (e.target.closest('.sheet-handle')) queueMicrotask(() => { state.expanded=root.querySelector('.sheet-handle')?.getAttribute('aria-expanded')==='true'; schedule(); });
  });
  root.addEventListener('keydown',e => {
    const dialog=e.target.closest('dialog[open]'); if (!dialog || e.key!=='Tab') return;
    const nodes=[...dialog.querySelectorAll('button,a[href],input,select,textarea,[tabindex]')].filter(n=>!n.disabled && n.tabIndex>=0 && n.getClientRects().length);
    const first=nodes[0], last=nodes.at(-1);
    if (!first) { e.preventDefault(); return; }
    if (e.shiftKey && (document.activeElement===first || !dialog.contains(document.activeElement))) { e.preventDefault(); last.focus(); }
    else if (!e.shiftKey && document.activeElement===last) { e.preventDefault(); first.focus(); }
  });
  addEventListener('pagehide',persist);
  scan();
}
export async function setPrincipal(token) {
  const current=++generation;
  if (timer) { clearTimeout(timer); timer=null; } persist();
  const old=scope; scope=''; state=null;
  for (const [node,info] of lists) { info.resize.disconnect(); info.mutations.disconnect(); info.notice.remove(); node.removeEventListener('scroll',info.scroll); } lists.clear();
  if (!token) { try { if(old) storage?.removeItem(old); } catch {} return false; }
  // A per-tab random salt prevents storing a reusable credential fingerprint. Only an opaque namespace is saved.
  let salt; try { salt=storage?.getItem('phone-use.ui.salt'); if (!salt) { salt=crypto.randomUUID(); storage?.setItem('phone-use.ui.salt',salt); } } catch { salt=crypto.randomUUID(); }
  const digest=await crypto.subtle.digest('SHA-256',new TextEncoder().encode(`${salt}:${location.origin}:${token}`));
  if (current!==generation) return false;
  scope='phone-use.ui.v1.'+[...new Uint8Array(digest)].map(b=>b.toString(16).padStart(2,'0')).join('');
  if (old && old!==scope) { try { storage?.removeItem(old); } catch {} }
  state=readState(storage,scope) || clean({}); const restoring=state.connected;
  queueMicrotask(() => { if (current!==generation) return; root.querySelector(`#tab-${state.tab}`)?.click(); const handle=root.querySelector('.sheet-handle'); if (handle && (handle.getAttribute('aria-expanded')==='true')!==state.expanded) handle.click(); scan(); });
  return restoring;
}
export function rememberConnection() { if(state && !state.connected) { state.connected=true; schedule(); } }

export function openDialog(dialog) {
  if (dialog.open) return;
  const trigger=document.activeElement;
  dialog.addEventListener('close', () => {
    if (trigger?.isConnected && typeof trigger.focus==='function') trigger.focus({preventScroll:true});
  }, {once:true});
  dialog.showModal();
  dialog.querySelector('[autofocus]')?.focus({preventScroll:true});
}

export function fadeFrame(image) {
  const active=image.getAnimations();
  const opacity=active.length ? getComputedStyle(image).opacity : 0;
  for (const animation of active) animation.cancel();
  if (!matchMedia('(prefers-reduced-motion: reduce)').matches) {
    image.animate([{opacity},{opacity:1}],{duration:80});
  }
}
