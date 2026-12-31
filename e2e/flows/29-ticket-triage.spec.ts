// Flow 29 — Ticket triage & routing (#413): run the built-in triage template
// from a ticket's Workflows & tasks panel, park on the first-response human
// task, record a real staff response, and confirm the run verifies and links it.
// The template copy is scratch state enabled for this run and archived after.
import { expect, test } from "../helpers/harness";
import { authedFetch, createDemoTicket } from "../helpers/api";

interface WorkflowView {
  id: string;
  name: string;
  enabled: boolean;
  trigger_event: string;
  revision: number;
  template_key?: string | null;
}

interface TaskView {
  id: string;
  run_id: string;
  rule_id: string | null;
  title: string;
  status: string;
}

interface RunView {
  id: string;
  rule_id: string | null;
  status: string;
}

interface SlaView {
  applied: boolean;
  state: { first_responded_at: string | null } | null;
}

async function archive(
  api: <T>(path: string, init?: { method?: string; body?: unknown }) => Promise<T>,
  id: string,
) {
  try {
    await api(`/workflows/documents/${id}/archive`, { method: "POST" });
  } catch {
    // Best-effort cleanup of the scratch copy in this run's own org.
  }
}

async function poll<T>(
  read: () => Promise<T>,
  done: (value: T) => boolean,
  label: string,
  timeoutMs = 60_000,
): Promise<T> {
  const deadline = Date.now() + timeoutMs;
  let last: T | null = null;
  while (Date.now() < deadline) {
    last = await read();
    if (done(last)) return last;
    await new Promise((resolve) => setTimeout(resolve, 500));
  }
  throw new Error(`${label} did not settle within ${timeoutMs}ms; last=${JSON.stringify(last)}`);
}

test.describe("ticket triage & routing", { tag: "@surface:tickets" }, () => {
  test("triages a new ticket from the ticket surface and links a real first response", async ({
    authedPage,
    ownerTokens,
  }) => {
    const api = authedFetch(ownerTokens.access_token);
    const stamp = `${Date.now()}-${Math.floor(Math.random() * 1_000_000)}`;
    const ticket = await createDemoTicket(
      ownerTokens.access_token,
      `Ticket triage ${stamp}`,
    );
    const workflowName = `Ticket triage E2E ${stamp}`;
    let workflowId: string | null = null;

    try {
      const created = await api<WorkflowView>("/workflows/templates/ticket-triage/use", {
        method: "POST",
        body: { name: workflowName },
      });
      workflowId = created.id;
      expect(created.template_key).toBe("ticket-triage");

      // Enable a manual copy so this flow drives the run from the ticket
      // panel rather than depending on the demo org's event-trigger timing.
      await api(`/workflows/documents/${workflowId}`, {
        method: "PATCH",
        body: { trigger_event: "trigger.manual", enabled: true },
      });

      await authedPage.goto(`/tickets/${ticket.id}`);
      const panel = authedPage.getByRole("region", { name: "Workflows and tasks" });
      await expect(panel).toBeVisible({ timeout: 30_000 });
      const row = panel.getByRole("link", { name: workflowName }).locator("..");
      await expect(row).toBeVisible({ timeout: 15_000 });
      await expect(row).toContainText("Deterministic");

      const runPost = authedPage.waitForResponse(
        (res) =>
          res.url().includes(`/api/v1/workflows/documents/${workflowId}/run`) &&
          res.request().method() === "POST",
      );
      await row.getByRole("button", { name: "Run now" }).click();
      await panel.getByRole("button", { name: "Start run" }).click();
      expect((await runPost).status()).toBe(200);
      await expect(row.getByRole("button", { name: /Started/ })).toBeVisible({
        timeout: 15_000,
      });

      // The run parks on the first-response human task on this ticket.
      const task = await poll(
        async () => {
          const inbox = await api<{ tasks: TaskView[] }>(
            `/workflow-tasks?subject_kind=ticket&subject_id=${ticket.id}&history=true`,
          );
          return (
            inbox.tasks.find(
              (t) =>
                t.rule_id === workflowId &&
                t.title === "Record the first response" &&
                t.status === "open",
            ) ?? null
          );
        },
        (found) => found !== null,
        "first-response task created",
      );
      expect(task).not.toBeNull();

      // Record a real staff response on the ticket, then complete the task.
      await api(`/tickets/${ticket.id}/comments`, {
        method: "POST",
        body: {
          body: "We have started triaging your request.",
          kind: "client_visible",
        },
      });
      await api(`/workflow-tasks/${task!.id}/complete`, {
        method: "POST",
        body: {
          note: "Replied to the client from the ticket.",
          fields: {
            first_response_channel: "ticket_comment",
            first_response_summary: "Told the client we started triage.",
          },
          files: [],
        },
      });

      // The worker resumes, verifies the real comment and finishes the run.
      await poll(
        () =>
          api<{ runs: RunView[] }>(`/workflows/runs?rule_id=${workflowId}&limit=10`),
        (page) => page.runs.some((run) => run.status === "succeeded"),
        "triage run succeeds after the first response",
        90_000,
      );
      const sla = await api<SlaView>(`/tickets/${ticket.id}/sla`);
      expect(sla.applied).toBe(true);
      expect(sla.state?.first_responded_at).toBeTruthy();

      // The ticket's record panel shows the completed first-response task.
      await authedPage.reload();
      const reloaded = authedPage.getByRole("region", { name: "Workflows and tasks" });
      await expect(reloaded).toBeVisible({ timeout: 30_000 });
      await expect(reloaded).toContainText("Record the first response");
      await expect(reloaded).toContainText("completed");
    } finally {
      if (workflowId) await archive(api, workflowId);
    }
  });
});
