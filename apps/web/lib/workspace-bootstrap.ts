// Workspace bootstrap client: one conditional GET for the shell snapshot.
//
// Purpose: the shell's first load is one request (`GET /api/v1/workspace/bootstrap`)
// carrying the caller's principal, settings, boards, bounded directories and
// counters. The response is a read model with a weak `ETag` keyed by the org's
// bootstrap revision, so a later refresh inside the same session sends
// `If-None-Match` and the server can answer `304` with no body. The last body
// is kept in memory beside its tag so a `304` still resolves to the snapshot.
//
// Non-purpose: no persistence in localStorage/sessionStorage (the snapshot is
// caller-scoped and lives only for this tab session), no retry loop, and no
// normalisation of the payload — the generated SDK types are the contract.

import type { components, MarulaClient } from "@marula-core/sdk";

export type WorkspaceBootstrap = components["schemas"]["WorkspaceBootstrapResponse"];

export interface BootstrapQuery {
  clients_limit?: number;
  clients_offset?: number;
}

export interface BootstrapResult {
  data: WorkspaceBootstrap | undefined;
  error: unknown;
  response: Response;
  status: number;
  /** Session generation the request started under; stale results are ignored. */
  generation: number;
  /** True when a newer bootstrap request started before this one settled. */
  superseded: boolean;
}

let cachedEtag: string | null = null;
let cachedBody: WorkspaceBootstrap | null = null;
let cachedKey: string | null = null;
let cachedEventsCursor: string | null = null;
let cacheGeneration = 0;
let requestSequence = 0;
let lastSnapshotStartedAt: number | null = null;
let snapshotOrder = 0;

/** Monotonic request-order stamp shared by bootstrap requests, working-set
 *  refreshes and unread-count reconciliations, so competing responses can be
 *  ordered by when their request started rather than by arrival time. */
export function nextSnapshotOrder(): number {
  return ++snapshotOrder;
}

/** Monotonic session generation for bootstrap requests. */
export function bootstrapCacheGeneration(): number {
  return cacheGeneration;
}

/** The snapshot's SSE resume cursor, or null when no event existed yet. */
export function cachedBootstrapEventsCursor(): string | null {
  return cachedEventsCursor;
}

/** Request-order stamp of the request that produced the current snapshot.
 *  Hooks that also own a fresher independent read use this to avoid letting a
 *  delayed, older snapshot overwrite the newer state. */
export function cachedBootstrapSnapshotStartedAt(): number | null {
  return lastSnapshotStartedAt;
}

/** Upserts one setting row in a bootstrap settings list. */
export function applySettingPatch(
  rows: WorkspaceBootstrap["user_settings"],
  key: string,
  value: unknown,
): WorkspaceBootstrap["user_settings"] {
  if (rows.some((row) => row.key === key)) {
    return rows.map((row) => (row.key === key ? { ...row, value } : row));
  }
  return [...rows, { key, value }];
}

function queryKey(query: BootstrapQuery): string {
  return `${query.clients_offset ?? 0}:${query.clients_limit ?? ""}`;
}

function emptyResponse(status: number): Response {
  return { status, headers: new Headers() } as unknown as Response;
}

/**
 * Fetch the bootstrap snapshot, revalidating with `If-None-Match` when the
 * same query's previous answer is still held. A `304` resolves to the held
 * body; if the tag matched but no body is held (a caller-supplied tag with an
 * empty cache), the request is repeated unconditionally once.
 */
export async function fetchWorkspaceBootstrap(
  client: MarulaClient,
  options: BootstrapQuery & { force?: boolean } = {},
): Promise<BootstrapResult> {
  const query: BootstrapQuery = {};
  if (options.clients_limit !== undefined) query.clients_limit = options.clients_limit;
  if (options.clients_offset !== undefined) query.clients_offset = options.clients_offset;
  const key = queryKey(query);
  const generation = cacheGeneration;
  const startedAt = nextSnapshotOrder();
  const sequence = ++requestSequence;
  const isSuperseded = () => sequence !== requestSequence;
  const generationChanged = () => generation !== cacheGeneration;
  const conditional =
    options.force !== true &&
    cachedEtag !== null &&
    cachedBody !== null &&
    cachedKey === key;

  try {
    const result = await client.api.GET("/api/v1/workspace/bootstrap", {
      params: { query },
      headers: conditional ? { "If-None-Match": cachedEtag ?? "" } : undefined,
    });
    const status = result.response?.status ?? 0;

    if (status === 304) {
      if (isSuperseded() || generationChanged()) {
        return {
          data: undefined,
          error: result.error,
          response: result.response,
          status,
          generation,
          superseded: true,
        };
      }
      if (cachedBody !== null && cachedKey === key) {
        const cursor = result.response?.headers?.get?.("x-events-cursor");
        if (cursor !== null && cursor !== undefined) cachedEventsCursor = cursor;
        lastSnapshotStartedAt = startedAt;
        return {
          data: cachedBody,
          error: undefined,
          response: result.response,
          status,
          generation,
          superseded: false,
        };
      }
      if (options.force !== true) {
        return fetchWorkspaceBootstrap(client, { ...options, force: true });
      }
      return {
        data: undefined,
        error: result.error,
        response: result.response,
        status,
        generation,
        superseded: false,
      };
    }

    const data = result.data as WorkspaceBootstrap | undefined;
    const superseded = isSuperseded();
    if (
      !superseded &&
      !generationChanged() &&
      status >= 200 &&
      status < 300 &&
      data !== undefined
    ) {
      const etag = result.response?.headers?.get?.("etag") ?? null;
      cachedEtag = etag;
      cachedBody = data;
      cachedKey = key;
      cachedEventsCursor = result.response?.headers?.get?.("x-events-cursor") ?? null;
      lastSnapshotStartedAt = startedAt;
    }
    return {
      data: superseded ? undefined : data,
      error: result.error,
      response: result.response,
      status,
      generation,
      superseded,
    };
  } catch (error) {
    return {
      data: undefined,
      error,
      response: emptyResponse(0),
      status: 0,
      generation,
      superseded: isSuperseded(),
    };
  }
}

/** Applies a local principal change to the held snapshot, so a later `304`
 *  cannot resurrect the pre-patch name/timezone. */
export function patchCachedBootstrapPrincipal(patch: Record<string, unknown>): void {
  // A request already in flight started before this local change and would
  // overwrite the patch on arrival: make every earlier request superseded,
  // even when the cache is empty (the provider may hold a /me-recovered
  // identity with no held snapshot body).
  requestSequence += 1;
  if (cachedBody === null) return;
  cachedBody = {
    ...cachedBody,
    principal: { ...cachedBody.principal, ...patch } as WorkspaceBootstrap["principal"],
  };
}

/** Applies a local setting write to the held snapshot, so a later 304 or a
 *  remount before revalidation cannot restore the pre-write row. */
export function patchCachedBootstrapSetting(
  scope: "user" | "org",
  key: string,
  value: unknown,
): void {
  // Invalidate pending reads so a pre-write 200 cannot replace this patch,
  // even when the cache is empty (a /me-recovered provider has no held body).
  requestSequence += 1;
  if (cachedBody === null) return;
  if (scope === "user") {
    cachedBody = {
      ...cachedBody,
      user_settings: applySettingPatch(cachedBody.user_settings, key, value),
    };
  } else {
    cachedBody = {
      ...cachedBody,
      org_settings: applySettingPatch(cachedBody.org_settings, key, value),
    };
  }
}

/** Drops the held tag and body. Called on sign-out, failed restore and by tests. */
export function clearBootstrapCache(): void {
  cacheGeneration += 1;
  cachedEtag = null;
  cachedBody = null;
  cachedKey = null;
  cachedEventsCursor = null;
  lastSnapshotStartedAt = null;
}
