// The sweep's baseline: what a reviewer has already seen and owned.
//
// Shape is deliberately the same idea as e2e/axe-baseline.json: an entry names
// its owner, a reason, and an expiry date. A finding that is not in the
// baseline fails the run. An entry whose expiry has passed fails with "fix it
// or renew it", so this cannot quietly become a graveyard.
//
// `QUALITY_UPDATE_BASELINE=1` rewrites the file from a run. That run is a
// deliberate review, not a convenience: every entry it writes is a decision
// somebody has to own. Existing entries keep their owner and reason when the
// key still matches; only new keys get the defaults.
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import * as path from "node:path";
import { dedupe, findingKey, legacyFindingKey, sortFindings, type CheckId, type Finding } from "./findings";

const BASELINE_PATH = path.join(__dirname, "baseline.json");

export interface BaselineEntry {
  check: string;
  surface: string;
  /** A layout defect can be theme-specific; the key must not hide the other one. */
  theme: string;
  viewport: string;
  selector: string;
  owner: string;
  reason: string;
  /** YYYY-MM-DD. */
  expires: string;
}

export interface QualityBaseline {
  _meta: { updated: string; note: string };
  entries: Record<string, BaselineEntry>;
}

const NOTE =
  "Known sweep findings, each with an owner and an expiry. A new error fails the run; a warn is recorded but does not block. Renew or fix before `expires`.";

const ENTRY_FIELDS: readonly (keyof BaselineEntry)[] = [
  "check",
  "surface",
  "theme",
  "viewport",
  "selector",
  "owner",
  "reason",
  "expires",
];

function invalid(reason: string): never {
  throw new Error(`baseline: ${reason} (${BASELINE_PATH})`);
}

/**
 * An existing file must have the shape this module writes. `{"entries":null}`
 * or a bare `[]` parses successfully, and treating either as an empty baseline
 * would let update mode replace every owner and reason with the defaults.
 */
function parseBaseline(text: string): QualityBaseline {
  const parsed: unknown = JSON.parse(text);
  if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) {
    invalid("the root must be an object");
  }
  const root = parsed as Record<string, unknown>;
  const entries = root.entries;
  if (typeof entries !== "object" || entries === null || Array.isArray(entries)) {
    invalid("`entries` must be an object");
  }
  for (const [key, value] of Object.entries(entries)) {
    if (typeof value !== "object" || value === null || Array.isArray(value)) {
      invalid(`entry "${key}" must be an object`);
    }
    for (const field of ENTRY_FIELDS) {
      if (typeof (value as Record<string, unknown>)[field] !== "string") {
        invalid(`entry "${key}" is missing a string \`${field}\``);
      }
    }
  }
  const meta = root._meta;
  if (meta !== undefined && (typeof meta !== "object" || meta === null || Array.isArray(meta))) {
    invalid("`_meta` must be an object when present");
  }
  return {
    _meta: (meta as QualityBaseline["_meta"] | undefined) ?? { updated: "", note: NOTE },
    entries: entries as Record<string, BaselineEntry>,
  };
}

export function loadBaseline(): QualityBaseline {
  if (!existsSync(BASELINE_PATH)) return { _meta: { updated: "", note: NOTE }, entries: {} };
  // An existing file that cannot be read or parsed is an error, not an empty
  // baseline: update mode would otherwise overwrite every owner and reason
  // with the defaults. A missing file stays a legitimate first run.
  return parseBaseline(readFileSync(BASELINE_PATH, "utf8"));
}

function today(): string {
  return new Date().toISOString().slice(0, 10);
}

export interface BaselineVerdict {
  /** Errors with no entry: these fail the run. */
  unbaselined: Finding[];
  /** Entries past their expiry that still match a finding: report and fail. */
  expired: BaselineEntry[];
  /** Entries past their expiry with no matching finding: stale, remove them. */
  stale: BaselineEntry[];
  /** Warnings with no entry: recorded, never blocking. */
  warnings: Finding[];
  /** Findings that matched a live entry. */
  baselined: Finding[];
}

export interface JudgeOptions {
  /** The check families the caller performs. When set, an expired entry from
   *  another family is neither this caller's stale set nor a failure: both
   *  sweeps share one surface/theme/viewport prefix in the baseline. */
  checks?: readonly CheckId[];
}

/**
 * Compare one surface's findings (for one viewport) against the baseline.
 * Baseline entries for other viewports of the same surface are not judged here.
 */
export function judge(
  surface: string,
  theme: string,
  viewport: string,
  findings: Finding[],
  baseline: QualityBaseline,
  options: JudgeOptions = {},
): BaselineVerdict {
  const unbaselined: Finding[] = [];
  const warnings: Finding[] = [];
  const baselined: Finding[] = [];
  const matched = new Set<string>();

  for (const finding of dedupe(findings)) {
    const key = findingKey(surface, theme, viewport, finding);
    let entry = baseline.entries[key];
    let matchedKey = key;
    if (!entry) {
      // A snapshot written before axe rules were part of the identity still
      // owns the finding it recorded; the next update run migrates it.
      const legacy = legacyFindingKey(surface, theme, viewport, finding);
      if (legacy) {
        entry = baseline.entries[legacy];
        if (entry) matchedKey = legacy;
      }
    }
    if (entry) {
      matched.add(matchedKey);
      if (entry.expires < today()) {
        // Handled below so the same entry is not reported twice.
      }
      baselined.push(finding);
    } else if (finding.severity === "error") {
      unbaselined.push(finding);
    } else {
      warnings.push(finding);
    }
  }

  const expired: BaselineEntry[] = [];
  const stale: BaselineEntry[] = [];
  const prefix = `${surface}|${theme}|${viewport}|`;
  const families = options.checks ? new Set<string>(options.checks) : null;
  for (const [key, entry] of Object.entries(baseline.entries)) {
    if (!key.startsWith(prefix)) continue;
    if (families && !families.has(entry.check)) continue;
    if (entry.expires >= today()) continue;
    if (matched.has(key)) expired.push(entry);
    else stale.push(entry);
  }

  return {
    unbaselined: sortFindings(unbaselined),
    expired,
    stale,
    warnings: sortFindings(warnings),
    baselined: sortFindings(baselined),
  };
}

/**
 * In update mode, return the baseline with every finding of this surface and
 * viewport recorded. Called once per swept cell, so each file write carries
 * forward the other cells.
 */
export function record(
  surface: string,
  theme: string,
  viewport: string,
  findings: Finding[],
  baseline: QualityBaseline,
  defaults: { owner: string; expires: string },
): QualityBaseline {
  const next: QualityBaseline = { ...baseline, entries: { ...baseline.entries } };
  for (const finding of dedupe(findings)) {
    // Warnings do not block, so they do not belong in the baseline. Recording
    // them would turn a report into a graveyard.
    if (finding.severity !== "error") continue;
    const key = findingKey(surface, theme, viewport, finding);
    if (next.entries[key]) continue;
    // Carry a pre-rule entry's decision onto the rule-scoped key instead of
    // leaving a duplicate behind for the stale check to report.
    const legacy = legacyFindingKey(surface, theme, viewport, finding);
    const previous = legacy ? next.entries[legacy] : undefined;
    if (legacy && previous) delete next.entries[legacy];
    next.entries[key] = {
      check: finding.check,
      surface,
      theme,
      viewport,
      selector: finding.selector,
      owner: previous?.owner ?? defaults.owner,
      reason: previous?.reason ?? "first sweep snapshot — review before the gate turns on",
      expires: previous?.expires ?? defaults.expires,
    };
  }
  next._meta = { updated: new Date().toISOString(), note: NOTE };
  return next;
}

export function saveBaseline(baseline: QualityBaseline): void {
  const sorted: QualityBaseline = { _meta: baseline._meta, entries: {} };
  for (const key of Object.keys(baseline.entries).sort()) {
    sorted.entries[key] = baseline.entries[key]!;
  }
  writeFileSync(BASELINE_PATH, `${JSON.stringify(sorted, null, 2)}\n`);
}

export const baselinePath = BASELINE_PATH;
