// Integration test: /search — the P4 rule. Search is the one surface where
// the AI is INVISIBLE: no sparkle, no hint, no "ask", no assistant stub, and
// a no-results state that never suggests another way to ask. Reranking
// happens where the user must never know it happened; the audit trail is
// the only trace.
import { describe, expect, it, beforeEach, vi } from "vitest";
import { cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { AuthProvider } from "../../lib/api";
import SearchPage from "../../app/search/page";
import { ME_FIXTURE, MockApi, seedAuthTokens } from "../helpers/mock-api";

vi.mock("next/navigation", () => ({
  useRouter: () => ({ replace: vi.fn(), push: vi.fn() }),
  usePathname: () => "/search",
}));

const HIT = {
  entity_kind: "ticket",
  entity_id: "81000000-0000-4000-8000-000000000001",
  title: "VPN disconnects every 20 to 30 minutes",
  snippet: "Acme Corporation reported drops every half hour",
  parent_id: null,
  score: 0.91,
};

function setupApi(results: unknown[]): MockApi {
  const mock = new MockApi();
  mock.on("GET", "/api/v1/me", () => ({ json: ME_FIXTURE }));
  mock.on("GET", "/api/v1/search", () => ({
    json: {
      query: "vpn",
      results,
      total: results.length,
      next_cursor: null,
    },
  }));
  mock.on("GET", "/api/v1/search/pins", () => ({ json: { pins: [] } }));
  mock.install();
  return mock;
}

beforeEach(() => {
  window.localStorage.clear();
  seedAuthTokens();
});

/** Everything the pack forbids on this surface, as one assertion. */
function expectNoAiAffordance(): void {
  const forbidden = /ask ai|assistant|sparkle|spark|try ai|let ai|ai suggestion|generate/i;
  for (const node of Array.from(document.querySelectorAll("body *"))) {
    const text = node.textContent?.trim() ?? "";
    if (text.length === 0) continue;
    expect(text).not.toMatch(forbidden);
  }
  // The stub pattern from the shared kit (a 40px spark with a count).
  expect(document.querySelector(".m-assistant-stub")).toBeNull();
}

describe("/search integration", () => {
  it("renders grouped results with counts and no AI trace", async () => {
    setupApi([HIT, { ...HIT, entity_kind: "client", title: "Acme Corporation" }]);
    const user = userEvent.setup();
    render(
      <AuthProvider>
        <SearchPage />
      </AuthProvider>,
    );
    await user.type(await screen.findByLabelText("Search"), "vpn");
    await screen.findByText("VPN disconnects every 20 to 30 minutes");
    // Grouped by kind, each group carrying its count.
    expect(screen.getByText("Tickets · 1")).toBeInTheDocument();
    expect(screen.getByText("Clients · 1")).toBeInTheDocument();
    expect(
      screen.getByText((_, el) => el?.textContent === "2 matches · Tickets 1 · Clients 1"),
    ).toBeInTheDocument();
    expectNoAiAffordance();
    cleanup();
  });

  it("keeps the no-results state plain and never suggests AI", async () => {
    setupApi([]);
    const user = userEvent.setup();
    render(
      <AuthProvider>
        <SearchPage />
      </AuthProvider>,
    );
    await user.type(await screen.findByLabelText("Search"), "zzzz");
    await screen.findByTestId("search-empty");
    expect(screen.getByText(/Nothing matches/)).toBeInTheDocument();
    // It points at the query, never at another way to ask.
    expect(screen.getByText(/Check the spelling/)).toBeInTheDocument();
    expectNoAiAffordance();
    cleanup();
  });

  it("states the resting shape under two characters without offering anything else", async () => {
    setupApi([]);
    render(
      <AuthProvider>
        <SearchPage />
      </AuthProvider>,
    );
    await screen.findByText("Type at least two characters");
    await waitFor(() => {
      expect(screen.queryByTestId("search-empty")).not.toBeInTheDocument();
    });
    expectNoAiAffordance();
    cleanup();
  });

  it("drops the previous results when the next query fails, so nothing stale is pin-able", async () => {
    const mock = new MockApi();
    mock.on("GET", "/api/v1/me", () => ({ json: ME_FIXTURE }));
    let searches = 0;
    mock.on("GET", "/api/v1/search", () => {
      searches += 1;
      if (searches === 1) {
        return { json: { query: "vpn", results: [HIT], total: 1, next_cursor: null } };
      }
      return { status: 500, bodyless: true };
    });
    mock.on("GET", "/api/v1/search/pins", () => ({ json: { pins: [] } }));
    mock.install();

    const user = userEvent.setup();
    render(
      <AuthProvider>
        <SearchPage />
      </AuthProvider>,
    );
    const box = await screen.findByLabelText("Search");
    await user.type(box, "vpn");
    await screen.findByText(HIT.title);
    const pinTestId = `search-pin-${HIT.entity_kind}-${HIT.entity_id}`;
    expect(screen.getByTestId(pinTestId)).toBeInTheDocument();

    await user.type(box, "x");
    await waitFor(() => {
      expect(screen.queryByText(HIT.title)).not.toBeInTheDocument();
    });
    expect(screen.queryByTestId(pinTestId)).not.toBeInTheDocument();
    expect(mock.callsTo("POST", "/api/v1/search/pins")).toHaveLength(0);
    cleanup();
  });

  it("pins under the query that produced the row, not a newer input", async () => {
    const mock = new MockApi();
    mock.on("GET", "/api/v1/me", () => ({ json: ME_FIXTURE }));
    let releaseNext: (() => void) | null = null;
    let searches = 0;
    mock.on("GET", "/api/v1/search", () => {
      searches += 1;
      if (searches === 1) {
        return { json: { query: "vpn", results: [HIT], total: 1, next_cursor: null } };
      }
      // Hold the read for the newer input, so the first query's rows stay
      // on screen while the box already reads "vpnx".
      return new Promise((resolve) => {
        releaseNext = () => resolve({ status: 500, bodyless: true });
      });
    });
    mock.on("GET", "/api/v1/search/pins", () => ({ json: { pins: [] } }));
    mock.on("POST", "/api/v1/search/pins", () => ({ json: { id: "pin-1" } }));
    mock.install();

    const user = userEvent.setup();
    render(
      <AuthProvider>
        <SearchPage />
      </AuthProvider>,
    );
    const box = await screen.findByLabelText("Search");
    await user.type(box, "vpn");
    await screen.findByText(HIT.title);

    await user.type(box, "x");
    // The debounced input has moved on (the held read proves it), while the
    // first query's rows are still on screen.
    await waitFor(() => {
      expect(searches).toBe(2);
    });
    await user.click(screen.getByTestId(`search-pin-${HIT.entity_kind}-${HIT.entity_id}`));

    await waitFor(() => {
      expect(mock.callsTo("POST", "/api/v1/search/pins")).toHaveLength(1);
    });
    expect(mock.lastBody<{ query: string }>("POST", "/api/v1/search/pins")).toMatchObject({
      query: "vpn",
    });
    if (releaseNext !== null) (releaseNext as () => void)();
    cleanup();
  });
});
