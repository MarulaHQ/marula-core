// One shared query cache for the client's directory reads (issue 315).
//
// Purpose: a first-party cache keyed by path + normalised query with
// in-flight dedupe, a TTL backstop, and event-driven invalidation from the
// existing instant stream. It is deliberately not a new dependency: the
// instant layer already owns the cache contract (invalidate by event, TTL
// only for a missed event), and contributors already know that model
// (`docs/instant-first.md`).
//
// Non-purpose: no persistence (a reload refetches), no writes, no
// permission-dependent data. Anything whose answer changes by caller stays
// outside this module, exactly as the server-side reference cache rule says.
"use client";

import { useEffect, useRef, useState } from "react";

export interface CachedResult<T> {
  data?: T;
  error?: unknown;
  response?: Response;
}

/** Backstop for a missed invalidation; matches the server reference cache's
 *  default TTL (`MARULA_REF_CACHE_TTL_SECS=30`). */
export const DEFAULT_QUERY_TTL_MS = 30_000;

type InvalidationReason = "invalidated" | "expired";

interface Entry {
  result: CachedResult<unknown>;
  fetchedAt: number;
  expiresAt: number;
  timer: ReturnType<typeof setTimeout> | null;
}

const entries = new Map<string, Entry>();
interface Inflight {
  promise: Promise<CachedResult<unknown>>;
  /** False once an invalidation or a cache clear owns the key's next answer. */
  valid: boolean;
}
const inflight = new Map<string, Inflight>();
// Bumped by clearQueryCache so a request started before the reset cannot
// repopulate entries or delete a replacement's in-flight record.
let cacheGeneration = 0;
const listeners = new Set<(key: string, reason: InvalidationReason) => void>();

function notify(key: string, reason: InvalidationReason): void {
  for (const listener of [...listeners]) listener(key, reason);
}

function clearEntry(key: string): boolean {
  const entry = entries.get(key);
  if (entry === undefined) return false;
  if (entry.timer !== null) clearTimeout(entry.timer);
  entries.delete(key);
  return true;
}

function timeToLive<T>(key: string, result: CachedResult<T>, ttlMs: number): void {
  clearEntry(key);
  const now = Date.now();
  const ttl = ttlMs > 0 ? ttlMs : DEFAULT_QUERY_TTL_MS;
  const entry: Entry = {
    result: result as CachedResult<unknown>,
    fetchedAt: now,
    expiresAt: now + ttl,
    timer: null,
  };
  // Delete at the deadline even if nobody reads again: a missed event cannot
  // extend an entry past its TTL. `unref` keeps a Node test runner from
  // holding the process open for a browser-shaped timer.
  const timer = setTimeout(() => {
    if (entries.get(key) !== entry) return;
    entries.delete(key);
    notify(key, "expired");
  }, ttl);
  const unref = (timer as unknown as { unref?: () => void }).unref;
  if (typeof unref === "function") unref.call(timer);
  entry.timer = timer;
  entries.set(key, entry);
}

/** Stable key for a path plus a query object (keys sorted, absent values
 *  omitted). `/clients` and `?limit=` never alias each other. */
export function queryKey(
  path: string,
  query?: Record<string, unknown> | null,
): string {
  const params = new URLSearchParams();
  for (const name of Object.keys(query ?? {}).sort()) {
    const value = query?.[name];
    if (value === undefined || value === null || value === "") continue;
    params.set(name, String(value));
  }
  const search = params.toString();
  return search === "" ? path : `${path}?${search}`;
}

/** Read-only cache peek for render paths. Expired entries read as absent;
 *  the effect path owns deletion so a render never mutates the cache. */
export function peekCachedQuery<T>(key: string): CachedResult<T> | undefined {
  const entry = entries.get(key);
  if (entry === undefined) return undefined;
  if (Date.now() >= entry.expiresAt) return undefined;
  return entry.result as CachedResult<T>;
}

/**
 * Reads through the cache. A fresh entry returns without a request; two
 * concurrent callers share one in-flight request; a failed read is returned
 * as `{ error }` and is not cached, so a retry issues a new request. Passing
 * `{ fresh: true }` bypasses the cached entry and any older in-flight read,
 * then stores the new successful answer with its TTL so later invalidations
 * still find and notify the entry.
 */
export async function fetchCachedQuery<T>(
  key: string,
  fetcher: () => Promise<CachedResult<T>>,
  ttlMs: number = DEFAULT_QUERY_TTL_MS,
  options: { fresh?: boolean } = {},
): Promise<CachedResult<T>> {
  const fresh = options.fresh === true;
  if (!fresh) {
    const cached = peekCachedQuery<T>(key);
    if (cached !== undefined) return cached;

    const running = inflight.get(key);
    if (running !== undefined) return running.promise as Promise<CachedResult<T>>;
  } else {
    const running = inflight.get(key);
    if (running !== undefined) {
      running.valid = false;
      inflight.delete(key);
    }
  }

  const generation = cacheGeneration;
  let record: Inflight | undefined;
  const promise = (async () => {
    const result = await fetcher();
    // A clear or invalidation that landed while this request was in flight
    // owns the cache now: the response still answers callers that started
    // before it, but it may not repopulate the cache.
    if (generation !== cacheGeneration || record?.valid !== true) return result;
    // Cache successful directory reads only. An error is an answer the page
    // must surface and retry, not a value to serve until the TTL.
    if (result.error === undefined && result.data !== undefined) {
      timeToLive(key, result, ttlMs);
    } else {
      clearEntry(key);
    }
    return result;
  })().finally(() => {
    if (inflight.get(key) === record) inflight.delete(key);
  });
  record = { promise: promise as Promise<CachedResult<unknown>>, valid: true };
  inflight.set(key, record);
  return promise;
}

/** Drops every entry whose key matches `predicate` and wakes mounted hooks.
 *  A matching in-flight read is detached from the cache too: a later read
 *  starts its own request instead of joining the pre-invalidation one, and
 *  the old response cannot repopulate the cache when it lands. */
export function invalidateCachedQueryWhere(
  predicate: (key: string) => boolean,
): void {
  const dropped = new Set<string>();
  for (const key of [...entries.keys()]) {
    if (!predicate(key)) continue;
    if (clearEntry(key)) dropped.add(key);
  }
  for (const [key, record] of [...inflight.entries()]) {
    if (!predicate(key)) continue;
    record.valid = false;
    inflight.delete(key);
    dropped.add(key);
  }
  for (const key of dropped) notify(key, "invalidated");
}

/** Drops one key, including an in-flight read, and wakes mounted hooks. */
export function invalidateCachedQuery(key: string): void {
  let touched = clearEntry(key);
  const record = inflight.get(key);
  if (record !== undefined) {
    record.valid = false;
    inflight.delete(key);
    touched = true;
  }
  if (touched) notify(key, "invalidated");
}

/** Test seam / sign-out: forget every entry and in-flight read. Pending
 *  responses from the previous generation are ignored when they settle. */
export function clearQueryCache(): void {
  cacheGeneration += 1;
  for (const key of [...entries.keys()]) clearEntry(key);
  for (const record of inflight.values()) record.valid = false;
  inflight.clear();
}

/** Subscribe to invalidation/expiry notifications for one or more keys. */
export function subscribeQueryInvalidation(
  listener: (key: string, reason: InvalidationReason) => void,
): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

export interface CachedQueryState<T> {
  data?: T;
  error?: unknown;
  loading: boolean;
  refresh(): void;
}

/**
 * React binding for the cache. The first read shows loading; a cache hit
 * paints without a flash (no loading state); a failed read exposes `error`
 * while keeping the retry action; an invalidation or TTL expiry refetches
 * one key and surfaces its loading/error state again.
 */
export function useCachedQuery<T>(
  key: string,
  fetcher: () => Promise<CachedResult<T>>,
  ttlMs: number = DEFAULT_QUERY_TTL_MS,
): CachedQueryState<T> {
  const fetcherRef = useRef(fetcher);
  fetcherRef.current = fetcher;
  const [nonce, setNonce] = useState(0);
  const [state, setState] = useState<{
    key: string;
    data?: T;
    error?: unknown;
    loading: boolean;
  }>(() => {
    const hit = peekCachedQuery<T>(key);
    return hit === undefined
      ? { key, loading: true }
      : { key, data: hit.data, error: hit.error, loading: false };
  });

  useEffect(() => {
    let cancelled = false;
    let runSeq = 0;
    const run = async (): Promise<void> => {
      const seq = ++runSeq;
      const hit = peekCachedQuery<T>(key);
      if (hit !== undefined) {
        if (!cancelled && seq === runSeq) {
          setState({ key, data: hit.data, error: hit.error, loading: false });
        }
        return;
      }
      if (!cancelled && seq === runSeq) {
        setState((previous) => ({
          key,
          data: previous.key === key ? previous.data : undefined,
          error: previous.key === key ? previous.error : undefined,
          loading: true,
        }));
      }
      try {
        const result = await fetchCachedQuery(key, () => fetcherRef.current(), ttlMs);
        if (!cancelled && seq === runSeq) {
          setState({
            key,
            data: result.data,
            error: result.error,
            loading: false,
          });
        }
      } catch (error) {
        if (!cancelled && seq === runSeq) {
          setState((previous) => ({
            key,
            data: previous.key === key ? previous.data : undefined,
            error,
            loading: false,
          }));
        }
      }
    };
    void run();
    const off = subscribeQueryInvalidation((changedKey) => {
      if (changedKey === key) void run();
    });
    return () => {
      cancelled = true;
      off();
    };
  }, [key, ttlMs, nonce]);

  const current =
    state.key === key
      ? state
      : (() => {
          const hit = peekCachedQuery<T>(key);
          return hit === undefined
            ? { key, loading: true }
            : { key, data: hit.data, error: hit.error, loading: false };
        })();

  return {
    data: current.data,
    error: current.error,
    loading: current.loading,
    refresh: () => {
      // An explicit refresh must bypass a successful (unexpired) entry, not
      // just restart the effect and hit the same cached value again.
      invalidateCachedQuery(key);
      setNonce((value) => value + 1);
    },
  };
}
