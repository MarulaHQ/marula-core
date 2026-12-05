// Per-context tour suppression for the quality sweeps.
//
// Tours are per-user server state: `tours.disabled` lives on the shared demo
// account, and a sweep that flips it is a cross-worker race — a per-cell
// restore can re-arm tours under a peer that is still measuring. The app also
// merges a client-local completion list (`marula-tours-completed`) with the
// server one, so seeding every shipped tour id there suppresses auto-starts
// for one browser context and leaves the account untouched.
import type { Page } from "@playwright/test";
import { TOURS } from "../../apps/web/lib/tours/tours";

const COMPLETED_KEY = "marula-tours-completed";

export async function suppressAutoTours(page: Page): Promise<void> {
  const completed = TOURS.map((tour) => tour.id);
  await page.addInitScript(
    ({ key, ids }) => window.localStorage.setItem(key, JSON.stringify(ids)),
    { key: COMPLETED_KEY, ids: completed },
  );
}
