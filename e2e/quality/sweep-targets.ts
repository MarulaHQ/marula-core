// What the breadth sweep actually opens, and the surfaces it deliberately does
// not open.
//
// The inventory (surface-inventory.json) classifies every route; it does not say
// which ones a browser can reach without a record id, a share token or a portal
// session. This module answers that once, from the API each page will itself
// call: a detail route gets a real id from a seeded row. A fixture is created
// only when the seed has none — or when the seed keeps only the hash of a
// one-time token, as scheduling links do. A surface that still cannot be opened
// carries a dated, owned entry in sweep-skips.json.
//
// It is separate from the spec because Playwright collects test titles when it
// loads the file, while ids only exist once the stack answers. Titles therefore
// come from the inventory, and the plan is built once per worker before the
// first test body runs.
//
// Seeded rows are inputs, not assertions. The demo stack reseeds before every
// run (e2e/README.md), so a missing collection is a seed regression, and this
// plan reports it by name and fails only the surface that needed it. It creates
// a record only where the seed genuinely has none.
import { readFileSync } from "node:fs";
import * as path from "node:path";
import { apiLogin, authedFetch, type TokenPair } from "../helpers/api";
import { SURFACES, type Surface } from "./surface-inventory";
import { portalApiLogin, type PortalTokens } from "./portal-session";

/** A surface the sweep does not open, and who owns closing the gap. */
export interface SweepSkip {
  id: string;
  reason: string;
  owner: string;
  expires: string;
}

/** A surface the sweep opens, with every dynamic segment resolved. */
export interface SweepTarget {
  surface: Surface;
  /** The concrete path the browser opens. */
  path: string;
  /** Set when the route is a redirect and that landing IS the surface's job. */
  redirectsTo?: string;
}

export interface SweepPlan {
  targets: SweepTarget[];
  skipped: SweepSkip[];
  /** Attempted surfaces whose record fixture could not be resolved. */
  failures: SweepFailure[];
  byId: Map<string, SweepTarget>;
}

export interface SweepFailure {
  id: string;
  path: string;
  reason: string;
}

interface Row {
  id: string;
}

/** Routes whose contract is "send the visitor somewhere else". */
const REDIRECTS: Record<string, string> = {
  // apps/web/app/page.tsx has no rendering of its own.
  root: "/today",
  // apps/web/app/portal/page.tsx renders nothing: an authenticated portal
  // visitor belongs on the ticket list.
  portal: "/portal/tickets",
};

const SKIP_FILE = path.join(__dirname, "sweep-skips.json");

export const SWEEP_SKIPS: SweepSkip[] = (
  JSON.parse(readFileSync(SKIP_FILE, "utf8")) as { skips: SweepSkip[] }
).skips;

export const SKIP_IDS = new Set(SWEEP_SKIPS.map((skip) => skip.id));

/** Every surface the sweep attempts: the inventory minus the dated skips. */
export function attemptedSurfaces(): Surface[] {
  return SURFACES.filter((surface) => !SKIP_IDS.has(surface.id));
}

/**
 * Structural checks on the skip registry. Returned rather than thrown so the
 * accounting test can report every entry at once, in the same style as the
 * route inventory test.
 */
export function skipProblems(today = new Date().toISOString().slice(0, 10)): string[] {
  const problems: string[] = [];
  const known = new Set(SURFACES.map((surface) => surface.id));
  const seen = new Set<string>();
  for (const skip of SWEEP_SKIPS) {
    if (!known.has(skip.id)) problems.push(`${skip.id}: no such surface in the inventory`);
    if (seen.has(skip.id)) problems.push(`${skip.id}: listed twice`);
    seen.add(skip.id);
    if (skip.reason.trim().length < 20) problems.push(`${skip.id}: the reason is too short to act on`);
    if (skip.owner.trim() === "") problems.push(`${skip.id}: no owner`);
    if (!/^\d{4}-\d{2}-\d{2}$/.test(skip.expires)) {
      problems.push(`${skip.id}: expires must be YYYY-MM-DD`);
    } else if (!isCalendarDate(skip.expires)) {
      problems.push(`${skip.id}: expires ${skip.expires} is not a real date`);
    } else if (skip.expires < today) {
      problems.push(`${skip.id}: expired ${skip.expires} — fix the gap or renew with a reason`);
    }
  }
  return problems;
}

/** `2027-99-99` matches the format and sorts after today; it is not a date. */
function isCalendarDate(value: string): boolean {
  const [year, month, day] = value.split("-").map(Number);
  const date = new Date(Date.UTC(year!, month! - 1, day!));
  return (
    date.getUTCFullYear() === year &&
    date.getUTCMonth() === month! - 1 &&
    date.getUTCDate() === day
  );
}

function firstId(rows: Row[] | undefined, what: string): string {
  if (!Array.isArray(rows) || rows.length === 0) throw new Error(`the demo org has no ${what}`);
  const id = rows[0]?.id;
  if (typeof id !== "string" || id === "") throw new Error(`the ${what} row carries no id`);
  return id;
}

/**
 * Resolve every attempted surface to a concrete path.
 *
 * One resolver per surface id; a dynamic route with no resolver is an error,
 * not a silent skip, so a route added to the inventory is either swept or named
 * in sweep-skips.json. Failures are collected and reported together: a stack
 * that is missing one fixture should say which one, not fail on the first.
 */
export async function buildSweepPlan(): Promise<SweepPlan> {
  // Sessions are lazy thunks: a failed portal login must not stop public and
  // staff surfaces from resolving, and a failed staff login must not take the
  // portal surfaces with it. The rejection is cached, so one failure is one
  // login attempt, reported against every surface that needed it.
  let staffToken: Promise<TokenPair> | null = null;
  let portalToken: Promise<PortalTokens> | null = null;
  const staff = () => (staffToken ??= apiLogin());
  const portal = () => (portalToken ??= portalApiLogin());
  const get = async <T>(path: string, init?: { method?: string; body?: unknown }): Promise<T> => {
    const call = authedFetch((await staff()).access_token);
    return call<T>(path, init);
  };
  const portalGet = async <T>(path: string): Promise<T> => {
    const call = authedFetch((await portal()).access_token);
    return call<T>(path);
  };

  // Shared records are fetched once per worker, even when several surfaces
  // read the same one (a project has a plan, a timeline and a task page).
  // The returned thunk is lazy: nothing starts until a resolver asks for it, so
  // a list call fails inside the resolution loop's per-surface error handling.
  const once = <T>(resolve: () => Promise<T>): (() => Promise<T>) => {
    let cached: Promise<T> | null = null;
    return () => {
      cached ??= resolve();
      return cached;
    };
  };

  const clientId = once(async () => firstId(await get<Row[]>("/clients"), "client"));
  const boardId = once(async () => firstId(await get<Row[]>("/boards"), "board"));
  const ticketId = once(async () =>
    firstId(await get<Row[]>("/tickets?limit=100"), "ticket"),
  );
  const invoiceId = once(async () => firstId(await get<Row[]>("/invoices"), "invoice"));
  const contractId = once(async () => firstId(await get<Row[]>("/contracts"), "contract"));
  const documentId = once(async () => firstId(await get<Row[]>("/documents"), "document"));
  const projectId = once(async () =>
    firstId(await get<Row[]>("/projects?limit=50"), "project"),
  );
  /** The task page needs a project that HAS a task; any project can render the
   *  plan, timeline and change-order pages, so the pair is resolved together. */
  const projectTask = once(async () => {
    const projects = await get<Row[]>("/projects?limit=50");
    for (const project of projects) {
      const tasks = await get<Row[]>(`/projects/${project.id}/tasks`).catch(() => [] as Row[]);
      if (tasks.length > 0) return { project: project.id, task: firstId(tasks, "project task") };
    }
    throw new Error("no project in the demo org has a task");
  });
  const projectTemplateId = once(async () =>
    firstId(await get<Row[]>("/project-templates"), "project template"),
  );
  const quoteId = once(async () => firstId(await get<Row[]>("/quotes"), "quote"));
  const purchaseOrderId = once(async () =>
    firstId(await get<Row[]>("/purchase-orders"), "purchase order"),
  );
  const stockId = once(async () => firstId(await get<Row[]>("/stock-items"), "stock item"));
  const assetId = once(async () => firstId(await get<Row[]>("/assets"), "asset"));
  const secretId = once(async () =>
    firstId(await get<Row[]>("/secrets/records"), "vault record"),
  );
  /** The article reader renders any lifecycle state, but the seed's published
   *  runbooks are the rows a reader reaches from the ticket documentation
   *  panel, so resolve one of those. Same list endpoint the articles page
   *  calls, narrowed to the state that has content. */
  const articleId = once(async () =>
    firstId(await get<Row[]>("/kb/articles?status=published"), "published knowledge article"),
  );

  /**
   * Create the fixture a surface needs, or adopt the row a parallel worker
   * created first. Four quality workers build their plans at once on a fresh
   * org, and the org+name unique index lets exactly one create win; the losers
   * see a 409 and must read the winner's row instead of failing the surface.
   * A unique violation only returns after the winning transaction commits, so
   * the immediate re-list sees it.
   */
  const createOrReuse = async (
    listPath: string,
    createPath: string,
    body: unknown,
    what: string,
  ): Promise<string> => {
    const existing = await get<Row[]>(listPath);
    if (existing.length > 0) return firstId(existing, what);
    try {
      const created = await get<Row>(createPath, { method: "POST", body });
      return firstId([created], `created ${what}`);
    } catch (error) {
      const raced = await get<Row[]>(listPath).catch(() => [] as Row[]);
      if (raced.length > 0) return firstId(raced, what);
      throw error;
    }
  };

  const rackId = once(async () => {
    const client = await clientId();
    return createOrReuse(
      `/knowledge/racks?client_id=${client}`,
      "/knowledge/racks",
      { client_id: client, name: "Sweep fixture rack", units: 42 },
      "rack",
    );
  });
  const networkId = once(async () => {
    const client = await clientId();
    return createOrReuse(
      `/knowledge/networks?client_id=${client}`,
      "/knowledge/networks",
      { client_id: client, name: "Sweep fixture network", kind: "lan" },
      "network",
    );
  });
  const procedureId = once(async () => {
    const client = await clientId();
    return createOrReuse(
      `/knowledge/procedures?client_id=${client}`,
      "/knowledge/procedures",
      {
        client_id: client,
        title: "Sweep fixture procedure",
        body: "Created by the breadth sweep so the procedure surface has a record to open.",
      },
      "procedure",
    );
  });
  const emailTemplateId = once(async () => {
    // This list answers `{ templates, vocabulary }`, not a bare array.
    const listed = await get<{ templates?: Array<Row & { kind?: string }> }>("/templates");
    const email = (listed.templates ?? []).filter((row) => row.kind === "email");
    if (email.length > 0) return firstId(email, "email template");
    const created = await get<Row>("/templates", {
      method: "POST",
      body: {
        kind: "email",
        // Per-process so two workers creating at once do not race on the
        // org+kind slug unique index.
        slug: `sweep-fixture-${crypto.randomUUID().slice(0, 8)}`,
        name: "Sweep fixture email",
        description: "Created by the breadth sweep so the template surface has a record to open.",
        subject: "A sweep opened this template",
        body: "This template exists so /settings/email/templates/[id] has a record to render.",
      },
    });
    return firstId([created], "created email template");
  });
  const schedulingPath = once(async () => {
    const types = await get<Array<Row & { is_active?: boolean }>>("/meeting-types");
    const active = types.find((type) => type.is_active !== false) ?? types[0];
    if (!active) throw new Error("the demo org has no meeting type to mint a link from");
    // The raw token is returned once and never stored, so this is the only way
    // to open /s/[token]; the link is a sweep fixture, not the seed's row.
    const created = await get<{ booking_path?: string }>("/scheduling-links", {
      method: "POST",
      body: {
        meeting_type_id: active.id,
        label: `sweep-${crypto.randomUUID().slice(0, 8)}`,
        idempotency_key: crypto.randomUUID(),
      },
    });
    if (typeof created.booking_path !== "string" || created.booking_path === "") {
      throw new Error("the scheduling-link response carried no booking_path");
    }
    return created.booking_path;
  });

  const portalInvoiceId = once(async () =>
    firstId(await portalGet<Row[]>("/portal/invoices"), "portal invoice"),
  );
  const portalArticleId = once(async () =>
    firstId(await portalGet<Row[]>("/portal/kb/articles"), "portal knowledge article"),
  );
  const portalProjectId = once(async () => {
    // This one answers `{ projects }`, not a bare array.
    const listed = await portalGet<{ projects?: Row[] }>("/portal/projects");
    return firstId(listed.projects, "portal project");
  });
  const portalQuoteId = once(async () =>
    firstId(await portalGet<Row[]>("/portal/quotes"), "portal quote"),
  );
  const portalTicketId = once(async () =>
    firstId(await portalGet<Row[]>("/portal/tickets"), "portal ticket"),
  );

  const resolvers: Record<string, () => Promise<string>> = {
    "assets-id": async () => `/assets/${await assetId()}`,
    "billing-id": async () => `/billing/${await invoiceId()}`,
    "boards-id": async () => `/boards/${await boardId()}`,
    "boards-id-fields": async () => `/boards/${await boardId()}/fields`,
    "clients-id": async () => `/clients/${await clientId()}`,
    "contracts-id": async () => `/contracts/${await contractId()}`,
    "documents-id": async () => `/documents/${await documentId()}`,
    "kb-articles-id": async () => `/kb/articles/${await articleId()}`,
    "kb-clients-id": async () => `/kb/clients/${await clientId()}`,
    "kb-networks-id": async () => `/kb/networks/${await networkId()}`,
    "kb-procedures-id": async () => `/kb/procedures/${await procedureId()}`,
    "kb-racks-id": async () => `/kb/racks/${await rackId()}`,
    "kb-secrets-id": async () => `/kb/secrets/${await secretId()}`,
    "portal-invoices-id": async () => `/portal/invoices/${await portalInvoiceId()}`,
    "portal-kb-articles-id": async () => `/portal/kb/articles/${await portalArticleId()}`,
    "portal-projects-id": async () => `/portal/projects/${await portalProjectId()}`,
    "portal-quotes-id": async () => `/portal/quotes/${await portalQuoteId()}`,
    "portal-tickets-id": async () => `/portal/tickets/${await portalTicketId()}`,
    "projects-id": async () => `/projects/${await projectId()}`,
    "projects-id-change-orders": async () => `/projects/${await projectId()}/change-orders`,
    "projects-id-tasks-task_id": async () => {
      const pair = await projectTask();
      return `/projects/${pair.project}/tasks/${pair.task}`;
    },
    "projects-id-timeline": async () => `/projects/${await projectId()}/timeline`,
    "projects-templates-id": async () => `/projects/templates/${await projectTemplateId()}`,
    "purchasing-id": async () => `/purchasing/${await purchaseOrderId()}`,
    "s-token": async () => schedulingPath(),
    "sales-quotes-id": async () => `/sales/quotes/${await quoteId()}`,
    "settings-email-templates-id": async () => `/settings/email/templates/${await emailTemplateId()}`,
    "stock-id": async () => `/stock/${await stockId()}`,
    "tickets-id": async () => `/tickets/${await ticketId()}`,
    "tickets-classic-id": async () => `/tickets/classic/${await ticketId()}`,
  };

  const targets: SweepTarget[] = [];
  const failures: SweepFailure[] = [];
  for (const surface of attemptedSurfaces()) {
    try {
      const resolve = resolvers[surface.id];
      if (surface.dynamic && !resolve) {
        throw new Error("a dynamic route has no record resolver — add one or a skip entry");
      }
      const resolved = resolve ? await resolve() : surface.path;
      const redirect = REDIRECTS[surface.id];
      targets.push(redirect ? { surface, path: resolved, redirectsTo: redirect } : { surface, path: resolved });
    } catch (error) {
      const reason = error instanceof Error ? error.message : String(error);
      failures.push({ id: surface.id, path: surface.path, reason });
    }
  }

  // A failed fixture is one failed surface, not a failed run: returning the
  // failure lets the other 144 results stand, while the accounting test keeps
  // the run red and names the collection that was empty.
  return {
    targets,
    skipped: SWEEP_SKIPS,
    failures,
    byId: new Map(targets.map((target) => [target.surface.id, target])),
  };
}
