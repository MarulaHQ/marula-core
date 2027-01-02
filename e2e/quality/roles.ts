// The account matrix's actors and their hand-written expectations.
//
// The shipped presets live in crates/core-domain/src/policy.rs. The demo org
// logs in only four of them, so the spec mints the other four through the
// invite API with the demo password (the E2E harness logs in with that
// constant). Every email is per worker, so four workers do not race on 409s.
//
// The nav is role-blind on purpose: RAIL_SECTIONS and SETTINGS_RAIL say so in
// their headers, and the role spec asserts that everyone sees the same rail.
// What differs is the page state behind it, so the expectations below name the
// routes that must render a typed denial rather than a blank shell.

export interface RoleActor {
  id: string;
  label: string;
  /** Demo login, or null when the spec must mint the actor. */
  demoEmail: string | null;
  /** Builtin preset accepted by POST /api/v1/org/users. */
  preset: string;
  /** True when the actor's role comes from the demo seed. */
  seeded: boolean;
}

export const ROLE_ACTORS: RoleActor[] = [
  { id: "owner", label: "Owner", demoEmail: "owner@demo.local", preset: "owner", seeded: true },
  {
    id: "admin",
    label: "Admin (demo bookkeeper login)",
    demoEmail: "bookkeeper@demo.local",
    preset: "admin",
    seeded: true,
  },
  { id: "dispatcher", label: "Dispatcher", demoEmail: "dispatcher@demo.local", preset: "dispatcher", seeded: true },
  { id: "technician", label: "Technician", demoEmail: "tech@demo.local", preset: "technician", seeded: true },
  { id: "senior_tech", label: "Senior technician", demoEmail: null, preset: "senior_tech", seeded: false },
  { id: "bookkeeper", label: "Bookkeeper", demoEmail: null, preset: "bookkeeper", seeded: false },
  { id: "auditor", label: "Auditor", demoEmail: null, preset: "auditor", seeded: false },
  { id: "read_only", label: "Read-only", demoEmail: null, preset: "read_only", seeded: false },
];

/** A page that the role must be refused, with copy it must show instead. */
const ADMIN_MODULE = [
  "/settings/quarantine",
  "/settings/dead-work",
  "/settings/object-integrity",
];
const MANAGER_ONLY = ["/settings/export", "/settings/team", "/settings/self-host", "/settings/payroll"];
// Tax settings read `tax:read`. Bookkeeper and Auditor hold it; Dispatcher,
// Technician, Senior Tech and Read-only do not.
const TAX_SETTINGS = ["/settings/tax"];
// E-signature settings read `esign:read`; the migration backfills it onto the
// Owner and Admin presets only.
const ESIGN_SETTINGS = ["/settings/esign"];
// The run ledger reads `admin:view`, so every role without the Admin module
// gets its typed refusal while the authoring list above it still opens.
const AUTOMATION_RUNS = ["/automations/runs"];
// The Commercial module is the back office's: Technician and Senior Tech hold
// MoveStock but no Commercial view, so every Commercial surface refuses them.
const COMMERCIAL_SURFACES = [
  "/stock",
  "/stock/locations",
  "/stock/tools",
  "/purchasing",
  "/purchasing/vendors",
  "/sales/quotes",
  "/sales/pipeline",
  "/sales/catalog",
];
// The report authoring surface is gated on the AI feature being enabled on
// this stack, so it renders its typed "not available" state for every actor,
// the owner included.
const REPORTS_AUTHOR = ["/reports/author"];

export const DENIED_ROUTES: Record<string, string[]> = {
  owner: [...REPORTS_AUTHOR],
  admin: [...REPORTS_AUTHOR],
  dispatcher: [
    ...ADMIN_MODULE,
    "/settings/export",
    "/settings/self-host",
    "/settings/reporting",
    "/settings/payroll",
    ...TAX_SETTINGS,
    ...ESIGN_SETTINGS,
    ...AUTOMATION_RUNS,
    ...REPORTS_AUTHOR,
  ],
  technician: [
    ...ADMIN_MODULE,
    ...MANAGER_ONLY,
    "/settings/reporting",
    ...TAX_SETTINGS,
    ...ESIGN_SETTINGS,
    ...COMMERCIAL_SURFACES,
    ...AUTOMATION_RUNS,
    ...REPORTS_AUTHOR,
  ],
  senior_tech: [
    ...ADMIN_MODULE,
    ...MANAGER_ONLY,
    "/settings/reporting",
    ...TAX_SETTINGS,
    ...ESIGN_SETTINGS,
    ...COMMERCIAL_SURFACES,
    ...AUTOMATION_RUNS,
    ...REPORTS_AUTHOR,
  ],
  // A bookkeeper holds Invoicing plus view on Clients, Commercial, Time and
  // Reporting — not the knowledge base.
  bookkeeper: [
    ...ADMIN_MODULE,
    ...MANAGER_ONLY,
    "/settings/reporting",
    ...ESIGN_SETTINGS,
    ...AUTOMATION_RUNS,
    "/kb",
    "/kb/domains",
    "/kb/expirations",
    ...REPORTS_AUTHOR,
  ],
  auditor: [
    "/settings/export",
    "/settings/team",
    "/settings/self-host",
    "/settings/reporting",
    "/settings/payroll",
    ...ESIGN_SETTINGS,
    ...REPORTS_AUTHOR,
  ],
  read_only: [
    "/settings/export",
    "/settings/team",
    "/settings/self-host",
    "/settings/reporting",
    "/settings/payroll",
    ...TAX_SETTINGS,
    ...ESIGN_SETTINGS,
    ...REPORTS_AUTHOR,
  ],
};

/** A typed refusal, in the copy the app actually renders. The last two
 *  alternatives are the shared IF3 `forbidden` copy a page shows when its
 *  module read is refused (e.g. every Commercial surface for a technician). */
export const DENIAL_PATTERN =
  /not available yet|cannot read the admin module|cannot read the directory|available to managers|role cannot read|doesn't allow viewing|not visible in your workspace|don't have permission|do not have permission/i;

/** Route suffixes that are deliberately not part of the staff sweep. */
export const ROLE_SWEEP_SKIP = new Set(["/", "/dev", "/welcome", "/share", "/onboarding"]);
