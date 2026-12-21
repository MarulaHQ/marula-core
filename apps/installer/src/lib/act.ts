/**
 * The small decisions the lifecycle review screens make, kept out of the
 * components so they can be tested without a browser.
 *
 * Purpose: what counts as a changed value, how a diff is ordered, what a typed
 * removal confirmation accepts, and the receipt text a person copies. The
 * engine still decides the plan; these functions only read and format it.
 */

import type { ReconfigureRow, ReconfigureView, State, UninstallView } from "../types";
import { effectiveValue } from "./model";

/** A descriptor effect class in the words the screen shows beside a row. */
export function effectLabel(effect: string): string {
  switch (effect) {
    case "first-boot":
    case "first boot":
      return "first boot";
    case "signs-out":
    case "signs out":
      return "signs out";
    case "restart":
      return "restart";
    case "recreate":
      return "recreate";
    default:
      return effect.replace(/-/g, " ");
  }
}

const EFFECT_ORDER: Record<string, number> = {
  restart: 0,
  recreate: 1,
  "first boot": 2,
  "signs out": 3,
};

export interface OrderedChange {
  kind: "changed" | "added" | "removed";
  row: ReconfigureRow;
}

/**
 * The diff in the order a person reads it: changed then added then removed,
 * grouped by when each value takes effect. Ties keep the engine's name order.
 */
export function orderedChanges(view: ReconfigureView): OrderedChange[] {
  const rows: OrderedChange[] = [
    ...view.changes.changed.map((row) => ({ kind: "changed" as const, row })),
    ...view.changes.added.map((row) => ({ kind: "added" as const, row })),
    ...view.changes.removed.map((row) => ({ kind: "removed" as const, row })),
  ];
  return rows.sort((left, right) => {
    const effect = (EFFECT_ORDER[effectLabel(left.row.effect)] ?? 9) - (EFFECT_ORDER[effectLabel(right.row.effect)] ?? 9);
    return effect !== 0 ? effect : left.row.name.localeCompare(right.row.name);
  });
}

/** The levers the Configure screen actually changed, in name order. */
export function changedParamNames(
  state: State,
  profile: string,
  overrides: Record<string, string>,
): string[] {
  return Object.keys(overrides)
    .filter((name) => {
      const value = overrides[name];
      if (value === "") return false;
      const before = effectiveValue(name, state, profile, {});
      // A secret starts masked, so any non-empty value the operator typed is a
      // change; for every other lever the value is compared with what it was.
      const param = state.params.find((candidate) => candidate.name === name);
      if (param?.secret) return true;
      return value !== (before.value ?? "");
    })
    .sort();
}

/** The `--set NAME=value` list the engine's reconfigure plan takes. */
export function configureSets(
  state: State,
  profile: string,
  overrides: Record<string, string>,
): string[] {
  return changedParamNames(state, profile, overrides).map((name) => `${name}=${overrides[name]}`);
}

/** The directory's basename, which a purge asks a person to type. */
export function confirmName(dir: string): string {
  const trimmed = dir.replace(/\/+$/, "");
  const parts = trimmed.split("/");
  return parts[parts.length - 1] || trimmed;
}

/** Whether what was typed is enough for the purge confirmation. */
export function removalConfirmOk(dir: string, typed: string): boolean {
  const answer = typed.trim();
  if (answer === "" || dir.trim() === "") return false;
  const normalized = dir.replace(/\/+$/, "");
  return answer === "delete" || answer === confirmName(dir) || answer === normalized;
}

/** The copyable receipt of an uninstall run. */
export function removalReceipt(view: UninstallView): string {
  const lines: string[] = [];
  const reach = view.reach === "purge" ? "delete everything" : "keep my data";
  lines.push(`Marula uninstall — ${reach}`);
  if (view.dir) lines.push(`Install: ${view.dir}`);
  lines.push("");
  if (view.removed.length > 0) {
    lines.push("Removed:");
    for (const line of view.removed) lines.push(`  - ${line}`);
  } else {
    lines.push("Removed: nothing");
  }
  if (view.failed) lines.push(`Stopped at: ${view.failed}`);
  if (view.error) lines.push(`Note: ${view.error.message}`);
  if (view.residual.length > 0) {
    lines.push("");
    lines.push("Residual (not removed):");
    for (const line of view.residual) lines.push(`  - ${line}`);
  }
  if (view.kept.length > 0) {
    lines.push("");
    lines.push("Kept:");
    for (const line of view.kept) lines.push(`  - ${line}`);
  }
  if (view.left.length > 0) {
    lines.push("");
    lines.push("Left alone:");
    for (const line of view.left) lines.push(`  - ${line}`);
  }
  if (view.manual.length > 0) {
    lines.push("");
    lines.push("Still yours to do:");
    for (const line of view.manual) lines.push(`  - ${line}`);
  }
  if (view.backup) {
    lines.push("");
    lines.push(`Backup (verified): ${view.backup}`);
  }
  return lines.join("\n");
}

/** Whether both paths needed to review an update were typed. */
export function updatePathsReady(manifest: string, release: string): boolean {
  return manifest.trim() !== "" && release.trim() !== "";
}
