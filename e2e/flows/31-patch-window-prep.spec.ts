// Flow 31 — patch-window prep default workflow (#416): schedule a per-client
// patch window from the client record's panel, start an ad-hoc window, work
// through all five required prep tasks in the task inbox and see the recorded
// outcome in the client patch-window history.
import { expect, test } from "../helpers/harness";
import { authedFetch } from "../helpers/api";

interface WorkflowView {
  id: string;
  name: string;
  enabled: boolean;
  trigger_event: string;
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

interface PatchWindowView {
  outcome: string | null;
  outcome_evidence: string | null;
  outcome_notes: string | null;
  notice_state: string;
  prep_state: { total: number; completed: number; waived: number; open: number };
}

interface ClientPatchWindowView {
  upcoming: PatchWindowView[];
  history: PatchWindowView[];
  last_outcome: PatchWindowView | null;
}

interface ScheduleView {
  id: string;
  workflow_id: string;
  timezone: string;
  inputs: Record<string, unknown>;
  next_run_at: string;
}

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

const STEPS = [
  { title: "Confirm the patch window schedule", kind: "confirm" },
  { title: "Review the client notice state", kind: "notice" },
  { title: "Check maintenance periods and open risks", kind: "risks" },
  { title: "Confirm the lined-up pre-window work", kind: "work" },
  { title: "Record the patch window outcome", kind: "outcome" },
] as const;

test.describe("patch-window prep", { tag: "@surface:sweep" }, () => {
  test("schedules and starts a window, completes prep and records the outcome", async ({
    authedPage,
    ownerTokens,
  }) => {
    const api = authedFetch(ownerTokens.access_token);
    const run = `${Date.now()}-${Math.floor(Math.random() * 1_000_000)}`;
    const clientName = `E2E Patch Client ${run}`;
    const workflowName = `E2E Patch-window prep ${run}`;
    let workflowId: string | null = null;
    let scheduleId: string | null = null;

    const openTasks = async (clientId: string) =>
      (
        await api<{ tasks: TaskView[] }>(
          `/workflow-tasks?status=open&subject_kind=client&subject_id=${clientId}`,
        )
      ).tasks;

    try {
      const client = await api<{ id: string }>("/clients", {
        method: "POST",
        body: { name: clientName, idempotency_key: `e2e-patch-client-${run}` },
      });
      const created = await api<WorkflowView>("/workflows/templates/patch-window-prep/use", {
        method: "POST",
        body: { name: workflowName },
      });
      workflowId = created.id;
      const enabled = await api<WorkflowView>(`/workflows/documents/${workflowId}`, {
        method: "PATCH",
        body: { enabled: true },
      });
      expect(enabled.enabled).toBe(true);

      // Configure the per-client schedule on the client record panel.
      await authedPage.goto(`/clients/${client.id}`);
      const panel = authedPage.getByTestId("patch-window-panel");
      await expect(panel).toBeVisible({ timeout: 30_000 });
      await panel.getByLabel("Timezone").fill("America/New_York");
      await panel.getByLabel("Lead time before window (hours)").fill("24");
      await panel.getByLabel("Sites or scope").fill(`Acme HQ ${run}`);
      await panel.getByLabel("Responsible team").fill("Network operations");
      await panel.getByLabel("Extra notice emails").fill("it@acme.example");
      const createSchedule = authedPage.waitForResponse(
        (res) =>
          res.url().includes("/api/v1/workflows/schedules") &&
          res.request().method() === "POST",
      );
      await panel.getByTestId("patch-schedule-save").click();
      const scheduleResponse = await createSchedule;
      expect(scheduleResponse.status()).toBe(200);
      const saved = (await scheduleResponse.json()) as { schedule?: ScheduleView };
      scheduleId = saved.schedule?.id ?? null;
      await expect(panel.getByText("Schedule saved.")).toBeVisible({ timeout: 15_000 });
      expect(saved.schedule?.timezone).toBe("America/New_York");
      expect(saved.schedule?.inputs).toMatchObject({
        lead_time_hours: 24,
        scope: `Acme HQ ${run}`,
        responsible_team: "Network operations",
        notify_emails: "it@acme.example",
      });

      // Start an ad-hoc window from the same client panel.
      await panel.getByLabel("Window start").fill("2031-01-10T09:00");
      await panel.getByLabel("Window end").fill("2031-01-10T11:00");
      await panel.getByLabel("Ad-hoc scope").fill(`Branch office ${run}`);
      const runPost = authedPage.waitForResponse(
        (res) =>
          res.url().includes(`/api/v1/workflows/documents/${workflowId}/run`) &&
          res.request().method() === "POST",
      );
      await panel.getByTestId("patch-start-button").click();
      const runResponse = await runPost;
      expect(runResponse.status()).toBe(200);
      const started = (await runResponse.json()) as { subject_id?: string };
      expect(started.subject_id).toBe(client.id);
      await expect(panel.getByText("Patch-window prep started.")).toBeVisible({ timeout: 15_000 });

      // Every required prep step appears in order and gates on its fields/note.
      for (const step of STEPS) {
        const task = await poll(
          async () =>
            (await openTasks(client.id)).find((t) => t.title === step.title) ?? null,
          (found) => found !== null,
          `task "${step.title}" created`,
        );
        expect(task).not.toBeNull();

        await authedPage.goto("/automations/tasks");
        const article = authedPage
          .locator("article")
          .filter({ has: authedPage.locator(`a[href="/clients/${client.id}"]`) })
          .filter({ hasText: step.title })
          .first();
        await expect(article).toBeVisible({ timeout: 30_000 });
        if (step.kind === "confirm") {
          await article
            .getByRole("checkbox", { name: /Schedule and window confirmed/ })
            .check();
        } else if (step.kind === "risks") {
          await article
            .getByRole("checkbox", { name: /Maintenance periods and open risks reviewed/ })
            .check();
          await article.getByLabel(/Record links reviewed/).fill("None open for this window");
        } else if (step.kind === "work") {
          await article.getByLabel(/Work reference/).fill("Patch windows project");
        } else if (step.kind === "outcome") {
          await article.getByLabel(/Window outcome/).selectOption("went_ahead");
          await article.getByLabel(/Evidence reference/).fill("change CHG-E2E");
        }
        await article
          .getByPlaceholder("What did you do, check or find?")
          .fill(`Evidence for ${step.title} (${run})`);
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
          `task "${step.title}" recorded`,
        );
        expect(completed.status).toBe("completed");
      }

      const runs = await poll(
        () =>
          api<{ runs: RunView[] }>(`/workflows/runs?rule_id=${workflowId}&limit=10`),
        (page) => page.runs.some((r) => r.status === "succeeded"),
        "patch-window run succeeded",
      );
      expect(runs.runs.some((r) => r.status === "succeeded")).toBe(true);

      const view = await poll(
        () => api<ClientPatchWindowView>(`/workflows/patch-window/clients/${client.id}`),
        (v) => v.last_outcome?.outcome === "went_ahead",
        "patch-window outcome recorded",
      );
      expect(view.last_outcome?.outcome_evidence).toBe("change CHG-E2E");
      expect(view.last_outcome?.prep_state.total).toBe(5);

      // The client record panel shows the recorded outcome in its history.
      await authedPage.goto(`/clients/${client.id}`);
      await expect(panel).toBeVisible({ timeout: 30_000 });
      await expect(panel.getByTestId("patch-last-outcome")).toContainText("Went ahead");
      await expect(panel.getByTestId("patch-history-panel")).toContainText("change CHG-E2E");
    } finally {
      if (scheduleId) {
        await api(`/workflows/schedules/${scheduleId}`, { method: "DELETE" }).catch(() => {});
      }
      if (workflowId) {
        await api(`/workflows/documents/${workflowId}/archive`, { method: "POST" }).catch(
          () => {},
        );
      }
    }
  });
});
