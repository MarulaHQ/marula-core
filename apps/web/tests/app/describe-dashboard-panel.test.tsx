// DescribeDashboardPanel: dashboard describe → review → accept/reject.
//
// Purpose: drive the real panel over the SDK-typed mock routes: the author
// request carries target "dashboard", the review renders the multi-card
// layout, accept writes report definitions sequentially before one settings
// PUT, a partial create failure stops before settings and resumes on rename
// without duplicating the created card, and reject writes nothing (or names
// already-created reports after a partial save).
//
// Non-purpose: the pure orchestration (dashboard-accept.test.ts) and the
// review presentation details (dashboard-draft-row.test.tsx).

import { beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { DescribeDashboardPanel } from "../../components/reports/describe-dashboard-panel";
import { cardVocabulary } from "../../lib/dashboards";
import { MockApi, seedAuthTokens } from "../helpers/mock-api";

vi.mock("next/navigation", () => ({
  useRouter: () => ({ replace: vi.fn(), push: vi.fn() }),
  usePathname: () => "/dashboards",
}));

const CATALOG = {
  views: [],
  spans: ["quarter", "third", "half", "full"],
  heights: ["compact", "regular", "tall"],
  shapes: [
    { shape: "chart", viz: ["bar"], default_span: "half", default_height: "regular" },
    { shape: "stat", viz: ["stat"], default_span: "third", default_height: "compact" },
  ],
  card_rules: ["A card must draw something."],
};
const VOCAB = cardVocabulary(CATALOG);

const SPEC = {
  view: "tickets",
  filters: [],
  group_by: ["priority"],
  measures: [{ agg: "count" }],
  viz: "bar",
};

const CARD = {
  size: { span: "half", height: "regular" },
  window_days: 30,
  refresh: { every_minutes: 60, reach_days: 0 },
};

const DASHBOARD = {
  name: "Ops overview",
  reads: "A dashboard of 2 cards — Open tickets: chart. Total tickets: stat.",
  cards: [
    {
      index: 0,
      name: "Open tickets",
      spec: SPEC,
      card: CARD,
      shape: "chart",
      reads: "A chart over tickets grouped by priority, showing a count of rows.",
      diff: [{ op: "add", path: "view", after: "tickets" }],
    },
    {
      index: 1,
      name: "Total tickets",
      spec: SPEC,
      card: { ...CARD, size: { span: "third", height: "compact" } },
      shape: "stat",
      reads: "A stat over tickets, showing a count of rows.",
      diff: [{ op: "add", path: "view", after: "tickets" }],
    },
  ],
  arrangement: [
    { card_index: 1, span: "third", height: "compact" },
    { card_index: 0, span: "half", height: "regular" },
  ],
};

const ANSWER = {
  valid: true,
  saved: false,
  dashboard: DASHBOARD,
  issues: [],
  diff: [],
  tool_calls: [],
  usage: { prompt_tokens: 10, completion_tokens: 5, steps: 1 },
  model_info: { provider: "openai", model: "marula-test-chat", resolution: "requested" },
  catalogue: { views: 1, shapes: 2, rules: 1, prompt_chars: 100, max_cards: 8, max_steps: 24 },
  verification: {
    ran: true,
    checked: ["a chart has rows", "a stat has a number"],
    attempts: [{ round: 0, findings: [] }],
    repaired: [],
    findings: [],
  },
};

const AUTHOR_PATH = "/api/v1/reports/author";
const DEFINITIONS_PATH = "/api/v1/report-definitions";
const SETTINGS_PATH = "/api/v1/settings/user";

function storedExisting(value: string) {
  return [{ key: "dashboards.widgets", value }];
}

function setupApi(overrides: {
  author?: () => { status?: number; json: unknown };
  create?: (body: Record<string, unknown>, call: number) => { status?: number; json: unknown };
} = {}) {
  const mock = new MockApi();
  let createCalls = 0;
  mock.on("POST", AUTHOR_PATH, overrides.author ?? (() => ({ json: ANSWER })));
  mock.on("GET", SETTINGS_PATH, () => ({
    json: storedExisting(
      JSON.stringify({
        version: 2,
        widgets: [
          { id: "definition:existing", size: { span: "half", height: "regular" } },
        ],
      }),
    ),
  }));
  mock.on("GET", DEFINITIONS_PATH, () => ({ json: { definitions: [] } }));
  mock.on("POST", DEFINITIONS_PATH, (ctx) => {
    createCalls += 1;
    const body = (ctx.body ?? {}) as Record<string, unknown>;
    if (overrides.create !== undefined) return overrides.create(body, createCalls);
    return { json: { id: `id-${String(body.name)}`, mutation: {} } };
  });
  mock.on("PUT", SETTINGS_PATH, () => ({ json: { key: "dashboards.widgets", value: "" } }));
  mock.install();
  return mock;
}

function renderPanel() {
  render(<DescribeDashboardPanel vocabulary={VOCAB} />);
}

async function describeDashboard(transcript = "Open tickets and total tickets.") {
  const box = screen.getByLabelText("What should this dashboard answer?");
  fireEvent.change(box, { target: { value: transcript } });
  fireEvent.click(screen.getByRole("button", { name: "Generate a draft" }));
  return screen.findByTestId("dashboard-draft-row");
}

beforeEach(() => {
  cleanup();
  window.localStorage.clear();
  seedAuthTokens();
});

describe("DescribeDashboardPanel", () => {
  it("sends target dashboard, renders the review and writes nothing until accept", async () => {
    const mock = setupApi();
    renderPanel();
    const row = await describeDashboard();

    const body = mock.lastBody<{ target: string; transcript: string }>("POST", AUTHOR_PATH);
    expect(body.target).toBe("dashboard");
    expect(body.transcript).toBe("Open tickets and total tickets.");
    await waitFor(() => expect(row).toHaveAttribute("data-status", "ready"));
    expect(within(row).getByText("Ops overview")).toBeInTheDocument();
    expect(within(row).getByTestId("dashboard-layout-preview")).toHaveTextContent(
      "Total tickets",
    );
    expect(within(row).getByTestId("dashboard-verification-summary")).toHaveTextContent(
      "Checked 2 classes across 2 cards in 1 round; nothing failed.",
    );
    expect(within(row).getByLabelText("Card 1 name")).toHaveValue("Open tickets");
    expect(within(row).getByLabelText("Card 2 name")).toHaveValue("Total tickets");
    expect(mock.callsTo("POST", DEFINITIONS_PATH)).toHaveLength(0);
    expect(mock.callsTo("PUT", SETTINGS_PATH)).toHaveLength(0);
  });

  it("accepts through sequential creates and one settings PUT, then stops offering Accept", async () => {
    const mock = setupApi();
    renderPanel();
    await describeDashboard();
    await screen.findByTestId("dashboard-accept");
    fireEvent.click(screen.getByTestId("dashboard-accept"));

    await waitFor(() =>
      expect(mock.callsTo("POST", DEFINITIONS_PATH)).toHaveLength(2),
    );
    await waitFor(() => expect(mock.callsTo("PUT", SETTINGS_PATH)).toHaveLength(1));

    // Created in arrangement order (card 1 then card 0) with the card payload.
    const creates = mock.callsTo("POST", DEFINITIONS_PATH);
    expect((creates[0]?.body as { name: string }).name).toBe("Total tickets");
    expect((creates[1]?.body as { name: string }).name).toBe("Open tickets");
    expect((creates[0]?.body as { card: unknown }).card).toMatchObject({
      size: { span: "third", height: "compact" },
      window_days: 30,
    });
    const put = mock.lastBody<{ key: string; value: string }>("PUT", SETTINGS_PATH);
    expect(put.key).toBe("dashboards.widgets");
    const payload = JSON.parse(put.value) as {
      version: number;
      widgets: Array<{ id: string; size: { span: string; height: string } }>;
    };
    expect(payload.version).toBe(2);
    expect(payload.widgets).toEqual([
      { id: "definition:existing", size: { span: "half", height: "regular" } },
      { id: "definition:id-Total tickets", size: { span: "third", height: "compact" } },
      { id: "definition:id-Open tickets", size: { span: "half", height: "regular" } },
    ]);
    await waitFor(() =>
      expect(screen.getByTestId("dashboard-draft-row")).toHaveAttribute(
        "data-status",
        "accepted",
      ),
    );
    expect(screen.getByText(/Saved 2 reports and updated your dashboard/)).toBeInTheDocument();
    expect(screen.queryByTestId("dashboard-accept")).not.toBeInTheDocument();
  });

  it("stops before settings on a 409, resets the failed key on rename, and resumes without duplicates", async () => {
    let failOpen = true;
    const mock = setupApi({
      create: (body) => {
        if (body.name === "Open tickets" && failOpen) {
          failOpen = false;
          return {
            status: 409,
            json: { error: { reason: "conflict", message: "name already exists" } },
          };
        }
        return { json: { id: `id-${String(body.name)}`, mutation: {} } };
      },
    });
    renderPanel();
    await describeDashboard();
    await screen.findByTestId("dashboard-accept");
    fireEvent.click(screen.getByTestId("dashboard-accept"));

    await screen.findByText(/Failed: Open tickets/);
    expect(mock.callsTo("PUT", SETTINGS_PATH)).toHaveLength(0);
    const row = screen.getByTestId("dashboard-draft-row");
    expect(within(row).getAllByText("Total tickets").length).toBeGreaterThan(0);
    expect(
      within(row).getAllByText(/A saved report already uses the name/).length,
    ).toBeGreaterThan(0);
    expect(screen.getByTestId("dashboard-accept")).toHaveTextContent("Retry saving");
    const firstCreates = mock.callsTo("POST", DEFINITIONS_PATH);
    expect(firstCreates).toHaveLength(2);
    const failedKey = (firstCreates[1]?.body as { idempotency_key: string })
      .idempotency_key;

    // Rename the failed card (card index 0); its key resets for the retry.
    fireEvent.change(screen.getByLabelText("Card 1 name"), {
      target: { value: "Open tickets renamed" },
    });
    fireEvent.click(screen.getByTestId("dashboard-accept"));
    await waitFor(() =>
      expect(screen.getByTestId("dashboard-draft-row")).toHaveAttribute(
        "data-status",
        "accepted",
      ),
    );
    const allCreates = mock.callsTo("POST", DEFINITIONS_PATH);
    expect(allCreates).toHaveLength(3);
    const retryBody = allCreates[2]?.body as {
      name: string;
      idempotency_key: string;
    };
    expect(retryBody.name).toBe("Open tickets renamed");
    expect(retryBody.idempotency_key).not.toBe(failedKey);
    // The created card was not posted again.
    expect(
      allCreates
        .slice(1)
        .filter((call) => (call.body as { name: string }).name === "Total tickets"),
    ).toHaveLength(0);
    expect(mock.callsTo("PUT", SETTINGS_PATH)).toHaveLength(1);
  });

  it("names created reports when the reviewer discards after a partial save", async () => {
    const mock = setupApi({
      create: (body) =>
        body.name === "Open tickets"
          ? { status: 409, json: { error: { reason: "conflict", message: "taken" } } }
          : { json: { id: "id-total", mutation: {} } },
    });
    renderPanel();
    await describeDashboard();
    await screen.findByTestId("dashboard-accept");
    fireEvent.click(screen.getByTestId("dashboard-accept"));
    await screen.findByText(/Failed: Open tickets/);
    expect(screen.getByRole("button", { name: "Generate a draft" })).toBeDisabled();

    fireEvent.click(screen.getByRole("button", { name: "Discard draft" }));
    const note = await screen.findByTestId("dashboard-rejected-note");
    expect(note).toHaveTextContent(/already saved before you dismissed it/i);
    expect(note).toHaveTextContent("Total tickets");
    expect(note).not.toHaveTextContent(/Nothing was stored/i);
    expect(mock.callsTo("PUT", SETTINGS_PATH)).toHaveLength(0);
    expect(screen.getByRole("button", { name: "Generate a draft" })).toBeEnabled();
  });

  it("treats a server error as ambiguous, locks the name, and warns on discard", async () => {
    const mock = setupApi({
      create: (body) =>
        body.name === "Open tickets"
          ? { status: 503, json: { error: { message: "upstream unavailable" } } }
          : { json: { id: "id-total", mutation: {} } },
    });
    renderPanel();
    await describeDashboard();
    await screen.findByTestId("dashboard-accept");
    fireEvent.click(screen.getByTestId("dashboard-accept"));
    await screen.findByText(/Failed: Open tickets/);
    expect(screen.getByLabelText("Card 1 name")).toBeDisabled();
    expect(screen.getByTestId("dashboard-accept")).toHaveTextContent("Retry saving");

    fireEvent.click(screen.getByRole("button", { name: "Discard draft" }));
    const note = await screen.findByTestId("dashboard-rejected-note");
    expect(note).toHaveTextContent(/Total tickets/);
    expect(note).toHaveTextContent(/already saved before you dismissed it/i);
    expect(note).toHaveTextContent(/Open tickets/i);
    expect(note).toHaveTextContent(/may also exist/i);
    expect(note).not.toHaveTextContent(/Nothing was stored/i);
    expect(mock.callsTo("PUT", SETTINGS_PATH)).toHaveLength(0);
  });

  it("keeps an unanswered save locked after a preflight failure", async () => {
    const mock = setupApi({
      create: (body, call) =>
        body.name === "Open tickets" && call === 2
          ? { status: 503, json: { error: { message: "upstream unavailable" } } }
          : { json: { id: `id-${String(body.name)}`, mutation: {} } },
    });
    renderPanel();
    await describeDashboard();
    await screen.findByTestId("dashboard-accept");
    fireEvent.click(screen.getByTestId("dashboard-accept"));
    await screen.findByText(/Failed: Open tickets/);
    expect(screen.getByLabelText("Card 1 name")).toBeDisabled();

    mock.on("GET", DEFINITIONS_PATH, () => ({
      status: 503,
      json: { error: { message: "definitions down" } },
    }));
    fireEvent.click(screen.getByTestId("dashboard-accept"));
    await screen.findByText(/saved reports could not be read before saving/i);
    expect(screen.getByLabelText("Card 1 name")).toBeDisabled();
    expect(screen.getByTestId("dashboard-accept")).toHaveTextContent("Retry saving");
    expect(screen.getByTestId("dashboard-draft-row")).toHaveTextContent(
      /did not return an answer/i,
    );
  });

  it("warns on discard that an unconfirmed placement may already have applied", async () => {
    const mock = setupApi();
    mock.on("PUT", SETTINGS_PATH, () => ({
      status: 503,
      json: { error: { message: "upstream unavailable" } },
    }));
    renderPanel();
    await describeDashboard();
    await screen.findByTestId("dashboard-accept");
    fireEvent.click(screen.getByTestId("dashboard-accept"));
    await screen.findByText(
      /All 2 reports were saved, but the dashboard update did not return an answer/,
    );
    expect(screen.getByTestId("dashboard-accept")).toHaveTextContent("Retry placement");

    fireEvent.click(screen.getByRole("button", { name: "Discard draft" }));
    const note = await screen.findByTestId("dashboard-rejected-note");
    expect(note).toHaveTextContent(/may already include these cards/i);
    expect(mock.callsTo("PUT", SETTINGS_PATH)).toHaveLength(1);
  });

  it("keeps an unconfirmed placement warning when a placement retry fails preflight", async () => {
    const mock = setupApi();
    mock.on("PUT", SETTINGS_PATH, () => ({
      status: 503,
      json: { error: { message: "upstream unavailable" } },
    }));
    renderPanel();
    await describeDashboard();
    await screen.findByTestId("dashboard-accept");
    fireEvent.click(screen.getByTestId("dashboard-accept"));
    await screen.findByText(
      /All 2 reports were saved, but the dashboard update did not return an answer/,
    );

    mock.on("GET", DEFINITIONS_PATH, () => ({
      status: 503,
      json: { error: { message: "definitions down" } },
    }));
    fireEvent.click(screen.getByTestId("dashboard-accept"));
    await screen.findByText(/saved reports could not be read before saving/i);
    expect(screen.getByTestId("dashboard-draft-row")).toHaveTextContent(
      /earlier dashboard update did not return an answer/i,
    );
    expect(screen.getByTestId("dashboard-accept")).toHaveTextContent("Retry placement");

    fireEvent.click(screen.getByRole("button", { name: "Discard draft" }));
    const note = await screen.findByTestId("dashboard-rejected-note");
    expect(note).toHaveTextContent(/may already include these cards/i);
    expect(note).not.toHaveTextContent(/Your dashboard arrangement was not changed/);
    expect(mock.callsTo("PUT", SETTINGS_PATH)).toHaveLength(1);
  });

  it("rejects an unsaved draft and writes nothing", async () => {
    const mock = setupApi();
    renderPanel();
    await describeDashboard();
    await screen.findByTestId("dashboard-accept");
    fireEvent.click(screen.getByRole("button", { name: "Reject" }));
    expect(await screen.findByTestId("dashboard-rejected-note")).toHaveTextContent(
      /Nothing was stored/,
    );
    expect(mock.callsTo("POST", DEFINITIONS_PATH)).toHaveLength(0);
    expect(mock.callsTo("PUT", SETTINGS_PATH)).toHaveLength(0);
  });

  it("shows a server refusal as a gate notice and offers no accept", async () => {
    const mock = setupApi({
      author: () => ({
        status: 403,
        json: { error: { reason: "ai_features_disabled", message: "AI is off." } },
      }),
    });
    renderPanel();
    const row = await describeDashboard();
    await waitFor(() => expect(row).toHaveAttribute("data-status", "refused"));
    expect(await screen.findByTestId("ai-gate-notice")).toHaveAttribute(
      "data-reason",
      "ai_features_disabled",
    );
    fireEvent.click(screen.getByRole("button", { name: "Dismiss" }));
    expect(mock.callsTo("POST", DEFINITIONS_PATH)).toHaveLength(0);
  });

  it("keeps failure states distinct for an unchecked dashboard", async () => {
    setupApi({
      author: () => ({
        json: {
          ...ANSWER,
          valid: true,
          verification: { ran: false, checked: [], attempts: [], repaired: [], findings: [] },
        },
      }),
    });
    renderPanel();
    const row = await describeDashboard();
    await waitFor(() => expect(row).toHaveAttribute("data-status", "needs_fixes"));
    expect(
      within(row).getByTestId("dashboard-verification-summary"),
    ).toHaveTextContent("Not checked: no data check ran for this draft.");
    expect(screen.getByTestId("dashboard-accept")).toBeDisabled();
  });
});
