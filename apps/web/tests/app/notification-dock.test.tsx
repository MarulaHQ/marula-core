// The notification dock loads its inbox lazily on first open: while that
// read is in flight it must show loading, and only a successful empty page
// may read as "all caught up".
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { AuthProvider } from "../../lib/api";
import { NotificationDock } from "../../components/notification-dock";
import { __resetInstantRuntimeForTests } from "../../lib/instant/runtime";
import { ME_FIXTURE, MockApi, seedAuthTokens } from "../helpers/mock-api";

vi.mock("next/navigation", () => ({
  useRouter: () => ({ replace: vi.fn(), push: vi.fn() }),
  usePathname: () => "/",
}));

beforeEach(() => {
  window.localStorage.clear();
  seedAuthTokens();
  __resetInstantRuntimeForTests();
});

afterEach(() => {
  cleanup();
});

describe("NotificationDock lazy inbox", () => {
  it("shows loading during the first inbox read and the empty state only after it succeeds", async () => {
    let release: ((value: { json: unknown }) => void) | undefined;
    let markStarted: (() => void) | undefined;
    const started = new Promise<void>((resolve) => {
      markStarted = resolve;
    });
    const mock = new MockApi();
    mock.on("GET", "/api/v1/me", () => ({ json: ME_FIXTURE }));
    mock.on("GET", "/api/v1/notifications/unread-count", () => ({ json: { count: 1 } }));
    mock.on("GET", "/api/v1/notifications", () => {
      markStarted?.();
      return new Promise((resolve) => {
        release = resolve;
      });
    });
    mock.install();

    render(
      <AuthProvider>
        <NotificationDock />
      </AuthProvider>,
    );

    const bell = await screen.findByRole("button", { name: /Notifications/ });
    fireEvent.click(bell);
    await started;
    expect(await screen.findByText("Loading notifications…")).toBeInTheDocument();
    expect(screen.queryByText("You're all caught up.")).toBeNull();

    await act(async () => {
      release?.({ json: { items: [], next_cursor: null } });
    });
    await waitFor(() => {
      expect(screen.getByText("You're all caught up.")).toBeInTheDocument();
    });
  });

  it("shows the failed read and recovers when Retry succeeds", async () => {
    let calls = 0;
    const mock = new MockApi();
    mock.on("GET", "/api/v1/me", () => ({ json: ME_FIXTURE }));
    mock.on("GET", "/api/v1/notifications/unread-count", () => ({ json: { count: 0 } }));
    mock.on("GET", "/api/v1/notifications", () => {
      calls += 1;
      if (calls === 1) {
        return { status: 500, json: { error: { message: "inbox unavailable" } } };
      }
      return { json: { items: [], next_cursor: null } };
    });
    mock.install();

    render(
      <AuthProvider>
        <NotificationDock />
      </AuthProvider>,
    );

    const bell = await screen.findByRole("button", { name: /Notifications/ });
    fireEvent.click(bell);
    expect(await screen.findByText("Couldn't load notifications.")).toBeInTheDocument();
    const retry = screen.getByRole("button", { name: "Retry" });
    fireEvent.click(retry);
    await waitFor(() => {
      expect(screen.getByText("You're all caught up.")).toBeInTheDocument();
    });
    expect(calls).toBe(2);
  });
});
