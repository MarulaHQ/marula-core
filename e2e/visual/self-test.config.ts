// The comparator self-test — no stack, no web server, no API.
//
// It renders two committed static pages (a reference grid and a clone shifted
// by exactly one pixel) and proves the pixel comparator does what this suite
// depends on: the reference matches its committed baseline, and the shifted
// clone fails against that same baseline. That is what makes the lane
// verifiable before a demo stack exists.
//
// Platform policy, the one exception: the real state baselines are split per
// platform, but this fixture's baseline is not. The fixture contains no text,
// no gradients, no radii and no shadows — only integer-positioned solid fills
// and one 1px border — which Chromium rasterizes identically on macOS and
// Linux. Keeping one baseline means the self-test runs green on a contributor
// machine and in CI without a platform-specific capture step. If a future
// fixture needs text, give it `{platform}` in the template instead of relaxing
// the comparison.
import { defineConfig, devices } from "@playwright/test";

export default defineConfig({
  testDir: "./self-test",
  testMatch: "*.spec.ts",
  outputDir: "../test-results/visual-self-test",
  // No `{platform}` on purpose (see the header). No `{projectName}` either:
  // there is one project.
  snapshotPathTemplate: "{testDir}/__screenshots__/{arg}{ext}",
  workers: 1,
  fullyParallel: false,
  retries: 0,
  forbidOnly: Boolean(process.env.CI),
  timeout: 30_000,
  expect: {
    timeout: 10_000,
    toHaveScreenshot: {
      maxDiffPixels: 0,
      threshold: 0,
      animations: "disabled",
      caret: "hide",
      scale: "css",
    },
  },
  reporter: "list",
  use: {
    ...devices["Desktop Chrome"],
    viewport: { width: 480, height: 320 },
    deviceScaleFactor: 1,
    locale: "en-US",
    timezoneId: "UTC",
    colorScheme: "light",
    reducedMotion: "reduce",
  },
});
