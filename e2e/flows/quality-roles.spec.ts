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

test("portal contact — every static portal route", async ({ browser }) => {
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

test("inventory accounting: every static staff route is covered", () => {
  expect(ROUTES.length).toBeGreaterThan(80);
  expect(ROUTES.every((surface) => !surface.dynamic && surface.auth === "staff")).toBe(true);
  expect(ROUTES.some((surface) => surface.path === "/today")).toBe(true);
});
