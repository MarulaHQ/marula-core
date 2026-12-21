// Unit tests for the workspace bootstrap client.
//
// The snapshot is one conditional GET. The behaviour worth pinning is the
// revalidation contract: a second read of the same query sends
// `If-None-Match`, a `304` resolves to the held body, a different query or a
// forced refresh skips the conditional header, a local principal patch is
// what a later `304` returns, and clearing the cache drops the tag so the
// next request is unconditional again.
import { beforeEach, describe, expect, it } from "vitest";
import {
  cachedBootstrapEventsCursor,
  clearBootstrapCache,
  fetchWorkspaceBootstrap,
  patchCachedBootstrapPrincipal,
  patchCachedBootstrapSetting,
} from "../../lib/workspace-bootstrap";
import { api } from "../../lib/api";
import { ME_FIXTURE, MockApi } from "../helpers/mock-api";

function snapshot(version: number, over: Record<string, unknown> = {}) {
  return {
    version,
    principal: {
      ...ME_FIXTURE,
      user_id: ME_FIXTURE.user_id,
      org_id: ME_FIXTURE.org_id,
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
  clearBootstrapCache();
});

describe("fetchWorkspaceBootstrap", () => {
  it("stores the first answer's ETag and revalidates the same query with If-None-Match", async () => {
    const first = snapshot(1);
    let requests = 0;
    const mock = new MockApi();
    mock.on("GET", "/api/v1/workspace/bootstrap", ({ headers }) => {
      requests += 1;
      if (headers["if-none-match"] === 'W/"bootstrap-1"') {
        return { status: 304, bodyless: true, headers: { etag: 'W/"bootstrap-1"' } };
      }
      return { json: first, headers: { etag: 'W/"bootstrap-1"' } };
    });
    mock.install();

    const initial = await fetchWorkspaceBootstrap(api);
    expect(initial.status).toBe(200);
    expect(initial.data?.version).toBe(1);
    expect(mock.callsTo("GET", "/api/v1/workspace/bootstrap")[0]?.headers["if-none-match"]).toBeUndefined();

    const revalidated = await fetchWorkspaceBootstrap(api);
    expect(requests).toBe(2);
    expect(mock.callsTo("GET", "/api/v1/workspace/bootstrap")[1]?.headers["if-none-match"]).toBe(
      'W/"bootstrap-1"',
    );
    expect(revalidated.status).toBe(304);
    expect(revalidated.data).toEqual(first);
    expect(revalidated.error).toBeUndefined();
  });

  it("skips the conditional header for a different client directory query", async () => {
    const mock = new MockApi();
    mock.on("GET", "/api/v1/workspace/bootstrap", ({ query }) => {
      if (query.clients_offset === "200") {
        return {
          json: snapshot(1, {
            clients: { items: [], limit: 200, offset: 200, next_offset: null },
          }),
          headers: { etag: 'W/"bootstrap-page-2"' },
        };
      }
      return { json: snapshot(1), headers: { etag: 'W/"bootstrap-1"' } };
    });
    mock.install();

    await fetchWorkspaceBootstrap(api);
    const next = await fetchWorkspaceBootstrap(api, { clients_limit: 200, clients_offset: 200 });
    expect(next.status).toBe(200);
    expect(next.data?.clients.offset).toBe(200);
    const call = mock.callsTo("GET", "/api/v1/workspace/bootstrap")[1];
    expect(call?.query).toEqual({ clients_limit: "200", clients_offset: "200" });
    expect(call?.headers["if-none-match"]).toBeUndefined();
  });

  it("skips the conditional header when forced, and a fresh answer replaces the held body", async () => {
    const mock = new MockApi();
    let version = 1;
    mock.on("GET", "/api/v1/workspace/bootstrap", () => {
      const current = snapshot(version);
      return { json: current, headers: { etag: `W/"bootstrap-${version}"` } };
    });
    mock.install();

    await fetchWorkspaceBootstrap(api);
    version = 2;
    const forced = await fetchWorkspaceBootstrap(api, { force: true });
    expect(forced.status).toBe(200);
    expect(forced.data?.version).toBe(2);
    expect(mock.callsTo("GET", "/api/v1/workspace/bootstrap")[1]?.headers["if-none-match"]).toBeUndefined();

    // The replacement tag is the one the next conditional read presents.
    const revalidated = await fetchWorkspaceBootstrap(api);
    expect(mock.callsTo("GET", "/api/v1/workspace/bootstrap")[2]?.headers["if-none-match"]).toBe(
      'W/"bootstrap-2"',
    );
    expect(revalidated.data?.version).toBe(2);
  });

  it("serves a patched principal from the held body on a later 304", async () => {
    const mock = new MockApi();
    mock.on("GET", "/api/v1/workspace/bootstrap", ({ headers }) => {
      if (headers["if-none-match"] !== undefined) {
        return { status: 304, bodyless: true, headers: { etag: 'W/"bootstrap-1"' } };
      }
      return { json: snapshot(1), headers: { etag: 'W/"bootstrap-1"' } };
    });
    mock.install();

    await fetchWorkspaceBootstrap(api);
    patchCachedBootstrapPrincipal({ display_name: "Renamed User" });
    const revalidated = await fetchWorkspaceBootstrap(api);
    expect(revalidated.data?.principal.display_name).toBe("Renamed User");
  });

  it("clearing the cache makes the next request unconditional", async () => {
    const mock = new MockApi();
    mock.on("GET", "/api/v1/workspace/bootstrap", () => ({
      json: snapshot(1),
      headers: { etag: 'W/"bootstrap-1"' },
    }));
    mock.install();

    await fetchWorkspaceBootstrap(api);
    clearBootstrapCache();
    await fetchWorkspaceBootstrap(api);
    expect(mock.callsTo("GET", "/api/v1/workspace/bootstrap")[1]?.headers["if-none-match"]).toBeUndefined();
  });

  it("retries unconditionally once when a 304 arrives with no held body", async () => {
    let requests = 0;
    const mock = new MockApi();
    mock.on("GET", "/api/v1/workspace/bootstrap", () => {
      requests += 1;
      if (requests === 1) {
        return { status: 304, bodyless: true, headers: { etag: 'W/"bootstrap-1"' } };
      }
      return { json: snapshot(3), headers: { etag: 'W/"bootstrap-1"' } };
    });
    mock.install();

    const result = await fetchWorkspaceBootstrap(api);
    expect(requests).toBe(2);
    expect(result.status).toBe(200);
    expect(result.data?.version).toBe(3);
    expect(mock.callsTo("GET", "/api/v1/workspace/bootstrap")[1]?.headers["if-none-match"]).toBeUndefined();
  });

  it("drops an in-flight answer that completes after the session cache cleared", async () => {
    let release: ((value: { json: unknown; headers?: Record<string, string> }) => void) | undefined;
    let markStarted: (() => void) | undefined;
    const started = new Promise<void>((resolve) => {
      markStarted = resolve;
    });
    let calls = 0;
    const mock = new MockApi();
    mock.on("GET", "/api/v1/workspace/bootstrap", () => {
      calls += 1;
      if (calls === 1) {
        markStarted?.();
        return new Promise((resolve) => {
          release = resolve;
        });
      }
      return { json: snapshot(2), headers: { etag: 'W/"bootstrap-2"' } };
    });
    mock.install();

    const pending = fetchWorkspaceBootstrap(api);
    await started;
    clearBootstrapCache();
    release?.({ json: snapshot(1), headers: { etag: 'W/"bootstrap-1"' } });
    const result = await pending;
    expect(result.data?.version).toBe(1);

    // The cleared session must not have been refilled by the completion:
    // the next read is unconditional and returns the new answer.
    const next = await fetchWorkspaceBootstrap(api);
    expect(next.data?.version).toBe(2);
    expect(
      mock.callsTo("GET", "/api/v1/workspace/bootstrap")[1]?.headers["if-none-match"],
    ).toBeUndefined();
  });

  it("holds the events cursor beside the tag and drops it on clear", async () => {
    const cursor = "00000000-0000-7000-8000-000000000001";
    const mock = new MockApi();
    mock.on("GET", "/api/v1/workspace/bootstrap", ({ headers }) => {
      if (headers["if-none-match"] !== undefined) {
        return {
          status: 304,
          bodyless: true,
          headers: { etag: 'W/"bootstrap-1"', "x-events-cursor": cursor },
        };
      }
      return {
        json: snapshot(1),
        headers: { etag: 'W/"bootstrap-1"', "x-events-cursor": cursor },
      };
    });
    mock.install();

    await fetchWorkspaceBootstrap(api);
    expect(cachedBootstrapEventsCursor()).toBe(cursor);
    await fetchWorkspaceBootstrap(api);
    expect(cachedBootstrapEventsCursor()).toBe(cursor);
    clearBootstrapCache();
    expect(cachedBootstrapEventsCursor()).toBeNull();
  });

  it("serves a patched setting from the held body on a later 304", async () => {
    const mock = new MockApi();
    mock.on("GET", "/api/v1/workspace/bootstrap", ({ headers }) => {
      if (headers["if-none-match"] !== undefined) {
        return { status: 304, bodyless: true, headers: { etag: 'W/"bootstrap-1"' } };
      }
      return { json: snapshot(1), headers: { etag: 'W/"bootstrap-1"' } };
    });
    mock.install();

    await fetchWorkspaceBootstrap(api);
    patchCachedBootstrapSetting("user", "tours.disabled", true);
    const revalidated = await fetchWorkspaceBootstrap(api);
    const rows = revalidated.data?.user_settings as { key: string; value: unknown }[];
    expect(rows.find((row) => row.key === "tours.disabled")?.value).toBe(true);
  });

  it("rejects an older same-session refresh that finishes after a newer one", async () => {
    let releaseOld: ((value: { json: unknown; headers?: Record<string, string> }) => void) | undefined;
    let releaseNew: ((value: { json: unknown; headers?: Record<string, string> }) => void) | undefined;
    let markOld: (() => void) | undefined;
    let markNew: (() => void) | undefined;
    const oldStarted = new Promise<void>((resolve) => {
      markOld = resolve;
    });
    const newStarted = new Promise<void>((resolve) => {
      markNew = resolve;
    });
    let calls = 0;
    const mock = new MockApi();
    mock.on("GET", "/api/v1/workspace/bootstrap", () => {
      calls += 1;
      if (calls === 1) {
        markOld?.();
        return new Promise((resolve) => {
          releaseOld = resolve;
        });
      }
      if (calls === 2) {
        markNew?.();
        return new Promise((resolve) => {
          releaseNew = resolve;
        });
      }
      return { json: snapshot(2), headers: { etag: 'W/"bootstrap-2"' } };
    });
    mock.install();

    const oldRead = fetchWorkspaceBootstrap(api);
    await oldStarted;
    const newRead = fetchWorkspaceBootstrap(api);
    await newStarted;
    releaseNew?.({ json: snapshot(2), headers: { etag: 'W/"bootstrap-2"' } });
    const newer = await newRead;
    expect(newer.data?.version).toBe(2);
    expect(newer.superseded).toBe(false);

    releaseOld?.({ json: snapshot(1), headers: { etag: 'W/"bootstrap-1"' } });
    const older = await oldRead;
    expect(older.superseded).toBe(true);
    expect(older.data).toBeUndefined();

    // The held cache is the newer answer, not the superseded completion.
    const revalidated = await fetchWorkspaceBootstrap(api);
    expect(revalidated.data?.version).toBe(2);
    expect(
      mock.callsTo("GET", "/api/v1/workspace/bootstrap")[2]?.headers["if-none-match"],
    ).toBe('W/"bootstrap-2"');
  });

  it("does not cache an error answer", async () => {
    const mock = new MockApi();
    mock.on("GET", "/api/v1/workspace/bootstrap", () => ({
      status: 500,
      json: { error: { message: "boom" } },
    }));
    mock.install();

    const failed = await fetchWorkspaceBootstrap(api);
    expect(failed.status).toBe(500);
    expect(failed.data).toBeUndefined();
    expect(failed.error).toBeDefined();

    const retry = await fetchWorkspaceBootstrap(api);
    expect(mock.callsTo("GET", "/api/v1/workspace/bootstrap")[1]?.headers["if-none-match"]).toBeUndefined();
    expect(retry.status).toBe(500);
  });

  it("invalidates an in-flight refresh when a successful settings patch lands first", async () => {
    let release: ((value: { json: unknown; headers?: Record<string, string> }) => void) | undefined;
    let markStarted: (() => void) | undefined;
    const started = new Promise<void>((resolve) => {
      markStarted = resolve;
    });
    let calls = 0;
    const mock = new MockApi();
    mock.on("GET", "/api/v1/workspace/bootstrap", ({ headers }) => {
      calls += 1;
      if (calls === 2) {
        markStarted?.();
        return new Promise((resolve) => {
          release = resolve;
        });
      }
      if (headers["if-none-match"] === 'W/"bootstrap-1"') {
        return { status: 304, bodyless: true, headers: { etag: 'W/"bootstrap-1"' } };
      }
      return { json: snapshot(1), headers: { etag: 'W/"bootstrap-1"' } };
    });
    mock.install();

    await fetchWorkspaceBootstrap(api);
    const pending = fetchWorkspaceBootstrap(api);
    await started;
    patchCachedBootstrapSetting("user", "density", "compact");
    release?.({
      json: snapshot(1, { user_settings: [{ key: "density", value: "comfortable" }] }),
      headers: { etag: 'W/"bootstrap-1"' },
    });
    const stale = await pending;
    expect(stale.superseded).toBe(true);
    expect(stale.data).toBeUndefined();

    // The cache kept the patch rather than the pre-write response.
    const revalidated = await fetchWorkspaceBootstrap(api);
    const rows = revalidated.data?.user_settings as { key: string; value: unknown }[];
    expect(rows.find((row) => row.key === "density")?.value).toBe("compact");
  });

  it("invalidates a pending read from a settings patch when the cache is empty", async () => {
    let release: ((value: { json: unknown; headers?: Record<string, string> }) => void) | undefined;
    let markStarted: (() => void) | undefined;
    const started = new Promise<void>((resolve) => {
      markStarted = resolve;
    });
    let calls = 0;
    const mock = new MockApi();
    mock.on("GET", "/api/v1/workspace/bootstrap", () => {
      calls += 1;
      if (calls === 1) {
        markStarted?.();
        return new Promise((resolve) => {
          release = resolve;
        });
      }
      return { json: snapshot(2), headers: { etag: 'W/"bootstrap-2"' } };
    });
    mock.install();

    const pending = fetchWorkspaceBootstrap(api);
    await started;
    patchCachedBootstrapSetting("user", "density", "compact");
    release?.({
      json: snapshot(1, { user_settings: [{ key: "density", value: "comfortable" }] }),
      headers: { etag: 'W/"bootstrap-1"' },
    });
    const stale = await pending;
    expect(stale.superseded).toBe(true);
    expect(stale.data).toBeUndefined();

    // The stale completion did not populate the cache: the next read is
    // unconditional and returns the fresh answer.
    const next = await fetchWorkspaceBootstrap(api);
    expect(next.data?.version).toBe(2);
    expect(
      mock.callsTo("GET", "/api/v1/workspace/bootstrap")[1]?.headers["if-none-match"],
    ).toBeUndefined();
  });

  it("invalidates a pending read from a principal patch when the cache is empty", async () => {
    let release: ((value: { json: unknown; headers?: Record<string, string> }) => void) | undefined;
    let markStarted: (() => void) | undefined;
    const started = new Promise<void>((resolve) => {
      markStarted = resolve;
    });
    let calls = 0;
    const mock = new MockApi();
    mock.on("GET", "/api/v1/workspace/bootstrap", () => {
      calls += 1;
      if (calls === 1) {
        markStarted?.();
        return new Promise((resolve) => {
          release = resolve;
        });
      }
      return { json: snapshot(2), headers: { etag: 'W/"bootstrap-2"' } };
    });
    mock.install();

    const pending = fetchWorkspaceBootstrap(api);
    await started;
    patchCachedBootstrapPrincipal({ display_name: "Renamed User" });
    release?.({ json: snapshot(1), headers: { etag: 'W/"bootstrap-1"' } });
    const stale = await pending;
    expect(stale.superseded).toBe(true);
    expect(stale.data).toBeUndefined();

    const next = await fetchWorkspaceBootstrap(api);
    expect(next.data?.version).toBe(2);
  });
});
