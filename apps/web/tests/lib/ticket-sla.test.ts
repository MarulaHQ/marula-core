// Unit tests for the shared SLA clock reader.
//
// The route is a batch (`GET /api/v1/tickets/sla?ids=<csv>`) carrying at most
// 100 ids. The behaviour worth pinning is that a page of rows becomes one
// request (never one per row), that later callers are served from the
// per-ticket cache, that concurrent callers for one id share the in-flight
// answer, and that a batch answer maps each id — including a forbidden or
// missing one, cached as `null` — back to its caller.
//
// `MockApi` cannot measure concurrency: it invokes route handlers synchronously
// and does not await them. These tests stub `fetch` directly and hold each
// response open long enough to observe overlap.
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { clearTicketSlaCache, invalidateTicketSla, readTicketSla } from "../../lib/ticket-sla";
import { ME_FIXTURE, seedAuthTokens } from "../helpers/mock-api";
import { setFetchRouter } from "../helpers/fetch-router";

const ids = Array.from(
  { length: 12 },
  (_, i) => `00000000-0000-4000-8000-${String(i).padStart(12, "0")}`,
);

/** Long enough that any overlapping requests are unambiguously simultaneous. */
const HOLD_MS = 10;

interface FetchSpy {
  paths: string[];
  requests: string[][];
  peak: () => number;
  restore: () => void;
}

function urlOf(input: RequestInfo | URL): URL {
  if (typeof input === "string") return new URL(input);
  if (input instanceof URL) return input;
  return new URL(input.url);
}

function jsonResponse(body: unknown, status = 200): Response {
  return {
    ok: status >= 200 && status < 300,
    status,
    // openapi-fetch decides whether to parse a body by its content type, so a
    // stub without one yields `data: undefined` and looks like an empty 200.
    headers: new Headers({ "content-type": "application/json" }),
    json: async () => body,
    text: async () => JSON.stringify(body),
  } as unknown as Response;
}

const clockStatus = (id: string, minutes = 42): unknown => ({
  applied: true,
  breached: false,
  minutes_remaining: minutes,
  paused: false,
  state: {
    ticket_id: id,
    policy_id: "00000000-0000-4000-8000-0000000000ff",
    paused_business_secs: 0,
    paused_since: null,
    breached: false,
    first_response_due: "2026-01-01T00:00:00Z",
    first_responded_at: null,
    resolution_due: "2026-01-01T04:00:00Z",
    resolved_at: null,
  },
});

function idsFrom(url: URL): string[] {
  const raw = url.searchParams.get("ids") ?? "";
  return raw === "" ? [] : raw.split(",").filter((id) => id !== "");
}

/**
 * Every batch read resolves after `HOLD_MS`, recording the running overlap and
 * each request's id set.
 *
 * Routed through `setFetchRouter` rather than assigned to `globalThis.fetch`:
 * the SDK client captured the router at import time, so replacing the global
 * later is silently ignored.
 */
function installSlaFetch(): FetchSpy {
  const open = new Set<number>();
  const paths: string[] = [];
  const requests: string[][] = [];
  let peak = 0;
  let seq = 0;

  setFetchRouter(async (input) => {
    const url = urlOf(input);
    const batch = idsFrom(url);
    const ticket = seq++;
    paths.push(url.pathname);
    requests.push(batch);
    open.add(ticket);
    peak = Math.max(peak, open.size);
    await new Promise((resolve) => setTimeout(resolve, HOLD_MS));
    open.delete(ticket);
    return jsonResponse({
      statuses: batch.map((id) => ({ ticket_id: id, status: clockStatus(id) })),
    });
  });

  return {
    paths,
    requests,
    peak: () => peak,
    restore: () => setFetchRouter(null),
  };
}

function installForbiddenFetch(): FetchSpy {
  const paths: string[] = [];
  const requests: string[][] = [];
  setFetchRouter(async (input) => {
    const url = urlOf(input);
    paths.push(url.pathname);
    requests.push(idsFrom(url));
    return jsonResponse({ error: { message: "forbidden" } }, 403);
  });
  return { paths, requests, peak: () => 0, restore: () => setFetchRouter(null) };
}

const batchReadsFor = (spy: FetchSpy, id: string): number =>
  spy.paths.filter((p, i) => p === "/api/v1/tickets/sla" && spy.requests[i]?.includes(id)).length;

let spy: FetchSpy;

beforeEach(() => {
  window.localStorage.clear();
  seedAuthTokens();
  clearTicketSlaCache();
  spy = installSlaFetch();
});

afterEach(() => {
  spy.restore();
});

describe("shared SLA clock reader", () => {
  it("reads a ticket's clock once and serves later callers from cache", async () => {
    const first = await readTicketSla(ids[0] as string);
    const second = await readTicketSla(ids[0] as string);

    expect(first?.applied).toBe(true);
    expect(second?.applied).toBe(true);
    expect(spy.paths).toEqual(["/api/v1/tickets/sla"]);
    expect(batchReadsFor(spy, ids[0] as string)).toBe(1);
  });

  it("shares one batch and one in-flight read between callers for the same id", async () => {
    const all = await Promise.all([
      readTicketSla(ids[1] as string),
      readTicketSla(ids[1] as string),
      readTicketSla(ids[1] as string),
    ]);

    expect(all.every((v) => v?.applied === true)).toBe(true);
    // One waiter exists per id, and the batch carries the id once.
    expect(spy.paths).toHaveLength(1);
    expect(spy.requests[0]).toEqual([ids[1]]);
  });

  it("coalesces a ledger page into one request and maps each id's answer", async () => {
    const values = await Promise.all(ids.map((id) => readTicketSla(id)));

    expect(values.every((v) => v?.applied === true)).toBe(true);
    expect(spy.paths).toHaveLength(1);
    expect(spy.requests[0]).toEqual(ids);
    // Never the per-ticket route.
    expect(spy.paths.some((p) => p !== "/api/v1/tickets/sla")).toBe(false);
  });

  it("splits more than 100 ids into bounded batches and caps concurrent batches", async () => {
    const many = Array.from(
      { length: 1200 },
      (_, i) => `00000000-0000-4000-8100-${String(i).padStart(12, "0")}`,
    );
    const values = await Promise.all(many.map((id) => readTicketSla(id)));

    expect(values.every((v) => v?.applied === true)).toBe(true);
    expect(spy.requests.length).toBe(12);
    for (const request of spy.requests) {
      expect(request.length).toBeLessThanOrEqual(100);
    }
    expect(spy.requests.flat().sort()).toEqual([...many].sort());
    // Twelve batches against a cap of six: overlap stays within the cap.
    expect(spy.peak()).toBeGreaterThan(1);
    expect(spy.peak()).toBeLessThanOrEqual(6);
  });

  it("does not cache a whole-request failure, so a later read retries", async () => {
    spy.restore();
    spy = installForbiddenFetch();

    expect(await readTicketSla(ids[2] as string)).toBeNull();
    // The failed batch fell back to the single-ticket route, which also
    // refused; neither was cached.
    expect(spy.paths[0]).toBe("/api/v1/tickets/sla");
    expect(spy.paths[1]).toContain(`/api/v1/tickets/${ids[2]}/sla`);
    expect(await readTicketSla(ids[2] as string)).toBeNull();
    expect(spy.paths.filter((p) => p === "/api/v1/tickets/sla")).toHaveLength(2);
  });

  it("recovers a failed batch through the single-ticket route and caches the answer", async () => {
    setFetchRouter(async (input) => {
      const url = urlOf(input);
      if (url.pathname === "/api/v1/tickets/sla") {
        return jsonResponse({ error: { message: "batch unavailable" } }, 503);
      }
      const id = url.pathname.split("/").at(-2) ?? "";
      return jsonResponse(clockStatus(id));
    });

    const value = await readTicketSla(ids[2] as string);
    expect(value?.applied).toBe(true);
    // Once recovered, the ticket is cached and served locally.
    const second = await readTicketSla(ids[2] as string);
    expect(second?.applied).toBe(true);
  });

  it("ignores a superseded batch completion after the cache cleared", async () => {
    let releaseOld: ((response: Response) => void) | undefined;
    let releaseFresh: ((response: Response) => void) | undefined;
    let markOldStarted: (() => void) | undefined;
    let markFreshStarted: (() => void) | undefined;
    const oldStarted = new Promise<void>((resolve) => {
      markOldStarted = resolve;
    });
    const freshStarted = new Promise<void>((resolve) => {
      markFreshStarted = resolve;
    });
    let calls = 0;
    setFetchRouter(async () => {
      calls += 1;
      if (calls === 1) {
        markOldStarted?.();
        return new Promise<Response>((resolve) => {
          releaseOld = resolve;
        });
      }
      markFreshStarted?.();
      return new Promise<Response>((resolve) => {
        releaseFresh = resolve;
      });
    });

    const id8 = ids[8] as string;
    const oldRead = readTicketSla(id8);
    await oldStarted;
    clearTicketSlaCache();
    expect(await oldRead).toBeNull();
    const fresh = readTicketSla(id8);
    await freshStarted;

    // Complete the old response first with its distinct stale value; it must
    // neither resolve the fresh waiter nor populate the cache.
    releaseOld?.(
      jsonResponse({
        statuses: [{ ticket_id: id8, status: clockStatus(id8, 10) }],
      }),
    );
    await new Promise((resolve) => setTimeout(resolve, 0));
    releaseFresh?.(
      jsonResponse({
        statuses: [{ ticket_id: id8, status: clockStatus(id8, 99) }],
      }),
    );
    const value = await fresh;
    expect(value?.minutes_remaining).toBe(99);
    const cached = await readTicketSla(id8);
    expect(cached?.minutes_remaining).toBe(99);
    expect(calls).toBe(2);
  });

  it("caps concurrent single-ticket fallback requests", async () => {
    const open = new Set<number>();
    let peak = 0;
    let singles = 0;
    const fallbackIds = ids.slice(0, 12);
    setFetchRouter(async (input) => {
      const url = urlOf(input);
      if (url.pathname === "/api/v1/tickets/sla") {
        return jsonResponse({ error: { message: "batch unavailable" } }, 503);
      }
      const ticket = singles++;
      open.add(ticket);
      peak = Math.max(peak, open.size);
      await new Promise((resolve) => setTimeout(resolve, HOLD_MS));
      open.delete(ticket);
      const id = url.pathname.split("/").at(-2) ?? "";
      return jsonResponse(clockStatus(id));
    });

    const values = await Promise.all(fallbackIds.map((id) => readTicketSla(id)));
    expect(values.every((v) => v?.applied === true)).toBe(true);
    expect(singles).toBe(fallbackIds.length);
    expect(peak).toBeGreaterThan(1);
    expect(peak).toBeLessThanOrEqual(6);
  });

  it("answers null for an id absent from the batch response (missing or hidden)", async () => {
    setFetchRouter(async (input) => {
      const batch = idsFrom(urlOf(input));
      return jsonResponse({
        statuses: batch
          .filter((id) => id !== ids[6])
          .map((id) => ({ ticket_id: id, status: clockStatus(id) })),
      });
    });

    const [present, absent] = await Promise.all([
      readTicketSla(ids[5] as string),
      readTicketSla(ids[6] as string),
    ]);
    expect(present?.applied).toBe(true);
    expect(absent).toBeNull();
  });

  it("re-reads a ticket after its clock is invalidated", async () => {
    await readTicketSla(ids[3] as string);
    invalidateTicketSla(ids[3] as string);
    await readTicketSla(ids[3] as string);

    expect(spy.paths).toHaveLength(2);
    expect(batchReadsFor(spy, ids[3] as string)).toBe(2);
  });

  it("does not need the viewer to be the ticket's assignee", async () => {
    // A guard against a future "optimisation" that scopes the read to me: the
    // ledger shows every reachable ticket, not just my own work.
    expect(ME_FIXTURE.user_id).toBeTruthy();
    const value = await readTicketSla(ids[4] as string);
    expect(value).not.toBeNull();
  });
});
