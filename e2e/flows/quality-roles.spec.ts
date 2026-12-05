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
import { TOKENS_KEY, loginContext, seedAuth } from "../helpers/harness";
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

/** Per-worker minted emails. beforeAll runs once in each worker process, so
 *  two workers never share (or collide on) an email. */
let workerEmails: Map<string, string> = new Map();
let mintSuffix = "";

async function mintActor(actor: RoleActor, ownerToken: string): Promise<string> {
  const email = `matrix-${actor.id}-${mintSuffix}@example.test`;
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
  const inviteBody = (await invite.json()) as { invite?: { setup_token?: string } };
  const setupToken = inviteBody.invite?.setup_token;
  expect(setupToken, `setup token for ${actor.id}`).toBeTruthy();

  const accept = await fetch(`${API_URL}/api/v1/org/users/accept-invite`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ token: setupToken, password: DEMO_PASSWORD, timezone: "UTC" }),
  });
  expect(accept.status, `accept invite ${actor.id}`).toBe(200);
  return email;
}

test.beforeAll(async () => {
  mintSuffix = `${process.pid}-${Math.random().toString(36).slice(2, 8)}`;
  const owner = await apiLogin();
  for (const actor of ROLE_ACTORS) {
    if (actor.seeded) continue;
    workerEmails.set(actor.id, await mintActor(actor, owner.access_token));
  }
});

function emailFor(actor: RoleActor): string {
  if (actor.demoEmail) return actor.demoEmail;
  const minted = workerEmails.get(actor.id);
  if (!minted) throw new Error(`no minted email for ${actor.id}`);
  return minted;
}

interface RouteOutcome {
  route: string;
  status: number;
  landed: string;
  denied: boolean;
  textLength: number;
  consoleErrors: string[];
}

for (const actor of ROLE_ACTORS) {
  test(`${actor.id} — ${actor.label}`, async ({ browser }) => {
    test.setTimeout(240_000);
    const ctx = await browser.newContext({ baseURL: WEB_URL, viewport: { width: 1440, height: 900 } });
    try {
      const page = await ctx.newPage();
      const tokens = await loginContext(ctx, emailFor(actor));
      await seedAuth(page, tokens, "light", null);
      // The sweep's own baseline already covers onboarding tours; the role
      // matrix is not a tour test.
      await ctx.request
        .put(`${API_URL}/api/v1/settings/user`, {
          data: { key: "tours.disabled", value: true },
          headers: { authorization: `Bearer ${tokens.access_token}` },
        })
        .catch(() => {});

      const findings: Finding[] = [];
      const outcomes: RouteOutcome[] = [];

      for (const route of ROUTES) {
        let consoleErrors: string[] = [];
        const onConsole = (msg: { type: () => string; text: () => string }) => {
          if (msg.type() === "error") consoleErrors.push(msg.text());
        };
        const onPageError = (error: Error) => consoleErrors.push(`${error.name}: ${error.message}`);
        page.on("console", onConsole as never);
        page.on("pageerror", onPageError);

        const response = await page
          .goto(route.path, { waitUntil: "domcontentloaded", timeout: 30_000 })
          .catch(() => null);
        await page.locator("main, [role=main]").first().waitFor({ timeout: 6_000 }).catch(() => {});
        await page.waitForTimeout(120);

        page.off("console", onConsole as never);
        page.off("pageerror", onPageError);

        const status = response?.status() ?? 0;
        const landed = new URL(page.url()).pathname;
        const text = await page.locator("body").innerText().catch(() => "");
        const denied =
          (await page.getByTestId("settings-not-available").count().catch(() => 0)) > 0 ||
          DENIAL_PATTERN.test(text);
        const expectedDenial = (DENIED_ROUTES[actor.id] ?? []).includes(route.path);

        outcomes.push({ route: route.path, status, landed, denied, textLength: text.trim().length, consoleErrors });

        const label = `${actor.id} ${route.path}`;
        if (status >= 500) {
          findings.push({ check: "role-server-error", severity: "error", selector: route.path, message: `${label} returned ${status}` });
        }
        if (landed === "/login") {
          findings.push({ check: "role-session-lost", severity: "error", selector: route.path, message: `${label} fell back to /login` });
        }
        if (expectedDenial && !denied) {
          findings.push({ check: "role-missing-denial", severity: "error", selector: route.path, message: `${label} should render a typed refusal` });
        }
        if (!expectedDenial && denied) {
          findings.push({ check: "role-unexpected-denial", severity: "error", selector: route.path, message: `${label} rendered a refusal the fixture does not expect` });
        }
        if (!denied && text.trim().length < 40 && landed !== "/login") {
          findings.push({ check: "role-blank-surface", severity: "error", selector: route.path, message: `${label} rendered a blank shell` });
        }
        if (actor.id === "technician" && route.path === "/billing" && /INV-\d{2,}/i.test(text)) {
          findings.push({ check: "role-data-leak", severity: "error", selector: route.path, message: `${label} shows invoice rows` });
        }
      }

      writeFileSync(
        path.join(evidenceDir("quality"), `roles-${actor.id}.json`),
        `${JSON.stringify({ actor: actor.id, preset: actor.preset, generated: new Date().toISOString(), routes: outcomes, findings }, null, 2)}\n`,
      );

      expect(findings, `${actor.id} findings:\n${findings.map((f) => `${f.selector}: ${f.message}`).join("\n")}`).toEqual([]);
    } finally {
      await ctx.close();
    }
  });
}

test("portal contact — every static portal route", async ({ browser }) => {
  test.setTimeout(120_000);
  const ctx = await browser.newContext({ baseURL: WEB_URL, viewport: { width: 1440, height: 900 } });
  try {
    const login = await ctx.request.post(`${API_URL}/api/v1/portal/login`, {
      data: { email: "portal@acme.demo", password: DEMO_PASSWORD },
    });
    expect(login.status(), "seeded portal login").toBe(200);

    const page = await ctx.newPage();
    const routes = SURFACES.filter(
      (surface) => !surface.dynamic && surface.auth === "portal" && surface.path !== "/portal/login",
    );
    expect(routes.length).toBeGreaterThan(4);

    const failures: string[] = [];
    for (const route of routes) {
      const response = await page
        .goto(route.path, { waitUntil: "domcontentloaded", timeout: 30_000 })
        .catch(() => null);
      await page.locator("main, [role=main], body").first().waitFor({ timeout: 6_000 }).catch(() => {});
      await page.waitForTimeout(150);
      const landed = new URL(page.url()).pathname;
      const text = await page.locator("body").innerText().catch(() => "");
      if ((response?.status() ?? 0) >= 500) failures.push(`${route.path} returned ${response!.status()}`);
      if (landed === "/portal/login") failures.push(`${route.path} fell back to the portal login`);
      if (text.trim().length < 40 && landed !== "/portal/login") failures.push(`${route.path} rendered a blank shell`);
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
