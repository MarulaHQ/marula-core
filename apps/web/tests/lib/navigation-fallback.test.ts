import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  fallbackHrefForClick,
  installNavigationFallback,
  NAVIGATION_FALLBACK_MS,
  NAVIGATION_FALLBACK_POLL_MS,
} from "../../lib/navigation-fallback";

function fakeLocation(initial: string) {
  let href = initial;
  const assigned: string[] = [];
  return {
    get href() {
      return href;
    },
    origin: new URL(initial).origin,
    assign: (url: string) => {
      assigned.push(url);
    },
    commit(next: string) {
      href = next;
    },
    assigned,
  };
}

function makeAnchor(href: string, attrs: Record<string, string> = {}): HTMLAnchorElement {
  const anchor = document.createElement("a");
  anchor.setAttribute("href", href);
  for (const [key, value] of Object.entries(attrs)) anchor.setAttribute(key, value);
  document.body.appendChild(anchor);
  return anchor;
}

function click(
  target: HTMLElement,
  init: MouseEventInit = {},
  preventDefault = false,
): MouseEvent {
  const listener = (event: MouseEvent) => {
    if (preventDefault) event.preventDefault();
  };
  target.addEventListener("click", listener);
  const event = new MouseEvent("click", {
    bubbles: true,
    cancelable: true,
    button: 0,
    ...init,
  });
  target.dispatchEvent(event);
  target.removeEventListener("click", listener);
  return event;
}

function inspect(anchor: HTMLAnchorElement, location: ReturnType<typeof fakeLocation>, init: MouseEventInit = {}) {
  let result: string | null | undefined;
  const listener = (event: MouseEvent) => {
    result = fallbackHrefForClick(event, location);
  };
  anchor.addEventListener("click", listener);
  anchor.dispatchEvent(
    new MouseEvent("click", { bubbles: true, cancelable: true, button: 0, ...init }),
  );
  anchor.removeEventListener("click", listener);
  return result;
}

describe("navigation fallback", () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });
  afterEach(() => {
    vi.useRealTimers();
    document.body.replaceChildren();
  });

  it("accepts a plain same-origin link to another route", () => {
    const location = fakeLocation("https://tenant.example/clients");
    const anchor = makeAnchor("/tickets");
    expect(inspect(anchor, location)).toBe("https://tenant.example/tickets");
    expect(inspect(makeAnchor("/tickets?view=mine#top"), location)).toBe(
      "https://tenant.example/tickets?view=mine#top",
    );
  });

  it("ignores same-page, external, download, new-tab and modified clicks", () => {
    const location = fakeLocation("https://tenant.example/clients?view=open");
    expect(inspect(makeAnchor("/clients?view=open"), location)).toBeNull();
    expect(inspect(makeAnchor("#top"), location)).toBeNull();
    expect(inspect(makeAnchor(""), location)).toBeNull();
    expect(inspect(makeAnchor("   "), location)).toBeNull();
    expect(inspect(makeAnchor("http://["), location)).toBeNull();
    expect(inspect(makeAnchor("https://other.example/tickets"), location)).toBeNull();
    expect(inspect(makeAnchor("mailto:help@example.test"), location)).toBeNull();
    expect(inspect(makeAnchor("/tickets", { target: "_blank" }), location)).toBeNull();
    expect(inspect(makeAnchor("/tickets", { download: "" }), location)).toBeNull();
    expect(inspect(makeAnchor("/tickets", { rel: "external nofollow" }), location)).toBeNull();
    expect(inspect(makeAnchor("/tickets", { "data-navigation-fallback": "off" }), location)).toBeNull();
    expect(inspect(makeAnchor("/tickets"), location, { metaKey: true })).toBeNull();
    expect(inspect(makeAnchor("/tickets"), location, { ctrlKey: true })).toBeNull();
    expect(inspect(makeAnchor("/tickets"), location, { shiftKey: true })).toBeNull();
    expect(inspect(makeAnchor("/tickets"), location, { altKey: true })).toBeNull();
    expect(inspect(makeAnchor("/tickets"), location, { button: 1 })).toBeNull();
  });

  it("falls back to a document navigation when an intercepted click never changes the route", () => {
    const location = fakeLocation("https://tenant.example/clients");
    const cleanup = installNavigationFallback({
      document,
      location,
      setTimeout: (callback, delayMs) => window.setTimeout(callback, delayMs),
      clearTimeout: (handle) => window.clearTimeout(handle),
    });
    try {
      const anchor = makeAnchor("/tickets");
      click(anchor, {}, true);
      expect(location.assigned).toEqual([]);
      vi.advanceTimersByTime(0);
      vi.advanceTimersByTime(NAVIGATION_FALLBACK_MS - 1);
      expect(location.assigned).toEqual([]);
      vi.advanceTimersByTime(1);
      expect(location.assigned).toEqual(["https://tenant.example/tickets"]);
    } finally {
      cleanup();
    }
  });

  it("does not touch a native link or a route change that commits in time", () => {
    const location = fakeLocation("https://tenant.example/clients");
    const cleanup = installNavigationFallback({
      document,
      location,
      setTimeout: (callback, delayMs) => window.setTimeout(callback, delayMs),
      clearTimeout: (handle) => window.clearTimeout(handle),
    });
    try {
      // Native navigation: default was not prevented.
      click(makeAnchor("/tickets"), {}, false);
      vi.advanceTimersByTime(NAVIGATION_FALLBACK_MS + 10);
      expect(location.assigned).toEqual([]);

      // Intercepted click, but the router commits before the grace expires.
      const anchor = makeAnchor("/today");
      click(anchor, {}, true);
      vi.advanceTimersByTime(0);
      location.commit("https://tenant.example/today");
      vi.advanceTimersByTime(NAVIGATION_FALLBACK_MS);
      expect(location.assigned).toEqual([]);
    } finally {
      cleanup();
    }
  });

  it("invalidates a pending fallback when another route commits or history traverses", () => {
    const location = fakeLocation("https://tenant.example/clients");
    const cleanup = installNavigationFallback({
      document,
      location,
      setTimeout: (callback, delayMs) => window.setTimeout(callback, delayMs),
      clearTimeout: (handle) => window.clearTimeout(handle),
    });
    try {
      // Commit to another route, then return to the starting URL before the
      // grace period ends: the poll saw the commit and dropped the pending op.
      click(makeAnchor("/tickets"), {}, true);
      vi.advanceTimersByTime(0);
      vi.advanceTimersByTime(NAVIGATION_FALLBACK_POLL_MS);
      location.commit("https://tenant.example/today");
      vi.advanceTimersByTime(NAVIGATION_FALLBACK_POLL_MS);
      location.commit("https://tenant.example/clients");
      vi.advanceTimersByTime(NAVIGATION_FALLBACK_MS);
      expect(location.assigned).toEqual([]);

      // A popstate (Back/Forward) supersedes the pending click immediately.
      click(makeAnchor("/tickets"), {}, true);
      vi.advanceTimersByTime(0);
      window.dispatchEvent(new Event("popstate"));
      location.commit("https://tenant.example/today");
      location.commit("https://tenant.example/clients");
      vi.advanceTimersByTime(NAVIGATION_FALLBACK_MS);
      expect(location.assigned).toEqual([]);
    } finally {
      cleanup();
    }
  });

  it("cancels an earlier fallback on a current-route link, another control, or a key press", () => {
    const location = fakeLocation("https://tenant.example/today");
    const cleanup = installNavigationFallback({
      document,
      location,
      setTimeout: (callback, delayMs) => window.setTimeout(callback, delayMs),
      clearTimeout: (handle) => window.clearTimeout(handle),
    });
    try {
      // Stalled /tickets click, then the user selects the current /today route.
      click(makeAnchor("/tickets"), {}, true);
      vi.advanceTimersByTime(0);
      click(makeAnchor("/today"), {}, true);
      vi.advanceTimersByTime(NAVIGATION_FALLBACK_MS);
      expect(location.assigned).toEqual([]);

      // Stalled /tickets click, then a programmatic-route button (e.g. Switch
      // ticket) is clicked before the grace timer expires.
      const button = document.createElement("button");
      button.type = "button";
      document.body.appendChild(button);
      click(makeAnchor("/tickets"), {}, true);
      vi.advanceTimersByTime(0);
      click(button);
      vi.advanceTimersByTime(NAVIGATION_FALLBACK_MS);
      expect(location.assigned).toEqual([]);

      // Stalled /tickets click, then a keyboard shortcut is pressed.
      click(makeAnchor("/tickets"), {}, true);
      vi.advanceTimersByTime(0);
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "2", bubbles: true }));
      vi.advanceTimersByTime(NAVIGATION_FALLBACK_MS);
      expect(location.assigned).toEqual([]);
    } finally {
      cleanup();
    }
  });

  it("cancels a pending fallback on cleanup and on a newer click", () => {
    const location = fakeLocation("https://tenant.example/clients");
    const cleanup = installNavigationFallback({
      document,
      location,
      setTimeout: (callback, delayMs) => window.setTimeout(callback, delayMs),
      clearTimeout: (handle) => window.clearTimeout(handle),
    });
    const first = makeAnchor("/tickets");
    const second = makeAnchor("/today");
    click(first, {}, true);
    vi.advanceTimersByTime(0);
    click(second, {}, true);
    vi.advanceTimersByTime(0);
    vi.advanceTimersByTime(NAVIGATION_FALLBACK_MS);
    expect(location.assigned).toEqual(["https://tenant.example/today"]);

    click(first, {}, true);
    vi.advanceTimersByTime(0);
    cleanup();
    vi.advanceTimersByTime(NAVIGATION_FALLBACK_MS);
    expect(location.assigned).toEqual(["https://tenant.example/today"]);
  });
});
