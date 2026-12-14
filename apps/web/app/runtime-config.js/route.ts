// Runtime API base for the served document (issue 300).
//
// Purpose: an image is built once and deployed at many hostnames, so the URL
// the BROWSER uses to reach the API cannot be a build-time inline. The root
// layout loads this from <head> before the app bundle, and it assigns
// `window.__MARULA_API_URL__` — the same global the desktop shell injects
// (apps/desktop, ADR 0005), so both paths reach `resolveApiBaseUrl` alike.
//
// Non-purpose: no secrets and no other config. The value is a public origin
// the browser already has to be able to reach; `Cache-Control: no-store`
// keeps a rolling deployment from serving the previous tenant's URL.
//
// The desktop app ships this app as a Next standalone *server*
// (scripts/build-desktop.sh), not a static export, so `force-dynamic` cannot
// block that build.
export const dynamic = "force-dynamic";

export function GET(): Response {
  // Trimmed, and only emitted when set: an empty assignment would clobber the
  // desktop shell's earlier injection, and the client falls back to the page
  // origin on its own when the global is absent.
  const configured = process.env.MARULA_WEB_API_URL?.trim() ?? "";
  // JSON.stringify quotes and escapes the value, so a quote or a newline in
  // the deployment config cannot break out of the string literal.
  const body =
    configured === ""
      ? ""
      : `window.__MARULA_API_URL__=${JSON.stringify(configured)};`;
  return new Response(body, {
    headers: {
      "Content-Type": "application/javascript; charset=utf-8",
      "Cache-Control": "no-store",
      "X-Content-Type-Options": "nosniff",
    },
  });
}
