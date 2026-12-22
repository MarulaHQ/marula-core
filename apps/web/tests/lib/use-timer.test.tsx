// The timer working set is shared across surfaces in one tab: a surface that
// starts a timer and refreshes must not leave a later mount seeded with the
// cold-load bootstrap snapshot.
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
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
      <button type="button" onClick={() => void auth.refreshBootstrap()}>
        Refresh bootstrap
      </button>
      <button type="button" onClick={() => void auth.logout()}>
        Sign out
      </button>
    </>
  );
}

function snapshot(over: Record<string, unknown> = {}) {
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
    ...over,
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
      expect(screen.getByTestId("status").textContent).toBe("authed");
    });
    await waitFor(() => {
      expect(screen.getByTestId("count").textContent).toBe("1");
    });
  });

  it("does not let a delayed older bootstrap snapshot overwrite a newer working-set refresh", async () => {
    let releaseBootstrap: ((value: { json: unknown; headers?: Record<string, string> }) => void) | undefined;
    let markBootstrapStarted: (() => void) | undefined;
    const bootstrapStarted = new Promise<void>((resolve) => {
      markBootstrapStarted = resolve;
    });
    let bootstrapCalls = 0;
    const mock = new MockApi();
    mock.on("GET", "/api/v1/me", () => ({ json: ME_FIXTURE }));
    mock.on("GET", "/api/v1/workspace/bootstrap", () => {
      bootstrapCalls += 1;
      if (bootstrapCalls === 2) {
        markBootstrapStarted?.();
        return new Promise((resolve) => {
          releaseBootstrap = resolve;
        });
      }
      return { json: snapshot(), headers: { etag: 'W/"bootstrap-1"' } };
    });
    mock.on("GET", "/api/v1/timers/working-set", () => ({ json: [] }));
    mock.install();

    render(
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

    // Start a bootstrap refresh that read a running timer, then refresh the
    // working set after a stop; the delayed bootstrap response arrives last.
    fireEvent.click(screen.getByRole("button", { name: "Refresh bootstrap" }));
    await bootstrapStarted;
    await new Promise((resolve) => setTimeout(resolve, 5));
    fireEvent.click(screen.getByRole("button", { name: "Refresh timers" }));
    await waitFor(() => {
      expect(mock.callsTo("GET", "/api/v1/timers/working-set")).toHaveLength(1);
    });
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 5));
    });
    expect(screen.getByTestId("count").textContent).toBe("0");

    await act(async () => {
      releaseBootstrap?.({
        json: snapshot({ version: 2, working_timer: [RUNNING] }),
        headers: { etag: 'W/"bootstrap-2"' },
      });
      await Promise.resolve();
      await Promise.resolve();
    });
    // The stale snapshot must not publish the stopped timer as running.
    expect(screen.getByTestId("count").textContent).toBe("0");
  });

  it("discards a delayed older working-set response after a newer refresh", async () => {
    let releaseOld: ((value: { json: unknown }) => void) | undefined;
    let markOldStarted: (() => void) | undefined;
    const oldStarted = new Promise<void>((resolve) => {
      markOldStarted = resolve;
    });
    let calls = 0;
    const mock = new MockApi();
    mock.on("GET", "/api/v1/me", () => ({ json: ME_FIXTURE }));
    mock.on("GET", "/api/v1/workspace/bootstrap", () => ({
      json: snapshot(),
      headers: { etag: 'W/"bootstrap-1"' },
    }));
    mock.on("GET", "/api/v1/timers/working-set", () => {
      calls += 1;
      if (calls === 1) {
        markOldStarted?.();
        return new Promise((resolve) => {
          releaseOld = resolve;
        });
      }
      return { json: [RUNNING] };
    });
    mock.install();

    render(
      <AuthProvider>
        <Probe />
      </AuthProvider>,
    );
    await waitFor(() => {
      expect(screen.getByTestId("status").textContent).toBe("authed");
    });
    fireEvent.click(screen.getByRole("button", { name: "Refresh timers" }));
    await oldStarted;
    fireEvent.click(screen.getByRole("button", { name: "Refresh timers" }));
    await waitFor(() => {
      expect(screen.getByTestId("count").textContent).toBe("1");
    });

    await act(async () => {
      releaseOld?.({ json: [] });
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(screen.getByTestId("count").textContent).toBe("1");
  });

  it("discards a pending working-set read that finishes after logout", async () => {
    let release: ((value: { json: unknown }) => void) | undefined;
    let markStarted: (() => void) | undefined;
    const started = new Promise<void>((resolve) => {
      markStarted = resolve;
    });
    const mock = new MockApi();
    mock.on("GET", "/api/v1/me", () => ({ json: ME_FIXTURE }));
    mock.on("GET", "/api/v1/workspace/bootstrap", () => ({
      json: snapshot(),
      headers: { etag: 'W/"bootstrap-1"' },
    }));
    mock.on("GET", "/api/v1/timers/working-set", () => {
      markStarted?.();
      return new Promise((resolve) => {
        release = resolve;
      });
    });
    mock.on("POST", "/api/v1/auth/logout", () => ({ status: 204, bodyless: true }));
    mock.install();

    render(
      <AuthProvider>
        <Probe />
      </AuthProvider>,
    );
    await waitFor(() => {
      expect(screen.getByTestId("status").textContent).toBe("authed");
    });
    fireEvent.click(screen.getByRole("button", { name: "Refresh timers" }));
    await started;
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Sign out" }));
      await Promise.resolve();
      await Promise.resolve();
    });
    await waitFor(() => {
      expect(screen.getByTestId("status").textContent).toBe("anonymous");
    });
    await waitFor(() => {
      expect(screen.getByTestId("count").textContent).toBe("0");
    });

    await act(async () => {
      release?.({ json: [RUNNING] });
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(screen.getByTestId("count").textContent).toBe("0");
  });

  it("does not let a delayed working-set response overwrite a newer bootstrap publication", async () => {
    let release: ((value: { json: unknown }) => void) | undefined;
    let markStarted: (() => void) | undefined;
    const started = new Promise<void>((resolve) => {
      markStarted = resolve;
    });
    let bootstrapCalls = 0;
    const mock = new MockApi();
    mock.on("GET", "/api/v1/me", () => ({ json: ME_FIXTURE }));
    mock.on("GET", "/api/v1/workspace/bootstrap", () => {
      bootstrapCalls += 1;
      if (bootstrapCalls === 1) {
        return {
          json: snapshot({ working_timer: [RUNNING] }),
          headers: { etag: 'W/"bootstrap-1"' },
        };
      }
      return {
        json: snapshot({ version: 2, working_timer: [] }),
        headers: { etag: 'W/"bootstrap-2"' },
      };
    });
    mock.on("GET", "/api/v1/timers/working-set", () => {
      markStarted?.();
      return new Promise((resolve) => {
        release = resolve;
      });
    });
    mock.install();

    render(
      <AuthProvider>
        <Probe />
      </AuthProvider>,
    );
    await waitFor(() => {
      expect(screen.getByTestId("status").textContent).toBe("authed");
    });
    await waitFor(() => {
      expect(screen.getByTestId("count").textContent).toBe("1");
    });

    // The working-set read captures a running timer, then the timer stops and
    // a newer bootstrap publication carries the stopped state.
    fireEvent.click(screen.getByRole("button", { name: "Refresh timers" }));
    await started;
    fireEvent.click(screen.getByRole("button", { name: "Refresh bootstrap" }));
    await waitFor(() => {
      expect(screen.getByTestId("count").textContent).toBe("0");
    });

    await act(async () => {
      release?.({ json: [RUNNING] });
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(screen.getByTestId("count").textContent).toBe("0");
  });
});
