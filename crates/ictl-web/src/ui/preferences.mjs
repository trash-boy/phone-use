// Presentation only. Invalid or inaccessible storage falls back to system defaults.
export function applyPreferences(appearance, lang, env = globalThis) {
  try { appearance ??= JSON.parse(env.localStorage.getItem('ictl.appearance.v1')); lang ||= env.localStorage.getItem('ictl.lang'); } catch {}
  appearance ||= {};
  const root = env.document.documentElement;
  root.dataset.scheme = ['light', 'dark'].includes(appearance.theme) ? appearance.theme
    : env.matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light';
  root.dataset.textSize = ['large', 'xlarge'].includes(appearance.textSize) ? appearance.textSize : 'standard';
  root.lang = lang === 'en' ? 'en' : 'zh-CN';
}
if (typeof window !== 'undefined') {
  window.matchMedia('(prefers-color-scheme: dark)').addEventListener('change', () => applyPreferences());
  window.addEventListener('storage', e => { if (e.key === null || e.key === 'ictl.appearance.v1') applyPreferences(); });
}
