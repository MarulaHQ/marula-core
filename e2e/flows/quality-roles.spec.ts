// The UI account matrix: what each shipped role actually gets.
//
// One test per preset actor. Each opens every static staff route and asserts
// one of the outcomes the strategy allows: the page, or a typed refusal. A
// blank shell, a 5xx, a session that fell back to /login, or a refusal that the
// fixture says should not happen all fail the run.
//
// The rail is role-blind by design (see rail-model.ts and settings/ia.ts), so
// this spec asserts the same sections for every actor instead of pretending the
// nav filters. The difference between roles lives behind the nav, which is what
// the route sweep and the denial fixture measure.
//
// Mutating setup: this spec mints one user per unseeded preset through the
// admin API. It runs against the quality stack, and every email is per worker so
// parallel workers do not collide.
import { test, expect, type BrowserContext, type Page } from "@playwright/test";
import { writeFileSync } from "node:fs";
import * as path from "node:path";
import { API_URL, WEB_URL, apiLogin } from "../helpers/api";
import { loginContext, pinRefresh, seedAuth } from "../helpers/harness";
import { suppressAutoTours } from "../helpers/tours";
import { evidenceDir } from "../helpers/evidence";
import { SURFACES } from "../quality/surface-inventory";
import {
  DENIAL_PATTERN,
  DENIED_ROUTES,
  ROLE_ACTORS,
  ROLE_SWEEP_SKIP,
  type RoleActor,
} from "../quality/roles";
import type { Finding } from "../quality/findings";
import {
  AFFORDANCE_BASELINE,
  SURFACE_ACTIONS,
  affordanceKey,
  validateAffordanceBaseline,
  type ActionLocator,
} from "../quality/actions";
import { installQuarantine } from "../helpers/quarantine";

installQuarantine(test);

const DEMO_PASSWORD = "demo-password-123";
const ROUTES = SURFACES.filter(
  (surface) => !surface.dynamic && surface.auth === "staff" && !ROLE_SWEEP_SKIP.has(surface.path),
);
/** The shipped rail is role-blind (rail-model.ts): every actor sees these. */
const EXPECTED_RAIL = [
  "/today",
  "/tickets",
  "/clients",
  "/assets",
  "/stock",
  "/purchasing",
  "/automations",
  "/kb",
  "/reports",
  "/settings",
];

/** Scratch accounts are unique to this run: an interrupted setup cannot leave a
 *  pending invitation that a later run mistakes for a usable account. */
const runId = `${process.pid}-${Math.random().toString(36).slice(2, 8)}`;
const mintedEmails: string[] = [];
/** A real invoice number from the demo org, so the leak check cannot pass
 *  merely because the org has no invoices. */
let invoiceNumber: string | null = null;

function matrixEmail(actor: RoleActor): string {
  return `matrix-${actor.id}-${runId}@example.test`;
}

async function mintActor(actor: RoleActor, ownerToken: string): Promise<void> {
  const email = matrixEmail(actor);
  const invite = await fetch(`${API_URL}/api/v1/org/users`, {
    method: "POST",
    headers: { "content-type": "application/json", authorization: `Bearer ${ownerToken}` },
    body: JSON.stringify({
      email,
      display_name: actor.label,
      role: actor.preset,
      timezone: "UTC",
      idempotency_key: crypto.randomUUID(),
    }),
  });
  expect(invite.status, `invite ${actor.id}`).toBe(200);
  mintedEmails.push(email);
  const inviteBody = (await invite.json()) as { invite?: { setup_token?: string } };
  const setupToken = inviteBody.invite?.setup_token;
  expect(setupToken, `setup token for ${actor.id}`).toBeTruthy();

  // The setup token stays valid until it is used, so a transient failure can be
  // retried without leaving the account half-made.
  let acceptNote = "";
  let accepted = false;
  for (let attempt = 0; attempt < 3 && !accepted; attempt += 1) {
    const accept = await fetch(`${API_URL}/api/v1/org/users/accept-invite`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ token: setupToken, password: DEMO_PASSWORD, timezone: "UTC" }),
    });
    acceptNote = `${accept.status} ${await accept.text()}`;
    accepted = accept.ok;
    if (!accepted) await new Promise((resolve) => setTimeout(resolve, 1_000));
  }
  expect(accepted, `accept invite ${actor.id}: ${acceptNote}`).toBe(true);
}

test.afterAll(async () => {
  if (mintedEmails.length === 0) return;
  // There is no member-delete endpoint, so cleanup is deactivation. The emails
  // are unique per run, so a failure here strands nothing that a later run uses.
  const owner = await apiLogin();
  const list = await fetch(`${API_URL}/api/v1/org/users?limit=200`, {
    headers: { authorization: `Bearer ${owner.access_token}` },
  });
  if (!list.ok) return;
  const body = (await list.json()) as { users?: Array<{ id: string; email: string }> };
  const mine = new Set(mintedEmails);
  for (const user of body.users ?? []) {
    if (!mine.has(user.email)) continue;
    await fetch(`${API_URL}/api/v1/org/users/${user.id}/status`, {
      method: "PATCH",
      headers: { "content-type": "application/json", authorization: `Bearer ${owner.access_token}` },
      body: JSON.stringify({ active: false }),
    });
  }
});

async function firstInvoiceNumber(accessToken: string): Promise<string | null> {
  const response = await fetch(`${API_URL}/api/v1/invoices`, {
    headers: { authorization: `Bearer ${accessToken}` },
  });
  if (!response.ok) return null;
  const rows = (await response.json()) as Array<{ number?: string }>;
  return Array.isArray(rows) ? (rows[0]?.number ?? null) : null;
}

/** Bill one client's unbilled work in the last 90 days and return the first
 *  issued number, or null when there is nothing billable. Scoping to the first
 *  candidate's client keeps the run from sweeping the whole org. */
async function createInvoiceRun(accessToken: string): Promise<string | null> {
  const headers = { authorization: `Bearer ${accessToken}` };
  // The candidate feed lists billable cost lines and expenses only; a
  // time-and-materials org can have unbilled time and an empty feed. Fall back
  // to the first client so the run still has a scope, and let an empty run say
  // whether there was work to bill.
  const candidates = await fetch(`${API_URL}/api/v1/invoice-candidates`, { headers });
  let clientId: string | undefined;
  if (candidates.ok) {
    const rows = (await candidates.json()) as Array<{ client_id?: string }>;
    clientId = rows[0]?.client_id;
  }
  if (clientId === undefined) {
    const clients = await fetch(`${API_URL}/api/v1/clients`, { headers });
    if (!clients.ok) return null;
    const rows = (await clients.json()) as Array<{ id?: string }>;
    clientId = rows[0]?.id;
  }
  if (clientId === undefined) return null;
  const to = new Date();
  const from = new Date(to.getTime() - 90 * 24 * 60 * 60 * 1000);
  const iso = (date: Date) => date.toISOString().slice(0, 10);
  const response = await fetch(`${API_URL}/api/v1/billing/invoice-runs`, {
    method: "POST",
    headers: { ...headers, "content-type": "application/json" },
    body: JSON.stringify({
      from: iso(from),
      to: iso(to),
      client_id: clientId,
      due_in_days: 30,
      idempotency_key: crypto.randomUUID(),
    }),
  });
  if (!response.ok) return null;
  const body = (await response.json()) as { invoices?: Array<{ invoice?: { number?: string } }> };
  return body.invoices?.[0]?.invoice?.number ?? null;
}

test.beforeAll(async () => {
  const owner = await apiLogin();
  for (const actor of ROLE_ACTORS) {
    if (actor.seeded) continue;
    await mintActor(actor, owner.access_token);
  }
  invoiceNumber = await firstInvoiceNumber(owner.access_token);
  if (invoiceNumber === null) {
    // An org with no invoice row still needs one for the leak check. The run is
    // the only door that creates invoices, so bill whatever is unbilled.
    invoiceNumber = await createInvoiceRun(owner.access_token);
  }
});

function emailFor(actor: RoleActor): string {
  return actor.demoEmail ?? matrixEmail(actor);
}

interface RouteOutcome {
  route: string;
  status: number;
  landed: string;
  denied: boolean;
  textLength: number;
  consoleErrors: string[];
}

/** Readiness: the shell renders before the page's own data, so "main has
 *  text" is true while a permission refusal or a table is still on the wire.
 *  Record every fetch and only sample after the last one answers and a quiet
 *  gap follows. `fetch` resolves at headers, so a stream clears the wait. */
async function trackNetwork(page: Page): Promise<void> {
  await page.addInitScript(() => {
    type Net = { last: number; pending: Map<number, number> };
    const net: Net = { last: Date.now(), pending: new Map() };
    (window as unknown as { __qualityNet?: Net }).__qualityNet = net;
    const call = window.fetch;
    let next = 0;
    window.fetch = (...args: Parameters<typeof fetch>) => {
      const id = (next += 1);
      net.last = Date.now();
      net.pending.set(id, Date.now());
      const pending = call(...args);
      const stamp = () => {
        net.pending.delete(id);
        net.last = Date.now();
      };
      void pending.then(stamp, stamp);
      return pending;
    };
  });
}

/** True when the route has no request in flight and 400 ms have passed since
 *  the last one. Passed as `denialSource`/`invoice` through evaluate args. */
const READY = ({ denialSource, invoice }: { denialSource: string | null; invoice: boolean }) => {
  const net = (
    window as unknown as { __qualityNet?: { last: number; pending: Map<number, number> } }
  ).__qualityNet;
  if (net !== undefined) {
    if (net.pending.size > 0) return false;
    if (Date.now() - net.last < 400) return false;
  }
  const main = document.querySelector("main, [role=main]");
  const text = main?.textContent ?? "";
  if (denialSource !== null) {
    return (
      main?.querySelector("[data-testid=settings-not-available]") !== null ||
      new RegExp(denialSource, "i").test(text)
    );
  }
  if (invoice) return /INV-\d+/i.test(text);
  return text.trim().length >= 40;
};

for (const actor of ROLE_ACTORS) {
  test(`${actor.id} — ${actor.label}`, async ({ browser }) => {
    test.setTimeout(240_000);
    const ctx = await browser.newContext({ baseURL: WEB_URL, viewport: { width: 1440, height: 900 } });
    try {
      const page = await ctx.newPage();
      await trackNetwork(page);
      const email = emailFor(actor);
      const tokens = await loginContext(ctx, email);
      // ~94 hard loads per actor would rotate the refresh cookie once per
      // document and arm the auth gate; replay the token instead. See
      // pinRefresh.
      await pinRefresh(ctx, "/api/v1/auth/refresh", tokens, () => loginContext(ctx, email));
      await seedAuth(page, tokens, "light", null);
      // The role matrix is not a tour test. Suppress tours per context, not on
      // the shared account: four workers would race on that row.
      await suppressAutoTours(page);

      const findings: Finding[] = [];
      const outcomes: RouteOutcome[] = [];
      let billingText: string | undefined;

      for (const route of ROUTES) {
        let consoleErrors: string[] = [];
        const onConsole = (msg: { type: () => string; text: () => string }) => {
          if (msg.type() === "error") consoleErrors.push(msg.text());
        };
        const onPageError = (error: Error) => consoleErrors.push(`${error.name}: ${error.message}`);
        const serverErrors: string[] = [];
        const onResponse = (res: { status: () => number; url: () => string }) => {
          if (res.status() >= 500) serverErrors.push(`${res.status()} ${new URL(res.url()).pathname}`);
        };
        page.on("console", onConsole as never);
        page.on("pageerror", onPageError);
        page.on("response", onResponse);

        const response = await page
          .goto(route.path, { waitUntil: "domcontentloaded", timeout: 30_000 })
          .catch(() => null);
        await page.locator("main, [role=main]").first().waitFor({ timeout: 6_000 }).catch(() => {});
        const expectedDenial = (DENIED_ROUTES[actor.id] ?? []).includes(route.path);
        const ownerBilling = actor.id === "owner" && route.path === "/billing";
        // The shell is not the page: wait for the content this check reads.
        // A refusal arrives after the shell, the invoice table after its
        // fetch, and a cold data route can take seconds behind four workers.
        // The bound is generous because a timeout is reported, not retried.
        const settled = await page
          .waitForFunction(
            READY,
            { denialSource: expectedDenial ? DENIAL_PATTERN.source : null, invoice: ownerBilling },
            { timeout: 15_000, polling: 100 },
          )
          .then(() => true)
          .catch(() => false);
        if (!settled) {
          const pending = await page
            .evaluate(() => (window as unknown as { __qualityNet?: { pending: Map<number, number> } }).__qualityNet?.pending.size ?? 0)
            .catch(() => 0);
          if (pending > 0) {
            findings.push({
              check: "role-slow-load",
              severity: "error",
              selector: route.path,
              message: `${actor.id} ${route.path} still had ${pending} request(s) in flight after 15 s`,
            });
          }
        }

        page.off("console", onConsole as never);
        page.off("pageerror", onPageError);
        page.off("response", onResponse);

        const status = response?.status() ?? 0;
        const landed = new URL(page.url()).pathname;
        const main = page.locator("main, [role=main]").first();
        const hasMain = (await main.count().catch(() => 0)) > 0;
        // Navigation chrome is not the page. Measure the settled route content.
        const text = hasMain ? await main.innerText().catch(() => "") : "";
        if (route.path === "/billing") billingText = text;
        const denied =
          (await page.getByTestId("settings-not-available").count().catch(() => 0)) > 0 ||
          DENIAL_PATTERN.test(text);

        outcomes.push({ route: route.path, status, landed, denied, textLength: text.trim().length, consoleErrors });

        const label = `${actor.id} ${route.path}`;
        if (!response) {
          findings.push({ check: "role-http-error", severity: "error", selector: route.path, message: `${label} produced no document response` });
        } else if (status >= 400) {
          findings.push({ check: "role-http-error", severity: "error", selector: route.path, message: `${label} returned ${status}` });
        }
        if (landed === "/login") {
          findings.push({ check: "role-session-lost", severity: "error", selector: route.path, message: `${label} fell back to /login` });
        }
        if (serverErrors.length > 0) {
          findings.push({
            check: "role-server-error",
            severity: "error",
            selector: route.path,
            message: `${label} saw ${serverErrors.length} API 5xx: ${serverErrors.slice(0, 3).join(", ")}`,
          });
        }
        if (!hasMain) {
          findings.push({ check: "role-blank-surface", severity: "error", selector: route.path, message: `${label} rendered no main landmark` });
        }
        if (expectedDenial && !denied) {
          findings.push({ check: "role-missing-denial", severity: "error", selector: route.path, message: `${label} should render a typed refusal` });
        }
        if (!expectedDenial && denied) {
          findings.push({ check: "role-unexpected-denial", severity: "error", selector: route.path, message: `${label} rendered a refusal the fixture does not expect` });
        }
        if (hasMain && !denied && text.trim().length < 40 && landed !== "/login") {
          findings.push({ check: "role-blank-surface", severity: "error", selector: route.path, message: `${label} rendered a blank shell` });
        }
      }

      const rail = await page
        .$$eval('a[data-testid^="rail-"]', (links) =>
          links.map((link) => new URL((link as HTMLAnchorElement).href).pathname).sort(),
        )
        .catch(() => [] as string[]);
      const expectedRail = [...EXPECTED_RAIL].sort();
      if (rail.join(",") !== expectedRail.join(",")) {
        findings.push({
          check: "role-rail-drift",
          severity: "error",
          selector: "nav",
          message: `${actor.id} rail is ${rail.join(", ")}`,
        });
      }

      // The stack's deterministic seed carries invoices; if it ever stops, one
      // actor says so instead of eight. There is no API that creates an invoice
      // directly (the run is the only door), so the seed is the fixture.
      if (actor.id === "owner" && invoiceNumber === null) {
        findings.push({ check: "role-fixture-missing", severity: "warn", selector: "/billing", message: "the demo org has no invoice and no unbilled work to create one from" });
      } else if (invoiceNumber !== null) {
        if (actor.id === "owner" && !billingText?.includes(invoiceNumber)) {
          findings.push({ check: "role-fixture-missing", severity: "error", selector: "/billing", message: `owner billing does not show ${invoiceNumber}` });
        } else if (actor.id === "technician") {
          const leaked = billingText?.match(/INV-\d+/gi) ?? [];
          if (leaked.length > 0) {
            findings.push({ check: "role-data-leak", severity: "error", selector: "/billing", message: `technician billing shows ${leaked.join(", ")}` });
          }
        }
      }

      writeFileSync(
        path.join(evidenceDir("quality"), `roles-${actor.id}.json`),
        `${JSON.stringify({ actor: actor.id, preset: actor.preset, generated: new Date().toISOString(), routes: outcomes, findings }, null, 2)}\n`,
      );

      // The policy mirrors the sweep's: an error blocks, a warn is recorded in
      // the evidence and does not fail the matrix.
      const errors = findings.filter((finding) => finding.severity === "error");
      expect(errors, `${actor.id} findings:\n${errors.map((f) => `${f.selector}: ${f.message}`).join("\n")}`).toEqual([]);
    } finally {
      await ctx.close();
    }
  });
}

interface PortalTokens {
  access_token: string;
  refresh_token: string;
  session_id: string;
  expires_in: number;
}

async function portalLogin(ctx: BrowserContext): Promise<PortalTokens> {
  // Portal login has its own gate kind but shares the per-IP limiter. A flow
  // that runs after other auth traffic can see 401/429; retry with a bound.
  let last = "";
  for (let attempt = 0; attempt < 12; attempt += 1) {
    const response = await ctx.request.post(`${API_URL}/api/v1/portal/login`, {
      data: { email: "portal@acme.demo", password: DEMO_PASSWORD },
    });
    if (response.ok()) return (await response.json()) as PortalTokens;
    last = `${response.status()} ${await response.text()}`;
    if (response.status() !== 401 && response.status() !== 429) break;
    await new Promise((resolve) => setTimeout(resolve, 3_000));
  }
  throw new Error(`seeded portal login failed: ${last}`);
}

test("portal contact — every static portal route @surface:sweep", async ({ browser }) => {
  test.setTimeout(120_000);
  const ctx = await browser.newContext({ baseURL: WEB_URL, viewport: { width: 1440, height: 900 } });
  try {
    const tokens = await portalLogin(ctx);
    // Same hard-load rotation storm as the staff matrix; replay the pair.
    await pinRefresh(ctx, "/api/v1/portal/refresh", tokens, () => portalLogin(ctx));

    const page = await ctx.newPage();
    await trackNetwork(page);
    const pageErrors: string[] = [];
    page.on("response", (res) => {
      if (res.status() >= 500) pageErrors.push(`${res.status()} ${new URL(res.url()).pathname}`);
    });
    const routes = SURFACES.filter(
      (surface) => !surface.dynamic && surface.auth === "portal" && surface.path !== "/portal/login",
    );
    expect(routes.length).toBeGreaterThan(4);

    const failures: string[] = [];
    for (const route of routes) {
      const response = await page
        .goto(route.path, { waitUntil: "domcontentloaded", timeout: 30_000 })
        .catch(() => null);
      await page.locator("main, [role=main]").first().waitFor({ timeout: 6_000 }).catch(() => {});
      const settled = await page
        .waitForFunction(READY, { denialSource: null, invoice: false }, { timeout: 15_000, polling: 100 })
        .then(() => true)
        .catch(() => false);
      if (!settled) {
        const pending = await page
          .evaluate(() => (window as unknown as { __qualityNet?: { pending: Map<number, number> } }).__qualityNet?.pending.size ?? 0)
          .catch(() => 0);
        if (pending > 0) failures.push(`${route.path} still had ${pending} request(s) in flight after 15 s`);
      }
      const landed = new URL(page.url()).pathname;
      const main = page.locator("main, [role=main]").first();
      const hasMain = (await main.count().catch(() => 0)) > 0;
      const text = hasMain ? await main.innerText().catch(() => "") : "";
      if (!response) failures.push(`${route.path} produced no document response`);
      else if (response.status() >= 400) failures.push(`${route.path} returned ${response.status()}`);
      if (landed === "/portal/login") failures.push(`${route.path} fell back to the portal login`);
      if (!hasMain) failures.push(`${route.path} rendered no main landmark`);
      else if (text.trim().length < 40 && landed !== "/portal/login") failures.push(`${route.path} rendered a blank shell`);
      const seen = pageErrors.splice(0);
      if (seen.length > 0) failures.push(`${route.path} saw API 5xx: ${seen.slice(0, 3).join(", ")}`);
    }
    expect(failures, `portal findings:\n${failures.join("\n")}`).toEqual([]);
  } finally {
    await ctx.close();
  }
});

/** Is the mapped control rendered and visible on the settled page? */
async function controlVisible(page: Page, locator: ActionLocator): Promise<boolean> {
  const target =
    "testId" in locator
      ? page.getByTestId(locator.testId)
      : page.getByRole(locator.role, { name: locator.name });
  if ((await target.count().catch(() => 0)) === 0) return false;
  return target.first().isVisible().catch(() => false);
}

/** The affordance half of the account matrix.
 *
 *  For every mapped mutation control, the actor's own `GET /api/v1/me`
 *  permissions answer whether the grant exists — the same principal the API
 *  guard reads — and a deliberately invalid body proves the route still
 *  requires that grant (403 refused, 422 allowed). A control rendered without
 *  the grant is a leak. The baseline records the leaks already open; a new
 *  one, a stale entry, or an expired entry fails the run. */
test("affordance parity — mapped mutation controls match the enforced permission @surface:sweep", async ({ browser }) => {
  test.setTimeout(600_000);
  const today = new Date().toISOString().slice(0, 10);
  const baseline = new Map(
    AFFORDANCE_BASELINE.map((leak) => [
      affordanceKey(leak.surface, leak.control, leak.permission, leak.actor),
      leak,
    ]),
  );
  const unused = new Set(baseline.keys());
  /** `surface|actor` pairs whose page actually rendered, so a baseline entry
   *  that stops matching can only be called stale for a page we could read. */
  const evaluated = new Set<string>();
  const surfaceKey = (surface: string, actor: string) => `${surface}|${actor}`;
  const findings: Finding[] = [];
  const records: Array<Record<string, unknown>> = [];

  // An expiry is checked before any surface is visited, so a date that passes
  // fails even when the page it names never rendered.
  for (const leak of AFFORDANCE_BASELINE) {
    if (leak.expires < today) {
      findings.push({
        check: "role-affordance-baseline",
        severity: "error",
        selector: affordanceKey(leak.surface, leak.control, leak.permission, leak.actor),
        message: `${leak.surface} ${leak.control}: baseline expired on ${leak.expires}`,
      });
    }
  }

  // A baseline entry must still name an action in the map and an actor in the
  // role list. A removed action or actor would otherwise turn its entries into
  // warnings and let the suite pass with no probe behind them.
  const invalidReferences = validateAffordanceBaseline(
    AFFORDANCE_BASELINE,
    SURFACE_ACTIONS,
    ROLE_ACTORS,
  );
  const invalidKeys = new Set(invalidReferences.map((error) => error.key));
  for (const invalid of invalidReferences) {
    findings.push({
      check: "role-affordance-baseline",
      severity: "error",
      selector: invalid.key,
      message: invalid.message,
    });
  }

  for (const actor of ROLE_ACTORS) {
    const ctx = await browser.newContext({ baseURL: WEB_URL, viewport: { width: 1440, height: 900 } });
    try {
      const page = await ctx.newPage();
      await trackNetwork(page);
      const email = emailFor(actor);
      const tokens = await loginContext(ctx, email);
      await pinRefresh(ctx, "/api/v1/auth/refresh", tokens, () => loginContext(ctx, email));
      await seedAuth(page, tokens, "light", null);
      await suppressAutoTours(page);

      // The enforced source: the server computes this from the same principal
      // `require_permission` reads, not from a role table copied into the test.
      const meResponse = await ctx.request.get(`${API_URL}/api/v1/me`, {
        headers: { authorization: `Bearer ${tokens.access_token}` },
      });
      expect(meResponse.ok(), `${actor.id} /me`).toBe(true);
      const me = (await meResponse.json()) as { permissions?: string[] };
      const granted = new Set(me.permissions ?? []);

      for (const action of SURFACE_ACTIONS) {
        // A 403 is the permission gate refusing before the handler. A 422
        // means the gate passed and the deliberately invalid body was rejected
        // by validation, so nothing is written. Both are asserted exactly.
        const probe = await ctx.request.fetch(`${API_URL}${action.probe.path}`, {
          method: action.probe.method,
          headers: { authorization: `Bearer ${tokens.access_token}` },
          data: action.probe.body,
        });
        const status = probe.status();
        const allowed = granted.has(action.permission);
        // Refused: the permission gate stops the request (403). Granted: the
        // gate passes and the deliberately invalid body is rejected (422).
        // Anything else is drift, and a 2xx would mean the probe wrote a row.
        const expected = allowed ? 422 : 403;
        if (status !== expected) {
          findings.push({
            check: "role-affordance-drift",
            severity: "error",
            selector: `${action.surface}:${action.control}`,
            message: `${actor.id}: /me says ${action.permission} is ${allowed ? "granted" : "absent"}, so ${action.probe.method} ${action.probe.path} should answer ${expected}; it answered ${status}`,
          });
        }

        const response = await page
          .goto(action.surface, { waitUntil: "domcontentloaded", timeout: 30_000 })
          .catch(() => null);
        await page.locator("main, [role=main]").first().waitFor({ timeout: 6_000 }).catch(() => {});
        const settled = await page
          .waitForFunction(READY, { denialSource: null, invoice: false }, { timeout: 15_000, polling: 100 })
          .then(() => true)
          .catch(() => false);
        const main = page.locator("main, [role=main]").first();
        const hasMain = (await main.count().catch(() => 0)) > 0;
        const text = hasMain ? await main.innerText().catch(() => "") : "";
        // A typed refusal, not merely a load failure: a role without the
        // module read can see "Failed to load the knowledge base." while the
        // page header still renders. That is the leak this probe measures,
        // not a denial, so only the refusal copy counts here.
        const denied =
          (await page.getByTestId("settings-not-available").count().catch(() => 0)) > 0 ||
          DENIAL_PATTERN.test(text);
        const visible = await controlVisible(page, action.locator);
        // No observation, no verdict: a renamed route, a blank shell or a
        // request still in flight must fail rather than let an expected leak
        // pass because the page never rendered.
        const reached =
          response !== null &&
          response.status() < 400 &&
          hasMain &&
          (denied || (settled && text.trim().length >= 40));
        records.push({
          actor: actor.id,
          surface: action.surface,
          control: action.control,
          permission: action.permission,
          granted: allowed,
          api_status: status,
          visible,
          denied,
          reached,
        });
        if (!reached) {
          findings.push({
            check: "role-http-error",
            severity: "error",
            selector: `${action.surface}:${action.control}`,
            message: `${actor.id}: ${action.surface} did not reach content or a typed refusal (document ${response?.status() ?? 0}, main ${hasMain}, settled ${settled}, ${text.trim().length} chars)`,
          });
          continue;
        }
        evaluated.add(surfaceKey(action.surface, actor.id));

        if (denied) {
          if (visible) {
            findings.push({
              check: "role-affordance-leak",
              severity: "error",
              selector: `${action.surface}:${action.control}`,
              message: `${actor.id}: a refused surface still renders ${action.control}`,
            });
          }
          continue;
        }
        if (visible === allowed) continue;
        if (!visible) {
          // A missing control for a role that holds the grant is a usability
          // gap, not an authorization leak; the evidence record keeps it.
          continue;
        }
        const key = affordanceKey(action.surface, action.control, action.permission, actor.id);
        const known = baseline.get(key);
        if (known === undefined) {
          findings.push({
            check: "role-affordance-leak",
            severity: "error",
            selector: `${action.surface}:${action.control}`,
            message: `${actor.id} sees ${action.control} but /me does not grant ${action.permission}, and the API refuses it (${status})`,
          });
          continue;
        }
        unused.delete(key);
        records[records.length - 1].baseline = known.expires;
      }
    } finally {
      await ctx.close();
    }
  }

  for (const key of unused) {
    // An invalid reference is already a hard error above; do not also call it
    // a load failure. Every remaining unused entry is one of two things: the
    // surface rendered and the leak did not reproduce, or the surface failed
    // to load. A load failure is already an error from the actor loop; record
    // the entry as load-failure accounting, not as a stale reference.
    if (invalidKeys.has(key)) continue;
    const [surface, , , actorId] = key.split("|");
    const rendered = evaluated.has(surfaceKey(surface, actorId));
    findings.push({
      check: "role-affordance-baseline",
      severity: rendered ? "error" : "warn",
      selector: key,
      message: rendered
        ? "baseline entry no longer matches a rendered leak (fixed, re-granted or renamed); remove it"
        : "baseline entry not evaluated because the surface failed to load; the load failure is reported separately",
    });
  }

  writeFileSync(
    path.join(evidenceDir("quality"), "affordance-parity.json"),
    `${JSON.stringify({ generated: new Date().toISOString(), actions: SURFACE_ACTIONS.length, records, findings }, null, 2)}\n`,
  );

  const errors = findings.filter((finding) => finding.severity === "error");
  expect(
    errors,
    `affordance findings:\n${errors.map((finding) => `${finding.selector}: ${finding.message}`).join("\n")}`,
  ).toEqual([]);
});

test("affordance inventory: every mapped surface is a static staff route @surface:sweep", () => {
  const paths = new Set(
    SURFACES.filter((surface) => !surface.dynamic && surface.auth === "staff").map(
      (surface) => surface.path,
    ),
  );
  for (const action of SURFACE_ACTIONS) {
    expect(paths.has(action.surface), `${action.surface} is not a static staff surface`).toBe(true);
  }
});

test("affordance baseline validation rejects a removed action or actor @surface:sweep", () => {
  // Reproduce the failure mode the guard exists for: drop one action and the
  // five entries that name it, drop one actor and the entry that names it.
  const withoutClients = SURFACE_ACTIONS.filter((action) => action.surface !== "/clients");
  const removedAction = validateAffordanceBaseline(AFFORDANCE_BASELINE, withoutClients, ROLE_ACTORS);
  expect(removedAction).toHaveLength(5);
  expect(removedAction.every((error) => error.key.startsWith("/clients|"))).toBe(true);

  const withoutTechnician = ROLE_ACTORS.filter((actor) => actor.id !== "technician");
  const removedActor = validateAffordanceBaseline(AFFORDANCE_BASELINE, SURFACE_ACTIONS, withoutTechnician);
  expect(removedActor).toHaveLength(1);
  expect(removedActor[0].key.endsWith("|technician")).toBe(true);

  // The committed baseline is valid against the committed map and role list.
  expect(validateAffordanceBaseline(AFFORDANCE_BASELINE, SURFACE_ACTIONS, ROLE_ACTORS)).toEqual([]);
});

test("inventory accounting: every static staff route is covered @surface:sweep", () => {
  expect(ROUTES.length).toBeGreaterThan(80);
  expect(ROUTES.every((surface) => !surface.dynamic && surface.auth === "staff")).toBe(true);
  expect(ROUTES.some((surface) => surface.path === "/today")).toBe(true);
});
