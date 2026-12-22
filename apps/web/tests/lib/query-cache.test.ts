// The shared directory query cache: one request per key, event-driven
// invalidation across the instant stream, a TTL backstop, and the hook's
// loading/error contract.
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, renderHook, waitFor } from "@testing-library/react";
import { ME_FIXTURE, MockApi, seedAuthTokens } from "../helpers/mock-api";
import {
  getBoardsNav,
  getClients,
  getOrgUsers,
  getStockItems,
  getTags,
  useClients,
} from "../../lib/directory-cache";
import {
  DEFAULT_QUERY_TTL_MS,
  clearQueryCache,
  peekCachedQuery,
} from "../../lib/query-cache";
import {
  __resetInstantRuntimeForTests,
  instantRuntime,
} from "../../lib/instant/runtime";

const CLIENT = { id: "00000000-0000-4000-8000-00000000c001", name: "Acme Corp" };
const BOARD = {
  id: "00000000-0000-4000-8000-00000000b001",
  name: "Service desk",
  favorite: false,
  is_default: true,
  group_id: null,
};
const USER = {
  id: ME_FIXTURE.user_id,
  display_name: "Owner",
  email: "owner@marula.test",
};

function frame(type: string, entity: string): string {
  return JSON.stringify({
    type,
    org_id: ME_FIXTURE.org_id,
    entity,
    entity_id: "00000000-0000-4000-8000-00000000d001",
    seq: 1,
    at: "2026-12-22T12:00:00Z",
  });
}

beforeEach(() => {
  clearQueryCache();
  seedAuthTokens();
});

afterEach(() => {
  clearQueryCache();
  __resetInstantRuntimeForTests();
  vi.useRealTimers();
});

describe("directory query cache", () => {
  it("dedupes two concurrent reads of the same key into one request", async () => {
    const mock = new MockApi();
    let calls = 0;
    const gateRef: { release?: () => void } = {};
    const gate = new Promise<void>((resolve) => {
      gateRef.release = resolve;
    });
    mock.on("GET", "/api/v1/clients", async () => {
      calls += 1;
      await gate;
      return { json: [CLIENT] };
    });
    mock.install();

    const first = getClients();
    const second = getClients();
    await waitFor(() => expect(calls).toBe(1));
    gateRef.release?.();
    const [a, b] = await Promise.all([first, second]);
    expect(mock.callsTo("GET", "/api/v1/clients")).toHaveLength(1);
    expect(a.data).toEqual([CLIENT]);
    expect(b.data).toEqual([CLIENT]);
  });

  it("serves a repeat navigation from cache with zero requests", async () => {
    const mock = new MockApi();
    mock.on("GET", "/api/v1/org/users", () => ({ json: { users: [USER], total: 1 } }));
    mock.on("GET", "/api/v1/clients", () => ({ json: [CLIENT] }));
    mock.on("GET", "/api/v1/boards/nav", () => ({ json: [BOARD] }));
    mock.on("GET", "/api/v1/tags", () => ({ json: [] }));
    mock.on("GET", "/api/v1/stock-items", () => ({ json: [] }));
    mock.install();

    await getOrgUsers({ limit: 200 });
    await getClients();
    await getBoardsNav();
    await getTags();
    await getStockItems({ limit: 500 });

    // Ledger → workbench → ledger again: every directory is already held.
    const [users, clients, nav, tags, stock] = await Promise.all([
      getOrgUsers({ limit: 200 }),
      getClients(),
      getBoardsNav(),
      getTags(),
      getStockItems({ limit: 500 }),
    ]);
    expect(users.data?.users[0]?.id).toBe(USER.id);
    expect(clients.data?.[0]?.id).toBe(CLIENT.id);
    expect(nav.data?.[0]?.id).toBe(BOARD.id);
    expect(tags.data).toEqual([]);
    expect(stock.data).toEqual([]);
    expect(mock.callsTo("GET", "/api/v1/org/users")).toHaveLength(1);
    expect(mock.callsTo("GET", "/api/v1/clients")).toHaveLength(1);
    expect(mock.callsTo("GET", "/api/v1/boards/nav")).toHaveLength(1);
    expect(mock.callsTo("GET", "/api/v1/tags")).toHaveLength(1);
    expect(mock.callsTo("GET", "/api/v1/stock-items")).toHaveLength(1);
  });

  it("does not cache a failed read and surfaces the error", async () => {
    const mock = new MockApi();
    let calls = 0;
    mock.on("GET", "/api/v1/clients", () => {
      calls += 1;
      if (calls === 1) {
        return { status: 500, json: { error: { message: "directory unavailable" } } };
      }
      return { json: [CLIENT] };
    });
    mock.install();

    const failed = await getClients();
    expect(failed.error).toBeDefined();
    expect(failed.data).toBeUndefined();

    const retried = await getClients();
    expect(retried.data).toEqual([CLIENT]);
    expect(mock.callsTo("GET", "/api/v1/clients")).toHaveLength(2);
  });

  it("refetches after the TTL even if no invalidation event arrived", async () => {
    vi.useFakeTimers();
    const mock = new MockApi();
    mock.on("GET", "/api/v1/clients", () => ({ json: [CLIENT] }));
    mock.install();

    await getClients();
    expect(peekCachedQuery("/api/v1/clients")?.data).toEqual([CLIENT]);
    await vi.advanceTimersByTimeAsync(DEFAULT_QUERY_TTL_MS);
    expect(peekCachedQuery("/api/v1/clients")).toBeUndefined();

    await getClients();
    expect(mock.callsTo("GET", "/api/v1/clients")).toHaveLength(2);
  });

  it("invalidates the matching family on an instant-stream event", async () => {
    const mock = new MockApi();
    mock.on("GET", "/api/v1/org/users", () => ({ json: { users: [USER], total: 1 } }));
    mock.on("GET", "/api/v1/clients", () => ({ json: [CLIENT] }));
    mock.on("GET", "/api/v1/boards/nav", () => ({ json: [BOARD] }));
    mock.on("GET", "/api/v1/tags", () => ({ json: [] }));
    mock.on("GET", "/api/v1/stock-items", () => ({ json: [] }));
    mock.install();
    const runtime = instantRuntime();

    await Promise.all([
      getOrgUsers({ limit: 200 }),
      getClients(),
      getBoardsNav(),
      getTags(),
      getStockItems({ limit: 500 }),
    ]);

    runtime.stream.deliver(frame("client.updated", "client"), null);
    await getClients();
    expect(mock.callsTo("GET", "/api/v1/clients")).toHaveLength(2);
    // Sibling directory entries survive an unrelated family's event.
    await Promise.all([
      getOrgUsers({ limit: 200 }),
      getBoardsNav(),
      getTags(),
      getStockItems({ limit: 500 }),
    ]);
    expect(mock.callsTo("GET", "/api/v1/org/users")).toHaveLength(1);
    expect(mock.callsTo("GET", "/api/v1/boards/nav")).toHaveLength(1);
    expect(mock.callsTo("GET", "/api/v1/tags")).toHaveLength(1);
    expect(mock.callsTo("GET", "/api/v1/stock-items")).toHaveLength(1);

    runtime.stream.deliver(frame("board.updated", "board"), null);
    await getBoardsNav();
    expect(mock.callsTo("GET", "/api/v1/boards/nav")).toHaveLength(2);

    runtime.stream.deliver(frame("user.role_changed", "user"), null);
    await getOrgUsers({ limit: 200 });
    expect(mock.callsTo("GET", "/api/v1/org/users")).toHaveLength(2);

    runtime.stream.deliver(frame("tag.created", "tag"), null);
    await getTags();
    expect(mock.callsTo("GET", "/api/v1/tags")).toHaveLength(2);

    runtime.stream.deliver(frame("stock.item_updated", "stock_item"), null);
    await getStockItems({ limit: 500 });
    expect(mock.callsTo("GET", "/api/v1/stock-items")).toHaveLength(2);
  });

  it("binds loading, error and invalidation refetch through the hook", async () => {
    const mock = new MockApi();
    let calls = 0;
    let fail = true;
    mock.on("GET", "/api/v1/clients", () => {
      calls += 1;
      if (fail) return { status: 500, json: { error: { message: "offline" } } };
      return { json: [CLIENT] };
    });
    mock.install();
    const runtime = instantRuntime();

    const { result } = renderHook(() => useClients());
    expect(result.current.loading).toBe(true);
    await waitFor(() => expect(result.current.loading).toBe(false));
    expect(result.current.error).toBeDefined();
    expect(result.current.data).toBeUndefined();

    // Retry surfaces loading then the recovered data.
    fail = false;
    act(() => result.current.refresh());
    await waitFor(() => expect(result.current.data).toEqual([CLIENT]));
    expect(result.current.loading).toBe(false);
    expect(result.current.error).toBeUndefined();
    expect(calls).toBe(2);

    // A live event invalidates the mounted hook's entry and refetches it.
    runtime.stream.deliver(frame("client.updated", "client"), null);
    await waitFor(() => expect(calls).toBe(3));
    await waitFor(() => expect(result.current.data).toEqual([CLIENT]));
  });
});
