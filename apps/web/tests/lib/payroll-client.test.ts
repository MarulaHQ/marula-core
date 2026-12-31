// Unit tests for the manual payroll fetch client: mutations must keep the
// JSON content-type alongside auth and accept headers (a body without it is
// a 415), and the request payload must carry the idempotency key verbatim.
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { payrollApi } from "../../lib/payroll";
import { seedAuthTokens } from "../helpers/mock-api";

describe("payrollApi mutations", () => {
  beforeEach(() => {
    seedAuthTokens();
  });

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it("sends content-type, accept and bearer headers on createRun", async () => {
    const fetchMock = vi.fn(
      async (_input: RequestInfo | URL, _init?: RequestInit) =>
        new Response(JSON.stringify({ id: "run-1", status: "ready" }), {
          status: 200,
          headers: { "content-type": "application/json" },
        }),
    );
    vi.stubGlobal("fetch", fetchMock);

    const body = {
      connection_id: "90000000-0000-4000-8000-000000000001",
      period_from: "2026-03-01",
      period_to: "2026-03-15",
      idempotency_key: "key-123",
    };
    const result = await payrollApi.createRun(body);

    expect(result.ok).toBe(true);
    expect(fetchMock).toHaveBeenCalledTimes(1);
    const call = fetchMock.mock.calls[0];
    if (!call) throw new Error("expected a fetch call");
    const [url, init] = call;
    if (!init) throw new Error("expected request init");
    expect(url).toContain("/api/v1/org/payroll/runs");
    expect(init.method).toBe("POST");
    const headers = new Headers(init.headers);
    expect(headers.get("content-type")).toBe("application/json");
    expect(headers.get("accept")).toBe("application/json");
    expect(headers.get("authorization")).toBe("Bearer test-access");
    expect(JSON.parse(String(init.body))).toEqual(body);
  });

  it("keeps content-type on mapping PUTs as well", async () => {
    const fetchMock = vi.fn(
      async (_input: RequestInfo | URL, _init?: RequestInit) =>
        new Response(JSON.stringify({ mapping_version: 2 }), {
          status: 200,
          headers: { "content-type": "application/json" },
        }),
    );
    vi.stubGlobal("fetch", fetchMock);

    await payrollApi.putWorkerMapping(
      "90000000-0000-4000-8000-000000000001",
      "00000000-0000-4000-8000-000000000001",
      { provider_worker_id: "EMP-1" },
    );

    const call = fetchMock.mock.calls[0];
    if (!call) throw new Error("expected a fetch call");
    const [, init] = call;
    if (!init) throw new Error("expected request init");
    expect(init.method).toBe("PUT");
    expect(new Headers(init.headers).get("content-type")).toBe("application/json");
  });

  it("maps a 403 response to the forbidden contract", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => new Response(null, { status: 204 })),
    );
    // sanity: a bodyless success still completes
    const removed = await payrollApi.deleteWorkerMapping("conn-1", "user-1");
    if (!removed.ok) throw new Error("expected a bodyless 204 success");
    expect(removed.status).toBe(204);
    expect(removed.data).toBeNull();

    vi.stubGlobal(
      "fetch",
      vi.fn(async () =>
        new Response(JSON.stringify({ error: { message: "payroll is limited" } }), {
          status: 403,
          headers: { "content-type": "application/json" },
        }),
      ),
    );
    const denied = await payrollApi.createRun({
      connection_id: "90000000-0000-4000-8000-000000000001",
      period_from: "2026-03-01",
      period_to: "2026-03-15",
      idempotency_key: "k",
    });
    if (denied.ok) throw new Error("expected a forbidden failure");
    expect(denied.status).toBe(403);
    expect(denied.forbidden).toBe(true);
    expect(denied.message).toBe("payroll is limited");
  });

  it("maps a rejected fetch to the transport-failure contract", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => {
        throw new TypeError("network down");
      }),
    );
    const result = await payrollApi.listRuns({ limit: 10, offset: 0 });
    if (result.ok) throw new Error("expected a transport failure");
    expect(result.status).toBe(0);
    expect(result.forbidden).toBe(false);
    expect(result.message).toMatch(/could not be reached/i);
  });

  it("treats an unreadable 2xx JSON body as an ambiguous failure", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => new Response("{not-json", { status: 200 })),
    );
    const result = await payrollApi.createRun({
      connection_id: "90000000-0000-4000-8000-000000000001",
      period_from: "2026-03-01",
      period_to: "2026-03-15",
      idempotency_key: "k",
    });
    if (result.ok) throw new Error("expected an ambiguous failure");
    expect(result.status).toBe(0);
    expect(result.forbidden).toBe(false);
    expect(result.message).toMatch(/response was interrupted/i);
  });
});
