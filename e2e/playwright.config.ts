// Playwright E2E — Wave 14 lane 8 `p14-e2e-ci`.
//
// 10 core flows in BOTH themes: the `light` and `dark` projects run the same
// specs; every spec reads the theme through the harness fixture, and theme-
// specific assertions (dark parity) live in the flows that need them.
//
// Authenticated harness against the seeded demo env (marula seed-demo):
// tokens are seeded into localStorage per page — the same keys the app's
// AuthProvider reads — so specs exercise the real app bootstrap, not a mock.
//
// Local run (compose stack up + demo seeded):
//   pnpm exec playwright test --config=e2e/playwright.config.ts
import { defineConfig, devices } from "@playwright/test";
import { spawnSync } from "node:child_process";
import { readFileSync } from "node:fs";
import * as path from "node:path";
import { MAX_RETRIES } from "./helpers/budget";

// RUN-TIME env file written by scripts/e2e-stack.sh (p37-env-orchestration):
// per-run API/web ports + addresses. Loading it here kills the
// NEXT_PUBLIC_API_URL / port drift between manual boots and Playwright's
// webServer (report class 2): when the stack script produced the file, its
// values win; otherwise the historical defaults apply.
function loadStackEnv(): Record<string, string> {
  // resolved relative to THIS file (e2e/), independent of process cwd
  const dir = typeof __dirname !== "undefined" ? __dirname : process.cwd();
  try {
    const raw = readFileSync(path.join(dir, ".e2e-stack.env"), "utf8");
    const out: Record<string, string> = {};
    for (const line of raw.split("\n")) {
      const m = /^([A-Z0-9_]+)=(.*)$/.exec(line.trim());
      if (m) out[m[1]] = m[2];
    }
    return out;
  } catch {
    return {};
  }
}
const STACK_ENV = loadStackEnv();
// The config is the only reader of the stack file, but `helpers/api.ts` and
// `global-setup.ts` read `process.env` directly — so without this they dial the
// historical :8080 while the config points the webServer at the booted stack.
// Publish what was resolved; an explicit variable still wins.
for (const [key, value] of Object.entries(STACK_ENV)) process.env[key] ??= value;

const API_URL = STACK_ENV.E2E_API_URL ?? process.env.E2E_API_URL ?? "http://localhost:8080";
const WEB_PORT = STACK_ENV.E2E_WEB_PORT ?? process.env.E2E_WEB_PORT ?? "3000";
const WEB_URL = STACK_ENV.E2E_WEB_URL ?? process.env.E2E_WEB_URL ?? `http://localhost:${WEB_PORT}`;
const CI = Boolean(process.env.CI);

// Adopting a server that is already listening is OPT-IN (issue #260). Before
// this, `reuseExistingServer: !CI` made it the default, so a local run adopted
// whatever answered on `WEB_URL` — including another checkout's standalone
// build — and could pass while measuring a tree without the change. With the
// historical `:3000` fallback (no `e2e/.e2e-stack.env`), that neighbour is
// usually the frame every checkout's dev server wants.
//
// `E2E_ALLOW_REUSE=1` is the deliberate escape hatch, for a harness that
// started the bundle itself (scripts/p47-fidelity-audit.sh does). CI never
// reuses, as before: the runner owns its ports and adopting anything there
// would hide a broken boot.
const ALLOW_REUSE = process.env.E2E_ALLOW_REUSE === "1";

// True when a TCP listener accepts a connection on the URL's host:port. This
// has to run while the config module loads, because Playwright's webServer
// plugin (which answers "is this URL already used?") is set up BEFORE
// `globalSetup` — a later check would never explain the refusal. `net` has no
// synchronous form, so a one-shot child process does the probe; it needs no
// external tool, and it is skipped entirely when reuse is already allowed.
function urlAnswers(url: string): boolean {
  const probe = `
const net = require("node:net");
let u;
try { u = new URL(process.argv[1]); } catch { process.exit(1); }
const port = u.port ? Number(u.port) : (u.protocol === "https:" ? 443 : 80);
const sock = net.connect({ host: u.hostname, port });
sock.setTimeout(1000);
sock.once("connect", () => { sock.destroy(); process.exit(0); });
sock.once("timeout", () => { sock.destroy(); process.exit(1); });
sock.once("error", () => process.exit(1));
`;
  const res = spawnSync(process.execPath, ["-e", probe, url], { timeout: 3_000 });
  return res.status === 0;
}

// Playwright evaluates this file again inside each test WORKER, after its own
// webServer plugin has started the bundle for this run. Refusing there would
// reject the server Playwright just launched, so the probe runs only in the
// launching process. The worker entry sets TEST_WORKER_INDEX; the launcher and
// `--list` never do.
const IN_WORKER = process.env.TEST_WORKER_INDEX !== undefined;

if (!CI && !IN_WORKER && !ALLOW_REUSE && urlAnswers(WEB_URL)) {
  throw new Error(
    `[e2e] ${WEB_URL} already answers, and this run refuses to adopt a server it did not start.\n` +
      `      A green run against another checkout's build measures the wrong tree, so this is\n` +
      `      a failure rather than a pass. Either stop that process, or set E2E_ALLOW_REUSE=1\n` +
      `      to reuse it deliberately (a harness that started the bundle itself must set it).\n` +
      `      If this tree has no booted stack, run scripts/e2e-stack.sh up first so the env\n` +
      `      file names this run's own ports.`,
  );
}

export default defineConfig({
  testDir: "./flows",
  outputDir: "../test-results",
  testMatch: "**/*.spec.ts",
  globalSetup: "./global-setup.ts",
  // NOTE: the flake gate is NOT globalTeardown — Playwright flushes the
  // JSON report after teardown, so a teardown reader always sees nothing.
  // It runs as the post-test step (`node e2e/flake-gate.ts`) in CI and in
  // the `pnpm e2e` script.
  reporter: [
    ["list"],
    // Reporter paths resolve against THIS config file's dir (e2e/) — so
    // this lands at <repo>/e2e/test-results/report.json, which the
    // flake gate (cwd = repo root) reads as e2e/test-results/report.json.
    ["json", { outputFile: "test-results/report.json" }],
  ],
  // Flake budget: CI retries within the budget cap; the global teardown
  // fails the job if the number of retried tests exceeds the budget.
  retries: CI ? MAX_RETRIES : 0,
  // One worker: the flows share the seeded demo org's rows (same tickets,
  // same approvals queue). Parallel workers race on those rows and flake;
  // a deterministic gate beats a fast flaky one. Runtime stays ~3 min.
  workers: 1,
  timeout: 120_000,
  expect: { timeout: 15_000 },
  fullyParallel: true,
  forbidOnly: CI,
  use: {
    baseURL: WEB_URL,
    trace: "retain-on-failure",
    screenshot: "only-on-failure",
  },
  projects: [
    // The quality sweep owns its own widths and seeds its own theme, so the
    // base projects must not also pick up its specs (they used to match every
    // file under flows/).
    {
      name: "light",
      use: { ...devices["Desktop Chrome"] },
      testIgnore: ["flows/quality-*.spec.ts"],
    },
    {
      name: "dark",
      use: { ...devices["Desktop Chrome"] },
      testIgnore: ["flows/quality-*.spec.ts"],
    },
    // Wave 24 (leg C): the SHIPPED default presets ride the SAME flow
    // set as light/dark; arbitrary custom packs stay out of the matrix
    // (restyle-only manifests are enforced mechanically per-theme by
    // scripts/check-theme-packs.mjs instead). testIgnore keeps their
    // runtime scoped to the auth + settings + theme-matrix flows.
    {
      name: "warm-preset-light",
      use: { ...devices["Desktop Chrome"] },
      testMatch: [
        "flows/01-auth.spec.ts",
        "flows/10-settings.spec.ts",
        "flows/theme-matrix.spec.ts",
      ],
    },
    {
      name: "warm-preset-dark",
      use: { ...devices["Desktop Chrome"] },
      testMatch: [
        "flows/01-auth.spec.ts",
        "flows/10-settings.spec.ts",
        "flows/theme-matrix.spec.ts",
      ],
    },
    {
      name: "high-contrast-preset-light",
      use: { ...devices["Desktop Chrome"] },
      testMatch: [
        "flows/01-auth.spec.ts",
        "flows/10-settings.spec.ts",
        "flows/theme-matrix.spec.ts",
      ],
    },
    {
      name: "high-contrast-preset-dark",
      use: { ...devices["Desktop Chrome"] },
      testMatch: [
        "flows/01-auth.spec.ts",
        "flows/10-settings.spec.ts",
        "flows/theme-matrix.spec.ts",
      ],
    },
    // The breadth sweep. It is read-only and parallel-safe, so run it with
    // `--workers=4`. The interaction spec in this project self-skips unless
    // QUALITY_INTERACTIONS=1, which also requires its own stack run.
    {
      name: "quality",
      use: { ...devices["Desktop Chrome"] },
      testMatch: [
        "flows/quality-sweep.spec.ts",
        "flows/quality-collector.spec.ts",
        "flows/quality-interactions.spec.ts",
      ],
      fullyParallel: true,
    },
    // The account matrix logs in once per actor and mints users; it runs as
    // its own invocation so its auth traffic does not sit on top of the
    // sweep's ~200 logins (the stack rate-limits the auth endpoints).
    {
      name: "roles",
      use: { ...devices["Desktop Chrome"] },
      testMatch: ["flows/quality-roles.spec.ts"],
      fullyParallel: true,
    },
  ],
  // Production build served standalone (apps/web uses output:"standalone";
  // `next start` does NOT serve it). Build first with NEXT_PUBLIC_API_URL
  // set, then copy .next/static + public into the standalone root (Next does
  // not copy them itself). `pnpm e2e:build-web` does all three steps.
  webServer: {
    command: `sh -c 'cd "${process.cwd()}/apps/web" && HOSTNAME=127.0.0.1 PORT=${WEB_PORT} node .next/standalone/apps/web/server.js'`,
    url: WEB_URL,
    reuseExistingServer: !CI && ALLOW_REUSE,
    timeout: 120_000,
    env: { NEXT_PUBLIC_API_URL: API_URL },
  },
  metadata: { apiUrl: API_URL, webUrl: WEB_URL },
});
