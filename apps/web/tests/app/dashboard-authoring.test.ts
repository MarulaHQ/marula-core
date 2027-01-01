// Dashboard accept orchestration: existing definition + settings routes only,
// rollback on a known create failure, and placement retry without duplicate
// definitions.
import { beforeEach, describe, expect, it, vi } from "vitest";
import { MockApi, seedAuthTokens } from "../helpers/mock-api";
import { currentFetchRouter, setFetchRouter } from "../helpers/fetch-router";
import {
  acceptDashboardDraft,
  retryDashboardPlacement,
  type CreatedDashboardCard,
} from "../../lib/dashboard-authoring";
import type { CardVocabulary, WidgetPlacement } from "../../lib/dashboards";
import type { DashboardDraft, ReportSpec } from "../../lib/report-authoring";

const VOCAB: CardVocabulary = {
  spans: ["quarter", "third", "half", "full"],
  heights: ["compact", "regular", "tall"],
  shapes: [
    { shape: "chart", viz: ["bar", "line", "pie"], default_span: "half", default_height: "regular" },
    { shape: "stat", viz: ["stat"], default_span: "third", default_height: "compact" },
    { shape: "table", viz: ["table"], default_span: "full", default_height: "tall" },
  ],
  rules: ["A card must draw something."],
};

const SPEC_CHART: ReportSpec = {
  view: "tickets",
  filters: [],
  group_by: ["priority"],
  measures: [{ agg: "count" }],
  viz: "bar",
};
const SPEC_STAT: ReportSpec = {
  view: "tickets",
  filters: [],
  group_by: [],
  measures: [{ agg: "count" }],
  viz: "stat",
};

function draftFixture(): DashboardDraft {
  return {
    name: "Service desk",
    cards: [
      {
        card_index: 0,
        name: "Tickets by priority",
        spec: SPEC_CHART,
        card: {
          size: { span: "half", height: "regular" },
          window_days: 14,
          refresh: { every_minutes: 15, reach_days: 0 },
        },
        shape: "chart",
        reads: "Tickets by priority.",
        valid: true,
        issues: [],
        diff: [],
      },
      {
        card_index: 1,
        name: "Open tickets",
        spec: SPEC_STAT,
        card: {
          size: { span: "third", height: "compact" },
          window_days: 14,
          refresh: { every_minutes: 15, reach_days: 0 },
        },
        shape: "stat",
        reads: "Open tickets.",
        valid: true,
        issues: [],
        diff: [],
      },
    ],
    arrangement: [
      { card_index: 0, span: "half", height: "regular" },
      { card_index: 1, span: "third", height: "compact" },
    ],
    arrangement_adjustments: [],
    valid: true,
  };
}

const DEFINITION_ID = "00000000-0000-4000-8000-00000000d001";
const DEFINITIONS = {
  definitions: [
    {
      id: DEFINITION_ID,
      name: "Existing report",
      description: null,
      spec: SPEC_CHART,
      card: null,
      scope: "self",
      created_by: "u1",
      created_at: "2026-10-01T00:00:00Z",
      updated_at: "2026-10-01T00:00:00Z",
    },
  ],
};

function storedPlacements(value: string): WidgetPlacement[] {
  const parsed = JSON.parse(value) as { widgets: WidgetPlacement[] };
  return parsed.widgets;
}

function setup(options: { stored?: string; failCreateAt?: number; failPut?: boolean } = {}) {
  const mock = new MockApi();
  const created: { id: string; name: string }[] = [];
  const deleted: string[] = [];
  let stored = options.stored ?? JSON.stringify({ version: 2, widgets: [] });
  let createCalls = 0;
  let putCalls = 0;
  mock.on("GET", "/api/v1/me", () => ({ json: { user_id: "u1" } }));
  mock.on("GET", "/api/v1/report-definitions", () => ({
    json: { definitions: [...DEFINITIONS.definitions, ...created] },
  }));
  mock.on("POST", "/api/v1/report-definitions", (ctx) => {
    createCalls += 1;
    if (options.failCreateAt === createCalls) {
      return { status: 409, json: { error: { message: "report name already taken" } } };
    }
    const body = ctx.body as { name: string; spec: unknown; card: unknown };
    const id = `00000000-0000-4000-8000-00000000e00${createCalls}`;
    const row = {
      ...DEFINITIONS.definitions[0],
      id,
      name: body.name,
      spec: body.spec,
      card: body.card,
    };
    created.push({ id, name: body.name });
    return { json: row };
  });
  mock.on("DELETE", "/api/v1/report-definitions/00000000-0000-4000-8000-00000000e001", () => {
    deleted.push("00000000-0000-4000-8000-00000000e001");
    created.splice(0, created.length, ...created.filter((row) => !row.id.endsWith("e001")));
    return { json: { ...DEFINITIONS.definitions[0], id: "00000000-0000-4000-8000-00000000e001" } };
  });
  mock.on("GET", "/api/v1/settings/user", () => ({
    json: [{ key: "dashboards.widgets", value: stored }],
  }));
  mock.on("PUT", "/api/v1/settings/user", (ctx) => {
    putCalls += 1;
    if (options.failPut === true) {
      return { status: 500, json: { error: { message: "dashboard setting write failed" } } };
    }
    stored = (ctx.body as { value: string }).value;
    return { json: { key: "dashboards.widgets", value: stored } };
  });
  mock.install();
  return {
    mock,
    get created() {
      return created;
    },
    get deleted() {
      return deleted;
    },
    get createCalls() {
      return createCalls;
    },
    get putCalls() {
      return putCalls;
    },
    get stored() {
      return stored;
    },
  };
}

beforeEach(() => {
  window.localStorage.clear();
  seedAuthTokens();
});

describe("acceptDashboardDraft", () => {
  it("creates every definition first, then appends the proposed arrangement in order", async () => {
    const api = setup();
    const draft = draftFixture();
    const outcome = await acceptDashboardDraft({
      draft,
      names: ["Tickets by priority", "Open tickets"],
      mode: "add",
      vocabulary: VOCAB,
      verifiedClean: true,
    });
    expect(outcome.ok).toBe(true);
    expect(api.createCalls).toBe(2);
    expect(api.putCalls).toBe(1);
    if (!outcome.ok) return;
    expect(outcome.cards.map((card) => card.name)).toEqual([
      "Tickets by priority",
      "Open tickets",
    ]);
    expect(storedPlacements(api.stored)).toEqual([
      {
        id: "definition:00000000-0000-4000-8000-00000000e001",
        size: { span: "half", height: "regular" },
      },
      {
        id: "definition:00000000-0000-4000-8000-00000000e002",
        size: { span: "third", height: "compact" },
      },
    ]);
    const bodies = api.mock.callsTo("POST", "/api/v1/report-definitions").map((call) => call.body as { idempotency_key: string });
    expect(new Set(bodies.map((body) => body.idempotency_key)).size).toBe(2);
  });

  it("replaces the dashboard layout without touching definitions when replace is chosen", async () => {
    const api = setup({
      stored: JSON.stringify({
        version: 2,
        widgets: [{ id: "time_by_user:self", size: { span: "half", height: "regular" } }],
      }),
    });
    const outcome = await acceptDashboardDraft({
      draft: draftFixture(),
      names: ["Tickets by priority", "Open tickets"],
      mode: "replace",
      vocabulary: VOCAB,
      verifiedClean: true,
    });
    expect(outcome.ok).toBe(true);
    expect(storedPlacements(api.stored).map((placement) => placement.id)).toEqual([
      "definition:00000000-0000-4000-8000-00000000e001",
      "definition:00000000-0000-4000-8000-00000000e002",
    ]);
    expect(api.mock.callsTo("DELETE", "/api/v1/report-definitions/00000000-0000-4000-8000-00000000e001")).toHaveLength(0);
  });

  it("rolls back a known create failure and never writes the dashboard", async () => {
    const api = setup({ failCreateAt: 2 });
    const outcome = await acceptDashboardDraft({
      draft: draftFixture(),
      names: ["Tickets by priority", "Open tickets"],
      mode: "add",
      vocabulary: VOCAB,
      verifiedClean: true,
    });
    expect(outcome.ok).toBe(false);
    if (outcome.ok) return;
    expect(outcome.stage).toBe("create");
    expect(outcome.message).toMatch(/dashboard was not changed/i);
    expect(api.deleted).toEqual(["00000000-0000-4000-8000-00000000e001"]);
    expect(api.putCalls).toBe(0);
    expect(api.created).toHaveLength(0);
    expect(outcome.cards).toHaveLength(0);
  });

  it("stops in preflight on a name conflict without creating or placing anything", async () => {
    const api = setup();
    const outcome = await acceptDashboardDraft({
      draft: draftFixture(),
      names: ["Existing report", "Open tickets"],
      mode: "add",
      vocabulary: VOCAB,
      verifiedClean: true,
    });
    expect(outcome.ok).toBe(false);
    if (outcome.ok) return;
    expect(outcome.stage).toBe("preflight");
    expect(outcome.message).toMatch(/already named/i);
    expect(api.createCalls).toBe(0);
    expect(api.putCalls).toBe(0);
  });

  it("retries only placement after a settings failure, without creating duplicate reports", async () => {
    const api = setup({ failPut: true });
    const draft = draftFixture();
    const first = await acceptDashboardDraft({
      draft,
      names: ["Tickets by priority", "Open tickets"],
      mode: "add",
      vocabulary: VOCAB,
      verifiedClean: true,
    });
    expect(first.ok).toBe(false);
    if (first.ok) return;
    expect(first.stage).toBe("placement");
    expect(first.cards).toHaveLength(2);
    expect(api.createCalls).toBe(2);
    expect(api.created).toHaveLength(2);

    let persistedValue = "";
    api.mock.on("PUT", "/api/v1/settings/user", (ctx) => {
      const value = (ctx.body as { value: string }).value;
      persistedValue = value;
      return { json: { key: "dashboards.widgets", value } };
    });
    const retried = await retryDashboardPlacement({
      draft,
      cards: first.cards,
      mode: "add",
      vocabulary: VOCAB,
      keys: first.keys,
    });
    expect(retried.ok).toBe(true);
    if (!retried.ok) return;
    expect(api.createCalls).toBe(2);
    expect(api.mock.callsTo("PUT", "/api/v1/settings/user")).toHaveLength(2);
    expect(retried.cards).toHaveLength(2);
    expect(retried.placements.map((placement) => placement.id)).toEqual([
      "definition:00000000-0000-4000-8000-00000000e001",
      "definition:00000000-0000-4000-8000-00000000e002",
    ]);
    expect(storedPlacements(persistedValue)).toEqual(retried.placements);
  });

  it("completes a partial placement retry and keeps existing placements", async () => {
    const api = setup({
      stored: JSON.stringify({
        version: 2,
        widgets: [
          {
            id: "definition:00000000-0000-4000-8000-00000000e001",
            size: { span: "full", height: "tall" },
          },
          {
            id: "time_by_user:self",
            size: { span: "half", height: "regular" },
          },
        ],
      }),
    });
    const draft = draftFixture();
    const cards: CreatedDashboardCard[] = draft.cards.map((card, index) => ({
      id: `00000000-0000-4000-8000-00000000e00${index + 1}`,
      name: card.name,
      card_index: card.card_index,
      spec: card.spec,
      card: card.card,
    }));
    const outcome = await retryDashboardPlacement({
      draft,
      cards,
      mode: "add",
      vocabulary: VOCAB,
      keys: ["k0", "k1"],
    });
    expect(outcome.ok).toBe(true);
    if (!outcome.ok) return;
    expect(api.putCalls).toBe(1);
    expect(storedPlacements(api.stored)).toEqual([
      {
        id: "definition:00000000-0000-4000-8000-00000000e001",
        size: { span: "half", height: "regular" },
      },
      {
        id: "time_by_user:self",
        size: { span: "half", height: "regular" },
      },
      {
        id: "definition:00000000-0000-4000-8000-00000000e002",
        size: { span: "third", height: "compact" },
      },
    ]);
  });

  it("refuses accept before any write when the data check did not run clean", async () => {
    const api = setup();
    const outcome = await acceptDashboardDraft({
      draft: draftFixture(),
      names: ["Tickets by priority", "Open tickets"],
      mode: "add",
      vocabulary: VOCAB,
      verifiedClean: false,
    });
    expect(outcome.ok).toBe(false);
    if (outcome.ok) return;
    expect(outcome.stage).toBe("preflight");
    expect(outcome.message).toMatch(/data check/i);
    expect(api.createCalls).toBe(0);
    expect(api.putCalls).toBe(0);
  });

  it("reports an unconfirmed create without changing the dashboard", async () => {
    const api = setup();
    const inner = currentFetchRouter();
    let posts = 0;
    setFetchRouter(async (input, init) => {
      const url =
        typeof input === "string"
          ? new URL(input)
          : input instanceof URL
            ? input
            : new URL(input.url);
      const method =
        typeof input !== "string" && !(input instanceof URL)
          ? input.method
          : (init?.method ?? "GET");
      if (url.pathname.endsWith("/api/v1/report-definitions") && method.toUpperCase() === "POST") {
        posts += 1;
        throw new TypeError("network down");
      }
      if (inner === null) throw new Error("no inner router");
      return inner(input, init);
    });
    try {
      const outcome = await acceptDashboardDraft({
        draft: draftFixture(),
        names: ["Tickets by priority", "Open tickets"],
        mode: "add",
        vocabulary: VOCAB,
        verifiedClean: true,
      });
      expect(posts).toBe(2);
      expect(outcome.ok).toBe(false);
      if (outcome.ok) return;
      expect(outcome.stage).toBe("unknown");
      expect(outcome.message).toMatch(/Could not confirm whether card 1/i);
      expect(outcome.cards).toHaveLength(0);
      expect(outcome.keys).toHaveLength(2);
      expect(new Set(outcome.keys).size).toBe(2);
      expect(api.putCalls).toBe(0);
    } finally {
      setFetchRouter(inner);
    }
  });

  it("resolves an uncertain create with its preserved key before a name conflict", async () => {
    const api = setup();
    const inner = currentFetchRouter();
    const seenKeys = new Map<string, unknown>();
    let dropResponses = 2;
    setFetchRouter(async (input, init) => {
      const url =
        typeof input === "string"
          ? new URL(input)
          : input instanceof URL
            ? input
            : new URL(input.url);
      const method =
        typeof input !== "string" && !(input instanceof URL)
          ? input.method
          : (init?.method ?? "GET");
      if (url.pathname.endsWith("/api/v1/report-definitions") && method.toUpperCase() === "POST") {
        const rawBody =
          init?.body ??
          (input instanceof Request
            ? await input.clone().text()
            : "{}");
        const body = JSON.parse(String(rawBody)) as {
          idempotency_key?: string;
        };
        const key = body.idempotency_key ?? "";
        if (seenKeys.has(key)) {
          if (dropResponses > 0) {
            dropResponses -= 1;
            throw new TypeError("network down");
          }
          return new Response(JSON.stringify(seenKeys.get(key)), {
            status: 200,
            headers: { "content-type": "application/json" },
          });
        }
        if (inner === null) throw new Error("no inner router");
        const response = await inner(input, init);
        const snapshot = await response.json();
        seenKeys.set(key, snapshot);
        if (dropResponses > 0) {
          dropResponses -= 1;
          throw new TypeError("network down");
        }
        return response;
      }
      if (inner === null) throw new Error("no inner router");
      return inner(input, init);
    });
    try {
      const draft = draftFixture();
      const names = ["Tickets by priority", "Open tickets"];
      const first = await acceptDashboardDraft({
        draft,
        names,
        mode: "add",
        vocabulary: VOCAB,
        verifiedClean: true,
      });
      expect(first.ok).toBe(false);
      if (first.ok) return;
      expect(first.stage).toBe("unknown");
      expect(api.created).toHaveLength(1);
      const retried = await acceptDashboardDraft({
        draft,
        names,
        mode: "add",
        vocabulary: VOCAB,
        verifiedClean: true,
        idempotencyKeys: first.keys,
      });
      expect(retried.ok).toBe(true);
      if (!retried.ok) return;
      expect(retried.cards.map((card) => card.name)).toEqual(names);
      expect(api.created).toHaveLength(2);
      expect(api.created.filter((row) => row.name === "Tickets by priority")).toHaveLength(1);
      expect(api.putCalls).toBe(1);
    } finally {
      setFetchRouter(inner);
    }
  });

  it("treats a rejected definitions read as a preflight failure and writes nothing", async () => {
    const api = setup();
    const inner = currentFetchRouter();
    setFetchRouter(async (input, init) => {
      const url =
        typeof input === "string"
          ? new URL(input)
          : input instanceof URL
            ? input
            : new URL(input.url);
      const method =
        typeof input !== "string" && !(input instanceof URL)
          ? input.method
          : (init?.method ?? "GET");
      if (
        url.pathname.endsWith("/api/v1/report-definitions") &&
        method.toUpperCase() === "GET"
      ) {
        throw new TypeError("network down");
      }
      if (inner === null) throw new Error("no inner router");
      return inner(input, init);
    });
    try {
      const outcome = await acceptDashboardDraft({
        draft: draftFixture(),
        names: ["Tickets by priority", "Open tickets"],
        mode: "add",
        vocabulary: VOCAB,
        verifiedClean: true,
      });
      expect(outcome.ok).toBe(false);
      if (outcome.ok) return;
      expect(outcome.stage).toBe("preflight");
      expect(outcome.message).toMatch(/Saved reports could not be checked/i);
      expect(api.createCalls).toBe(0);
      expect(api.putCalls).toBe(0);
    } finally {
      setFetchRouter(inner);
    }
  });

  it("names both reports and the rollback failure when cleanup is refused", async () => {
    const api = setup({ failCreateAt: 2 });
    api.mock.on("DELETE", "/api/v1/report-definitions/00000000-0000-4000-8000-00000000e001", () => ({
      status: 403,
      json: { error: { message: "delete not allowed" } },
    }));
    const outcome = await acceptDashboardDraft({
      draft: draftFixture(),
      names: ["Tickets by priority", "Open tickets"],
      mode: "add",
      vocabulary: VOCAB,
      verifiedClean: true,
    });
    expect(outcome.ok).toBe(false);
    if (outcome.ok) return;
    expect(outcome.message).toMatch(/could not be removed/i);
    expect(outcome.remaining).toEqual([
      { id: "00000000-0000-4000-8000-00000000e001", name: "Tickets by priority" },
    ]);
    expect(api.putCalls).toBe(0);
  });
});

// Keep the import used in the type-only assertion above from drifting.
export type _CreatedCard = CreatedDashboardCard;
