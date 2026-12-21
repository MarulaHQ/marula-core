/**
 * The wire shape of `crates/marula-core-cli/src/install/view.rs`.
 *
 * Purpose: one declaration of what the engine sends, shared by both hosts. The
 * native shell receives it from a Tauri command and the loopback fallback from
 * `/api/state`; the payloads are the same struct serialised, so a field renamed
 * on one side is a typecheck failure on this one rather than a blank cell.
 *
 * Non-purpose: no decisions. Nothing here computes a floor, a default or a
 * consequence — those arrive decided, from the descriptor.
 */

export interface HostFacts {
  cores: number;
  ram_mb: number | null;
  free_disk_gb: number | null;
  docker: string | null;
  gpu: string | null;
  lines: string[];
}

export interface Floors {
  cores: number;
  ram_mb: number;
  disk_gb: number;
}

export interface Service {
  name: string;
  role: string;
  ports: number[];
  needs: string[];
}

export interface ProfileSet {
  name: string;
  value: string;
  secret: boolean;
}

export interface Profile {
  name: string;
  title: string;
  description: string;
  floors: Floors;
  services: Service[];
  fits: boolean;
  missing: string[];
  sets: ProfileSet[];
}

export type ParamKind = "string" | "integer" | "boolean" | "url" | "secret";

export interface Param {
  name: string;
  group: string;
  kind: ParamKind;
  required: boolean;
  default: string | null;
  secret: boolean;
  description: string;
  consequence: string;
  default_rationale: string | null;
  requires: string[];
  conflicts: string[];
  /** `"value (profile)"` when a shipped profile pins this lever. */
  profile_value: string | null;
  /** The closed set this lever accepts. Empty means free text. */
  values: string[];
  /** When a changed value takes effect: restart, recreate, first boot, signs out. */
  effect: string;
}

export interface ConfigRow {
  name: string;
  /** The descriptor's group, or `infrastructure` for the compose-only values. */
  group: string;
  /** The descriptor's one-line description, or why an infrastructure value exists. */
  description: string;
  value: string;
  secret: boolean;
  present: boolean;
  /** `you` | `profile` | `generated` | `kept` | `default`. */
  source: string;
}

export interface Shortfall {
  profile: string;
  needs: string[];
}

export interface Recommendation {
  profile: string | null;
  why: string[];
  shortfall: Shortfall | null;
  embedding_fits: boolean;
}

export interface Status {
  target: string;
  services: string[];
  error: string | null;
}

export interface Installation {
  /** `recorded`, `adopted`, `none` or `refused`. */
  source: "recorded" | "adopted" | "none" | "refused";
  profile: string | null;
  version: string | null;
  dir: string;
  target: string | null;
  compose_project: string | null;
  owned_files: string[];
  reason: string | null;
}

export interface State {
  host: HostFacts;
  profiles: Profile[];
  recommendation: Recommendation;
  params: Param[];
  groups: string[];
  env: ConfigRow[];
  status: Status;
  installation: Installation;
  /** Choices an existing install already made; null fields mean none. */
  defaults: InstallDefaults;
  dir: string;
  embedding: string;
  retrieval: string;
  param_count: number;
  /** The core version this installer was built from. */
  core_version: string;
  /** Whether this app may change the install it is open on. */
  can_write: boolean;
  /** Why writing is refused; null when `can_write` is true. */
  write_refusal: string | null;
}

export interface InstallDefaults {
  profile: string | null;
  images: "build" | "registry" | null;
  restart: "unless-stopped" | "always" | "no" | null;
  image_base: string | null;
}

export interface PlanStep {
  kind: "write" | "run";
  headline: string;
  reason: string;
  source: string;
}

export interface Plan {
  profile: string;
  target: string;
  raw: string;
  steps: PlanStep[];
  manual: string[];
  /** What the plan noticed and did not decide: a dropped lever, a rebuilt shape. */
  notes: string[];
  config: ConfigRow[];
  generated: string[];
  /** Floors this host misses, when a developer install planned past them. */
  unmet_floors: string[];
}

export interface Check {
  name: string;
  ok: boolean;
  /** True for a non-blocking warning, such as a certificate nearing expiry. */
  warning?: boolean;
  detail: string;
}

export interface Doctor {
  ok: boolean;
  checks: Check[];
  services: string[];
  error: string | null;
}

export interface ApplyState {
  running: boolean;
  done: string[];
  failed: string | null;
  manual: string[];
}

/** What an explicit update check found (ADR 0039). */
export interface UpdateCheck {
  installed: string;
  /** `current`, `available` or `none`. */
  availability: "current" | "available" | "none";
  latest: string | null;
  severity: "normal" | "high" | "security" | null;
  revoke: boolean;
  advisories: {
    id: string;
    severity: "normal" | "high" | "security";
    summary: string;
    fixed_in: string;
  }[];
  sentence: string;
  error: string | null;
}

export interface PlanRequest {
  profile: string;
  overrides: Record<string, string>;
  /** `build` compiles this checkout, `registry` pulls the release's digests. */
  images?: "build" | "registry";
  /** What the long-running services do after an exit. */
  restart?: "unless-stopped" | "always" | "no";
  /** Developer mode may plan a shape this machine cannot carry. */
  allow_unfit?: boolean;
  /** The registry prefix for a registry install, when a person types one. */
  image_base?: string;
}

export interface Credentials {
  /** A one-time token redeemed from the terminal's URL, browser host only. */
  token?: string;
}

/** One step of a lifecycle act, as the engine's JSON reports it. */
export interface ActStep {
  number: number;
  step: string;
  reason: string;
  source: string;
}

export interface ActError {
  kind: "ok" | "refused" | "failed" | "needs-person" | string;
  message: string;
}

export interface InstalledRef {
  dir: string;
  profile: string;
  version: string;
}

/** `marula repair` plan or result. */
export interface RepairView {
  schema: string;
  installed: InstalledRef | null;
  target: string;
  plan: ActStep[];
  changes: ActStep[];
  keeps: string[];
  manual: string[];
  notes: string[];
  drift: string[];
  missing: string[];
  backups: string[];
  applied: string[];
  doctor: Check[];
  error: ActError | null;
}

export interface ReconfigureRow {
  name: string;
  effect: string;
  consequence: string;
  before: string | null;
  after: string | null;
  secret: boolean;
}

/** `marula reconfigure` diff or result. */
export interface ReconfigureView {
  schema: string;
  installed: InstalledRef | null;
  target: string;
  profile: { from: string; to: string } | null;
  changes: {
    added: ReconfigureRow[];
    changed: ReconfigureRow[];
    removed: ReconfigureRow[];
  };
  services: { restart: string[]; recreate: string[]; added: string[]; removed: string[] };
  plan: ActStep[];
  keeps: string[];
  manual: string[];
  notes: string[];
  applied: string[];
  doctor: Check[];
  error: ActError | null;
}

export interface RemovalStepView {
  step: number;
  action: string;
  resource: string;
  reason: string;
}

/** `marula uninstall` ledger or receipt. */
export interface UninstallView {
  schema: number;
  installed: boolean;
  target: string;
  reach: string;
  dir: string | null;
  plan: RemovalStepView[];
  kept: string[];
  left: string[];
  notes: string[];
  refused: string[];
  manual: string[];
  removed: string[];
  /** Resources Compose or Docker reported but could not remove. */
  residual: string[];
  failed: string | null;
  /** A backup whose dump exists after the run. */
  backup: string | null;
  /** The backup path a purge plan will write; null for keep-data. */
  backup_planned: string | null;
  error: ActError | null;
}

/** `marula update --apply` review or result for a signed local release. */
export interface UpdateActView {
  schema: string;
  installed: string;
  version: string;
  profile: string;
  advisories: {
    id: string;
    severity: string;
    summary: string;
    fixed_in: string;
  }[];
  plan: ActStep[];
  changes: ActStep[];
  keeps: string[];
  manual: string[];
  notes: string[];
  backup: string | null;
  backup_files?: number;
  applied: string[];
  failed?: string | null;
  rolled_back?: string | null;
  restored?: string[];
  restore_error?: string | null;
  doctor: Check[];
  error: ActError | null;
}
