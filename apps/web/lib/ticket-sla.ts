// SLA clock reads, shared by every ticket surface.
//
// Purpose: the resolution clock a customer is promised lives behind
// `GET /api/v1/tickets/sla?ids=<csv>` (one batch of up to 100 tickets) and
// the per-ticket `GET /api/v1/tickets/{id}/sla` route. A ledger page needs
// the clocks for every visible row; without batching that was one call per
// row, so this module pools reads into chunks of at most 100 ids and keeps:
//
//   1. RESULTS CACHED BY TICKET ID for the session. Opening the ledger,
//      then Today, then a ticket costs one read of that ticket's clock, not
//      three.
//   2. ONE BATCH PER PAGE. Reads requested in the same turn are coalesced
//      into as few requests as the 100-id bound allows, and at most six
//      reads (batches or per-ticket fallbacks) are open at once across every
//      surface.
//   3. IN-FLIGHT READS ARE SHARED. Two surfaces that want the same ticket
//      while its read is still open attach to that read instead of opening a
//      second one.
//
// A cached clock goes stale as time passes, which is why the cache stores the
// SERVER'S ANSWER, not a computed label: the label is derived per render from
// the cached deadline, so a row that was 12 minutes out reads 2 minutes out
// without a refetch. Only `applied`, `breached` and the state's `resolution_due`
// are cached, and those are the facts — everything else is derived.
//
// Non-purpose: the single-ticket route stays for the workbench/portal (and for
// callers that never batch), and no local mutation lives here.
"use client";

import type { components } from "@marula-core/sdk";
import { useEffect, useMemo, useState } from "react";
import { api } from "./api";

export type TicketSlaStatus = components["schemas"]["TicketSlaStatus"];

/** The most ids one batch request may carry (server-enforced bound). */
export const SLA_BATCH_LIMIT = 100;
/** How many batch reads may be in flight at once, across every surface. */
const CONCURRENCY = 6;

interface InFlight {
  promise: Promise<TicketSlaStatus | null>;
  resolve: (value: TicketSlaStatus | null) => void;
}

/** ticket id -> the server's answer. A cached `null` is a real answer (no
 *  policy applies, or the caller may not read it), not a cache miss. */
const cache = new Map<string, TicketSlaStatus | null>();
/** ticket id -> the promise every concurrent caller for that id is holding. */
const inFlight = new Map<string, InFlight>();
/** ids waiting for the next coalesced batch flush. */
let pendingIds: string[] = [];
let flushScheduled = false;
/** id chunks waiting for a concurrency slot. */
const batchQueue: string[][] = [];
/** single-ticket ids queued after a batch failure, behind the same cap. */
const fallbackQueue: string[] = [];
let activeRequests = 0;
/** Bumped by clearTicketSlaCache so a superseded batch cannot repopulate it. */
let cacheGeneration = 0;

function settle(id: string, value: TicketSlaStatus | null, generation: number): void {
  if (generation !== cacheGeneration) return;
  cache.set(id, value);
  const entry = inFlight.get(id);
  if (entry !== undefined) {
    inFlight.delete(id);
    entry.resolve(value);
  }
}

/** Resolves one waiter without caching: used when the read itself failed. */
function release(id: string, value: TicketSlaStatus | null, generation: number): void {
  if (generation !== cacheGeneration) return;
  const entry = inFlight.get(id);
  if (entry !== undefined) {
    inFlight.delete(id);
    entry.resolve(value);
  }
}

/** On a whole-batch failure, recover each id through the still-supported
 *  per-ticket route behind the same concurrency cap as batches. A successful
 *  single answer is authoritative and cacheable; a failed one is not cached,
 *  so the next read retries instead of pinning null for the session. */
async function fetchSingle(id: string, generation: number): Promise<void> {
  if (generation !== cacheGeneration) return;
  try {
    const res = await api.api.GET("/api/v1/tickets/{id}/sla", {
      params: { path: { id } },
    });
    if (generation !== cacheGeneration) return;
    if (res.error === undefined && res.data !== undefined) {
      settle(id, res.data, generation);
    } else {
      release(id, null, generation);
    }
  } catch {
    release(id, null, generation);
  }
}

async function fetchBatch(ids: string[], generation: number): Promise<void> {
  if (generation !== cacheGeneration) return;
  let failed: string[] | null = null;
  try {
    const res = await api.api.GET("/api/v1/tickets/sla", {
      params: { query: { ids: ids.join(",") } },
    });
    if (generation !== cacheGeneration) return;
    if (res.error !== undefined || res.data === undefined) {
      failed = ids;
    } else {
      const answers = new Map<string, TicketSlaStatus | null>();
      for (const entry of res.data.statuses ?? []) {
        answers.set(entry.ticket_id, entry.status ?? null);
      }
      // The batch response is authoritative per id: a listed null means the
      // ticket has no policy or is not visible to the caller.
      for (const id of ids) settle(id, answers.get(id) ?? null, generation);
      return;
    }
  } catch {
    failed = ids;
  }
  if (failed !== null && generation === cacheGeneration) {
    fallbackQueue.push(...failed);
  }
}

/**
 * Start queued batch and single-ticket fallback requests, at most
 * `CONCURRENCY` network reads at a time. Each batch carries at most
 * `SLA_BATCH_LIMIT` ids; fallback singles share the same slot pool so a failed
 * 100-id batch does not fan out 100 simultaneous requests.
 */
function pumpRequests(): void {
  while (
    activeRequests < CONCURRENCY &&
    (fallbackQueue.length > 0 || batchQueue.length > 0)
  ) {
    if (fallbackQueue.length > 0) {
      const id = fallbackQueue.shift();
      if (id === undefined) return;
      activeRequests += 1;
      const generation = cacheGeneration;
      void fetchSingle(id, generation).finally(() => {
        activeRequests -= 1;
        pumpRequests();
      });
      continue;
    }
    const chunk = batchQueue.shift();
    if (chunk === undefined) return;
    activeRequests += 1;
    const generation = cacheGeneration;
    void fetchBatch(chunk, generation).finally(() => {
      activeRequests -= 1;
      pumpRequests();
    });
  }
}

/** Coalesce ids queued in the same turn into bounded batch requests. */
function flushPending(): void {
  flushScheduled = false;
  if (pendingIds.length === 0) return;
  const ids = [...new Set(pendingIds)];
  pendingIds = [];
  for (let i = 0; i < ids.length; i += SLA_BATCH_LIMIT) {
    batchQueue.push(ids.slice(i, i + SLA_BATCH_LIMIT));
  }
  pumpRequests();
}

function scheduleFlush(): void {
  if (flushScheduled) return;
  flushScheduled = true;
  void Promise.resolve().then(flushPending);
}

/**
 * Read one ticket's clock. Joins an in-flight read for the same id rather than
 * opening a second one, and returns the cached answer without any call at all.
 * Reads requested in the same turn are coalesced into one batch request.
 */
export function readTicketSla(id: string): Promise<TicketSlaStatus | null> {
  const cached = cache.get(id);
  if (cached !== undefined) return Promise.resolve(cached);
  const running = inFlight.get(id);
  if (running !== undefined) return running.promise;

  let resolveWith: (value: TicketSlaStatus | null) => void = () => {};
  const promise = new Promise<TicketSlaStatus | null>((resolve) => {
    resolveWith = resolve;
  });
  inFlight.set(id, { promise, resolve: resolveWith });
  pendingIds.push(id);
  scheduleFlush();
  return promise;
}

/** Drop one ticket's cached clock — call after a change that resets it. */
export function invalidateTicketSla(id: string): void {
  cache.delete(id);
}

/** Drop every cached clock. Used by tests and by sign-out. */
export function clearTicketSlaCache(): void {
  cacheGeneration += 1;
  cache.clear();
  const waiters = [...inFlight.values()];
  inFlight.clear();
  pendingIds = [];
  flushScheduled = false;
  batchQueue.length = 0;
  fallbackQueue.length = 0;
  for (const waiter of waiters) waiter.resolve(null);
}

/**
 * Resolve the clocks for a set of tickets, returning a map keyed by id.
 *
 * Seeded from the cache on every run, so revisiting a surface paints from
 * memory immediately and only reaches the network for ids this session has
 * never read — all in as few batch requests as the 100-id bound allows.
 */
export function useTicketSlaMap(ids: readonly string[]): {
  clocks: Record<string, TicketSlaStatus | null>;
  pending: boolean;
} {
  // The joined key is the stable identity of the id SET. `ids` is a fresh array
  // on every render and must not itself be the dependency.
  const key = ids.join("|");
  const wanted = useMemo(() => (key === "" ? [] : key.split("|")), [key]);
  const [clocks, setClocks] = useState<Record<string, TicketSlaStatus | null>>({});
  const [pending, setPending] = useState(false);

  useEffect(() => {
    if (wanted.length === 0) {
      setClocks({});
      setPending(false);
      return;
    }
    let cancelled = false;

    const seeded: Record<string, TicketSlaStatus | null> = {};
    let missing = 0;
    for (const id of wanted) {
      const cached = cache.get(id);
      if (cached === undefined) missing += 1;
      else seeded[id] = cached;
    }
    setClocks(seeded);
    setPending(missing > 0);

    void Promise.all(wanted.map(async (id) => [id, await readTicketSla(id)] as const)).then(
      (settledPairs) => {
        if (cancelled) return;
        const next: Record<string, TicketSlaStatus | null> = {};
        for (const [id, value] of settledPairs) next[id] = value;
        setClocks(next);
        setPending(false);
      },
    );

    return () => {
      cancelled = true;
    };
  }, [wanted]);

  return { clocks, pending };
}
