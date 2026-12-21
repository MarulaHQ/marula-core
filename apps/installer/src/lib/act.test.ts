import { describe, expect, it } from "vitest";

import type { ReconfigureView, State, UninstallView } from "../types";
import {
  changedParamNames,
  configureSets,
  confirmName,
  effectLabel,
  orderedChanges,
  removalConfirmOk,
  removalReceipt,
  updatePathsReady,
} from "./act";

function state(overrides: Partial<State> = {}): State {
  return {
    host: { cores: 4, ram_mb: 4096, free_disk_gb: 50, docker: "29.9.2", gpu: null, lines: [] },
    profiles: [],
    recommendation: { profile: "split", why: [], shortfall: null, embedding_fits: true },
    params: [
      {
        name: "MARULA_HTTP_PORT",
        group: "topology",
        kind: "integer",
        required: true,
        default: "8080",
        secret: false,
        description: "port",
        consequence: "moves the API",
        default_rationale: null,
        requires: [],
        conflicts: [],
        profile_value: null,
        values: [],
        effect: "recreate",
      },
      {
        name: "MARULA_SECRET_KEY",
        group: "secrets",
        kind: "secret",
        required: true,
        default: null,
        secret: true,
        description: "signing key",
        consequence: "signs everyone out",
        default_rationale: null,
        requires: [],
        conflicts: [],
        profile_value: null,
        values: [],
        effect: "signs-out",
      },
    ],
    groups: ["topology", "secrets"],
    env: [
      {
        name: "MARULA_HTTP_PORT",
        group: "topology",
        description: "port",
        value: "8080",
        secret: false,
        present: true,
        source: "kept",
      },
    ],
    status: { target: "compose", services: ["core-api"], error: null },
    installation: {
      source: "recorded",
      profile: "split",
      version: "0.9.0",
      dir: "/srv/marula",
      target: "compose",
      compose_project: "marula",
      owned_files: [],
      reason: null,
    },
    defaults: { profile: "split", images: "registry", restart: "unless-stopped", image_base: null },
    dir: "/srv/marula",
    embedding: "",
    retrieval: "",
    param_count: 2,
    core_version: "0.9.0",
    can_write: true,
    write_refusal: null,
    ...overrides,
  };
}

describe("configure", () => {
  it("sends only values that differ from the install", () => {
    const current = state();
    expect(changedParamNames(current, "split", { MARULA_HTTP_PORT: "8080" })).toEqual([]);
    expect(configureSets(current, "split", { MARULA_HTTP_PORT: "8090" })).toEqual([
      "MARULA_HTTP_PORT=8090",
    ]);
    // A secret is masked before editing, so any non-empty typed value is a
    // change; clearing the field is not a change.
    expect(changedParamNames(current, "split", { MARULA_SECRET_KEY: "new-secret" })).toEqual([
      "MARULA_SECRET_KEY",
    ]);
    expect(changedParamNames(current, "split", { MARULA_SECRET_KEY: "" })).toEqual([]);
  });

  it("can restore an installed value that differs from the profile preset", () => {
    const current = state({
      profiles: [
        {
          name: "split",
          title: "Split",
          description: "",
          floors: { cores: 4, ram_mb: 4096, disk_gb: 40 },
          services: [],
          fits: true,
          missing: [],
          sets: [{ name: "MARULA_REPORTING_POOL_MAX", value: "8", secret: false }],
        },
      ],
      params: [
        ...state().params,
        {
          name: "MARULA_REPORTING_POOL_MAX",
          group: "database",
          kind: "integer",
          required: false,
          default: "8",
          secret: false,
          description: "pool",
          consequence: "changes the pool",
          default_rationale: null,
          requires: [],
          conflicts: [],
          profile_value: "8 (split)",
          values: [],
          effect: "restart",
        },
      ],
      env: [
        ...state().env,
        {
          name: "MARULA_REPORTING_POOL_MAX",
          group: "database",
          description: "pool",
          value: "4",
          secret: false,
          present: true,
          source: "kept",
        },
      ],
    });
    expect(changedParamNames(current, "split", { MARULA_REPORTING_POOL_MAX: "4" })).toEqual([]);
    expect(changedParamNames(current, "split", { MARULA_REPORTING_POOL_MAX: "8" })).toEqual([
      "MARULA_REPORTING_POOL_MAX",
    ]);
    expect(configureSets(current, "split", { MARULA_REPORTING_POOL_MAX: "8" })).toEqual([
      "MARULA_REPORTING_POOL_MAX=8",
    ]);
  });

  it("accepts the old value as an override when a shape change drops a pinned preset", () => {
    const current = state({
      profiles: [
        {
          name: "split",
          title: "Split",
          description: "",
          floors: { cores: 4, ram_mb: 4096, disk_gb: 40 },
          services: [],
          fits: true,
          missing: [],
          sets: [{ name: "MARULA_REPORTING_POOL_MAX", value: "8", secret: false }],
        },
        {
          name: "all-in-one",
          title: "All in one",
          description: "",
          floors: { cores: 4, ram_mb: 4096, disk_gb: 40 },
          services: [],
          fits: true,
          missing: [],
          sets: [],
        },
      ],
      params: [
        {
          name: "MARULA_REPORTING_POOL_MAX",
          group: "database",
          kind: "integer",
          required: false,
          default: "8",
          secret: false,
          description: "pool",
          consequence: "changes the pool",
          default_rationale: null,
          requires: [],
          conflicts: [],
          profile_value: "8 (split)",
          values: [],
          effect: "restart",
        },
      ],
      env: [
        {
          name: "MARULA_REPORTING_POOL_MAX",
          group: "database",
          description: "pool",
          value: "4",
          secret: false,
          present: true,
          source: "kept",
        },
      ],
    });
    expect(
      changedParamNames(current, "all-in-one", { MARULA_REPORTING_POOL_MAX: "4" }),
    ).toEqual(["MARULA_REPORTING_POOL_MAX"]);
  });

  it("groups a diff by effect class and keeps name order within a class", () => {
    const view = {
      changes: {
        changed: [
          { name: "B", effect: "restart", consequence: "", before: "a", after: "b", secret: false },
          { name: "A", effect: "first-boot", consequence: "", before: "a", after: "b", secret: false },
        ],
        added: [{ name: "C", effect: "signs-out", consequence: "", before: null, after: "x", secret: true }],
        removed: [],
      },
    } as unknown as ReconfigureView;
    expect(orderedChanges(view).map((entry) => entry.row.name)).toEqual(["B", "A", "C"]);
    expect(effectLabel("first-boot")).toBe("first boot");
    expect(effectLabel("signs-out")).toBe("signs out");
  });
});

describe("remove", () => {
  it("accepts the basename, the full path or delete, and nothing else", () => {
    expect(confirmName("/srv/Marula Data/")).toBe("Marula Data");
    expect(removalConfirmOk("/srv/Marula Data", "Marula Data")).toBe(true);
    expect(removalConfirmOk("/srv/Marula Data", "/srv/Marula Data")).toBe(true);
    expect(removalConfirmOk("/srv/Marula Data", "delete")).toBe(true);
    expect(removalConfirmOk("/srv/Marula Data", "srv")).toBe(false);
    expect(removalConfirmOk("/srv/Marula Data", "")).toBe(false);
  });

  it("writes a receipt with removed, kept and manual sections", () => {
    const view: UninstallView = {
      schema: 1,
      installed: true,
      target: "compose",
      reach: "keep-data",
      dir: "/srv/marula",
      plan: [],
      kept: ["marula_pgdata (volume)"],
      left: [],
      notes: [],
      refused: [],
      manual: ["point the DNS back"],
      removed: ["docker compose down core-api"],
      residual: [],
      failed: null,
      backup: null,
      backup_planned: null,
      error: null,
    };
    const text = removalReceipt(view);
    expect(text).toContain("Removed:");
    expect(text).toContain("marula_pgdata");
    expect(text).toContain("point the DNS back");
  });

  it("states that nothing was removed when the removed list is empty", () => {
    const view: UninstallView = {
      schema: 1,
      installed: true,
      target: "compose",
      reach: "keep-data",
      dir: "/srv/marula",
      plan: [],
      kept: ["marula_pgdata (volume)"],
      left: [],
      notes: [],
      refused: [],
      manual: [],
      removed: [],
      residual: [],
      failed: null,
      backup: null,
      backup_planned: null,
      error: null,
    };
    const text = removalReceipt(view);
    expect(text).toContain("Removed: nothing");
    expect(text).not.toContain("Backup");
  });

  it("preserves a failure message and residual resources in the receipt", () => {
    const view: UninstallView = {
      schema: 1,
      installed: true,
      target: "compose",
      reach: "keep-data",
      dir: "/srv/marula",
      plan: [],
      kept: [],
      left: [],
      notes: [],
      refused: [],
      manual: [],
      removed: ["docker compose down core-api"],
      residual: ["the network marula_default is still in use"],
      failed: "the database dump: exited 1",
      backup: null,
      backup_planned: "/srv/marula/backups/uninstall-x",
      error: { kind: "failed", message: "the removal stopped" },
    };
    const text = removalReceipt(view);
    expect(text).toContain("Stopped at: the database dump: exited 1");
    expect(text).toContain("Note: the removal stopped");
    expect(text).toContain("Residual (not removed):");
    expect(text).toContain("marula_default");
    expect(text).not.toContain("Backup");
  });
});

describe("update apply", () => {
  it("needs both the signed document and the unpacked directory", () => {
    expect(updatePathsReady("", "/srv/release")).toBe(false);
    expect(updatePathsReady("/srv/release.json", "")).toBe(false);
    expect(updatePathsReady("/srv/release.json", "/srv/release")).toBe(true);
  });
});
