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
});
