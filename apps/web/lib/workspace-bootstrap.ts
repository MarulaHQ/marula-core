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
}

let cachedEtag: string | null = null;
let cachedBody: WorkspaceBootstrap | null = null;
let cachedKey: string | null = null;
let cacheGeneration = 0;

/** Monotonic session generation for bootstrap requests. */
export function bootstrapCacheGeneration(): number {
  return cacheGeneration;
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
      if (generation !== cacheGeneration) {
        return {
          data: undefined,
          error: result.error,
          response: result.response,
          status,
          generation,
        };
      }
      if (cachedBody !== null && cachedKey === key) {
        return {
          data: cachedBody,
          error: undefined,
          response: result.response,
          status,
          generation,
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
      };
    }

    const data = result.data as WorkspaceBootstrap | undefined;
    if (status >= 200 && status < 300 && data !== undefined && generation === cacheGeneration) {
      const etag = result.response?.headers?.get?.("etag") ?? null;
      cachedEtag = etag;
      cachedBody = data;
      cachedKey = key;
    }
    return {
      data,
      error: result.error,
      response: result.response,
      status,
      generation,
    };
  } catch (error) {
    return {
      data: undefined,
      error,
      response: emptyResponse(0),
      status: 0,
      generation,
    };
  }
}

/** Applies a local principal change to the held snapshot, so a later `304`
 *  cannot resurrect the pre-patch name/timezone. */
export function patchCachedBootstrapPrincipal(patch: Record<string, unknown>): void {
  if (cachedBody === null) return;
  cachedBody = {
    ...cachedBody,
    principal: { ...cachedBody.principal, ...patch } as WorkspaceBootstrap["principal"],
  };
}

/** Drops the held tag and body. Called on sign-out, failed restore and by tests. */
export function clearBootstrapCache(): void {
  cacheGeneration += 1;
  cachedEtag = null;
  cachedBody = null;
  cachedKey = null;
}
