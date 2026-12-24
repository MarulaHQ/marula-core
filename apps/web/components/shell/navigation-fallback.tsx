// NavigationFallback — mounts the client-router failure fallback once in the
// staff shell. Renders nothing.
//
// Client boundary required: the fallback owns a document click listener and
// reads window.location, neither of which exists during server rendering.

"use client";

import { useEffect } from "react";
import { installNavigationFallback } from "../../lib/navigation-fallback";

export function NavigationFallback(): null {
  useEffect(
    () =>
      installNavigationFallback({
        document,
        location: window.location,
        setTimeout: (callback, delayMs) => window.setTimeout(callback, delayMs),
        clearTimeout: (handle) => window.clearTimeout(handle),
      }),
    [],
  );
  return null;
}
