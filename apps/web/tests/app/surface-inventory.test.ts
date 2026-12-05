// Surface inventory integrity: every page.tsx route must be classified in
// e2e/quality/surface-inventory.ts, and every classified route must still
// exist. This is the test that makes coverage decay impossible to do
// silently — adding a page without adding it to the inventory fails here.
//
// It is deliberately a set comparison, not a count: counts drift with a
// comment. Every route is compared, both directions.
import { existsSync, readFileSync, readdirSync, statSync } from "fs";
import { join } from "path";
import { describe, expect, it } from "vitest";

// Read the data file directly rather than importing the E2E module: this test
// lives inside the web package, and the inventory deliberately lives at the
// repo root where the Playwright suite and the plain-node report can both read
// it. A path read keeps that boundary without widening Vitest's fs allowlist.
interface Surface {
  id: string;
  path: string;
  area: string;
  auth: string;
  dynamic: boolean;
  critical: boolean;
}

const INVENTORY = join(__dirname, "../../../../e2e/quality/surface-inventory.json");
const SURFACES: Surface[] = (
  JSON.parse(readFileSync(INVENTORY, "utf8")) as { surfaces: Surface[] }
).surfaces;

const APP_DIR = join(__dirname, "../../app");
const AREAS = new Set([
  "today", "tickets", "clients", "devices", "stock", "purchasing",
  "automation", "knowledge", "reports", "settings", "auth",
  "portal", "share", "dev", "onboarding", "global",
]);

/** Every route the app serves, route groups removed, dynamic names kept. */
function collectRoutes(dir: string, prefix = ""): string[] {
  const routes: string[] = [];
  for (const entry of readdirSync(dir)) {
    const full = join(dir, entry);
    if (!statSync(full).isDirectory()) continue;
    const segment = entry.replace(/\(.*\)/g, "");
    const next = `${prefix}/${segment}`.replace(/\/+/g, "/");
    if (existsSync(join(full, "page.tsx"))) routes.push(next);
    routes.push(...collectRoutes(full, next));
  }
  return routes;
}

const routes = new Set(collectRoutes(APP_DIR));
// The app's own root page (/ → /today redirect) is not inside a subdirectory,
// so collectRoutes never reaches it.
if (existsSync(join(APP_DIR, "page.tsx"))) routes.add("/");
const inventory = new Map(SURFACES.map((s) => [s.path, s]));

describe("surface inventory", () => {
  it("classifies every route the app serves", () => {
    const unclassified = [...routes].filter((r) => !inventory.has(r)).sort();
    expect(unclassified, `Unclassified routes — add them to e2e/quality/surface-inventory.ts:\n${unclassified.join("\n")}`).toEqual([]);
  });

  it("lists no route the app does not serve", () => {
    const missing = [...inventory.keys()].filter((r) => !routes.has(r)).sort();
    expect(missing, `Inventory entries with no page.tsx — remove or fix:\n${missing.join("\n")}`).toEqual([]);
  });

  it("uses a unique id per surface", () => {
    const ids = SURFACES.map((s) => s.id);
    expect(new Set(ids).size).toBe(ids.length);
  });

  it("marks a dynamic route as dynamic, and only a dynamic route", () => {
    for (const surface of SURFACES) {
      expect(surface.dynamic, surface.path).toBe(surface.path.includes("["));
    }
  });

  it("uses a known area and a valid auth tier", () => {
    for (const surface of SURFACES as Surface[]) {
      expect(AREAS.has(surface.area), `${surface.path} area ${surface.area}`).toBe(true);
      expect(["staff", "portal", "public"], surface.path).toContain(surface.auth);
    }
  });

  it("keeps the critical set meaningful", () => {
    const critical = SURFACES.filter((s) => s.critical);
    // The sweep and the studio both default to the critical set, so it must
    // stay small enough to run on a PR and large enough to cover the day.
    expect(critical.length).toBeGreaterThanOrEqual(15);
    expect(critical.length).toBeLessThanOrEqual(40);
    expect(critical.some((s) => s.path === "/today")).toBe(true);
    expect(critical.some((s) => s.path === "/tickets")).toBe(true);
  });
});
