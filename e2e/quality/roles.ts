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
const MANAGER_ONLY = ["/settings/export", "/settings/team", "/settings/self-host"];
// The report authoring surface is gated on the AI feature being enabled on
// this stack, so it renders its typed "not available" state for every actor,
// the owner included.
const REPORTS_AUTHOR = ["/reports/author"];

export const DENIED_ROUTES: Record<string, string[]> = {
  owner: [...REPORTS_AUTHOR],
  admin: [...REPORTS_AUTHOR],
  dispatcher: [...ADMIN_MODULE, "/settings/export", "/settings/self-host", ...REPORTS_AUTHOR],
  technician: [...ADMIN_MODULE, ...MANAGER_ONLY, ...REPORTS_AUTHOR],
  senior_tech: [...ADMIN_MODULE, ...MANAGER_ONLY, ...REPORTS_AUTHOR],
  bookkeeper: [...ADMIN_MODULE, ...MANAGER_ONLY, ...REPORTS_AUTHOR],
  auditor: ["/settings/export", "/settings/team", "/settings/self-host", ...REPORTS_AUTHOR],
  read_only: ["/settings/export", "/settings/team", "/settings/self-host", ...REPORTS_AUTHOR],
};

/** A typed refusal, in the copy the app actually renders. */
export const DENIAL_PATTERN =
  /not available yet|cannot read the admin module|cannot read the directory|available to managers|role cannot read|doesn't allow viewing|not visible in your workspace/i;

/** Route suffixes that are deliberately not part of the staff sweep. */
export const ROLE_SWEEP_SKIP = new Set(["/", "/dev", "/welcome", "/share", "/onboarding"]);
