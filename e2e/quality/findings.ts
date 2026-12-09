// Shared vocabulary for the quality sweep: what a finding is, how it is keyed,
// and how severity is decided.
//
// The key is what the baseline stores, so it must be stable across runs and
// across machines: surface id (never the URL, which carries query state),
// viewport, check, and a selector that is truncated but deterministic. An axe
// finding also carries its rule id: two rules can report the same element, and
// one rule's baseline entry must not accept the other's violation.
//
// Severity is the difference between a defect and a suspicion. `error` fails
// the run when it is not baselined. `warn` is written to the record and never
// fails: a heuristic that cannot prove intent (clipped text can be deliberate,
// a control can be occluded by its own tooltip) must not block a merge on its
// first day.

export type CheckId =
  // Layout (e2e/quality/layout.ts)
  | "page-overflow-x"
  | "element-past-viewport"
  | "clipped-text"
  | "child-escapes-parent"
  | "zero-size-control"
  | "touch-target-small"
  | "occluded-control"
  | "overlapping-siblings"
  // Runtime (e2e/quality/runtime.ts)
  | "runtime-pageerror"
  | "console-error"
  | "console-warn"
  | "request-failed"
  | "server-error"
  | "forbidden"
  | "unexpected-redirect"
  // Accessibility (axe, riding the same pass)
  | "axe-critical"
  // Interaction sweep (e2e/quality/interactions.ts)
  | "dead-control"
  | "control-crashed"
  | "background-error"
  // Account matrix (e2e/flows/quality-roles.spec.ts)
  | "role-blank-surface"
  | "role-server-error"
  | "role-session-lost"
  | "role-missing-denial"
  | "role-unexpected-denial"
  | "role-data-leak"
  | "role-http-error"
  | "role-slow-load"
  | "role-rail-drift"
  | "role-fixture-missing"
  // Affordance parity (e2e/flows/quality-roles.spec.ts, e2e/quality/actions.ts)
  | "role-affordance-leak"
  | "role-affordance-drift"
  | "role-affordance-baseline";

/** The check families each sweep performs. `judge` takes a caller's list so the
 *  other sweep's expiring entries stay out of its stale set: breadth and
 *  interaction findings share one surface/theme/viewport prefix in the
 *  baseline, and a prefix scan alone would fail the breadth run for an expired
 *  interaction entry it never performs. */
export const BREADTH_CHECKS: readonly CheckId[] = [
  "page-overflow-x",
  "element-past-viewport",
  "clipped-text",
  "child-escapes-parent",
  "zero-size-control",
  "touch-target-small",
  "occluded-control",
  "overlapping-siblings",
  "runtime-pageerror",
  "console-error",
  "console-warn",
  "request-failed",
  "server-error",
  "forbidden",
  "unexpected-redirect",
  "axe-critical",
];

export const INTERACTION_CHECKS: readonly CheckId[] = ["dead-control", "control-crashed"];

export type Severity = "error" | "warn";

export interface Finding {
  check: CheckId;
  severity: Severity;
  /** Stable, human-scannable element path. Truncated at 180 chars. */
  selector: string;
  /** One line a reviewer can act on, including the measured amount. */
  message: string;
  /** Machine detail (rects, deltas, rule id) for the record, not the gate. */
  detail?: Record<string, unknown>;
}

export const MAX_SELECTOR = 180;

/** The axe rule id, when the finding carries one. */
function axeRule(finding: Finding): string {
  const rule = finding.detail?.rule;
  return typeof rule === "string" ? rule : "";
}

/** The baseline key: surface + theme + viewport + check + selector, plus the
 *  axe rule id so two rules on one element keep separate identities. */
export function findingKey(surface: string, theme: string, viewport: string, finding: Finding): string {
  const rule = finding.check === "axe-critical" ? axeRule(finding) : "";
  return `${surface}|${theme}|${viewport}|${finding.check}|${finding.selector}${rule ? `|${rule}` : ""}`;
}

/** The key this finding would have had before axe rules were part of it. The
 *  committed snapshot predates that discriminator, so entries keep matching
 *  until an update run rewrites them under the rule-scoped key. */
export function legacyFindingKey(
  surface: string,
  theme: string,
  viewport: string,
  finding: Finding,
): string | null {
  if (finding.check !== "axe-critical") return null;
  return `${surface}|${theme}|${viewport}|${finding.check}|${finding.selector}`;
}

/** Two findings for the same control can arrive from different checks; this
 *  collapses exact duplicates without hiding a second, different problem. */
export function dedupe(findings: Finding[]): Finding[] {
  const seen = new Map<string, Finding>();
  for (const finding of findings) {
    const key = `${finding.check}|${finding.selector}|${finding.message}`;
    if (!seen.has(key)) seen.set(key, finding);
  }
  return [...seen.values()];
}

/** Errors first, then by check, so a report reads worst-first. */
export function sortFindings(findings: Finding[]): Finding[] {
  const rank = (f: Finding) => (f.severity === "error" ? 0 : 1);
  return [...findings].sort(
    (a, b) => rank(a) - rank(b) || a.check.localeCompare(b.check) || a.selector.localeCompare(b.selector),
  );
}
