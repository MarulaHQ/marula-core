// resolveApiBaseUrl — the API origin the browser calls (issue 300).
//
// The hosted failure this pins: a page served from a normal hostname posted
// sign-in to http://localhost:8080 (the visitor's own machine) because the
// only fallback was the loopback dev default. Same-origin behind an ingress
// is the shape a published image must support, so a non-loopback host falls
// back to its own origin.
import { afterEach, describe, expect, it, vi } from "vitest";
import { resolveApiBaseUrl } from "../../lib/api";

const hosted = { hostname: "acme.marula.example", origin: "https://acme.marula.example" };
const loopback = { hostname: "localhost", origin: "http://localhost:3000" };

afterEach(() => {
  delete window.__MARULA_API_URL__;
  vi.unstubAllEnvs();
});

describe("resolveApiBaseUrl", () => {
  it("prefers the injected global over the env and the page origin", () => {
    window.__MARULA_API_URL__ = "https://api.override.example/";
    vi.stubEnv("NEXT_PUBLIC_API_URL", "https://env.example");
    expect(resolveApiBaseUrl(hosted)).toBe("https://api.override.example");
  });

  it("uses the page origin on a non-loopback host when nothing else is set", () => {
    vi.stubEnv("NEXT_PUBLIC_API_URL", "");
    expect(resolveApiBaseUrl(hosted)).toBe("https://acme.marula.example");
  });

  it("ignores the image's baked localhost env on a hosted page", () => {
    // deploy/Dockerfile.web defaults the build arg to http://localhost:8080.
    vi.stubEnv("NEXT_PUBLIC_API_URL", "http://localhost:8080");
    expect(resolveApiBaseUrl(hosted)).toBe("https://acme.marula.example");
  });

  it("keeps the localhost API port on a loopback dev host", () => {
    vi.stubEnv("NEXT_PUBLIC_API_URL", "");
    expect(resolveApiBaseUrl(loopback)).toBe("http://localhost:8080");
  });

  it("recognises the bracketed IPv6 loopback host", () => {
    vi.stubEnv("NEXT_PUBLIC_API_URL", "");
    expect(resolveApiBaseUrl(new URL("http://[::1]:3000"))).toBe("http://localhost:8080");
  });

  it("recognises the whole 127.0.0.0/8 loopback range", () => {
    vi.stubEnv("NEXT_PUBLIC_API_URL", "");
    expect(resolveApiBaseUrl(new URL("http://127.0.0.2:3000"))).toBe("http://localhost:8080");
  });

  it("still honours the build-time env between the two fallbacks", () => {
    vi.stubEnv("NEXT_PUBLIC_API_URL", "https://env.example/");
    expect(resolveApiBaseUrl(hosted)).toBe("https://env.example");
  });
});
