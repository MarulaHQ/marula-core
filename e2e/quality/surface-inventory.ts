// The canonical surface inventory — every route a browser can open.
//
// Purpose: one list the sweep, the role matrix, the report and the axe audit
// read, so "which surfaces exist" has a single answer that is checked against
// the route tree (apps/web/tests/app/surface-inventory.test.ts). A new
// page.tsx that is not classified here fails that test; a listed route that no
// longer exists fails it too.
//
// The data lives beside this module in surface-inventory.json so a plain
// `node` script can read it without a TypeScript loader; this module is the
// typed view the E2E helpers import.
//
// Fields:
//   id        stable key, used in baselines and report tables — never reused
//   path      the route as the app serves it ("[id]" for a dynamic segment)
//   area      the rail section that owns it (RAIL_SECTIONS id), or one of
//             "auth" | "portal" | "share" | "dev" | "onboarding" | "global"
//   auth      who may open it: "staff" | "portal" | "public"
//   dynamic   true when the path needs a real record id to render
//   critical  true when a broken layout or dead control stops daily work
//
// Non-purpose: permissions per role (that is e2e/quality/roles.ts) and test
// status (that is scripts/quality-report.mjs reading the run artifacts).

import { readFileSync } from "node:fs";
import * as path from "node:path";

export type SurfaceArea =
  | "today" | "tickets" | "clients" | "devices" | "stock" | "purchasing"
  | "automation" | "knowledge" | "reports" | "settings" | "auth"
  | "portal" | "share" | "dev" | "onboarding" | "global";

export type SurfaceAuth = "staff" | "portal" | "public";

export interface Surface {
  id: string;
  path: string;
  area: SurfaceArea;
  auth: SurfaceAuth;
  dynamic: boolean;
  critical: boolean;
}

interface InventoryFile {
  surfaces: Surface[];
}

export const SURFACES: Surface[] = (
  JSON.parse(
    readFileSync(path.join(__dirname, "surface-inventory.json"), "utf8"),
  ) as InventoryFile
).surfaces;

/** Surfaces a reviewer can open without a seeded record behind them. */
export const STATIC_SURFACES = SURFACES.filter((s) => !s.dynamic);

/** The small set the interaction sweep and the studio default to. */
export const CRITICAL_SURFACES = SURFACES.filter((s) => s.critical);
