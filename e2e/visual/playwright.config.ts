// Visual regression baselines — the 16 chosen states, light and dark.
//
// This is a SECOND Playwright config, not a project in `e2e/playwright.config.ts`:
// the comparator self-test (`self-test.config.ts`) has to run with no stack and
// no web server, and a config-level `webServer` cannot be switched off per
// project. The flow suite also owns its own report and flake gate, which a
// pixel comparison must not feed (a baseline that fails is not a flake).
//
// What decides the pixels:
//   - one test per state per theme, one fresh browser context per test;
//   - the state's own viewport, not a resize after load, so a media query is
//     measured where the page first laid out;
//   - `maxDiffPixels: 0` and `threshold: 0` (the per-state escape hatch lives
//     in lib/states.ts, and it must carry a written reason);
//   - animations disabled and the caret hidden by Playwright;
//   - the clock pinned for the duration of each test (see lib/visual.ts);
//   - `document.fonts.ready` plus a settled main region before capture.
//
// Platforms: Playwright suffixes a snapshot with the platform. The path
// template below puts each platform in its own directory, so a macOS run
// writes `__screenshots__/darwin/**` and can never touch the committed
// `__screenshots__/linux/**` set. Linux is the CI truth: the `visual` job in
// .github/workflows/e2e.yml runs on ubuntu-24.04.
//
// Local run (stack up, web built):
//   pnpm exec playwright test --config=e2e/visual/playwright.config.ts
// Write baselines for THIS platform only (review the diff like code):
//   pnpm e2e:visual:update
import { defineConfig, devices } from "@playwright/test";
import { readFileSync } from "node:fs";
import * as path from "node:path";

// scripts/e2e-stack.sh writes per-run ports here. Same contract as the flow
// suite's config: the file's values win, explicit env still wins over them,
// and `helpers/api.ts` dials `process.env` — so publish what was resolved
// before any worker imports it.
function loadStackEnv(): Record<string, string> {
  const dir = typeof __dirname !== "undefined" ? __dirname : process.cwd();
  try {
    const raw = readFileSync(path.join(dir, "..", ".e2e-stack.env"), "utf8");
    const out: Record<string, string> = {};
    for (const line of raw.split("\n")) {
      const match = /^([A-Z0-9_]+)=(.*)$/.exec(line.trim());
      if (match) out[match[1]] = match[2];
    }
    return out;
  } catch {
    return {};
  }
}
const STACK_ENV = loadStackEnv();
for (const [key, value] of Object.entries(STACK_ENV)) process.env[key] ??= value;

const API_URL = STACK_ENV.E2E_API_URL ?? process.env.E2E_API_URL ?? "http://localhost:8080";
const WEB_PORT = STACK_ENV.E2E_WEB_PORT ?? process.env.E2E_WEB_PORT ?? "3000";
const WEB_URL = STACK_ENV.E2E_WEB_URL ?? process.env.E2E_WEB_URL ?? `http://localhost:${WEB_PORT}`;
const CI = Boolean(process.env.CI);

// Deterministic raster, not a looser comparison. Two Chromium launches painted
// a stroke that crosses a raster-tile seam with one unit of antialiasing
// difference, which is invisible to a reader and fatal to a zero-threshold
// comparison. Partial raster reuses tiles painted before the mask mutation and
// the seam then moves between runs; Skia's CPU-specific fast paths are chosen
// per process. Both flags are raster determinism only: `maxDiffPixels` stays 0
// and `threshold` stays 0.
const LAUNCH_OPTIONS = {
  args: ["--disable-partial-raster", "--disable-skia-runtime-opts"],
};

export default defineConfig({
  testDir: ".",
  // Only the state specs. `self-test/` belongs to self-test.config.ts.
  testMatch: "specs/**/*.spec.ts",
  outputDir: "../test-results/visual",
  // `{platform}` is the whole platform policy: a darwin run writes darwin/
  // and leaves a committed linux/ set alone. `{projectName}` is the theme.
  snapshotPathTemplate: "{testDir}/__screenshots__/{platform}/{projectName}/{arg}{ext}",
  // Same fast-fail as the flow suite: wait for health + the demo login before
  // the first state, rather than 16 states failing on the same missing stack.
  globalSetup: "../global-setup.ts",
  // One worker: every state logs in as the same seeded owner and shares the
  // demo org's rows. Parallel workers would race the auth gate and the one
  // user whose preferences the fixture resets.
  workers: 1,
  fullyParallel: false,
  // A pixel comparison is not retried. A real diff fails twice; a render that
  // only settles on the second attempt is nondeterminism this suite exists to
  // report, not to hide.
  retries: 0,
  forbidOnly: CI,
  timeout: 90_000,
  expect: {
    timeout: 15_000,
    toHaveScreenshot: {
      // Any pixel outside the tolerance fails: a one-pixel shift in the shell
      // moves thousands of pixels, and a one-pixel shift of one glyph moves
      // enough that maxDiffPixels 0 catches it.
      maxDiffPixels: 0,
      threshold: 0,
      animations: "disabled",
      caret: "hide",
      scale: "css",
    },
  },
  // Both reporters: the list for the log, the HTML report because it is where
  // the expected/actual/diff triple is readable next to each other.
  reporter: [
    ["list"],
    ["html", { outputFolder: "../test-results/visual-report", open: "never" }],
  ],
  use: {
    baseURL: WEB_URL,
    trace: "retain-on-failure",
    // The screenshot is the record; Playwright's own failure screenshot would
    // only duplicate it.
    screenshot: "off",
    video: "off",
  },
  projects: [
    {
      name: "light",
      use: {
        ...devices["Desktop Chrome"],
        launchOptions: LAUNCH_OPTIONS,
        viewport: { width: 1440, height: 900 },
        deviceScaleFactor: 1,
        locale: "en-US",
        timezoneId: "UTC",
        colorScheme: "light",
        reducedMotion: "reduce",
      },
    },
    {
      name: "dark",
      use: {
        ...devices["Desktop Chrome"],
        launchOptions: LAUNCH_OPTIONS,
        viewport: { width: 1440, height: 900 },
        deviceScaleFactor: 1,
        locale: "en-US",
        timezoneId: "UTC",
        colorScheme: "dark",
        reducedMotion: "reduce",
      },
    },
  ],
  // The same production standalone bundle the flow suite serves. Building it
  // is `pnpm e2e:build-web`; this config never builds.
  webServer: {
    command: `sh -c 'cd "${process.cwd()}/apps/web" && HOSTNAME=127.0.0.1 PORT=${WEB_PORT} node .next/standalone/apps/web/server.js'`,
    url: WEB_URL,
    // Adoption is opt-in, for the reason recorded in the flow config (issue
    // #260): a green comparison against another checkout's build measures the
    // wrong tree. A taken port fails loudly instead.
    reuseExistingServer: !CI && process.env.E2E_ALLOW_REUSE === "1",
    timeout: 120_000,
    env: { NEXT_PUBLIC_API_URL: API_URL },
  },
  metadata: { apiUrl: API_URL, webUrl: WEB_URL },
});
