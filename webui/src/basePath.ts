// The browser sees the external Ingress prefix; Supervisor strips it before forwarding.
function resolveBasePath(): string {
  const path = window.location.pathname;
  const ingress = path.match(/^\/api\/hassio_ingress\/[^/]+(?=\/|$)/);
  if (ingress) return ingress[0];
  if (path === "/app/u-fanctl" || path.startsWith("/app/u-fanctl/")) return "/app/u-fanctl";
  return "";
}
export const basePath = resolveBasePath();
