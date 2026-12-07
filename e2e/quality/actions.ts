// The per-surface mutation actions and the grant each one requires.
//
// The account matrix (e2e/flows/quality-roles.spec.ts) proves which surfaces a
// role may open. This map is the other half: the mutation control a person
// sees, and the permission the API route guard demands for that mutation. The
// spec reads the actor's `permissions` from `GET /api/v1/me` — the server's own
// answer, computed from the same principal the guard reads
// (crates/core-api/src/auth/middleware.rs, `require_permission`) — so the check
// compares the UI against the enforced source instead of a second role table.
//
// Each entry also carries the endpoint the control mutates. The spec probes it
// with a body shaped for the endpoint's request struct, so the JSON extractor
// accepts it and the handler runs: the permission gate answers `403` before
// validation, or the deliberately invalid value is rejected with `422` after
// the gate. Nothing is written, and a route whose guard moves to a different
// permission turns the check red instead of letting this map drift.
//
// The list is deliberately small: it covers the header primary of each surface
// a role can reach with a wrong grant. Add a row when a surface gains a
// mutation control; the baseline names the mismatches already recorded.

import { readFileSync } from "node:fs";
import * as path from "node:path";

export type ActionLocator =
  | { testId: string }
  | { role: "button" | "link"; name: string };

export interface SurfaceAction {
  /** Route path from the surface inventory. */
  surface: string;
  /** Stable control name used in the evidence record and the baseline key. */
  control: string;
  /** How the spec finds the control. */
  locator: ActionLocator;
  /** Wire permission key the API route guard requires. */
  permission: string;
  /**
   * The mutation the control performs. `body` must deserialize and then fail
   * validation, so an allowed actor reaches the handler and a refused actor is
   * stopped at the permission gate.
   */
  probe: {
    method: "POST" | "PATCH" | "PUT";
    path: string;
    body: Record<string, unknown>;
  };
}

export const SURFACE_ACTIONS: SurfaceAction[] = [
  {
    surface: "/clients",
    control: "new-record",
    locator: { testId: "new-record" },
    permission: "clients:create",
    probe: { method: "POST", path: "/api/v1/clients", body: { name: "" } },
  },
  {
    surface: "/stock",
    control: "stock-new-item",
    locator: { testId: "stock-new-item" },
    permission: "commercial:create",
    probe: {
      method: "POST",
      path: "/api/v1/stock-items",
      body: { name: "", currency: "USD" },
    },
  },
  {
    surface: "/kb/articles",
    control: "kb-new-article",
    locator: { testId: "kb-new-article" },
    // CreateArticleRequest carries `title: String`, so this body deserializes
    // and the handler reaches `require_permission(kb:create)` before
    // `validate_title` rejects the empty value with 422.
    permission: "kb:create",
    probe: { method: "POST", path: "/api/v1/kb/articles", body: { title: "" } },
  },
  {
    surface: "/settings/tags",
    control: "create-tag",
    locator: { testId: "create-tag" },
    permission: "special:manage_boards",
    probe: { method: "POST", path: "/api/v1/tags", body: { name: "" } },
  },
  {
    surface: "/settings/team",
    control: "invite-member",
    locator: { role: "button", name: "Invite member" },
    permission: "special:manage_users",
    probe: {
      method: "POST",
      path: "/api/v1/org/users",
      body: { email: "", display_name: "", role: "technician" },
    },
  },
];

export interface AffordanceLeak {
  surface: string;
  control: string;
  permission: string;
  actor: string;
  /** ISO date. An expired entry fails the accounting check. */
  expires: string;
}

interface BaselineFile {
  leaks: AffordanceLeak[];
}

/**
 * A known mismatch: the control renders for an actor who lacks the grant.
 *
 * This is the minimal expected-failure list the public suite needs: the
 * control identity, the actor, and the date by which the surface should hide
 * it. The spec fails on a mismatch that is not listed, on a listed entry that
 * no longer matches, and on an entry whose date has passed, so the list cannot
 * rot. The API refuses each listed action; the mismatch is only that the
 * control still renders.
 */
export const AFFORDANCE_BASELINE: AffordanceLeak[] = (
  JSON.parse(
    readFileSync(path.join(__dirname, "affordance-baseline.json"), "utf8"),
  ) as BaselineFile
).leaks;

/** Stable identity for one actor's one leaked control. */
export function affordanceKey(
  surface: string,
  control: string,
  permission: string,
  actor: string,
): string {
  return `${surface}|${control}|${permission}|${actor}`;
}

export interface AffordanceBaselineError {
  key: string;
  message: string;
}

/**
 * A baseline entry only means something while the action it names exists in
 * the map and the actor it names exists in the role list. Without this check a
 * removed action or actor turns its entries into warnings, so the suite passes
 * with stale entries and without that probe.
 */
export function validateAffordanceBaseline(
  leaks: readonly AffordanceLeak[],
  actions: readonly SurfaceAction[],
  actors: readonly { id: string }[],
): AffordanceBaselineError[] {
  const errors: AffordanceBaselineError[] = [];
  const actorIds = new Set(actors.map((actor) => actor.id));
  const seen = new Set<string>();
  for (const leak of leaks) {
    const key = affordanceKey(leak.surface, leak.control, leak.permission, leak.actor);
    if (seen.has(key)) {
      errors.push({ key, message: "duplicate baseline entry; keep one" });
      continue;
    }
    seen.add(key);
    const action = actions.find(
      (candidate) =>
        candidate.surface === leak.surface &&
        candidate.control === leak.control &&
        candidate.permission === leak.permission,
    );
    if (action === undefined) {
      errors.push({
        key,
        message: `no mapped action for ${leak.surface} ${leak.control} ${leak.permission}; restore the action or remove the entry`,
      });
    }
    if (!actorIds.has(leak.actor)) {
      errors.push({
        key,
        message: `no role actor ${leak.actor}; restore the actor or remove the entry`,
      });
    }
  }
  return errors;
}
