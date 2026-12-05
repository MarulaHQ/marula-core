/// <summary>
/// Vitest config: jsdom for component tests; token tests run in node env via per-file pragma.
/// </summary>
import { defineConfig } from "vitest/config";

export default defineConfig({
  test: {
    environment: "jsdom",
    globals: true,
    setupFiles: ["./tests/setup.ts"],
    include: ["tests/**/*.test.?(c|m)[jt]s?(x)"],
    // Coverage trend line (testing strategy Phase 0). Tests and the setup file
    // live under tests/, outside the include set, so nothing test-only counts
    // as source.
    coverage: {
      provider: "v8",
      reporter: ["text", "lcov", "json-summary"],
      reportsDirectory: "./coverage",
      include: ["src/**/*.{ts,tsx}"],
      exclude: ["**/*.test.{ts,tsx}", "**/*.spec.{ts,tsx}", "**/*.d.ts"],
    },
  },
});
