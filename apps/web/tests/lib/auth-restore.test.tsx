// Auth restore against a reply with no body (lib/api.tsx).
//
// Purpose: openapi-fetch reports neither data nor error for an empty reply
// (content-length: 0). A 401/403 in that shape is still a sign-out and must
// clear the tokens and the session-user binding; a 2xx in that shape is a
// contract violation and must not sign the user out or drop the outbox.
import { beforeEach, describe, expect, it, vi } from "vitest";
import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";

import {
  AuthProvider,
  clearTokens,
  loadTokens,
  refreshAccessTokens,
  sessionUserId,
  useAuth,
} from "../../lib/api";
import { getTags } from "../../lib/directory-cache";
import { peekCachedQuery } from "../../lib/query-cache";
import { ME_FIXTURE, MockApi, seedAuthTokens } from "../helpers/mock-api";
import { currentFetchRouter, setFetchRouter } from "../helpers/fetch-router";

vi.mock("next/navigation", () => ({
  useRouter: () => ({ replace: vi.fn(), push: vi.fn() }),
  usePathname: () => "/",
}));

function StatusProbe() {
  const auth = useAuth();
  return (
    <>
      <span data-testid="status">{auth.status}</span>
      <button type="button" onClick={() => void auth.logout()}>
        Sign out
      </button>
    </>
  );
}

beforeEach(() => {
  window.localStorage.clear();
  seedAuthTokens();
});

describe("AuthProvider restore with an empty reply", () => {
  it("settles anonymous and clears the session on a body-less 401", async () => {
    const mock = new MockApi();
    mock.on("GET", "/api/v1/workspace/bootstrap", () => ({ status: 401, bodyless: true }));
    mock.install();

    render(
      <AuthProvider>
        <StatusProbe />
      </AuthProvider>,
    );

    await waitFor(() => {
      expect(screen.getByTestId("status")).toHaveTextContent("anonymous");
    });
    expect(loadTokens()).toBeNull();
    expect(sessionUserId()).toBeNull();
    expect(mock.callsTo("GET", "/api/v1/workspace/bootstrap")).toHaveLength(1);
  });

  it("keeps the session on a body-less 2xx and restores identity from /me", async () => {
    const mock = new MockApi();
    mock.on("GET", "/api/v1/workspace/bootstrap", () => ({ status: 200, bodyless: true }));
    mock.on("GET", "/api/v1/me", () => ({ json: ME_FIXTURE }));
    mock.install();

    render(
      <AuthProvider>
        <StatusProbe />
      </AuthProvider>,
    );

    await waitFor(() => {
      expect(screen.getByTestId("status")).toHaveTextContent("authed");
    });
    expect(loadTokens()).not.toBeNull();
    expect(mock.callsTo("GET", "/api/v1/workspace/bootstrap")).toHaveLength(1);
    expect(mock.callsTo("GET", "/api/v1/me")).toHaveLength(1);
  });

  it("recovers identity from /me when the bootstrap shell read fails without rejecting the token", async () => {
    const mock = new MockApi();
    mock.on("GET", "/api/v1/workspace/bootstrap", () => ({
      status: 500,
      json: { error: { message: "shell unavailable" } },
    }));
    mock.on("GET", "/api/v1/me", () => ({ json: ME_FIXTURE }));
    mock.install();

    render(
      <AuthProvider>
        <StatusProbe />
      </AuthProvider>,
    );

    await waitFor(() => {
      expect(screen.getByTestId("status")).toHaveTextContent("authed");
    });
    expect(loadTokens()).not.toBeNull();
    expect(mock.callsTo("GET", "/api/v1/me")).toHaveLength(1);
  });

  it("keeps tokens on a transport failure and retries until bootstrap succeeds", async () => {
    const mock = new MockApi();
    mock.on("GET", "/api/v1/workspace/bootstrap", () => ({
      json: {
        version: 1,
        principal: { ...ME_FIXTURE, subject: "user", mcp_capabilities: [], roles: ["owner"] },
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
      },
      headers: { etag: 'W/"bootstrap-1"' },
    }));
    mock.install();
    const base = currentFetchRouter();
    expect(base).not.toBeNull();
    let offline = true;
    let attempts = 0;
    setFetchRouter(async (input, init) => {
      const url = new URL(typeof input === "string" ? input : input instanceof URL ? input : input.url);
      if (url.pathname === "/api/v1/workspace/bootstrap") attempts += 1;
      if (offline && url.pathname === "/api/v1/workspace/bootstrap") {
        throw new TypeError("network down");
      }
      return base!(input, init);
    });

    render(
      <AuthProvider>
        <StatusProbe />
      </AuthProvider>,
    );

    await waitFor(() => {
      expect(attempts).toBeGreaterThanOrEqual(1);
    });
    // The transport error must not clear the session or flip radio silence
    // into anonymous; the retry timer restores it once the API answers.
    expect(loadTokens()).not.toBeNull();
    expect(screen.getByTestId("status")).not.toHaveTextContent("anonymous");
    offline = false;
    await waitFor(
      () => {
        expect(screen.getByTestId("status")).toHaveTextContent("authed");
      },
      { timeout: 4000 },
    );
    expect(attempts).toBeGreaterThanOrEqual(2);
    setFetchRouter(null);
  });

  it("keeps the session anonymous when it expires while the fallback /me request is pending", async () => {
    let release: ((value: { json: unknown }) => void) | undefined;
    let markStarted: (() => void) | undefined;
    const started = new Promise<void>((resolve) => {
      markStarted = resolve;
    });
    const mock = new MockApi();
    mock.on("GET", "/api/v1/workspace/bootstrap", () => ({
      status: 500,
      json: { error: { message: "shell unavailable" } },
    }));
    mock.on("GET", "/api/v1/me", () => {
      markStarted?.();
      return new Promise((resolve) => {
        release = resolve;
      });
    });
    mock.on("POST", "/api/v1/auth/logout", () => ({ status: 204, bodyless: true }));
    mock.install();

    render(
      <AuthProvider>
        <StatusProbe />
      </AuthProvider>,
    );
    await started;
    fireEvent.click(screen.getByRole("button", { name: "Sign out" }));
    await waitFor(() => {
      expect(screen.getByTestId("status")).toHaveTextContent("anonymous");
    });
    release?.({ json: ME_FIXTURE });
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
    });

    // The delayed /me answer belongs to the expired session and must not
    // restore it.
    expect(screen.getByTestId("status")).toHaveTextContent("anonymous");
    expect(loadTokens()).toBeNull();
    expect(sessionUserId()).toBeNull();
  });

  it("does not restore tokens from a refresh that lands after sign-out", async () => {
    let release: ((value: { json: unknown }) => void) | undefined;
    let markStarted: (() => void) | undefined;
    const started = new Promise<void>((resolve) => {
      markStarted = resolve;
    });
    const mock = new MockApi();
    mock.on("POST", "/api/v1/auth/refresh", () => {
      markStarted?.();
      return new Promise((resolve) => {
        release = resolve;
      });
    });
    mock.install();

    const pending = refreshAccessTokens();
    await started;
    clearTokens();
    release?.({
      json: {
        access_token: "late-access",
        refresh_token: "late-refresh",
        session_id: "late-session",
        expires_in: 900,
      },
    });
    await expect(pending).rejects.toThrow("session ended before refresh completed");
    expect(loadTokens()).toBeNull();
  });

  it("clears cached directory entries on sign-out", async () => {
    const mock = new MockApi();
    mock.on("GET", "/api/v1/workspace/bootstrap", () => ({ status: 200, bodyless: true }));
    mock.on("GET", "/api/v1/me", () => ({ json: ME_FIXTURE }));
    mock.on("GET", "/api/v1/tags", () => ({ json: [] }));
    mock.on("POST", "/api/v1/auth/logout", () => ({ status: 204, bodyless: true }));
    mock.install();

    render(
      <AuthProvider>
        <StatusProbe />
      </AuthProvider>,
    );
    await waitFor(() => {
      expect(screen.getByTestId("status")).toHaveTextContent("authed");
    });
    await getTags();
    expect(peekCachedQuery("/api/v1/tags")).toBeDefined();

    fireEvent.click(screen.getByRole("button", { name: "Sign out" }));
    await waitFor(() => {
      expect(screen.getByTestId("status")).toHaveTextContent("anonymous");
    });
    expect(peekCachedQuery("/api/v1/tags")).toBeUndefined();
  });
});
