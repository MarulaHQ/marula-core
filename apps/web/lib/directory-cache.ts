// Typed directory reads — the five repeated reference lists migrated behind
// one helper (issue 315).
//
// Purpose: one helper per read (`org/users`, `clients`, `boards/nav`, `tags`,
// `stock-items`) so a page never constructs the same directory request in
// its own component state. Caller-independent reads (`org/users`, `tags`)
// ride the shared query cache: event families invalidate the matching entry;
// a short TTL covers a missed event. Caller-permission answers (`clients`,
// `boards/nav`, `stock-items`) stay uncached under this helper, as issue 315
// and the server-side reference cache rule require.
//
// Non-purpose: no UI state — pages keep their loading/error rendering and
// can bind `useCachedQuery` for the same contract; no writes.
"use client";

import type { components } from "@marula-core/sdk";
import { useCallback, useEffect, useMemo, useRef } from "react";
import { api } from "./api";
import {
  fetchCachedQuery,
  invalidateCachedQuery,
  invalidateCachedQueryWhere,
  queryKey,
  subscribeQueryInvalidation,
  useCachedQuery,
  type CachedQueryState,
  type CachedResult,
} from "./query-cache";
import type { InstantEvent } from "./instant/events";

export type OrgUsersPayload = components["schemas"]["OrgUserListResponse"];
export type ClientRow = components["schemas"]["Client"];
export type BoardNavEntry = components["schemas"]["BoardNavEntry"];
export type TagView = components["schemas"]["TagView"];
export type StockItemView = components["schemas"]["StockItemView"];

export interface OrgUsersQuery {
  limit?: number;
  offset?: number;
}

export interface StockItemsQuery {
  active?: boolean;
  search?: string;
  limit?: number;
}

const ORG_USERS_PATH = "/api/v1/org/users";
const CLIENTS_PATH = "/api/v1/clients";
const BOARDS_NAV_PATH = "/api/v1/boards/nav";
const TAGS_PATH = "/api/v1/tags";
const STOCK_ITEMS_PATH = "/api/v1/stock-items";

const ORG_USERS_KEY = (query?: OrgUsersQuery): string =>
  queryKey(ORG_USERS_PATH, query as Record<string, unknown> | undefined);
const TAGS_KEY = TAGS_PATH;

export function getOrgUsers(
  query?: OrgUsersQuery,
  options?: { fresh?: boolean },
): Promise<CachedResult<OrgUsersPayload>> {
  const request = () =>
    api.api.GET(ORG_USERS_PATH, { params: { query: query ?? {} } });
  if (options?.fresh === true) return request();
  return fetchCachedQuery(ORG_USERS_KEY(query), request);
}

/** Caller-permission reads: excluded from the shared cache (issue 315). */
export function getClients(): Promise<CachedResult<ClientRow[]>> {
  return api.api.GET(CLIENTS_PATH);
}

export function getBoardsNav(): Promise<CachedResult<BoardNavEntry[]>> {
  return api.api.GET(BOARDS_NAV_PATH);
}

/** Caller-independent read: cached under the shared key. */
export function getTags(): Promise<CachedResult<TagView[]>> {
  return fetchCachedQuery(TAGS_KEY, () => api.api.GET(TAGS_PATH));
}

/** Caller-permission read: excluded from the shared cache (issue 315). */
export function getStockItems(
  query?: StockItemsQuery,
): Promise<CachedResult<StockItemView[]>> {
  return api.api.GET(STOCK_ITEMS_PATH, { params: { query: query ?? {} } });
}

/** Explicit refresh: bypass the cached tags entry and fetch fresh. */
export function refreshTags(): Promise<CachedResult<TagView[]>> {
  invalidateCachedQuery(TAGS_KEY);
  return getTags();
}

const isOrgUsersKey = (key: string): boolean =>
  key === ORG_USERS_PATH || key.startsWith(`${ORG_USERS_PATH}?`);
const isTagsKey = (key: string): boolean => key === TAGS_KEY;

/** Explicit refresh: bypass every cached org-users page and fetch fresh. */
export function refreshOrgUsers(
  query?: OrgUsersQuery,
): Promise<CachedResult<OrgUsersPayload>> {
  invalidateCachedQueryWhere(isOrgUsersKey);
  return getOrgUsers(query);
}

export function useOrgUsers(
  query?: OrgUsersQuery,
): CachedQueryState<OrgUsersPayload> {
  return useCachedQuery(ORG_USERS_KEY(query), () =>
    api.api.GET(ORG_USERS_PATH, { params: { query: query ?? {} } }),
  );
}

export function useTags(): CachedQueryState<TagView[]> {
  return useCachedQuery(TAGS_KEY, () => api.api.GET(TAGS_PATH));
}

export type DirectoryCacheFamily = "orgUsers" | "tags";

/** Calls `listener` when a cached directory in `family` is invalidated or
 *  expires, so retained state can reload the same way the reactive hooks do.
 *  `enabled` gates lazy consumers until they have loaded once. */
export function useDirectoryInvalidation(
  family: DirectoryCacheFamily,
  listener: () => void,
  enabled = true,
): void {
  const latest = useRef(listener);
  latest.current = listener;
  useEffect(() => {
    if (!enabled) return undefined;
    let active = true;
    let queued = false;
    const schedule = (): void => {
      if (queued) return;
      queued = true;
      queueMicrotask(() => {
        queued = false;
        if (active) latest.current();
      });
    };
    const off = subscribeQueryInvalidation((key) => {
      if (family === "orgUsers" ? isOrgUsersKey(key) : isTagsKey(key)) schedule();
    });
    return () => {
      active = false;
      off();
    };
  }, [family, enabled]);
}

/** One guard per local directory state: every async read that can write the
 *  state takes a token, and only the newest token may commit its result or
 *  error. Prevents a superseded read from overwriting a newer answer. */
export interface LatestRequestGuard {
  begin(): number;
  isCurrent(token: number): boolean;
}

export function useLatestRequest(): LatestRequestGuard {
  const sequence = useRef(0);
  const begin = useCallback(() => {
    sequence.current += 1;
    return sequence.current;
  }, []);
  const isCurrent = useCallback((token: number) => sequence.current === token, []);
  return useMemo(() => ({ begin, isCurrent }), [begin, isCurrent]);
}

/** Drops the directory entries the event family can have changed. Only the
 *  two cached directories need invalidation; the caller-dependent reads stay
 *  uncached and are fresh on their next call. */
export function invalidateDirectoriesForEvent(
  event: Pick<InstantEvent, "type" | "entity">,
): void {
  const type = event.type;
  if (
    type.startsWith("user.") ||
    type.startsWith("role.") ||
    type.startsWith("directory_group.")
  ) {
    invalidateCachedQueryWhere(isOrgUsersKey);
  }
  if (type.startsWith("tag.") || type === "ticket.tags_changed") {
    invalidateCachedQueryWhere(isTagsKey);
  }
}
