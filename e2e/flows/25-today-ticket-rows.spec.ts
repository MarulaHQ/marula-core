// Flow 25 — a ticket row opens without a 404, and its runbooks open.
//
// The interaction sweep on /today (`quality/interactions.ts`) reported three
// "Failed to load resource: 404" lines after every seeded row click. The
// ticket workspace's Documentation panel linked published runbooks at
// `/kb/{id}`, a route this app never had, so the production build prefetched a
// dead link for each row on every detail load. The rows now link
// `/kb/articles/{id}` and that reader exists; this pins both halves: the row
// opens the real ticket, and no same-origin request 404s while it does.
//
// The flow stages its own ticket (assigned to the demo owner, so it enters the
// /today queue) and its own runbooks, then archives/deletes them, because a
// read-only dependence on shared demo rows flakes as soon as another test
// mutates them (e2e/README.md rule 3). It also opens the reader and covers its
// empty-body and failed-detail paths: a destination check alone would pass even
// if the reader always rendered an error.
import { expect, test } from "../helpers/harness";
import { authedFetch, DEMO_SERVICE_DESK_BOARD_ID, WEB_URL } from "../helpers/api";

interface MeView {
  user_id: string;
}

/** The mutation envelopes are flattened: entity fields at the top level. */
interface CreatedTicket {
  id: string;
  number: string;
}

interface CreatedArticle {
  id: string;
  title: string;
}

test.describe("today ticket rows", { tag: "@surface:tickets" }, () => {
  test("a staged ticket opens with no 404 and its runbooks open", async ({
    authedPage: page,
    ownerTokens,
  }) => {
    const api = authedFetch(ownerTokens.access_token);
    const run = `${Date.now()}-${Math.floor(Math.random() * 1_000_000)}`;
    const ticketTitle = `E2E today row ${run}`;
    const articleTitle = `E2E runbook ${run}`;
    const articleBody = `Runbook body for ${run}. The reader must render this paragraph.`;
    let ticketId: string | null = null;
    const articleIds: string[] = [];

    try {
      const me = await api<MeView>("/me");
      const created = await api<CreatedTicket>("/tickets", {
        method: "POST",
        body: {
          board_id: DEMO_SERVICE_DESK_BOARD_ID,
          title: ticketTitle,
          priority: "p1",
          assignee_id: me.user_id,
          due_at: new Date(Date.now() + 3_600_000).toISOString(),
        },
      });
      ticketId = created.id;
      const article = await api<CreatedArticle>("/kb/articles", {
        method: "POST",
        body: {
          title: articleTitle,
          body: articleBody,
          status: "published",
          client_visible: false,
        },
      });
      articleIds.push(article.id);
      const emptyTitle = `E2E empty runbook ${run}`;
      const emptyArticle = await api<CreatedArticle>("/kb/articles", {
        method: "POST",
        body: { title: emptyTitle, body: "", status: "published", client_visible: false },
      });
      articleIds.push(emptyArticle.id);

      const origin = new URL(WEB_URL).origin;
      const notFound: string[] = [];
      page.on("response", (res) => {
        if (res.status() !== 404) return;
        let url: URL;
        try {
          url = new URL(res.url());
        } catch {
          return;
        }
        if (url.origin !== origin) return;
        notFound.push(`${res.request().method()} ${url.pathname}`);
      });

      await page.goto("/today", { waitUntil: "domcontentloaded" });
      // The queue renders after my-work. Find this run's row by its id, which
      // is also the assertion that the row is id-keyed, not code-keyed.
      const row = page.locator(`main a[href="/tickets/${ticketId}"]`).first();
      await expect(row, "the staged ticket's /today row").toBeVisible({ timeout: 30_000 });
      const href = (await row.getAttribute("href")) ?? "";
      expect(href).toBe(`/tickets/${ticketId}`);
      expect(href, "the row must carry the ticket id, never its display code").toMatch(
        /^\/tickets\/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/,
      );

      await row.click();
      await expect(page).toHaveURL(new RegExp(`${href}$`));

      // The Documentation rows are what used to prefetch the dead links. Wait
      // for them to render, then let their prefetches settle before judging.
      const documentation = page.locator("section").filter({ hasText: "Documentation" }).first();
      await expect(documentation, "the ticket's Documentation panel").toBeVisible({
        timeout: 30_000,
      });
      const docLinks = documentation.locator("a[href]");
      await expect(docLinks.first(), "at least one runbook row").toBeVisible();
      const docCount = await docLinks.count();
      for (let index = 0; index < docCount; index += 1) {
        const docHref = await docLinks.nth(index).getAttribute("href");
        expect(docHref ?? "", "a documentation row must open the article reader").toMatch(
          /^\/kb\/articles\/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/,
        );
      }

      // Open the staged runbook from the row: the destination and the reader
      // body both have to be real.
      await documentation.locator(`a[href="/kb/articles/${article.id}"]`).click();
      await expect(page).toHaveURL(new RegExp(`/kb/articles/${article.id}$`));
      await expect(page.getByTestId("kb-article-page")).toBeVisible({ timeout: 30_000 });
      await expect(page.getByRole("heading", { level: 1, name: articleTitle })).toBeVisible();
      await expect(page.getByText(articleBody)).toBeVisible();

      // Empty body: the reader says so instead of rendering a blank card.
      await page.goto(`/kb/articles/${emptyArticle.id}`, { waitUntil: "domcontentloaded" });
      await expect(page.getByTestId("kb-article-page")).toBeVisible({ timeout: 30_000 });
      await expect(page.getByText(/canonical content is empty/)).toBeVisible();

      // Failed detail read: the error is distinct from the empty state and its
      // retry reaches the real article once the read is allowed through.
      let failNext = true;
      const detailPattern = `**/api/v1/kb/articles/${article.id}`;
      await page.route(detailPattern, async (route) => {
        if (!failNext) {
          await route.continue();
          return;
        }
        failNext = false;
        await route.fulfill({
          status: 500,
          contentType: "application/json",
          headers: { "access-control-allow-origin": "*" },
          body: JSON.stringify({ error: { message: "staged read failure" } }),
        });
      });
      await page.goto(`/kb/articles/${article.id}`, { waitUntil: "domcontentloaded" });
      await expect(
        page.getByRole("alert").filter({ hasText: "The article did not load" }),
      ).toBeVisible();
      await page.unroute(detailPattern);
      await page.getByRole("button", { name: "Retry" }).click();
      await expect(page.getByTestId("kb-article-page")).toBeVisible({ timeout: 30_000 });
      await expect(page.getByRole("heading", { level: 1, name: articleTitle })).toBeVisible();
      await expect(page.getByText(articleBody)).toBeVisible();

      // The ticket page keeps the instant stream open, so "networkidle" never
      // arrives. The prefetches start on the render that produced these links;
      // one settle window is enough for their responses to land.
      await page.waitForTimeout(1_200);

      // The sweep's framing named the ticket API, so name it directly: a code
      // where an id belongs would land here first.
      const ticketApi404 = notFound.filter((line) => line.includes("/api/v1/tickets/"));
      expect(
        ticketApi404,
        `404s on the ticket API after a row click:\n${ticketApi404.join("\n")}`,
      ).toEqual([]);
      expect(notFound, `404s while opening the ticket:\n${notFound.join("\n")}`).toEqual([]);
    } finally {
      for (const id of articleIds) {
        await api(`/kb/articles/${id}`, { method: "DELETE" }).catch(() => undefined);
      }
      if (ticketId !== null) {
        await api(`/tickets/${ticketId}/archive`, {
          method: "POST",
          body: { archived: true },
        }).catch(() => undefined);
      }
    }
  });
});
