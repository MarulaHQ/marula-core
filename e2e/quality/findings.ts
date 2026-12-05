// Shared vocabulary for the quality sweep: what a finding is, how it is keyed,
// and how severity is decided.
//
// The key is what the baseline stores, so it must be stable across runs and
// across machines: surface id (never the URL, which carries query state),
// viewport, check, and a selector that is truncated but deterministic.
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
  | "control-crashed";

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

/** The baseline key: surface + theme + viewport + check + selector. */
export function findingKey(surface: string, theme: string, viewport: string, finding: Finding): string {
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
