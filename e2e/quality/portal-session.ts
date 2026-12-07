// The portal's own session, for helpers that open client-facing surfaces.
//
// The portal keeps its tokens in memory and rotates through an httpOnly cookie
// (apps/web/lib/portal-api.tsx), so a browser context authenticates by logging
// in through its own request jar — the same shape the portal leg of
// quality-roles.spec.ts uses. It lives here, not in that spec, because a spec
// that another spec imports from is one refactor away from coupling the two.
//
// The login is retried: portal login has its own gate kind but shares the
// per-IP limiter with every auth surface, and a run that arrives behind other
// auth traffic can legitimately see 401/429 for a few seconds.
import type { BrowserContext } from "@playwright/test";
import { API_URL } from "../helpers/api";
import { pinRefresh } from "../helpers/harness";

/** The seeded portal seat for Acme. Every portal route reads one client. */
export const DEMO_PORTAL_EMAIL = "portal@acme.demo";
/** The E2E harness password (same constant the staff logins use). */
const DEMO_PASSWORD = "demo-password-123";

export interface PortalTokens {
  access_token: string;
  refresh_token: string;
  session_id: string;
  expires_in: number;
}

/** The slice of a fetch/Playwright response the retry loop reads. */
interface LoginResponse {
  ok: boolean;
  status: number;
  text: () => Promise<string>;
  json: () => Promise<unknown>;
}

async function loginWith(attempt: () => Promise<LoginResponse>): Promise<PortalTokens> {
  let last = "";
  // Same budget as loginContext/apiLogin (20 × 3 s): the durable gate may hold
  // a login for its full window, and the portal shares the per-IP limiter.
  for (let tries = 0; tries < 20; tries += 1) {
    const response = await attempt();
    if (response.ok) return (await response.json()) as PortalTokens;
    last = `${response.status} ${await response.text()}`;
    // Only the limiter's answers are worth waiting out; anything else is real.
    if (response.status !== 401 && response.status !== 429) break;
    await new Promise((resolve) => setTimeout(resolve, 3_000));
  }
  throw new Error(`seeded portal login failed: ${last}`);
}

/** A bearer session for the portal API, with no browser context attached. */
export async function portalApiLogin(): Promise<PortalTokens> {
  return loginWith(async () => {
    const response = await fetch(`${API_URL}/api/v1/portal/login`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ email: DEMO_PORTAL_EMAIL, password: DEMO_PASSWORD }),
    });
    return {
      ok: response.ok,
      status: response.status,
      text: () => response.text(),
      json: () => response.json(),
    };
  });
}

/** Sign a browser context in, and keep its refresh cookie from rotating under
 *  a run that opens many documents from one IP. */
export async function portalSession(ctx: BrowserContext): Promise<PortalTokens> {
  const login = () =>
    loginWith(async () => {
      const response = await ctx.request.post(`${API_URL}/api/v1/portal/login`, {
        data: { email: DEMO_PORTAL_EMAIL, password: DEMO_PASSWORD },
      });
      return {
        ok: response.ok(),
        status: response.status(),
        text: () => response.text(),
        json: () => response.json(),
      };
    });
  const tokens = await login();
  await pinRefresh(ctx, "/api/v1/portal/refresh", tokens, login);
  return tokens;
}
