// Envelope mutation boundary: an older server's empty 404/405 for a route
// added later must read as an unsupported endpoint, while a structured error
// envelope (e.g. not_found) stays a normal refusal.
import { describe, expect, it } from "vitest";
import { isUnsupportedEndpoint } from "../../lib/envelope-write";

describe("isUnsupportedEndpoint", () => {
  it("recognizes an unstructured 404 or 405 from an older server", () => {
    expect(isUnsupportedEndpoint({ ok: false, status: 405 })).toBe(true);
    expect(isUnsupportedEndpoint({ ok: false, status: 404 })).toBe(true);
  });

  it("does not treat a structured not-found response as a missing route", () => {
    expect(
      isUnsupportedEndpoint({
        ok: false,
        status: 404,
        reason: "not_found",
        message: "not found",
        structuredError: true,
      }),
    ).toBe(false);
  });

  it("leaves other statuses and successes alone", () => {
    expect(isUnsupportedEndpoint({ ok: false, status: 409 })).toBe(false);
    expect(isUnsupportedEndpoint({ ok: true, status: 200 })).toBe(false);
  });
});
