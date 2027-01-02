// Shared mock-fetch harness for page-level integration tests.
//
// Purpose: installs a route-table-based global.fetch stub so real SDK
// clients (openapi-fetch typing intact) issue requests through it.
// Records every call (method/path/body) for payload assertions, returns
// fabrications shaped like fetch Responses.
//
// Non-purpose: no HTTP listening and no Node interceptors (msw etc.);
// everything here is dependency-light and synchronous.
import { setFetchRouter } from "./fetch-router";
import { saveTokens } from "../../lib/api";

interface RecordedCall {
  method: string;
  path: string;
  query: Record<string, string>;
  body: unknown;
  headers: Record<string, string>;
}

type MockResponse = { status?: number; json?: unknown; bodyless?: boolean; headers?: Record<string, string> };
type RouteHandler = (
  ctx: Pick<RecordedCall, "query" | "body" | "headers">,
) => MockResponse | Promise<MockResponse>;

const TYPED_EMPTY_SLA = {
  applied: false,
  breached: false,
  minutes_remaining: null,
  paused: false,
  state: null,
};

async function invokeRoute(
  routes: Map<string, RouteHandler>,
  method: string,
  path: string,
  query: Record<string, string> = {},
  headers: Record<string, string> = {},
): Promise<MockResponse | undefined> {
  const handler = routes.get(`${method.toUpperCase()} ${path}`);
  if (handler === undefined) return undefined;
  try {
    return await handler({ query, body: undefined, headers });
  } catch {
    return undefined;
  }
}

function asRecord(value: unknown): Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : {};
}

function arrayOf(value: unknown, key: string): unknown[] {
  if (Array.isArray(value)) return value;
  const nested = asRecord(value)[key];
  return Array.isArray(nested) ? nested : [];
}

/**
 * Compose the default `GET /api/v1/workspace/bootstrap` answer from the routes
 * a test registered for the individual reads, without recording those reads as
 * calls (the shell's old per-read fan-out is what the bootstrap replaces).
 */
async function defaultBootstrap(
  routes: Map<string, RouteHandler>,
  query: Record<string, string>,
): Promise<MockResponse> {
  const meOut = await invokeRoute(routes, "GET", "/api/v1/me");
  const meRecord = asRecord(meOut?.json);
  const fallbackMe = ME_FIXTURE as unknown as Record<string, unknown>;
  const me = (meOut?.json !== undefined && (meOut.status ?? 200) < 400 ? meRecord : fallbackMe);
  const principal: Record<string, unknown> = {
    ...me,
    subject: typeof me.subject === "string" ? me.subject : "user",
    mcp_capabilities: Array.isArray(me.mcp_capabilities) ? me.mcp_capabilities : [],
    roles: Array.isArray(me.roles) ? me.roles : [],
  };

  const [orgOut, userOut, navOut, groupsOut, usersOut, clientsOut, unreadOut, timerOut] =
    await Promise.all([
      invokeRoute(routes, "GET", "/api/v1/settings/org"),
      invokeRoute(routes, "GET", "/api/v1/settings/user"),
      invokeRoute(routes, "GET", "/api/v1/boards/nav"),
      invokeRoute(routes, "GET", "/api/v1/board-groups"),
      invokeRoute(routes, "GET", "/api/v1/org/users"),
      invokeRoute(routes, "GET", "/api/v1/clients"),
      invokeRoute(routes, "GET", "/api/v1/notifications/unread-count"),
      invokeRoute(routes, "GET", "/api/v1/timers/working-set"),
    ]);

  const orgSettings = arrayOf(orgOut?.json, "values");
  const userSettings = arrayOf(userOut?.json, "values");
  const boards = arrayOf(navOut?.json, "boards");
  const boardGroups = arrayOf(groupsOut?.json, "groups");

  const staffItems = arrayOf(usersOut?.json, "users")
    .map((row) => asRecord(row))
    .map((row) => ({
      id: typeof row.id === "string" ? row.id : typeof row.user_id === "string" ? row.user_id : "",
      display_name: typeof row.display_name === "string" ? row.display_name : "",
    }))
    .filter((row) => row.id !== "");

  const rawClients = arrayOf(clientsOut?.json, "items");
  const parsedLimit = Number(query.clients_limit);
  const limit = Number.isFinite(parsedLimit)
    ? Math.min(200, Math.max(1, Math.trunc(parsedLimit)))
    : 200;
  const parsedOffset = Number(query.clients_offset);
  const offset = Number.isFinite(parsedOffset) ? Math.max(0, Math.trunc(parsedOffset)) : 0;
  const clientPage = rawClients.slice(offset, offset + limit).map((row) => {
    const record = asRecord(row);
    return {
      id: typeof record.id === "string" ? record.id : "",
      name: typeof record.name === "string" ? record.name : "",
    };
  });
  const nextOffset = offset + clientPage.length < rawClients.length ? offset + clientPage.length : null;
  const unread = Number(asRecord(unreadOut?.json).count ?? 0);
  const workingTimer = Array.isArray(timerOut?.json) ? timerOut.json : [];

  const orgId = typeof principal.org_id === "string" ? principal.org_id : ME_FIXTURE.org_id;
  const org = {
    id: orgId,
    name: "Marula",
    slug: "marula",
    ticket_prefix: "MAR",
    base_currency: "USD",
    default_cost_rate_minor: null,
  };

  return {
    json: {
      version: 1,
      principal,
      org,
      org_settings: orgSettings,
      user_settings: userSettings,
      brand: { name: org.name, logo_url: null },
      boards,
      board_groups: boardGroups,
      staff: { items: staffItems, truncated: false },
      clients: {
        items: clientPage,
        limit,
        offset,
        next_offset: nextOffset,
      },
      counters: {
        open_tickets: null,
        unread_notifications: Number.isFinite(unread) ? unread : 0,
      },
      working_timer: workingTimer,
    },
    headers: {
      etag: 'W/"bootstrap-1"',
      "x-events-cursor": "00000000-0000-7000-8000-000000000001",
    },
  };
}

/**
 * Compose the default batch SLA answer from the per-ticket `/sla` routes a
 * test registered. A ticket with no registered route gets the typed empty
 * state (the same "no policy applies" answer the single route returns).
 */
async function defaultSlaBatch(
  routes: Map<string, RouteHandler>,
  query: Record<string, string>,
  headers: Record<string, string>,
): Promise<MockResponse> {
  const raw = query.ids ?? "";
  const ids = raw === "" ? [] : raw.split(",").filter((id) => id !== "");
  const statuses = [];
  for (const id of ids) {
    const out = await invokeRoute(routes, "GET", `/api/v1/tickets/${id}/sla`, {}, headers);
    let status: unknown;
    if (out === undefined) {
      status = TYPED_EMPTY_SLA;
    } else {
      const code = out.status ?? 200;
      status = code >= 400 || out.bodyless === true ? null : out.json === undefined ? null : out.json;
    }
    statuses.push({ ticket_id: id, status });
  }
  return { json: { statuses } };
}

export class MockApi {
  private readonly routes = new Map<string, RouteHandler>();
  readonly calls: RecordedCall[] = [];

  /** Register a JSON responder for METHOD PATH ('?' ignored). */
  on(method: string, path: string, handler: RouteHandler): this {
    this.routes.set(`${method.toUpperCase()} ${path}`, handler);
    return this;
  }

  callsTo(method: string, path: string): RecordedCall[] {
    return this.calls.filter((c) => c.method === method.toUpperCase() && c.path === path);
  }

  lastBody<T>(method: string, path: string): T {
    const relevant = this.callsTo(method, path);
    const call = relevant[relevant.length - 1];
    if (call === undefined) throw new Error(`no ${method} ${path} recorded`);
    return call.body as T;
  }

  /**
   * Route global fetch through this table. The underlying stub is installed
   * once in tests/setup.ts; here we only swap the active handler.
   */
  install(): MockApi {
    const self = this;
    setFetchRouter(async (input, init) => {
      // openapi-fetch passes either (url, init) or a constructed Request
      // (mutation verbs) — normalize both.
      const isRequest = typeof input !== "string" && !(input instanceof URL);
      const url =
        typeof input === "string"
          ? new URL(input)
          : input instanceof URL
            ? input
            : new URL(input.url);
      const method = (
        isRequest && typeof input !== "string" && !(input instanceof URL)
          ? input.method
          : (init?.method ?? "GET")
      ).toUpperCase();
      let rawBody: string | undefined =
        typeof init?.body === "string"
          ? init.body
          : isRequest && typeof input !== "string" && !(input instanceof URL)
            ? await input.clone().text()
            : undefined;
      if (rawBody !== undefined && rawBody.length === 0) rawBody = undefined;
      const parsedBody =
        rawBody !== undefined ? (JSON.parse(rawBody) as unknown) : undefined;
      const query: Record<string, string> = {};
      url.searchParams.forEach((v, k) => {
        query[k] = v;
      });
      const headerSource =
        init?.headers ??
        (isRequest && typeof input !== "string" && !(input instanceof URL)
          ? input.headers
          : undefined);
      const headers: Record<string, string> = {};
      new Headers(headerSource).forEach((value, key) => {
        headers[key.toLowerCase()] = value;
      });
      // Routes are registered in their readable form (`/capabilities/clients:read`),
      // but openapi-fetch percent-encodes path parameters (`clients%3Aread`). Matching
      // the raw path silently missed every colon-bearing route and answered 500, which
      // reads as a rejected mutation rather than a broken test. Decode once, here.
      const path = decodeURIComponent(url.pathname);
      self.calls.push({ method, path, query, body: parsedBody, headers });

      const handler = self.routes.get(`${method} ${path}`);
      if (handler === undefined) {
        if (method === "GET" && path === "/api/v1/workspace/bootstrap") {
          const out = await defaultBootstrap(self.routes, query);
          return makeJsonResponse(out.json, out.status ?? 200, out.headers);
        }
        if (method === "GET" && path === "/api/v1/tickets/sla") {
          const out = await defaultSlaBatch(self.routes, query, headers);
          return makeJsonResponse(out.json, out.status ?? 200, out.headers);
        }
        return makeJsonResponse({ error: { message: `unmatched ${method} ${path}` } }, 500);
      }
      try {
        // Awaited so a test can defer a response (hold it behind a gate and
        // release it after asserting the loading state).
        const out = await handler({ query, body: parsedBody, headers });
        if (out.bodyless === true) return makeEmptyResponse(out.status ?? 200, out.headers);
        return makeJsonResponse(out.json, out.status ?? 200, out.headers);
      } catch (e) {
        return makeJsonResponse(
          { error: { message: e instanceof Error ? e.message : String(e) } },
          400,
        );
      }
    });
    return this;
  }
}

/** Minimal fetch-Response stand-in openapi-fetch relies on (ok/status/json/
 *  text/headers). The handler's `headers` merge in, so a route can simulate
 *  the contract headers the app reads (x-total-count on the tickets list). */
function makeJsonResponse(json: unknown, status: number, extraHeaders?: Record<string, string>): Response {
  const body = JSON.stringify(json) ?? "";
  return {
    ok: status >= 200 && status < 300,
    status,
    headers: new Headers({
      "content-type": "application/json",
      ...extraHeaders,
      // A real response states its length. Without it, openapi-fetch parses
      // through `text()` and hands back a parsed copy instead of the fixture
      // object, so a suite that mutates a fixture array and expects the page
      // to observe it sees the old contents (openapi-fetch >= 0.15.2).
      "content-length": String(new TextEncoder().encode(body).length),
    }),
    json: async () => json,
    text: async () => body,
    blob: async () => new Blob([body], { type: "application/json" }),
  } as unknown as Response;
}

/** A reply with no body and `content-length: 0`, which openapi-fetch reports
 *  as neither data nor error (its early return for empty replies). This is the
 *  shape a proxy or an empty 401 produces, and the guards under test must
 *  handle it without inventing a success. */
function makeEmptyResponse(status: number, extraHeaders?: Record<string, string>): Response {
  return {
    ok: status >= 200 && status < 300,
    status,
    headers: new Headers({
      "content-type": "application/json",
      ...extraHeaders,
      "content-length": "0",
    }),
    json: async () => {
      throw new SyntaxError("Unexpected end of JSON input");
    },
    text: async () => "",
  } as unknown as Response;
}

/** Seeds stored auth so AuthProvider restores instantly (no refresh call). */
/**
 * Wave 19 lane 5: tokens persist MEMORY-ONLY in lib/api (httpOnly cookie
 * owns the refresh secret now) — tests seed through saveTokens (the same
 * public surface pages use), not the localStorage family, which saveTokens
 * clears on first write.
 */
export function seedAuthTokens(): void {
  saveTokens({
    access_token: "test-access",
    refresh_token: "test-refresh",
    session_id: "sess",
    expires_in: 900,
  });
}

/** Standard /api/v1/me answer matching MeResponse (owner-permissioned). */
export const ME_FIXTURE = {
  user_id: "00000000-0000-4000-8000-000000000001",
  org_id: "00000000-0000-4000-8000-000000000002",
  email: "owner@marula.test",
  display_name: "Owner",
  timezone: "UTC",
  permissions: ["special:manage_boards", "admin:edit"],
  roles: ["owner"],
};
