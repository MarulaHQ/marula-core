import { describe, expect, it } from "vitest";

import type { Doctor, State } from "../types";
import {
  doctorFor,
  hasInstance,
  healthFor,
  orderedAdvisories,
  shellArg,
  toneFor,
  updateRowSentence,
  writeAccess,
} from "./lifecycle";

function state(overrides: Partial<State> = {}): State {
  return {
    host: { cores: 4, ram_mb: 4096, free_disk_gb: 50, docker: "29.9.2", gpu: null, lines: [] },
    profiles: [],
    recommendation: { profile: "split", why: [], shortfall: null, embedding_fits: true },
    params: [],
    groups: [],
    env: [],
    status: { target: "compose", services: ["core-api", "worker"], error: null },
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
    ...overrides,
  };
}

function doctor(ok: boolean, failed: number): Doctor {
  const checks = [
    { name: "host floors", ok: true, detail: "fine" },
    ...Array.from({ length: failed }, (_, index) => ({
      name: `check ${index}`,
      ok: false,
      detail: "broken",
    })),
  ];
  return { ok, checks, services: ["core-api"], error: null };
}

describe("the lifecycle home", () => {
  it("opens on the instance only when a record or an adopted install is here", () => {
    expect(hasInstance(state())).toBe(true);
    expect(hasInstance(state({ installation: { ...state().installation, source: "none" } }))).toBe(false);
    expect(hasInstance(state({ installation: { ...state().installation, source: "refused" } }))).toBe(false);
  });

  it("says not running when Docker did not answer", () => {
    const health = healthFor(
      state({ status: { target: "compose", services: [], error: "docker did not answer" } }),
      null,
    );
    expect(health.state).toBe("not running");
    expect(health.sentence).toContain("docker did not answer");
  });

  it("uses the doctor as the evidence once it has run", () => {
    expect(healthFor(state(), doctor(true, 0)).state).toBe("healthy");
    const failed = healthFor(state(), doctor(false, 2));
    expect(failed.state).toBe("needs repair");
    expect(failed.sentence).toContain("2 checks failed");
  });

  it("shows the doctor's error instead of a zero-count tally", () => {
    // A missing marula.env means the engine never ran the checks. `0 checks
    // failed` would be true and useless; the line is the explanation.
    const health = healthFor(state(), {
      ok: false,
      checks: [],
      services: [],
      error: "marula.env is missing",
    });
    expect(health.state).toBe("needs repair");
    expect(health.sentence).toContain("marula.env is missing");
    expect(health.sentence).not.toContain("0 checks");
  });

  it("does not call an install healthy before anything is up", () => {
    const health = healthFor(
      state({ status: { target: "compose", services: [], error: null } }),
      null,
    );
    expect(health.state).toBe("not running");
  });

  it("does not upgrade a partial stack to healthy without the doctor", () => {
    // `postgres` alone is non-empty; the CLI compares the recorded expected set
    // and says `needs repair`. The app keeps the weaker word until Check again.
    const health = healthFor(
      state({ status: { target: "compose", services: ["postgres"], error: null } }),
      null,
    );
    expect(health.state).toBe("running");
    expect(health.sentence).toContain("Check again");
  });

  it("keeps a probe only for the state it was taken against", () => {
    const checked = state();
    const probe = { checked, result: doctor(true, 0) };
    expect(doctorFor(checked, probe)?.ok).toBe(true);
    // Refresh this screen loads a new state object; the old verdict is not
    // evidence about it, and a probe that resolves late is dropped the same
    // way, leaving the loaded state as the fallback.
    expect(doctorFor(state(), probe)).toBeNull();
    expect(doctorFor(checked, null)).toBeNull();
  });
});

describe("the update row", () => {
  it("says current, available, or that the check failed", () => {
    expect(updateRowSentence(null)).toBe("check for a newer release");
    expect(
      updateRowSentence({
        installed: "0.9.0",
        availability: "current",
        latest: "0.9.0",
        severity: null,
        revoke: false,
        advisories: [],
        sentence: "",
        error: null,
      }),
    ).toBe("current");
    expect(
      updateRowSentence({
        installed: "0.9.0",
        availability: "available",
        latest: "0.10.0",
        severity: "security",
        revoke: false,
        advisories: [],
        sentence: "",
        error: null,
      }),
    ).toBe("0.10.0 is available");
    expect(
      updateRowSentence({
        installed: "0.9.0",
        availability: "none",
        latest: null,
        severity: null,
        revoke: false,
        advisories: [],
        sentence: "",
        error: null,
      }),
    ).toBe("no release on this channel yet");
    expect(
      updateRowSentence({
        installed: "0.9.0",
        availability: "available",
        latest: "0.10.0",
        severity: null,
        revoke: false,
        advisories: [],
        sentence: "",
        error: "the channel did not answer",
      }),
    ).toBe("the check did not answer");
  });

  it("orders security advisories before ordinary ones", () => {
    const ordered = orderedAdvisories({
      installed: "0.9.0",
      availability: "available",
      latest: "0.10.0",
      severity: "security",
      revoke: false,
      advisories: [
        { id: "M-2", severity: "normal", summary: "a typo", fixed_in: "0.10.0" },
        { id: "M-1", severity: "security", summary: "a leak", fixed_in: "0.10.0" },
        { id: "M-3", severity: "high", summary: "a crash", fixed_in: "0.10.0" },
      ],
      sentence: "",
      error: null,
    });
    expect(ordered.map((advisory) => advisory.id)).toEqual(["M-1", "M-3", "M-2"]);
  });

  it("has nothing to order when the check carried no advisories", () => {
    const ordered = orderedAdvisories({
      installed: "0.9.0",
      availability: "available",
      latest: "0.10.0",
      severity: null,
      revoke: false,
      advisories: [],
      sentence: "",
      error: null,
    });
    expect(ordered).toEqual([]);
  });
});

describe("the commands a person copies", () => {
  it("keeps a directory containing spaces and quotes as one argument", () => {
    expect(shellArg("/srv/marula")).toBe("'/srv/marula'");
    expect(shellArg("/srv/Marula Data")).toBe("'/srv/Marula Data'");
    expect(shellArg("/srv/it's here")).toBe("'/srv/it'\\''s here'");
  });
});

describe("the version guard", () => {
  it("refuses to write from an app older than the install, and keeps remove", () => {
    const guard = writeAccess(
      state({
        core_version: "0.7.3",
        can_write: false,
        write_refusal: "this installer is 0.7.3, and the install records 0.9.0",
      }),
    );
    expect(guard.canWrite).toBe(false);
    expect(guard.canRemove).toBe(true);
    expect(guard.refusal).toContain("0.9.0");
  });

  it("keeps status readable but refuses every write when the record is unreadable", () => {
    const guard = writeAccess(
      state({
        installation: { ...state().installation, source: "refused" },
        can_write: false,
        write_refusal: "the record is newer than this build",
      }),
    );
    expect(guard.canRemove).toBe(false);
  });
});

describe("tones", () => {
  it("repeats the word rather than replacing it", () => {
    expect(toneFor("healthy")).toBe("success");
    expect(toneFor("needs repair")).toBe("attention");
    expect(toneFor("not running")).toBe("breached");
    expect(toneFor("running")).toBe("neutral");
  });
});
