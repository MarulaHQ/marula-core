// Flow 27 — New-client onboarding default workflow (#409): start the seeded
// deterministic template for an existing client from the client record's
// Workflows & tasks panel, then work through all six required human steps in
// the task inbox until the run succeeds. Staged through the real API so the
// demo org's seeded copies stay untouched.
import { expect, test } from "../helpers/harness";
import { authedFetch } from "../helpers/api";

interface WorkflowView {
  id: string;
  name: string;
  enabled: boolean;
  trigger_event: string;
  revision: number;
}

interface TaskView {
  id: string;
  run_id: string;
  title: string;
  status: string;
}

interface RunView {
  id: string;
  rule_id: string | null;
  status: string;
}

const STEPS = [
  "Confirm client record and billing details",
  "Prepare portal access",
  "Set up shared folders and credential structure",
  "Confirm onboarding project and tasks",
  "Record welcome communication state",
  "Complete handover setup",
];

async function poll<T>(
  read: () => Promise<T>,
  done: (value: T) => boolean,
  label: string,
  timeoutMs = 90_000,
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

test.describe("new-client onboarding", { tag: "@surface:sweep" }, () => {
  test("start from the client record and complete every onboarding step", async ({
    authedPage,
    ownerTokens,
  }) => {
    const api = authedFetch(ownerTokens.access_token);
    const run = `${Date.now()}-${Math.floor(Math.random() * 1_000_000)}`;
    const clientName = `E2E onboarding client ${run}`;
    const workflowName = `E2E onboarding ${run}`;
    let workflowId: string | null = null;

    try {
      const client = await api<{ id: string }>("/clients", {
        method: "POST",
        body: { name: clientName },
      });
      const created = await api<WorkflowView>("/workflows/templates/new-client-onboarding/use", {
        method: "POST",
        body: { name: workflowName },
      });
      workflowId = created.id;
      const enabled = await api<WorkflowView>(`/workflows/documents/${workflowId}`, {
        method: "PATCH",
        body: { enabled: true },
      });
      expect(enabled.enabled).toBe(true);
      expect(enabled.trigger_event).toBe("trigger.manual");

      // Start the workflow from the client record's Workflows & tasks panel.
      await authedPage.goto(`/clients/${client.id}`);
      const panel = authedPage.getByRole("region", { name: "Workflows and tasks" });
      await expect(panel).toBeVisible({ timeout: 30_000 });
      const row = panel.getByRole("link", { name: workflowName }).locator("..");
      await expect(row).toBeVisible({ timeout: 15_000 });
      const runPost = authedPage.waitForResponse(
        (res) =>
          res.url().includes(`/api/v1/workflows/documents/${workflowId}/run`) &&
          res.request().method() === "POST",
      );
      await row.getByRole("button", { name: "Run now" }).click();
      await panel.getByRole("button", { name: "Start run" }).click();
      const runResponse = await runPost;
      expect(runResponse.status()).toBe(200);
      const started = (await runResponse.json()) as { subject_id?: string };
      expect(started.subject_id).toBe(client.id);
      await expect(row.getByRole("button", { name: /Started/ })).toBeVisible({ timeout: 15_000 });

      // Each required step appears in the inbox only after the previous one is
      // completed; every step requires an evidence note.
      for (const title of STEPS) {
        const task = await poll(
          async () => {
            const inbox = await api<{ tasks: TaskView[] }>(
              `/workflow-tasks?status=open&subject_kind=client&subject_id=${client.id}`,
            );
            return inbox.tasks.find((t) => t.title === title) ?? null;
          },
          (found) => found !== null,
          `task "${title}" created`,
        );
        expect(task).not.toBeNull();

        await authedPage.goto("/automations/tasks");
        const article = authedPage
          .locator("article")
          .filter({ has: authedPage.locator(`a[href="/clients/${client.id}"]`) })
          .filter({ hasText: title })
          .first();
        await expect(article).toBeVisible({ timeout: 30_000 });
        await article
          .getByPlaceholder("What did you do, check or find?")
          .fill(`Evidence for ${title} (${run})`);
        const completePost = authedPage.waitForResponse(
          (res) =>
            res.url().includes(`/api/v1/workflow-tasks/${task!.id}/complete`) &&
            res.request().method() === "POST",
        );
        await article.getByRole("button", { name: "Complete task" }).click();
        expect((await completePost).status()).toBe(200);
        const completed = await poll(
          () => api<TaskView>(`/workflow-tasks/${task!.id}`),
          (t) => t.status === "completed",
          `task "${title}" completion recorded`,
        );
        expect(completed.status).toBe("completed");
      }

      // The final task completion resumes the parked run to success.
      const runs = await poll(
        () =>
          api<{ runs: RunView[] }>(`/workflows/runs?rule_id=${workflowId}&limit=10`),
        (page) => page.runs.some((r) => r.status === "succeeded"),
        "onboarding run succeeded",
      );
      expect(runs.runs.some((r) => r.status === "succeeded")).toBe(true);
    } finally {
      if (workflowId) {
        try {
          await api(`/workflows/documents/${workflowId}/archive`, { method: "POST" });
        } catch {
          // Best-effort cleanup; the workflow belongs to the run's own org.
        }
      }
    }
  });
});
