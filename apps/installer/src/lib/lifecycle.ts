/**
 * The small decisions the lifecycle screens make, kept out of the components so
 * they can be tested without a DOM.
 *
 * Purpose: one place that says what the install is, whether it answers, and
 * whether this app may write to it. The engine decides everything else; the
 * screens render these answers.
 */

import type { Doctor, State, UpdateCheck } from "../types";

export type InstanceSource = "recorded" | "adopted" | "none" | "refused";

export type HealthState = "healthy" | "needs repair" | "not running" | "running" | "absent";

/** Whether the app should open on the install instead of the wizard. */
export function hasInstance(state: State): boolean {
  return state.installation.source === "recorded" || state.installation.source === "adopted";
}

/**
 * The one health line the home shows.
 *
 * The doctor is the evidence when a person has run it; before that, a non-empty
 * service list is the daemon's word for "something is up". Neither is called
 * healthy when Docker did not answer.
 */
export function healthFor(
  state: State,
  doctor: Doctor | null,
): { state: HealthState; sentence: string } {
  if (!hasInstance(state)) {
    return { state: "absent", sentence: "no install here" };
  }
  if (doctor) {
    // The engine could not run the checks at all (a missing marula.env, say).
    // There is no count to report, and `0 checks failed` would hide the reason
    // the person needs: the line is the error, not a tally.
    if (doctor.error) {
      return { state: "needs repair", sentence: `needs repair — ${doctor.error}` };
    }
    if (doctor.ok) {
      return {
        state: "healthy",
        sentence: `healthy — ${doctor.checks.length} checks passed`,
      };
    }
    const failed = doctor.checks.filter((check) => !check.ok).length;
    return {
      state: "needs repair",
      sentence: `needs repair — ${failed} ${failed === 1 ? "check" : "checks"} failed`,
    };
  }
  if (state.status.error) {
    return { state: "not running", sentence: `not running — ${state.status.error}` };
  }
  if (state.status.services.length === 0) {
    return { state: "not running", sentence: "not running — no services are up" };
  }
  // Without the doctor the app has not checked the recorded expected set, so a
  // non-empty list is "something is running", not "healthy". The CLI compares
  // that set and says `needs repair` when a service is missing; the app must
  // not upgrade the same install to healthy on a weaker check.
  return {
    state: "running",
    sentence: `${state.status.services.length} services up; run Check again to compare them with the record`,
  };
}

/**
 * A probe result is evidence only for the state it was taken against.
 *
 * Refresh this screen loads a new state, and a probe that resolves after that
 * reload answers about a stack nobody is looking at any more. Both are dropped;
 * the loaded state is the fallback until the next Check again.
 */
export function doctorFor(
  state: State,
  probe: { checked: State; result: Doctor } | null,
): Doctor | null {
  return probe?.checked === state ? probe.result : null;
}

/** The sentence the Update row shows before a check has run. */
export function updateRowSentence(check: UpdateCheck | null): string {
  if (!check) return "check for a newer release";
  if (check.error) return "the check did not answer";
  switch (check.availability) {
    case "available":
      return check.latest ? `${check.latest} is available` : "an update is available";
    case "current":
      return "current";
    default:
      return "no release on this channel yet";
  }
}

/** The tone a status pill uses. Only the words carry meaning; colour repeats it. */
export function toneFor(
  state: HealthState | "available" | "current",
): "success" | "attention" | "breached" | "neutral" {
  switch (state) {
    case "healthy":
    case "current":
      return "success";
    case "needs repair":
    case "available":
      return "attention";
    case "not running":
      return "breached";
    default:
      return "neutral";
  }
}

/**
 * Whether the Update, Configure, Repair and Remove rows may act.
 *
 * The guard is a refusal with a reason, not a disabled button with no
 * explanation. Status stays readable; Remove stays available unless the record
 * itself is the thing this build cannot read.
 */
export function writeAccess(state: State): {
  canWrite: boolean;
  canRemove: boolean;
  refusal: string | null;
} {
  return {
    canWrite: state.can_write,
    canRemove: state.installation.source !== "refused",
    refusal: state.write_refusal,
  };
}

/** The advisories, most urgent first: security before high before normal. */
export function orderedAdvisories(check: UpdateCheck): UpdateCheck["advisories"] {
  const rank = { security: 0, high: 1, normal: 2 } as const;
  return [...check.advisories].sort((left, right) => rank[left.severity] - rank[right.severity]);
}

/**
 * A directory as one shell argument.
 *
 * The screens show commands a person copies into a terminal. A path with a
 * space (`/srv/Marula Data`) split into two arguments and the CLI read the
 * wrong directory, so every generated `--dir` is single-quoted and an embedded
 * quote is escaped the POSIX way.
 */
export function shellArg(value: string): string {
  return `'${value.replace(/'/g, `'\\''`)}'`;
}
