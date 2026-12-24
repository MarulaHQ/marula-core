// Client-side navigation fallback for a router click that never lands.
//
// Purpose: when a same-origin link is intercepted by the client router, the
// browser's native navigation is cancelled before the RSC transition is
// requested. If a proxy or guard redirects that request instead of returning a
// flight payload, the App Router can leave the URL where it started with no
// error and no way to move through the shell. This listener watches only those
// intercepted same-origin link clicks: if the location has not changed after a
// short grace period, it falls back to a document navigation for the link's
// destination. Healthy client-side transitions are untouched.
//
// Non-purpose: no interception of its own. Plain links are left to the browser,
// same-page/hash links are ignored, and modifiers, downloads, other targets and
// external origins are skipped. A link that deliberately prevents default for
// custom behaviour can opt out with `data-navigation-fallback="off"`. Any newer
// click, key press or history traversal cancels an older pending fallback.
//
// The timer is deliberately short and only starts after `defaultPrevented` is
// observed after the click dispatch completes, so a normal native navigation
// never schedules a fallback.

export const NAVIGATION_FALLBACK_MS = 4_000;
export const NAVIGATION_FALLBACK_POLL_MS = 250;

export interface FallbackLocation {
  readonly href: string;
  readonly origin: string;
  assign(url: string): void;
}

export interface NavigationFallbackEnv {
  document: Document;
  location: FallbackLocation;
  setTimeout(callback: () => void, delayMs: number): number;
  clearTimeout(handle: number): void;
  delayMs?: number;
  pollMs?: number;
}

function anchorFor(event: MouseEvent): Element | null {
  const target = event.target;
  if (target === null || typeof target !== "object" || !("closest" in target)) {
    return null;
  }
  return (target as Element).closest("a[href]");
}

/** The absolute href a click should optionally fall back to, or null when the
 * click is not a plain same-origin document navigation. */
export function fallbackHrefForClick(
  event: MouseEvent,
  location: Pick<FallbackLocation, "href" | "origin">,
): string | null {
  if (event.button !== 0) return null;
  if (event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return null;
  const anchor = anchorFor(event);
  if (anchor === null) return null;
  const target = anchor.getAttribute("target");
  if (target !== null && target !== "" && target !== "_self") return null;
  if (anchor.hasAttribute("download")) return null;
  if (anchor.getAttribute("data-navigation-fallback") === "off") return null;
  const rel = anchor.getAttribute("rel");
  if (rel !== null && rel.split(/\s+/).includes("external")) return null;
  const raw = anchor.getAttribute("href");
  if (raw === null || raw.trim() === "") return null;

  let url: URL;
  let current: URL;
  try {
    url = new URL(raw, location.href);
    current = new URL(location.href);
  } catch {
    return null;
  }
  if (url.protocol !== "http:" && url.protocol !== "https:") return null;
  if (url.origin !== location.origin) return null;
  if (url.pathname === current.pathname && url.search === current.search) return null;
  return url.href;
}

/** Installs the capture-phase click watcher and returns its cleanup. */
export function installNavigationFallback({
  document,
  location,
  setTimeout: schedule,
  clearTimeout: cancel,
  delayMs = NAVIGATION_FALLBACK_MS,
  pollMs = NAVIGATION_FALLBACK_POLL_MS,
}: NavigationFallbackEnv): () => void {
  let armed: number | null = null;
  let pending: { handle: number; watch: number | null; startHref: string } | null = null;

  const clearArmed = () => {
    if (armed !== null) {
      cancel(armed);
      armed = null;
    }
  };
  const clearPending = () => {
    if (pending === null) return;
    cancel(pending.handle);
    if (pending.watch !== null) cancel(pending.watch);
    pending = null;
  };
  const clearAll = () => {
    clearArmed();
    clearPending();
  };

  const watch = (startHref: string) => {
    if (pending === null || pending.startHref !== startHref) return;
    // Another route committed during the grace period: the original click is
    // superseded, and a later history traversal back to startHref must not
    // revive it.
    if (location.href !== startHref) {
      clearPending();
      return;
    }
    pending.watch = schedule(() => watch(startHref), pollMs);
  };

  const onClick = (event: MouseEvent) => {
    const href = fallbackHrefForClick(event, location);
    if (href === null) {
      // A newer click — the current-route rail link, another control, or an
      // opted-out/same-page link — supersedes any older pending fallback.
      clearAll();
      return;
    }
    const startHref = location.href;
    // The latest click wins; an earlier pending fallback must not override it.
    clearAll();
    armed = schedule(() => {
      armed = null;
      // A click the router or an app handler did not intercept is already a
      // native navigation.
      if (!event.defaultPrevented) return;
      // A route change already landed before we even armed the grace timer.
      if (location.href !== startHref) return;
      const handle = schedule(() => {
        if (pending === null || pending.startHref !== startHref) return;
        if (pending.watch !== null) cancel(pending.watch);
        pending = null;
        // A commit or redirect happened during the grace period: never
        // override a navigation that actually moved the page.
        if (location.href !== startHref) return;
        location.assign(href);
      }, delayMs);
      pending = { handle, watch: null, startHref };
      pending.watch = schedule(() => watch(startHref), pollMs);
    }, 0);
  };

  document.addEventListener("click", onClick, true);
  document.addEventListener("keydown", clearAll, true);
  document.defaultView?.addEventListener("popstate", clearAll);
  return () => {
    document.removeEventListener("click", onClick, true);
    document.removeEventListener("keydown", clearAll, true);
    document.defaultView?.removeEventListener("popstate", clearAll);
    clearAll();
  };
}
