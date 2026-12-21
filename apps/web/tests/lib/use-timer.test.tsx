// The timer working set is shared across surfaces in one tab: a surface that
// starts a timer and refreshes must not leave a later mount seeded with the
// cold-load bootstrap snapshot.
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { AuthProvider, useAuth } from "../../lib/api";
import {
  __resetTimerCacheForTests,
  useTimer,
  type TimerSession,
} from "../../lib/use-timer";
import { clearBootstrapCache } from "../../lib/workspace-bootstrap";
import { ME_FIXTURE, MockApi, seedAuthTokens } from "../helpers/mock-api";

vi.mock("next/navigation", () => ({
  useRouter: () => ({ replace: vi.fn(), push: vi.fn() }),
  usePathname: () => "/",
}));

const RUNNING: TimerSession = {
  id: "00000000-0000-4000-8000-0000000000aa",
  org_id: ME_FIXTURE.org_id,
  user_id: ME_FIXTURE.user_id,
  ticket_id: "00000000-0000-4000-8000-0000000000bb",
  started_at: "2026-10-20T09:00:00Z",
  stopped_at: null,
  segments: [
    {
      started_at: "2026-10-20T09:00:00Z",
      ended_at: null,
      reason: null,
      end_kind: null,
    },
  ],
} as unknown as TimerSession;

function Probe() {
  const auth = useAuth();
  const { sessions, refresh } = useTimer();
  return (
    <>
      <span data-testid="status">{auth.status}</span>
      <span data-testid="count">{sessions?.length ?? -1}</span>
      <button type="button" onClick={() => void refresh()}>
        Refresh timers
      </button>
    </>
  );
}

function snapshot() {
  return {
    version: 1,
    principal: {
      ...ME_FIXTURE,
      subject: "user",
      mcp_capabilities: [],
      roles: ["owner"],
    },
    org: {
      id: ME_FIXTURE.org_id,
      name: "Marula",
      slug: "marula",
      ticket_prefix: "MAR",
      base_currency: "USD",
      default_cost_rate_minor: null,
    },
    org_settings: [],
    user_settings: [],
    brand: { name: "Marula", logo_url: null },
    boards: [],
    board_groups: [],
    staff: { items: [], truncated: false },
    clients: { items: [], limit: 200, offset: 0, next_offset: null },
    counters: { open_tickets: 0, unread_notifications: 0 },
    working_timer: [],
  };
}

beforeEach(() => {
  window.localStorage.clear();
  seedAuthTokens();
  __resetTimerCacheForTests();
  clearBootstrapCache();
});

afterEach(() => {
  cleanup();
  __resetTimerCacheForTests();
  clearBootstrapCache();
});

describe("useTimer shared working set", () => {
  it("keeps a later mount from seeding the stale bootstrap timer", async () => {
    const mock = new MockApi();
    mock.on("GET", "/api/v1/me", () => ({ json: ME_FIXTURE }));
    mock.on("GET", "/api/v1/workspace/bootstrap", () => ({
      json: snapshot(),
      headers: { etag: 'W/"bootstrap-1"' },
    }));
    mock.on("GET", "/api/v1/timers/working-set", () => ({ json: [RUNNING] }));
    mock.install();

    const first = render(
      <AuthProvider>
        <Probe />
      </AuthProvider>,
    );
    await waitFor(() => {
      expect(screen.getByTestId("status").textContent).toBe("authed");
    });
    await waitFor(() => {
      expect(screen.getByTestId("count").textContent).toBe("0");
    });
    fireEvent.click(screen.getByRole("button", { name: "Refresh timers" }));
    await waitFor(() => {
      expect(screen.getByTestId("count").textContent).toBe("1");
    });
    first.unmount();

    render(
      <AuthProvider>
        <Probe />
      </AuthProvider>,
    );
    await waitFor(() => {
      expect(screen.getByTestId("count").textContent).toBe("1");
    });
  });
});
