// Typed directory reads — the five repeated reference lists that go through
// the shared query cache (issue 315).
//
// Purpose: one helper per read (`org/users`, `clients`, `boards/nav`, `tags`,
// `stock-items`) so a page never constructs the same directory request in
// its own component state. Event families invalidate the matching entry; a
// short TTL covers a missed event. These reads are org reference data, not
// caller-permission answers, so they are safe under a shared key.
//
// Non-purpose: no UI state — pages keep their loading/error rendering and
// can bind `useCachedQuery` for the same contract; no writes.
"use client";

import type { components } from "@marula-core/sdk";
import { api } from "./api";
import {
  fetchCachedQuery,
  invalidateCachedQueryWhere,
  queryKey,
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
const CLIENTS_KEY = CLIENTS_PATH;
const BOARDS_NAV_KEY = BOARDS_NAV_PATH;
const TAGS_KEY = TAGS_PATH;
const STOCK_ITEMS_KEY = (query?: StockItemsQuery): string =>
  queryKey(STOCK_ITEMS_PATH, query as Record<string, unknown> | undefined);

export function getOrgUsers(
  query?: OrgUsersQuery,
): Promise<CachedResult<OrgUsersPayload>> {
  return fetchCachedQuery(ORG_USERS_KEY(query), () =>
    api.api.GET(ORG_USERS_PATH, { params: { query: query ?? {} } }),
  );
}

export function getClients(): Promise<CachedResult<ClientRow[]>> {
  return fetchCachedQuery(CLIENTS_KEY, () => api.api.GET(CLIENTS_PATH));
}

export function getBoardsNav(): Promise<CachedResult<BoardNavEntry[]>> {
  return fetchCachedQuery(BOARDS_NAV_KEY, () => api.api.GET(BOARDS_NAV_PATH));
}

export function getTags(): Promise<CachedResult<TagView[]>> {
  return fetchCachedQuery(TAGS_KEY, () => api.api.GET(TAGS_PATH));
}

export function getStockItems(
  query?: StockItemsQuery,
): Promise<CachedResult<StockItemView[]>> {
  return fetchCachedQuery(STOCK_ITEMS_KEY(query), () =>
    api.api.GET(STOCK_ITEMS_PATH, { params: { query: query ?? {} } }),
  );
}

export function useOrgUsers(
  query?: OrgUsersQuery,
): CachedQueryState<OrgUsersPayload> {
  return useCachedQuery(ORG_USERS_KEY(query), () =>
    api.api.GET(ORG_USERS_PATH, { params: { query: query ?? {} } }),
  );
}

export function useClients(): CachedQueryState<ClientRow[]> {
  return useCachedQuery(CLIENTS_KEY, () => api.api.GET(CLIENTS_PATH));
}

export function useBoardsNav(): CachedQueryState<BoardNavEntry[]> {
  return useCachedQuery(BOARDS_NAV_KEY, () => api.api.GET(BOARDS_NAV_PATH));
}

export function useTags(): CachedQueryState<TagView[]> {
  return useCachedQuery(TAGS_KEY, () => api.api.GET(TAGS_PATH));
}

export function useStockItems(
  query?: StockItemsQuery,
): CachedQueryState<StockItemView[]> {
  return useCachedQuery(STOCK_ITEMS_KEY(query), () =>
    api.api.GET(STOCK_ITEMS_PATH, { params: { query: query ?? {} } }),
  );
}

/** Drops the directory entries the event family can have changed. */
export function invalidateDirectoriesForEvent(
  event: Pick<InstantEvent, "type" | "entity">,
): void {
  const type = event.type;
  if (
    type.startsWith("user.") ||
    type.startsWith("role.") ||
    type.startsWith("directory_group.")
  ) {
    invalidateCachedQueryWhere((key) => key === ORG_USERS_PATH || key.startsWith(`${ORG_USERS_PATH}?`));
  }
  if (type.startsWith("client.")) {
    invalidateCachedQueryWhere((key) => key === CLIENTS_KEY);
  }
  if (type.startsWith("board.")) {
    invalidateCachedQueryWhere((key) => key === BOARDS_NAV_KEY);
  }
  if (type.startsWith("tag.") || type === "ticket.tags_changed") {
    invalidateCachedQueryWhere((key) => key === TAGS_KEY);
  }
  if (type.startsWith("stock.")) {
    invalidateCachedQueryWhere(
      (key) => key === STOCK_ITEMS_PATH || key.startsWith(`${STOCK_ITEMS_PATH}?`),
    );
  }
}
