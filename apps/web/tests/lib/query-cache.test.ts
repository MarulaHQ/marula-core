// The shared directory query cache: one request per key for caller-independent
// directories, event-driven invalidation across the instant stream, a TTL
// backstop, the hook's loading/error contract, and no caching for
// caller-permission reads.
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { useCallback, useEffect, useState } from "react";
import { act, renderHook, waitFor } from "@testing-library/react";
import { ME_FIXTURE, MockApi, seedAuthTokens } from "../helpers/mock-api";
import {
  getBoardsNav,
  getClients,
  getOrgUsers,
  getStockItems,
  getTags,
  refreshOrgUsers,
  refreshTags,
  useDirectoryInvalidation,
  useLatestRequest,
  useTags,
} from "../../lib/directory-cache";
import {
  DEFAULT_QUERY_TTL_MS,
  clearQueryCache,
  invalidateCachedQuery,
  peekCachedQuery,
  subscribeQueryInvalidation,
  useCachedQuery,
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
const TAG = { name: "vip", color: null };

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
    mock.on("GET", "/api/v1/org/users", async () => {
      calls += 1;
      await gate;
      return { json: { users: [USER], total: 1 } };
    });
    mock.install();

    const first = getOrgUsers({ limit: 200 });
    const second = getOrgUsers({ limit: 200 });
    await waitFor(() => expect(calls).toBe(1));
    gateRef.release?.();
    const [a, b] = await Promise.all([first, second]);
    expect(mock.callsTo("GET", "/api/v1/org/users")).toHaveLength(1);
    expect(a.data?.users).toEqual([USER]);
    expect(b.data?.users).toEqual([USER]);
  });

  it("dedupes concurrent reads of tags into one request", async () => {
    const mock = new MockApi();
    let calls = 0;
    let release: (() => void) | undefined;
    const gate = new Promise<void>((resolve) => { release = resolve; });
    mock.on("GET", "/api/v1/tags", async () => {
      calls += 1;
      await gate;
      return { json: [{ tag: TAG, applied_count: 0 }] };
    });
    mock.install();

    const first = getTags();
    const second = getTags();
    await waitFor(() => expect(calls).toBe(1));
    release?.();
    const [a, b] = await Promise.all([first, second]);
    expect(mock.callsTo("GET", "/api/v1/tags")).toHaveLength(1);
    expect(a.data).toEqual([{ tag: TAG, applied_count: 0 }]);
    expect(b.data).toEqual([{ tag: TAG, applied_count: 0 }]);
  });

  it("serves cached caller-independent directories with zero repeat requests", async () => {
    const mock = new MockApi();
    mock.on("GET", "/api/v1/org/users", () => ({ json: { users: [USER], total: 1 } }));
    mock.on("GET", "/api/v1/tags", () => ({ json: [{ tag: TAG, applied_count: 0 }] }));
    mock.install();

    await getOrgUsers({ limit: 200 });
    await getTags();

    const [users, tags] = await Promise.all([getOrgUsers({ limit: 200 }), getTags()]);
    expect(users.data?.users[0]?.id).toBe(USER.id);
    expect(tags.data?.[0]?.tag.name).toBe(TAG.name);
    expect(mock.callsTo("GET", "/api/v1/org/users")).toHaveLength(1);
    expect(mock.callsTo("GET", "/api/v1/tags")).toHaveLength(1);
  });

  it("keeps caller-permission reads uncached under the shared helper", async () => {
    const mock = new MockApi();
    mock.on("GET", "/api/v1/clients", () => ({ json: [CLIENT] }));
    mock.on("GET", "/api/v1/boards/nav", () => ({ json: [BOARD] }));
    mock.on("GET", "/api/v1/stock-items", () => ({ json: [] }));
    mock.install();

    await Promise.all([getClients(), getBoardsNav(), getStockItems({ limit: 500 })]);
    await Promise.all([getClients(), getBoardsNav(), getStockItems({ limit: 500 })]);

    expect(mock.callsTo("GET", "/api/v1/clients")).toHaveLength(2);
    expect(mock.callsTo("GET", "/api/v1/boards/nav")).toHaveLength(2);
    expect(mock.callsTo("GET", "/api/v1/stock-items")).toHaveLength(2);
    expect(peekCachedQuery("/api/v1/clients")).toBeUndefined();
    expect(peekCachedQuery("/api/v1/boards/nav")).toBeUndefined();
  });

  it("does not cache a failed read and surfaces the error", async () => {
    const mock = new MockApi();
    let calls = 0;
    mock.on("GET", "/api/v1/tags", () => {
      calls += 1;
      if (calls === 1) {
        return { status: 500, json: { error: { message: "directory unavailable" } } };
      }
      return { json: [{ tag: TAG, applied_count: 0 }] };
    });
    mock.install();

    const failed = await getTags();
    expect(failed.error).toBeDefined();
    expect(failed.data).toBeUndefined();

    const retried = await getTags();
    expect(retried.data).toEqual([{ tag: TAG, applied_count: 0 }]);
    expect(mock.callsTo("GET", "/api/v1/tags")).toHaveLength(2);
  });

  it("refetches after the TTL even if no invalidation event arrived", async () => {
    vi.useFakeTimers();
    const mock = new MockApi();
    mock.on("GET", "/api/v1/tags", () => ({ json: [{ tag: TAG, applied_count: 0 }] }));
    mock.install();

    await getTags();
    expect(peekCachedQuery("/api/v1/tags")?.data).toEqual([{ tag: TAG, applied_count: 0 }]);
    await vi.advanceTimersByTimeAsync(DEFAULT_QUERY_TTL_MS);
    expect(peekCachedQuery("/api/v1/tags")).toBeUndefined();

    await getTags();
    expect(mock.callsTo("GET", "/api/v1/tags")).toHaveLength(2);
  });

  it("invalidates the matching cached family on an instant-stream event", async () => {
    const mock = new MockApi();
    mock.on("GET", "/api/v1/org/users", () => ({ json: { users: [USER], total: 1 } }));
    mock.on("GET", "/api/v1/tags", () => ({ json: [] }));
    mock.install();
    const runtime = instantRuntime();

    await Promise.all([getOrgUsers({ limit: 200 }), getTags()]);

    runtime.stream.deliver(frame("user.role_changed", "user"), null);
    await getOrgUsers({ limit: 200 });
    expect(mock.callsTo("GET", "/api/v1/org/users")).toHaveLength(2);

    // Sibling cached directory survives an unrelated family's event.
    await Promise.all([getOrgUsers({ limit: 200 }), getTags()]);
    expect(mock.callsTo("GET", "/api/v1/org/users")).toHaveLength(2);
    expect(mock.callsTo("GET", "/api/v1/tags")).toHaveLength(1);

    runtime.stream.deliver(frame("tag.created", "tag"), null);
    await getTags();
    expect(mock.callsTo("GET", "/api/v1/tags")).toHaveLength(2);
  });

  it("does not let a read started after an invalidation join the pre-event request", async () => {
    const mock = new MockApi();
    let calls = 0;
    let releaseFirst: (() => void) | undefined;
    let releaseSecond: (() => void) | undefined;
    const firstGate = new Promise<void>((resolve) => { releaseFirst = resolve; });
    const secondGate = new Promise<void>((resolve) => { releaseSecond = resolve; });
    mock.on("GET", "/api/v1/tags", async () => {
      calls += 1;
      const n = calls;
      await (n === 1 ? firstGate : secondGate);
      return { json: [{ tag: { ...TAG, name: n === 1 ? "old" : "new" }, applied_count: 0 }] };
    });
    mock.install();

    const first = getTags();
    await waitFor(() => expect(calls).toBe(1));
    invalidateCachedQuery("/api/v1/tags");
    const second = getTags();
    const third = getTags();
    await waitFor(() => expect(calls).toBe(2));
    // The post-invalidation reads dedupe with each other, not the old request.
    releaseSecond?.();
    const [secondResult, thirdResult] = await Promise.all([second, third]);
    expect(secondResult.data?.[0]?.tag.name).toBe("new");
    expect(thirdResult.data?.[0]?.tag.name).toBe("new");
    releaseFirst?.();
    await first;
    // The pre-invalidation response cannot replace the post-invalidation entry.
    expect(peekCachedQuery<{ tag: { name: string } }[]>("/api/v1/tags")?.data?.[0]?.tag.name).toBe("new");
  });

  it("keeps cleared requests out of the next cache generation and their cleanup off replacements", async () => {
    const mock = new MockApi();
    let calls = 0;
    let releaseFirst: (() => void) | undefined;
    let releaseSecond: (() => void) | undefined;
    const firstGate = new Promise<void>((resolve) => { releaseFirst = resolve; });
    const secondGate = new Promise<void>((resolve) => { releaseSecond = resolve; });
    mock.on("GET", "/api/v1/tags", async () => {
      calls += 1;
      const n = calls;
      await (n === 1 ? firstGate : secondGate);
      return { json: [{ tag: { ...TAG, name: n === 1 ? "old" : "new" }, applied_count: 0 }] };
    });
    mock.install();

    const old = getTags();
    await waitFor(() => expect(calls).toBe(1));
    clearQueryCache();
    const fresh = getTags();
    const joined = getTags();
    await waitFor(() => expect(calls).toBe(2));
    releaseFirst?.();
    await old;
    // The old request's cleanup must not have deleted the fresh in-flight record:
    // another read still joins the second request instead of issuing a third.
    const afterOld = getTags();
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(calls).toBe(2);
    releaseSecond?.();
    await Promise.all([fresh, joined, afterOld]);
    expect(peekCachedQuery<{ tag: { name: string } }[]>("/api/v1/tags")?.data?.[0]?.tag.name).toBe("new");
  });

  it("refresh helpers bypass a successful cached entry", async () => {
    const mock = new MockApi();
    let calls = 0;
    mock.on("GET", "/api/v1/tags", () => {
      calls += 1;
      return { json: [{ tag: { ...TAG, name: `v${calls}` }, applied_count: 0 }] };
    });
    let userCalls = 0;
    mock.on("GET", "/api/v1/org/users", () => {
      userCalls += 1;
      return { json: { users: [{ ...USER, display_name: `u${userCalls}` }], total: 1 } };
    });
    mock.install();

    await getTags();
    expect((await getTags()).data?.[0]?.tag.name).toBe("v1");
    const refreshedTags = await refreshTags();
    expect(refreshedTags.data?.[0]?.tag.name).toBe("v2");

    await getOrgUsers();
    expect((await getOrgUsers()).data?.users[0]?.display_name).toBe("u1");
    const refreshedUsers = await refreshOrgUsers();
    expect(refreshedUsers.data?.users[0]?.display_name).toBe("u2");
  });

  it("reloads a directory that expires while another initial request is delayed", async () => {
    vi.useFakeTimers();
    const mock = new MockApi();
    let calls = 0;
    mock.on("GET", "/api/v1/org/users", () => {
      calls += 1;
      return {
        json: {
          users: [{ ...USER, display_name: calls === 1 ? "Old" : "New" }],
          total: 1,
        },
      };
    });
    mock.install();
    await getOrgUsers({ limit: 200 });
    expect(peekCachedQuery("/api/v1/org/users?limit=200")).toBeDefined();

    let releaseOther: (() => void) | undefined;
    const other = new Promise<void>((resolve) => { releaseOther = resolve; });
    const { result } = renderHook(() => {
      const [name, setName] = useState("");
      const { begin, isCurrent } = useLatestRequest();
      const load = useCallback(async () => {
        const token = begin();
        const res = await getOrgUsers({ limit: 200 });
        await other;
        if (isCurrent(token) && res.data !== undefined) {
          setName(res.data.users[0]?.display_name ?? "");
        }
      }, [begin, isCurrent]);
      useEffect(() => {
        void load();
      }, [load]);
      useDirectoryInvalidation("orgUsers", () => { void load(); });
      return name;
    });

    // The initial load read the cached "Old" entry and is waiting on another
    // request; the directory entry expires while that request is still open.
    await act(async () => {
      await Promise.resolve();
    });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(DEFAULT_QUERY_TTL_MS);
    });
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(calls).toBe(2);

    releaseOther?.();
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(result.current).toBe("New");
  });

  it("fresh directory reads repopulate the cache so a later event still notifies", async () => {
    vi.useFakeTimers();
    const mock = new MockApi();
    mock.on("GET", "/api/v1/org/users", () => ({ json: { users: [USER], total: 1 } }));
    mock.install();
    const runtime = instantRuntime();
    const key = "/api/v1/org/users?limit=50&offset=0";

    await getOrgUsers({ limit: 50, offset: 0 });
    expect(peekCachedQuery(key)).toBeDefined();
    await vi.advanceTimersByTimeAsync(DEFAULT_QUERY_TTL_MS);
    expect(peekCachedQuery(key)).toBeUndefined();

    // A background revalidation after expiry must store the fresh page again;
    // otherwise later directory events have no entry to invalidate or notify.
    await getOrgUsers({ limit: 50, offset: 0 }, { fresh: true });
    expect(peekCachedQuery(key)).toBeDefined();

    const seen: string[] = [];
    const off = subscribeQueryInvalidation((changedKey, reason) => {
      seen.push(`${changedKey}:${reason}`);
    });
    runtime.stream.deliver(frame("user.created", "user"), null);
    expect(peekCachedQuery(key)).toBeUndefined();
    expect(seen).toContain(`${key}:invalidated`);
    off();
  });

  it("binds loading, error and invalidation refetch through the hook", async () => {
    const mock = new MockApi();
    let calls = 0;
    let fail = true;
    mock.on("GET", "/api/v1/tags", () => {
      calls += 1;
      if (fail) return { status: 500, json: { error: { message: "offline" } } };
      return { json: [{ tag: { ...TAG, name: `v${calls}` }, applied_count: 0 }] };
    });
    mock.install();
    const runtime = instantRuntime();

    const { result } = renderHook(() => useTags());
    expect(result.current.loading).toBe(true);
    await waitFor(() => expect(result.current.loading).toBe(false));
    expect(result.current.error).toBeDefined();
    expect(result.current.data).toBeUndefined();

    // Retry surfaces loading then the recovered data.
    fail = false;
    act(() => result.current.refresh());
    await waitFor(() => expect(result.current.data?.[0]?.tag.name).toBe("v2"));
    expect(result.current.loading).toBe(false);
    expect(result.current.error).toBeUndefined();
    expect(calls).toBe(2);

    // An explicit refresh bypasses a successful cached entry.
    act(() => result.current.refresh());
    await waitFor(() => expect(result.current.data?.[0]?.tag.name).toBe("v3"));
    expect(calls).toBe(3);

    // A live event invalidates the mounted hook's entry and refetches it.
    runtime.stream.deliver(frame("tag.created", "tag"), null);
    await waitFor(() => expect(calls).toBe(4));
    await waitFor(() => expect(result.current.data?.[0]?.tag.name).toBe("v4"));
  });

  it("settles the hook when the fetcher rejects without caching the failure", async () => {
    let reject = true;
    const fetcher = () =>
      reject
        ? Promise.reject(new Error("network down"))
        : Promise.resolve({ data: "ok" });
    const { result } = renderHook(() => useCachedQuery("rejected-key", fetcher));
    await waitFor(() => expect(result.current.loading).toBe(false));
    expect(result.current.error).toBeInstanceOf(Error);
    expect(result.current.data).toBeUndefined();
    expect(peekCachedQuery("rejected-key")).toBeUndefined();

    reject = false;
    act(() => result.current.refresh());
    await waitFor(() => expect(result.current.data).toBe("ok"));
    expect(result.current.error).toBeUndefined();
  });
});
