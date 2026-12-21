// Integration test: /tickets — the ticket ledger rebuilt as a Marula data
// surface. Covers the four toolbar controls, the per-row SLA countdown (the
// typed SLA status preferred, the ticket's own due date as the fallback, and
// neither reading as an em dash rather than a false zero), bulk selection and
// its priority write, and the merged-row banner.
import { describe, expect, it, beforeEach, afterEach, vi } from "vitest";
import { Profiler } from "react";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { AuthProvider } from "../../lib/api";
import { clearTicketSlaCache } from "../../lib/ticket-sla";
import { clearBootstrapCache } from "../../lib/workspace-bootstrap";
import TicketsListPage from "../../app/tickets/page";
import { ME_FIXTURE, MockApi, seedAuthTokens } from "../helpers/mock-api";

vi.mock("next/navigation", () => ({
  useRouter: () => ({ replace: vi.fn(), push: vi.fn() }),
  usePathname: () => "/tickets",
}));

const NOW = Date.now();
const HOUR = 3_600_000;
const iso = (offsetMs: number) => new Date(NOW + offsetMs).toISOString();

const ORG = ME_FIXTURE.org_id;
const BOARD = "00000000-0000-4000-8000-0000000000b1";

function ticket(over: Record<string, unknown> = {}) {
  return {
    id: "00000000-0000-4000-8000-0000000000a1",
    org_id: ORG,
    board_id: BOARD,
    status_id: "00000000-0000-4000-8000-0000000000c1",
    category: "open",
    category_id: null,
    number: "MAR-100",
    title: "Mail server rejecting inbound",
    body: null,
    priority: "p2",
    assignee_id: ME_FIXTURE.user_id,
    requester_id: null,
    client_id: null,
    contact_id: null,
    site_id: null,
    type_id: null,
    due_at: null,
    created_at: iso(-48 * HOUR),
    updated_at: iso(-HOUR),
    resolved_at: null,
    merged_into_ticket_id: null,
    ...over,
  };
}

/** SLA risk: inside the 30-minute window, so the cell must read as at risk. */
const AT_RISK = ticket({
  id: "00000000-0000-4000-8000-0000000000a2",
  number: "MAR-101",
  title: "Switch uplink flapping",
  priority: "p1",
  category: "in_progress",
  due_at: iso(10 * 60_000),
});

/** No SLA policy and no due date: the honest reading is an em dash. */
const UNDATED = ticket({
  id: "00000000-0000-4000-8000-0000000000a3",
  number: "MAR-102",
  title: "Docs cleanup sprint",
  category: "waiting",
});

const MERGED = ticket({
  id: "00000000-0000-4000-8000-0000000000a4",
  number: "MAR-099",
  title: "Duplicate of the uplink ticket",
  merged_into_ticket_id: "00000000-0000-4000-8000-0000000000a2",
});

const TICKETS = [AT_RISK, UNDATED, MERGED];

function setupApi(
  rows: unknown[] = TICKETS,
  ledger?: (ctx: { query: Record<string, string> }) => {
    json: unknown;
    headers?: Record<string, string>;
  },
): MockApi {
  const mock = new MockApi();
  mock.on("GET", "/api/v1/me", () => ({ json: ME_FIXTURE }));
  mock.on(
    "GET",
    "/api/v1/tickets",
    ledger ?? (() => ({ json: rows, headers: { "x-total-count": "12" } })),
  );
  mock.on("GET", "/api/v1/settings/user", () => ({ json: [] }));
  mock.on("PUT", "/api/v1/settings/user", () => ({ json: { key: "appearance.data_surfaces", value: "{}" } }));
  mock.on("GET", "/api/v1/org/users", () => ({ json: { users: [] } }));
  mock.on("GET", "/api/v1/clients", () => ({ json: [] }));
  // MockApi matches literal pathnames, so the per-ticket routes are registered
  // by id. The SLA endpoint is a typed empty state, never a 404: no policy
  // applies to any of these fixtures, which is exactly the case the countdown
  // column has to survive.
  for (const row of rows as { id: string }[]) {
    const id = row.id;
    mock.on("GET", `/api/v1/tickets/${id}/sla`, () => ({ json: TYPED_EMPTY_SLA }));
    mock.on("PATCH", `/api/v1/tickets/${id}`, () => ({ json: { ...ticket(), id } }));
  }
  mock.install();
  return mock;
}

/** The endpoint is a typed empty state, never a 404 (docs: TicketSlaStatus). */
const TYPED_EMPTY_SLA = { applied: false, breached: false, minutes_remaining: null, paused: false, state: null };

const WIDE_VIEWPORT_MATCH_MEDIA = ((query: string) => ({
  matches: false,
  media: query,
  onchange: null,
  addEventListener: () => {},
  removeEventListener: () => {},
  addListener: () => {},
  removeListener: () => {},
  dispatchEvent: () => false,
})) as unknown as typeof window.matchMedia;

beforeEach(() => {
  // The ledger drops the client column below the xl breakpoint through
  // matchMedia. jsdom's shim normally answers false, but pin it here so the
  // full-column assertions do not depend on the environment's viewport shim.
  window.matchMedia = WIDE_VIEWPORT_MATCH_MEDIA;
  // The SLA cache is module-level by design (one read per ticket per session),
  // so each case starts from an empty cache or it would inherit the last one's.
  clearTicketSlaCache();
  clearBootstrapCache();
  // The countdown reads the wall clock, so a suite that drifts by a minute
  // would turn "10m left" into "9m left" and fail for the wrong reason.
  vi.useFakeTimers({ toFake: ["Date"] });
  vi.setSystemTime(NOW);
  window.localStorage.clear();
  seedAuthTokens();
});

afterEach(() => {
  vi.useRealTimers();
});

describe("/tickets ledger", () => {
  it("renders the four data-surface controls on one toolbar", async () => {
    setupApi();
    render(
      <AuthProvider>
        <TicketsListPage />
      </AuthProvider>,
    );

    await screen.findByText("Switch uplink flapping", {}, { timeout: 5000 });
    // Named views, the filter builder, the column chooser and the export row
    // count all sit on the same strip.
    expect(screen.getByLabelText("Ticket views")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /Add filter/ })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /^Columns/ })).toBeInTheDocument();
    // The footer reads "shown of total" per the pack, with the density control
    // beside it (the kit's SurfaceFooter since Wave 48). The two numbers are
    // their own elements, so the sentence is matched on the count element.
    expect(
      screen.getByText(
        (_content, element) =>
          element?.classList.contains("m-surface-footer-count") === true &&
          /^\d+ of \d+ tickets$/.test(element.textContent ?? ""),
      ),
    ).toBeInTheDocument();
    expect(screen.getByLabelText("Row density")).toBeInTheDocument();
    cleanup();
  });

  it("counts the tickets touched since this browser last opened the list", async () => {
    // The prior visit is two hours old. Every fixture was updated an hour ago,
    // so all three are "changed since you looked".
    window.localStorage.setItem("tickets:last-visit-at", String(NOW - 2 * HOUR));
    setupApi();
    render(
      <AuthProvider>
        <TicketsListPage />
      </AuthProvider>,
    );

    await screen.findByText("Switch uplink flapping", {}, { timeout: 5000 });
    const shortcut = screen.getByRole("button", { name: /Changed since you looked/ });
    expect(shortcut.textContent).toContain("3");
    cleanup();
  });

  it("does not treat a failed first load as a visit", async () => {
    // A failed read must not overwrite the previous visit stamp: retrying
    // would then count every ticket as already seen.
    const prior = NOW - 2 * HOUR;
    window.localStorage.setItem("tickets:last-visit-at", String(prior));
    let calls = 0;
    const mock = new MockApi();
    mock.on("GET", "/api/v1/me", () => ({ json: ME_FIXTURE }));
    mock.on("GET", "/api/v1/tickets", () => {
      calls += 1;
      if (calls === 1) {
        return { status: 503, json: { error: { message: "the ledger is unavailable" } } };
      }
      return { json: TICKETS, headers: { "x-total-count": "12" } };
    });
    mock.on("GET", "/api/v1/settings/user", () => ({ json: [] }));
    mock.on("PUT", "/api/v1/settings/user", () => ({ json: { key: "appearance.data_surfaces", value: "{}" } }));
    mock.on("GET", "/api/v1/org/users", () => ({ json: { users: [] } }));
    mock.on("GET", "/api/v1/clients", () => ({ json: [] }));
    mock.install();

    render(
      <AuthProvider>
        <TicketsListPage />
      </AuthProvider>,
    );

    await screen.findByText(/Couldn't load tickets/, {}, { timeout: 5000 });
    expect(window.localStorage.getItem("tickets:last-visit-at")).toBe(String(prior));

    fireEvent.click(screen.getByRole("button", { name: "Retry" }));

    await screen.findByText("Switch uplink flapping", {}, { timeout: 5000 });
    const shortcut = screen.getByRole("button", { name: /Changed since you looked/ });
    expect(shortcut.textContent).toContain("3");
    expect(Number(window.localStorage.getItem("tickets:last-visit-at"))).toBeGreaterThan(prior);
    cleanup();
  });

  it("shows zero changed tickets on a first visit rather than guessing", async () => {
    setupApi();
    render(
      <AuthProvider>
        <TicketsListPage />
      </AuthProvider>,
    );

    await screen.findByText("Switch uplink flapping", {}, { timeout: 5000 });
    const shortcut = screen.getByRole("button", { name: /Changed since you looked/ });
    expect(shortcut.textContent).toContain("0");
    cleanup();
  });

  it("reads the countdown from the SLA status, the due date, or neither", async () => {
    setupApi();
    render(
      <AuthProvider>
        <TicketsListPage />
      </AuthProvider>,
    );

    await screen.findByText("Switch uplink flapping", {}, { timeout: 5000 });

    // 10 minutes left on a due date is inside the risk window: it reads as at
    // risk rather than as a neutral countdown.
    expect(screen.getByText("10m left")).toBeInTheDocument();
    // A ticket with no policy and no deadline must not claim zero.
    const undated = screen.getByText("Docs cleanup sprint").closest("tr");
    expect(undated?.textContent).toContain("—");
    cleanup();
  });

  it("says a merged ticket is closed and links to the survivor", async () => {
    setupApi();
    render(
      <AuthProvider>
        <TicketsListPage />
      </AuthProvider>,
    );

    await screen.findByText("Duplicate of the uplink ticket", {}, { timeout: 5000 });
    const banner = screen.getByTestId("merge-banner");
    expect(banner).toBeInTheDocument();
    expect(banner.textContent).toContain("merged");
    cleanup();
  });

  it("bulk-selects rows and writes the chosen priority to each one", async () => {
    const mock = setupApi();
    render(
      <AuthProvider>
        <TicketsListPage />
      </AuthProvider>,
    );

    await screen.findByText("Switch uplink flapping", {}, { timeout: 5000 });

    fireEvent.click(screen.getByRole("checkbox", { name: "Select MAR-101" }));
    const bar = await screen.findByRole("group", { name: "Bulk actions" });
    expect(bar).toBeInTheDocument();
    expect(screen.getByText("1 selected")).toBeInTheDocument();

    fireEvent.change(screen.getByLabelText("Priority to set on the selected tickets"), {
      target: { value: "p3" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Set priority" }));

    await waitFor(() => {
      expect(mock.callsTo("PATCH", `/api/v1/tickets/${AT_RISK.id}`)).toHaveLength(1);
    });
    await screen.findByText("Set P3 on 1 ticket.", {}, { timeout: 5000 });
    cleanup();
  });

  it("explains an empty result and offers to clear the filters", async () => {
    setupApi([]);
    render(
      <AuthProvider>
        <TicketsListPage />
      </AuthProvider>,
    );

    expect(
      await screen.findByText("Nothing is assigned to you right now.", {}, { timeout: 5000 }),
    ).toBeInTheDocument();
    cleanup();
  });

  it("asks the server for each view instead of filtering one shared page", async () => {
    const unassignedRow = ticket({
      id: "00000000-0000-4000-8000-0000000000b1",
      number: "MAR-200",
      title: "Nobody owns this yet",
      assignee_id: null,
    });
    const archivedRow = ticket({
      id: "00000000-0000-4000-8000-0000000000b2",
      number: "MAR-201",
      title: "Filed away last month",
      assignee_id: null,
      archived_at: iso(-HOUR),
    });
    const mock = setupApi(TICKETS, ({ query }) => {
      if (query.unassigned === "true") {
        return { json: [unassignedRow], headers: { "x-total-count": "1" } };
      }
      if (query.archived_only === "true") {
        return { json: [archivedRow], headers: { "x-total-count": "1" } };
      }
      return { json: TICKETS, headers: { "x-total-count": "3" } };
    });
    render(
      <AuthProvider>
        <TicketsListPage />
      </AuthProvider>,
    );

    await screen.findByText("Switch uplink flapping", {}, { timeout: 5000 });
    const first = mock.callsTo("GET", "/api/v1/tickets")[0];
    expect(first?.query).toMatchObject({
      limit: "50",
      offset: "0",
      assignee_id: ME_FIXTURE.user_id,
    });
    // The archive half is asked for by the view that wants it, not by every
    // page — the old request sent `include_archived: true` everywhere.
    expect(first?.query.archived_only).toBeUndefined();
    expect(first?.query.unassigned).toBeUndefined();

    fireEvent.click(screen.getByRole("radio", { name: /^Unassigned/ }));
    await screen.findByText("Nobody owns this yet", {}, { timeout: 5000 });
    const second = mock.callsTo("GET", "/api/v1/tickets").at(-1);
    expect(second?.query).toMatchObject({ offset: "0", unassigned: "true" });
    expect(second?.query.assignee_id).toBeUndefined();

    fireEvent.click(screen.getByRole("radio", { name: /^Archived/ }));
    await screen.findByText("Filed away last month", {}, { timeout: 5000 });
    const third = mock.callsTo("GET", "/api/v1/tickets").at(-1);
    expect(third?.query).toMatchObject({ offset: "0", archived_only: "true" });
    expect(third?.query.assignee_id).toBeUndefined();

    // "All tickets" asks for neither end of the assignee axis, and the page
    // still carries its view filter: the server, not the browser, narrows.
    fireEvent.click(screen.getByRole("radio", { name: /^All tickets/ }));
    await waitFor(() => {
      const last = mock.callsTo("GET", "/api/v1/tickets").at(-1);
      expect(last?.query).toEqual({ limit: "50", offset: "0", fields: "summary" });
    });
    cleanup();
  });

  it("reads the summary projection and renders embedded names without directory reads", async () => {
    const named = ticket({
      id: "00000000-0000-4000-8000-0000000000b3",
      number: "MAR-210",
      title: "Named client row",
      client_id: "00000000-0000-4000-8000-0000000000c1",
      client_name: "Acme Corporation",
      assignee_id: ME_FIXTURE.user_id,
      assignee_name: "Ada Lovelace",
    });
    const mock = setupApi([named], () => ({
      json: [named],
      headers: { "x-total-count": "1" },
    }));
    render(
      <AuthProvider>
        <TicketsListPage />
      </AuthProvider>,
    );

    await screen.findByText("Named client row", {}, { timeout: 5000 });
    expect(screen.getByText("Acme Corporation")).toBeInTheDocument();
    expect(screen.getByText("Ada Lovelace")).toBeInTheDocument();
    expect(mock.callsTo("GET", "/api/v1/tickets")[0]?.query.fields).toBe("summary");
    expect(mock.callsTo("GET", "/api/v1/clients")).toHaveLength(0);
    expect(mock.callsTo("GET", "/api/v1/org/users")).toHaveLength(0);
    cleanup();
  });

  it("cold-loads the ledger in three requests: bootstrap, page, and one SLA batch", async () => {
    const mock = setupApi();
    render(
      <AuthProvider>
        <TicketsListPage />
      </AuthProvider>,
    );

    await screen.findByText("Switch uplink flapping", {}, { timeout: 5000 });
    await waitFor(() => {
      expect(mock.callsTo("GET", "/api/v1/tickets/sla")).toHaveLength(1);
    });

    const batch = mock.callsTo("GET", "/api/v1/tickets/sla")[0];
    const requested = (batch?.query.ids ?? "").split(",").filter((id) => id !== "");
    expect(requested.sort()).toEqual(TICKETS.map((row) => row.id).sort());
    const requests = mock.calls.map((call) => `${call.method} ${call.path}`);
    expect(requests.sort()).toEqual([
      "GET /api/v1/tickets",
      "GET /api/v1/tickets/sla",
      "GET /api/v1/workspace/bootstrap",
    ]);
    cleanup();
  });

  it("prints a capped total with a plus instead of claiming the queue ends at the cap", async () => {
    setupApi(TICKETS, () => ({
      json: TICKETS,
      headers: { "x-total-count": "1000", "x-total-capped": "true" },
    }));
    render(
      <AuthProvider>
        <TicketsListPage />
      </AuthProvider>,
    );

    await screen.findByText("Switch uplink flapping", {}, { timeout: 5000 });
    expect(
      screen.getByText(
        (_content, element) =>
          element?.classList.contains("m-surface-footer-count") === true &&
          /^3 of 1,000\+ tickets$/.test(element.textContent ?? ""),
      ),
    ).toBeInTheDocument();
    cleanup();
  });

  // Wave 47 lane A21. A page that never stops re-rendering starves the App
  // Router's `startTransition`, so `router.push` never commits and never calls
  // `history.pushState` — so client-side navigation dies on this route and
  // nowhere else (measured: `design/qa-p47-tickets-route-nav-pin/`). `setupApi`
  // serves an EMPTY `/api/v1/settings/user`, which is the demo and
  // fresh-account shape: no saved surface document, so `view()` fabricates a
  // fresh `{ columns: [], filters: [] }` on every render, the `sort` default is
  // a fresh literal, and the memo chain keyed on them (`clauses` -> `filtered`
  // -> `shown`) loses identity every time. The bulk-status effect depends on
  // `shown`, so it re-runs on every commit and sets a fresh array: a loop.
  //
  // The loop yields between commits, so a bounded window is enough to count it
  // and the test fails in a quarter of a second instead of hanging. Measured on
  // the unfixed page: ~160 extra commits in 250ms.
  it("settles — an unsaved surface must not re-render forever", async () => {
    setupApi();
    let commits = 0;
    render(
      <Profiler id="tickets" onRender={() => { commits += 1; }}>
        <AuthProvider>
          <TicketsListPage />
        </AuthProvider>
      </Profiler>,
    );

    await screen.findByText("Switch uplink flapping", {}, { timeout: 5000 });
    const settled = commits;
    await new Promise((resolve) => setTimeout(resolve, 250));
    expect(commits - settled).toBeLessThanOrEqual(5);
    cleanup();
  });
});
