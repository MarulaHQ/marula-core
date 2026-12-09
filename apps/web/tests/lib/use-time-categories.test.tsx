// useTimeCategories hydration race (issue 261).
//
// Purpose: a capture surface that mounts before AuthProvider's cookie-driven
// restore has landed a token must still populate its picker — the hook gates on
// the auth-ready promise and retries a 401 exactly once. A 403 is a permission
// answer and is surfaced without a retry; the plain 200 path is unchanged.
//
// Non-purpose: the provider's restore mechanics (tests/lib/api-auth-ready.test.tsx)
// and the capture surfaces themselves (tests/app/today-page.test.tsx).
import { act, renderHook, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { AuthProvider, clearTokens } from "../../lib/api";
import { useTimeCategories } from "../../lib/use-time-categories";
import { ME_FIXTURE, MockApi, seedAuthTokens } from "../helpers/mock-api";

const CAPTURE_DEFAULTS = "/api/v1/time-categories/capture-defaults";
const REFRESH = "/api/v1/auth/refresh";

const CATEGORY = {
  id: "00000000-0000-4000-8000-0000000000e3",
  org_id: ME_FIXTURE.org_id,
  slug: "remote-support",
  label: "Remote support",
  description: null,
  default_billable: true,
  requires_unbillable_reason: false,
  rate_card_affinity: false,
  position: 0,
  retired: false,
  created_at: "2026-12-01T00:00:00Z",
  updated_at: "2026-12-01T00:00:00Z",
};

const PAYLOAD = {
  categories: [CATEGORY],
  work_type_map: [
    {
      legacy_value: "Remote Support",
      category_slug: "remote-support",
      source: "backfill",
      created_at: "2026-12-01T00:00:00Z",
    },
  ],
};

const EXPECTED_PICK = {
  slug: "remote-support",
  label: "Remote support",
  description: null,
  defaultBillable: true,
  requiresUnbillableReason: false,
};

const renamed = (slug: string, label: string) => ({
  ...CATEGORY,
  id: `00000000-0000-4000-8000-0000000000${slug === "old" ? "e4" : "e5"}`,
  slug,
  label,
});

let warn: ReturnType<typeof vi.spyOn>;

beforeEach(() => {
  // Seeded tokens skip the authReady gate in most cases: those tests are about
  // the request path after readiness, not about waiting for the provider.
  seedAuthTokens();
  warn = vi.spyOn(console, "warn").mockImplementation(() => {});
});

afterEach(() => {
  warn.mockRestore();
});

describe("useTimeCategories", () => {
  it("holds the first request until auth restore settles when no token is held", async () => {
    clearTokens();
    let releaseRefresh!: () => void;
    const refreshGate = new Promise<void>((resolve) => {
      releaseRefresh = resolve;
    });
    const mock = new MockApi();
    mock.on("POST", REFRESH, async () => {
      await refreshGate;
      return {
        json: {
          access_token: "test-access",
          refresh_token: "test-refresh",
          session_id: "sess",
          expires_in: 900,
        },
      };
    });
    mock.on("GET", "/api/v1/me", () => ({ json: ME_FIXTURE }));
    mock.on("GET", CAPTURE_DEFAULTS, () => ({ json: PAYLOAD }));
    mock.install();

    const { result } = renderHook(() => useTimeCategories(), {
      wrapper: ({ children }) => <AuthProvider>{children}</AuthProvider>,
    });

    // The restore is still rotating its cookie session, so the hook must not
    // have sent a bearer-less read yet.
    await waitFor(() => expect(mock.callsTo("POST", REFRESH)).toHaveLength(1));
    expect(mock.callsTo("GET", CAPTURE_DEFAULTS)).toHaveLength(0);

    releaseRefresh();

    await waitFor(() => expect(result.current.categories).not.toBeNull());
    expect(result.current.categories).toEqual([EXPECTED_PICK]);
    expect(mock.callsTo("GET", CAPTURE_DEFAULTS)).toHaveLength(1);
    expect(warn).not.toHaveBeenCalled();
  });

  it("retries once after a 401 and populates the categories", async () => {
    let calls = 0;
    const mock = new MockApi();
    mock.on("GET", CAPTURE_DEFAULTS, () => {
      calls += 1;
      return calls === 1
        ? { status: 401, json: { error: { message: "unauthorized" } } }
        : { json: PAYLOAD };
    });
    mock.install();

    const { result } = renderHook(() => useTimeCategories());

    await waitFor(() => expect(result.current.categories).not.toBeNull());
    expect(result.current.categories).toEqual([EXPECTED_PICK]);
    expect(result.current.map).toEqual({ "remote support": "remote-support" });
    expect(result.current.error).toBeNull();
    expect(mock.callsTo("GET", CAPTURE_DEFAULTS)).toHaveLength(2);
    // The transient 401 is not a user-visible failure.
    expect(warn).not.toHaveBeenCalled();
  });

  it("surfaces a 403 without retrying and warns once with the status", async () => {
    const mock = new MockApi();
    mock.on("GET", CAPTURE_DEFAULTS, () => ({
      status: 403,
      json: { error: { message: "forbidden" } },
    }));
    mock.install();

    const { result } = renderHook(() => useTimeCategories());

    await waitFor(() =>
      expect(result.current.error).toBe("couldn't load time categories"),
    );
    expect(mock.callsTo("GET", CAPTURE_DEFAULTS)).toHaveLength(1);
    expect(result.current.categories).toBeNull();
    expect(warn).toHaveBeenCalledTimes(1);
    const line = String(warn.mock.calls[0]?.[0] ?? "");
    expect(line).toContain(CAPTURE_DEFAULTS);
    expect(line).toContain("403");
  });

  it("surfaces a second 401 after exactly one retry", async () => {
    const mock = new MockApi();
    mock.on("GET", CAPTURE_DEFAULTS, () => ({
      status: 401,
      json: { error: { message: "unauthorized" } },
    }));
    mock.install();

    const { result } = renderHook(() => useTimeCategories());

    await waitFor(() =>
      expect(result.current.error).toBe("couldn't load time categories"),
    );
    expect(mock.callsTo("GET", CAPTURE_DEFAULTS)).toHaveLength(2);
    expect(result.current.categories).toBeNull();
    expect(warn).toHaveBeenCalledTimes(1);
    expect(String(warn.mock.calls[0]?.[0] ?? "")).toContain("401");
  });

  it("loads on the first 200 with no warning and no retry", async () => {
    const mock = new MockApi();
    mock.on("GET", CAPTURE_DEFAULTS, () => ({ json: PAYLOAD }));
    mock.install();

    const { result } = renderHook(() => useTimeCategories());

    await waitFor(() => expect(result.current.categories).not.toBeNull());
    expect(result.current.categories).toEqual([EXPECTED_PICK]);
    expect(result.current.error).toBeNull();
    expect(mock.callsTo("GET", CAPTURE_DEFAULTS)).toHaveLength(1);
    expect(warn).not.toHaveBeenCalled();
  });

  it("treats an empty taxonomy as loaded, not as a failure", async () => {
    const mock = new MockApi();
    mock.on("GET", CAPTURE_DEFAULTS, () => ({
      json: { categories: [], work_type_map: [] },
    }));
    mock.install();

    const { result } = renderHook(() => useTimeCategories());

    await waitFor(() => expect(result.current.categories).not.toBeNull());
    expect(result.current.categories).toEqual([]);
    expect(result.current.map).toEqual({});
    expect(result.current.error).toBeNull();
    expect(warn).not.toHaveBeenCalled();
  });

  it("keeps the newest refresh when an older one completes last", async () => {
    let calls = 0;
    let releaseSlow!: () => void;
    let slowFinished = false;
    const slowGate = new Promise<void>((resolve) => {
      releaseSlow = resolve;
    });
    const mock = new MockApi();
    mock.on("GET", CAPTURE_DEFAULTS, async () => {
      calls += 1;
      if (calls === 1) return { json: PAYLOAD };
      if (calls === 2) {
        await slowGate;
        slowFinished = true;
        return { json: { categories: [renamed("old", "Old taxonomy")], work_type_map: [] } };
      }
      return { json: { categories: [renamed("new", "New taxonomy")], work_type_map: [] } };
    });
    mock.install();

    const { result } = renderHook(() => useTimeCategories());
    await waitFor(() => expect(result.current.categories).toEqual([EXPECTED_PICK]));

    act(() => {
      void result.current.refresh();
    });
    await waitFor(() => expect(mock.callsTo("GET", CAPTURE_DEFAULTS)).toHaveLength(2));

    act(() => {
      void result.current.refresh();
    });
    await waitFor(() => expect(result.current.categories?.[0]?.slug).toBe("new"));

    releaseSlow();
    await waitFor(() => expect(slowFinished).toBe(true));
    await act(async () => {
      await Promise.resolve();
    });
    expect(result.current.categories?.[0]?.slug).toBe("new");
  });
});
