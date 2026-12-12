// WEB_BASE controls static assets only. The viewer explicitly opts into mounted
// APIs; standalone /iphone/ deployments still call APIs at the origin root.
export function apiBase(explicit = "", page = globalThis) {
  const base = String(explicit || "").trim().replace(/\/+$/, "");
  const origin = page.location?.origin || "";
  return page.__PHONE_USE_CONSOLE__ && (!base || base === origin)
    ? `${base}/console` : base;
}
export function apiUrl(route, explicit = "", page = globalThis) {
  if (/^https?:\/\//i.test(route)) return new URL(route);
  const base = new URL(`${apiBase(explicit, page)}/`, `${page.location?.origin || "http://localhost"}/`);
  // Preserve an already mounted URL returned by the gateway.
  if (base.pathname !== "/" && route.startsWith(base.pathname)) return new URL(route, base);
  return new URL(route.replace(/^\//, ""), base);
}
