// Dashboard acceptance orchestration through the existing routes only.
//
// Purpose: pin the write sequence a described dashboard takes — preflight,
// sequential definition creates with stable idempotency keys, a single
// settings PUT — and every failure path: partial create failure stops before
// settings, retry resumes without duplicates, a confirmed 409 allows a rename
// and key reset, an ambiguous network failure retries the same key/payload,
// placement failure retries only the settings PUT, and an unreadable
// arrangement saves the definitions without placing them.
//
// Non-purpose: rendering (dashboard-draft-row / describe-dashboard-panel
// suites) and the server's route contracts (core-api flow tests).

import { beforeEach, describe, expect, it, vi } from "vitest";
import type { CardVocabulary } from "../../lib/dashboards";
import {
  acceptDashboardDraft,
  createDashboardAttempt,
  resetDashboardCardKey,
  type DashboardDraft,
  type DraftVerification,
  type ReportSpec,
  type ReportAuthoringIssue,
} from "../../lib/report-authoring";

const GET = vi.fn();
const POST = vi.fn();
const PUT = vi.fn();

vi.mock("../../lib/api", () => ({
  api: {
    api: {
      GET: (...args: unknown[]) => GET(...args),
      POST: (...args: unknown[]) => POST(...args),
      PUT: (...args: unknown[]) => PUT(...args),
    },
  },
  apiBaseUrl: () => "http://api.test",
  loadTokens: () => ({
    access_token: "test-token",
    refresh_token: "test-refresh",
    session_id: "test-session",
    expires_in: 3600,
  }),
}));

const SPEC = {
  view: "tickets",
  filters: [],
  group_by: ["priority"],
  measures: [{ agg: "count" }],
  viz: "bar",
} as unknown as ReportSpec;

const CARD = {
  size: { span: "half", height: "regular" },
  window_days: 30,
  refresh: { every_minutes: 60, reach_days: 0 },
};

const VOCAB: CardVocabulary = {
  spans: ["quarter", "third", "half", "full"],
  heights: ["compact", "regular", "tall"],
  shapes: [],
  rules: [],
};

const CLEAN: DraftVerification = {
  ran: true,
  checked: ["a chart has rows"],
  attempts: [{ round: 0, findings: [] }],
  repaired: [],
  findings: [],
};

const DASHBOARD = {
  name: "Ops",
  reads: "A dashboard of 2 cards — one: chart, two: table.",
  cards: [
    {
      index: 0,
      name: "Open tickets",
      spec: SPEC,
      card: CARD,
      shape: "chart",
      reads: "A chart over tickets.",
      diff: [],
    },
    {
      index: 1,
      name: "Total tickets",
      spec: SPEC,
      card: { ...CARD, size: { span: "third", height: "compact" } },
      shape: "table",
      reads: "A table over tickets.",
      diff: [],
    },
  ],
  arrangement: [
    { card_index: 1, span: "third", height: "compact" },
    { card_index: 0, span: "half", height: "regular" },
  ],
} as unknown as DashboardDraft;

const NAMES = { 0: "Open tickets", 1: "Total tickets" };

function settingsRow(value: unknown) {
  return [{ key: "dashboards.widgets", value }];
}

function existingStore(placements: Array<{ id: string; size: { span: string; height: string } }>) {
  return settingsRow(JSON.stringify({ version: 2, widgets: placements }));
}

function installReads(options: {
  settings?: unknown;
  settingsError?: boolean;
  definitionsError?: boolean;
} = {}) {
  GET.mockImplementation(async (path: string) => {
    if (path === "/api/v1/settings/user") {
      if (options.settingsError === true) {
        return { data: undefined, error: { message: "settings unavailable" } };
      }
      return {
        data: options.settings ?? settingsRow(JSON.stringify({ version: 2, widgets: [] })),
        error: undefined,
      };
    }
    if (path === "/api/v1/report-definitions") {
      if (options.definitionsError === true) {
        return { data: undefined, error: { message: "definitions unavailable" } };
      }
      return { data: { definitions: [] }, error: undefined };
    }
    throw new Error(`unexpected GET ${path}`);
  });
}

function installCreateSuccess(ids = ["def-1", "def-2"]) {
  let call = 0;
  POST.mockImplementation(async () => {
    const id = ids[call] ?? `def-${call + 1}`;
    call += 1;
    return { data: { id }, error: undefined };
  });
}

function installPutSuccess() {
  PUT.mockResolvedValue({ data: { key: "dashboards.widgets" }, error: undefined });
}

beforeEach(() => {
  GET.mockReset();
  POST.mockReset();
  PUT.mockReset();
});

describe("acceptDashboardDraft", () => {
  it("creates definitions in arrangement order with stable keys, then writes the add arrangement once", async () => {
    installReads({
      settings: existingStore([
        { id: "definition:existing-1", size: { span: "half", height: "regular" } },
      ]),
    });
    installCreateSuccess(["def-total", "def-open"]);
    installPutSuccess();

    const result = await acceptDashboardDraft({
      dashboard: DASHBOARD,
      names: NAMES,
      mode: "add",
      vocabulary: VOCAB,
      verification: CLEAN,
      issues: [],
    });

    expect(result.outcome).toBe("accepted");
    expect(result.placementSaved).toBe(true);
    expect(result.created.map((card) => [card.cardIndex, card.id, card.name])).toEqual([
      [0, "def-open", "Open tickets"],
      [1, "def-total", "Total tickets"],
    ]);
    // Sequential creates in arrangement order (card 1 then card 0).
    expect(POST).toHaveBeenCalledTimes(2);
    const first = POST.mock.calls[0] as [string, { body: Record<string, unknown> }];
    const second = POST.mock.calls[1] as [string, { body: Record<string, unknown> }];
    expect(first[0]).toBe("/api/v1/report-definitions");
    expect(first[1].body).toMatchObject({
      name: "Total tickets",
      scope: "self",
      card: { size: { span: "third", height: "compact" }, window_days: 30 },
    });
    expect(second[1].body).toMatchObject({ name: "Open tickets", scope: "self" });
    expect(first[1].body.idempotency_key).not.toBe(second[1].body.idempotency_key);

    // One settings PUT, after every definition exists.
    expect(PUT).toHaveBeenCalledTimes(1);
    const [path, init] = PUT.mock.calls[0] as [
      string,
      { body: { key: string; value: string } },
    ];
    expect(path).toBe("/api/v1/settings/user");
    expect(init.body.key).toBe("dashboards.widgets");
    const payload = JSON.parse(init.body.value) as {
      version: number;
      widgets: Array<{ id: string; size: { span: string; height: string } }>;
    };
    expect(payload.version).toBe(2);
    expect(payload.widgets).toEqual([
      { id: "definition:existing-1", size: { span: "half", height: "regular" } },
      { id: "definition:def-total", size: { span: "third", height: "compact" } },
      { id: "definition:def-open", size: { span: "half", height: "regular" } },
    ]);
  });

  it("replace applies exactly the proposed arrangement while keeping definitions", async () => {
    installReads({
      settings: existingStore([
        { id: "definition:existing-1", size: { span: "full", height: "tall" } },
      ]),
    });
    installCreateSuccess(["def-total", "def-open"]);
    installPutSuccess();

    const result = await acceptDashboardDraft({
      dashboard: DASHBOARD,
      names: NAMES,
      mode: "replace",
      vocabulary: VOCAB,
      verification: CLEAN,
      issues: [],
    });
    expect(result.outcome).toBe("accepted");
    const [, init] = PUT.mock.calls[0] as [
      string,
      { body: { value: string } },
    ];
    const payload = JSON.parse(init.body.value) as {
      widgets: Array<{ id: string; size: { span: string; height: string } }>;
    };
    expect(payload.widgets).toEqual([
      { id: "definition:def-total", size: { span: "third", height: "compact" } },
      { id: "definition:def-open", size: { span: "half", height: "regular" } },
    ]);
  });

  it.each([
    ["unchecked verification", { ...CLEAN, ran: false }],
    ["surviving findings", { ...CLEAN, findings: [{ kind: "no_rows", message: "No rows." }] }],
  ])("blocks preflight on %s without any write", async (_label, verification) => {
    installReads();
    const result = await acceptDashboardDraft({
      dashboard: DASHBOARD,
      names: NAMES,
      mode: "add",
      vocabulary: VOCAB,
      verification,
      issues: [],
    });
    expect(result.outcome).toBe("preflight_failed");
    expect(result.message).toMatch(/data check/i);
    expect(GET).not.toHaveBeenCalled();
    expect(POST).not.toHaveBeenCalled();
    expect(PUT).not.toHaveBeenCalled();
  });

  it("blocks duplicate, blank and over-long names before any route call", async () => {
    installReads();
    const duplicate = await acceptDashboardDraft({
      dashboard: DASHBOARD,
      names: { 0: "Same", 1: " Same " },
      mode: "add",
      vocabulary: VOCAB,
      verification: CLEAN,
      issues: [],
    });
    expect(duplicate.outcome).toBe("preflight_failed");
    expect(duplicate.message).toMatch(/unique name/i);

    const blank = await acceptDashboardDraft({
      dashboard: DASHBOARD,
      names: { 0: " ", 1: "Two" },
      mode: "add",
      vocabulary: VOCAB,
      verification: CLEAN,
      issues: [],
    });
    expect(blank.outcome).toBe("preflight_failed");

    const long = await acceptDashboardDraft({
      dashboard: DASHBOARD,
      names: { 0: "x".repeat(201), 1: "Two" },
      mode: "add",
      vocabulary: VOCAB,
      verification: CLEAN,
      issues: [],
    });
    expect(long.outcome).toBe("preflight_failed");
    expect(GET).not.toHaveBeenCalled();
    expect(POST).not.toHaveBeenCalled();
  });

  it("enforces the 16-widget cap when appending but allows replace", async () => {
    const full = Array.from({ length: 15 }, (_, index) => ({
      id: `definition:existing-${index}`,
      size: { span: "half", height: "regular" },
    }));
    installReads({ settings: existingStore(full) });
    const blocked = await acceptDashboardDraft({
      dashboard: DASHBOARD,
      names: NAMES,
      mode: "add",
      vocabulary: VOCAB,
      verification: CLEAN,
      issues: [],
    });
    expect(blocked.outcome).toBe("preflight_failed");
    expect(blocked.message).toMatch(/15 cards/);
    expect(blocked.message).toMatch(/limit is 16/);
    expect(POST).not.toHaveBeenCalled();
    expect(PUT).not.toHaveBeenCalled();

    installCreateSuccess();
    installPutSuccess();
    const replaced = await acceptDashboardDraft({
      dashboard: DASHBOARD,
      names: NAMES,
      mode: "replace",
      vocabulary: VOCAB,
      verification: CLEAN,
      issues: [],
    });
    expect(replaced.outcome).toBe("accepted");
    expect(POST).toHaveBeenCalledTimes(2);
    expect(PUT).toHaveBeenCalledTimes(1);
  });

  it("stops before settings on a partial create failure and reports every list", async () => {
    installReads({
      settings: existingStore([
        { id: "definition:existing-1", size: { span: "half", height: "regular" } },
      ]),
    });
    let call = 0;
    POST.mockImplementation(async () => {
      call += 1;
      if (call === 1) return { data: { id: "def-total" }, error: undefined };
      return {
        data: undefined,
        error: { error: { reason: "conflict", message: "name already exists" } },
        response: { status: 409 },
      };
    });
    installPutSuccess();

    const first = await acceptDashboardDraft({
      dashboard: DASHBOARD,
      names: NAMES,
      mode: "add",
      vocabulary: VOCAB,
      verification: CLEAN,
      issues: [],
    });
    expect(first.outcome).toBe("failed");
    expect(first.placementSaved).toBe(false);
    expect(PUT).not.toHaveBeenCalled();
    expect(first.created.map((card) => card.name)).toEqual(["Total tickets"]);
    expect(first.failed).toMatchObject({
      cardIndex: 0,
      name: "Open tickets",
      conflict: true,
      ambiguous: false,
    });
    expect(first.notAttempted).toEqual([]);
    expect(first.attempt.created[1]).toEqual({ id: "def-total", name: "Total tickets" });

    // A rename resets only the failed card's key; the created card keeps its
    // saved id and is not POSTed again.
    const failedKey = first.attempt.keys[0];
    const reset = resetDashboardCardKey(first.attempt, 0);
    expect(reset.created).toEqual(first.attempt.created);
    expect(reset.keys[1]).toBe(first.attempt.keys[1]);
    expect(reset.keys[0]).toBeUndefined();

    POST.mockReset();
    POST.mockResolvedValue({ data: { id: "def-open" }, error: undefined });
    const retried = await acceptDashboardDraft({
      dashboard: DASHBOARD,
      names: { 0: "Open tickets renamed", 1: "Total tickets" },
      mode: "add",
      attempt: reset,
      vocabulary: VOCAB,
      verification: CLEAN,
      issues: [],
    });
    expect(retried.outcome).toBe("accepted");
    expect(POST).toHaveBeenCalledTimes(1);
    const retryBody = (POST.mock.calls[0] as [string, { body: Record<string, unknown> }])[1]
      .body;
    expect(retryBody.name).toBe("Open tickets renamed");
    expect(typeof retryBody.idempotency_key).toBe("string");
    expect(retryBody.idempotency_key).not.toBe(failedKey);
    expect(PUT).toHaveBeenCalledTimes(1);
  });

  it("retries an ambiguous network failure with the same key and payload", async () => {
    installReads();
    let call = 0;
    POST.mockImplementation(async () => {
      call += 1;
      if (call === 1) throw new Error("socket closed");
      return { data: { id: `def-${call}` }, error: undefined };
    });
    installPutSuccess();

    const first = await acceptDashboardDraft({
      dashboard: DASHBOARD,
      names: NAMES,
      mode: "add",
      vocabulary: VOCAB,
      verification: CLEAN,
      issues: [],
    });
    expect(first.outcome).toBe("failed");
    expect(first.failed?.ambiguous).toBe(true);
    expect(first.failed?.conflict).toBe(false);
    expect(PUT).not.toHaveBeenCalled();
    const firstKey =
      (POST.mock.calls[0] as [string, { body: Record<string, unknown> }])[1].body
        .idempotency_key;

    const retried = await acceptDashboardDraft({
      dashboard: DASHBOARD,
      names: NAMES,
      mode: "add",
      attempt: first.attempt,
      vocabulary: VOCAB,
      verification: CLEAN,
      issues: [],
    });
    expect(retried.outcome).toBe("accepted");
    // First retried request repeats the exact key and body.
    expect((POST.mock.calls[1] as [string, { body: Record<string, unknown> }])[1].body).toMatchObject({
      name: "Total tickets",
      idempotency_key: firstKey,
    });
  });

  it("treats a 5xx create response as ambiguous and a key-reuse 409 as neither conflict nor ambiguous", async () => {
    installReads();
    POST.mockResolvedValueOnce({
      data: undefined,
      error: { error: { message: "upstream unavailable" } },
      response: { status: 503 },
    });
    const serverError = await acceptDashboardDraft({
      dashboard: DASHBOARD,
      names: NAMES,
      mode: "add",
      vocabulary: VOCAB,
      verification: CLEAN,
      issues: [],
    });
    expect(serverError.outcome).toBe("failed");
    expect(serverError.failed?.ambiguous).toBe(true);
    expect(serverError.failed?.conflict).toBe(false);

    POST.mockReset();
    POST.mockResolvedValueOnce({
      data: undefined,
      error: { error: { reason: "idempotency_key_reused", message: "key reused" } },
      response: { status: 409 },
    });
    const reused = await acceptDashboardDraft({
      dashboard: DASHBOARD,
      names: NAMES,
      mode: "add",
      vocabulary: VOCAB,
      verification: CLEAN,
      issues: [],
    });
    expect(reused.outcome).toBe("failed");
    expect(reused.failed?.ambiguous).toBe(false);
    expect(reused.failed?.conflict).toBe(false);
  });

  it("offers a placement-only retry after the settings PUT fails", async () => {
    installReads();
    installCreateSuccess();
    PUT.mockResolvedValueOnce({ data: undefined, error: { message: "settings write refused" } });
    PUT.mockResolvedValueOnce({ data: { key: "dashboards.widgets" }, error: undefined });

    const first = await acceptDashboardDraft({
      dashboard: DASHBOARD,
      names: NAMES,
      mode: "add",
      vocabulary: VOCAB,
      verification: CLEAN,
      issues: [],
    });
    expect(first.outcome).toBe("placement_failed");
    expect(first.created).toHaveLength(2);
    expect(first.message).toMatch(/All 2 reports were saved, but the dashboard did not update/);

    const retried = await acceptDashboardDraft({
      dashboard: DASHBOARD,
      names: NAMES,
      mode: "add",
      attempt: first.attempt,
      vocabulary: VOCAB,
      verification: CLEAN,
      issues: [],
    });
    expect(retried.outcome).toBe("accepted");
    expect(POST).toHaveBeenCalledTimes(2);
    expect(PUT).toHaveBeenCalledTimes(2);
  });

  it("saves definitions but does not write settings when the arrangement is unreadable", async () => {
    installReads({ settingsError: true });
    installCreateSuccess();
    const result = await acceptDashboardDraft({
      dashboard: DASHBOARD,
      names: NAMES,
      mode: "add",
      vocabulary: VOCAB,
      verification: CLEAN,
      issues: [],
    });
    expect(result.outcome).toBe("saved_unplaced");
    expect(result.placementSaved).toBe(false);
    expect(result.unplacedReason).toBe("unreadable");
    expect(result.created).toHaveLength(2);
    expect(POST).toHaveBeenCalledTimes(2);
    expect(PUT).not.toHaveBeenCalled();
  });

  it("does not write anything when definitions cannot be read before saving", async () => {
    installReads({ definitionsError: true });
    const result = await acceptDashboardDraft({
      dashboard: DASHBOARD,
      names: NAMES,
      mode: "add",
      vocabulary: VOCAB,
      verification: CLEAN,
      issues: [],
    });
    expect(result.outcome).toBe("preflight_failed");
    expect(result.message).toMatch(/Nothing was written/);
    expect(POST).not.toHaveBeenCalled();
    expect(PUT).not.toHaveBeenCalled();
  });

  it("keeps keys stable across a fresh attempt created from the draft", () => {
    const attempt = createDashboardAttempt(DASHBOARD);
    expect(Object.keys(attempt.keys).map(Number).sort()).toEqual([0, 1]);
    expect(attempt.keys[0]).not.toBe(attempt.keys[1]);
    const again = createDashboardAttempt(DASHBOARD);
    expect(again.keys[0]).not.toBe(attempt.keys[0]);
  });

  it("treats an issue list as a preflight blocker", async () => {
    installReads();
    const issues: ReportAuthoringIssue[] = [
      { code: "unknown_arrangement_card", message: "Unknown card." },
    ];
    const result = await acceptDashboardDraft({
      dashboard: DASHBOARD,
      names: NAMES,
      mode: "add",
      vocabulary: VOCAB,
      verification: CLEAN,
      issues,
    });
    expect(result.outcome).toBe("preflight_failed");
    expect(POST).not.toHaveBeenCalled();
  });
});
