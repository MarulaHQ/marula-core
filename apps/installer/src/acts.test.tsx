import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";

import {
  ActSteps,
  ReceiptCard,
  ReconfigureReview,
  RemoveScreen,
  RepairOutcome,
  UpdateOutcome,
} from "./acts";
import type {
  ReconfigureView,
  RepairView,
  State,
  UninstallView,
  UpdateActView,
} from "./types";

function state(): State {
  return {
    host: { cores: 4, ram_mb: 4096, free_disk_gb: 50, docker: "29.9.2", gpu: null, lines: [] },
    profiles: [
      {
        name: "split",
        title: "Split",
        description: "",
        floors: { cores: 4, ram_mb: 4096, disk_gb: 40 },
        services: [],
        fits: true,
        missing: [],
        sets: [],
      },
    ],
    recommendation: { profile: "split", why: [], shortfall: null, embedding_fits: true },
    params: [],
    groups: [],
    env: [],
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
    param_count: 0,
    core_version: "0.9.0",
    can_write: true,
    write_refusal: null,
  };
}

const checks = [
  { name: "host floors", ok: true, detail: "fine" },
  { name: "docker", ok: true, detail: "daemon answers" },
];

function repair(overrides: Partial<RepairView> = {}): RepairView {
  return {
    schema: "marula.repair/1",
    installed: { dir: "/srv/marula", profile: "split", version: "0.9.0" },
    target: "compose",
    plan: [],
    changes: [],
    keeps: [],
    manual: [],
    notes: [],
    drift: [],
    missing: [],
    backups: [],
    applied: [],
    doctor: [],
    error: null,
    ...overrides,
  };
}

function reconfigure(overrides: Partial<ReconfigureView> = {}): ReconfigureView {
  return {
    schema: "marula.reconfigure/1",
    installed: { dir: "/srv/marula", profile: "split", version: "0.9.0" },
    target: "compose",
    profile: { from: "split", to: "split" },
    changes: { added: [], changed: [], removed: [] },
    services: { restart: [], recreate: [], added: [], removed: [] },
    plan: [],
    keeps: [],
    manual: [],
    notes: [],
    applied: [],
    doctor: [],
    error: null,
    ...overrides,
  };
}

function uninstall(overrides: Partial<UninstallView> = {}): UninstallView {
  return {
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
    removed: [],
    residual: [],
    failed: null,
    backup: null,
    backup_planned: null,
    error: null,
    ...overrides,
  };
}

function update(overrides: Partial<UpdateActView> = {}): UpdateActView {
  return {
    schema: "marula.update-apply/1",
    installed: "0.9.0",
    version: "0.10.0",
    profile: "split",
    advisories: [],
    plan: [],
    changes: [],
    keeps: [],
    manual: [],
    notes: [],
    backup: "backups/0.9.0-20261221T000000Z",
    applied: [],
    failed: null,
    rolled_back: null,
    restored: [],
    restore_error: null,
    doctor: [],
    error: null,
    ...overrides,
  };
}

describe("repair screens", () => {
  it("shows a successful repair with its steps and doctor", () => {
    const html = renderToStaticMarkup(
      <RepairOutcome
        result={repair({
          applied: ["write marula.restart.yml", "docker compose up"],
          doctor: checks,
        })}
      />,
    );
    expect(html).toContain("Repaired. 2 steps ran");
    expect(html).toContain("healthy");
  });

  it("shows a refusal or failure instead of claiming success", () => {
    const html = renderToStaticMarkup(
      <RepairOutcome
        result={repair({
          error: { kind: "needs-person", message: "repaired the files, but 1 check failed" },
        })}
      />,
    );
    expect(html).toContain("repaired the files, but 1 check failed");
    expect(html).not.toContain("Repaired.");
  });

  it("renders the numbered plan with each reason", () => {
    const html = renderToStaticMarkup(
      <ActSteps
        title="What repair will do"
        steps={[{ number: 1, step: "write marula.restart.yml", reason: "missing", source: "record" }]}
      />,
    );
    expect(html).toContain("write marula.restart.yml");
    expect(html).toContain("missing");
  });

  it("renders the empty plan and the null or no-op repair states", () => {
    const empty = renderToStaticMarkup(<ActSteps title="What repair will do" steps={[]} />);
    expect(empty).toContain("Nothing to do.");
    const noop = renderToStaticMarkup(<RepairOutcome result={repair({ applied: [] })} />);
    expect(noop).toContain("Nothing to repair.");
    expect(noop).not.toContain("Repaired.");
    expect(renderToStaticMarkup(<RepairOutcome result={null} />)).toBe("");
  });
});

describe("reconfigure review", () => {
  it("renders the diff, effect classes and secret masking", () => {
    const html = renderToStaticMarkup(
      <ReconfigureReview
        state={state()}
        recordedProfile="split"
        view={reconfigure({
          changes: {
            changed: [
              {
                name: "MARULA_HTTP_PORT",
                effect: "recreate",
                consequence: "recreates core-api",
                before: "8080",
                after: "8090",
                secret: false,
              },
              {
                name: "MARULA_SECRET_KEY",
                effect: "signs-out",
                consequence: "signs everyone out",
                before: "****",
                after: "****",
                secret: true,
              },
            ],
            added: [],
            removed: [],
          },
          services: { restart: [], recreate: ["core-api"], added: [], removed: [] },
          plan: [{ number: 1, step: "write marula.env", reason: "changed port", source: "MARULA_HTTP_PORT" }],
        })}
      />,
    );
    expect(html).toContain("Review changes");
    expect(html).toContain("8090");
    expect(html).toContain("recreate");
    expect(html).toContain("signs out");
    expect(html).toContain("Recreates: core-api");
    expect(html).toContain("set");
    expect(html).toContain("changed");
    expect(html).not.toContain("****");
  });
});

describe("remove screens", () => {
  it("renders a keep-data receipt with the way back", () => {
    const html = renderToStaticMarkup(
      <ReceiptCard
        view={uninstall({
          removed: ["docker compose down core-api"],
          kept: ["marula_pgdata (volume)"],
          manual: ["point the DNS back"],
        })}
        copied={false}
        onCopy={() => {}}
        onSave={() => {}}
      />,
    );
    expect(html).toContain("Receipt");
    expect(html).toContain("marula_pgdata");
    expect(html).toContain("point the DNS back");
    expect(html).toContain("marula install --apply");
    expect(html).toContain("Copy receipt");
  });

  it("renders a purge receipt without the reinstall line", () => {
    const html = renderToStaticMarkup(
      <ReceiptCard
        view={uninstall({
          reach: "purge",
          removed: ["remove marula_pgdata"],
          residual: ["the network marula_default is still in use"],
          backup: "/srv/marula/backups/x",
          backup_planned: "/srv/marula/backups/planned",
        })}
        copied={false}
        onCopy={() => {}}
        onSave={() => {}}
      />,
    );
    expect(html).toContain("Backup (verified): /srv/marula/backups/x");
    expect(html).toContain("Residual (not removed)");
    expect(html).toContain("marula_default");
    expect(html).not.toContain("Backup (verified): /srv/marula/backups/planned");
    expect(html).not.toContain("marula install --apply");
  });

  it("shows the refusal and disables the controls when the record is unreadable", () => {
    const html = renderToStaticMarkup(
      <RemoveScreen
        state={state()}
        canRemove={false}
        refusal="this directory holds a record this installer cannot read."
        disabled={true}
        onBusy={() => {}}
        onReload={async () => {}}
      />,
    );
    expect(html).toContain("cannot read");
    expect(html).toContain("disabled");
  });
});

describe("update outcome", () => {
  it("shows the new version and doctor on success", () => {
    const html = renderToStaticMarkup(
      <UpdateOutcome result={update({ applied: ["docker compose pull", "run migrate"], doctor: checks })} />,
    );
    expect(html).toContain("Updated to 0.10.0");
    expect(html).toContain("2 steps");
  });

  it("shows the rollback and restored files on failure", () => {
    const html = renderToStaticMarkup(
      <UpdateOutcome
        result={update({
          error: { kind: "failed", message: "update rolled back: the doctor reports the install is not healthy" },
          rolled_back: "the doctor reports the install is not healthy",
          restored: ["marula.env", "VERSION"],
        })}
      />,
    );
    expect(html).toContain("update rolled back");
    expect(html).toContain("marula.env");
    expect(html).not.toContain("Updated to 0.10.0");
  });

  it("renders nothing before a result arrives", () => {
    expect(renderToStaticMarkup(<UpdateOutcome result={null} />)).toBe("");
  });
});
