// Flow 31 — new-device onboarding default workflow (#410): start the seeded
// deterministic template from the client record panel for a new device, see
// the created asset and its onboarding status, then work through the four
// required evidence-gated steps in the task inbox until the run succeeds.
// Staged through the real API so the demo org's seeded copies stay untouched.
import type { Locator } from "@playwright/test";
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

interface RunResponse {
  subject_kind: string;
  subject_id?: string | null;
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

test.describe("new-device onboarding", { tag: "@surface:sweep" }, () => {
  test("start from the client record, show asset status and complete every step", async ({
    authedPage,
    ownerTokens,
  }) => {
    const api = authedFetch(ownerTokens.access_token);
    const run = `${Date.now()}-${Math.floor(Math.random() * 1_000_000)}`;
    const clientName = `E2E device client ${run}`;
    const workflowName = `E2E device onboarding ${run}`;
    const deviceTag = `E2E-NB-${run.slice(-6)}`;
    let workflowId: string | null = null;

    try {
      const client = await api<{ id: string }>("/clients", {
        method: "POST",
        body: { name: clientName, idempotency_key: `e2e-device-client-${run}` },
      });
      const created = await api<WorkflowView>("/workflows/templates/new-device-onboarding/use", {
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

      // Start the workflow from the client record's New-device onboarding panel.
      await authedPage.goto(`/clients/${client.id}`);
      const panel = authedPage.getByRole("region", { name: "New-device onboarding" });
      await expect(panel).toBeVisible({ timeout: 30_000 });
      await panel.getByLabel("Device name *").fill(`E2E laptop ${run}`);
      await panel.getByLabel("Asset tag *").fill(deviceTag);
      await panel.getByLabel("Device type").fill("laptop");
      await panel.getByLabel("Serial number").fill(`SN-${run}`);
      const runPost = authedPage.waitForResponse(
        (res) =>
          res.url().includes(`/api/v1/workflows/documents/${workflowId}/run`) &&
          res.request().method() === "POST",
      );
      await panel.getByTestId("device-onboarding-start").click();
      const runResponse = await runPost;
      expect(runResponse.status()).toBe(200);
      const started = (await runResponse.json()) as RunResponse;
      expect(started.subject_kind).toBe("asset");
      const assetId = started.subject_id;
      expect(assetId).toBeTruthy();
      await expect(panel.getByRole("link", { name: "Open asset" })).toBeVisible({
        timeout: 15_000,
      });

      // The created asset exists on the client and its record shows onboarding
      // status plus the run timeline link.
      await authedPage.goto(`/assets/${assetId}`);
      const status = authedPage.getByTestId("device-onboarding-status");
      await expect(status).toBeVisible({ timeout: 30_000 });
      await expect(status).toContainText(/In progress|Waiting for a person/, {
        timeout: 30_000,
      });
      await expect(status.getByRole("link", { name: "Open run timeline" })).toBeVisible();

      // Complete each required step with typed evidence in the task inbox.
      const steps: {
        title: string;
        fill: (article: Locator) => Promise<void>;
      }[] = [
        {
          title: "Confirm the asset record",
          fill: async (article) => {
            await article.getByLabel(/Asset record check/).selectOption("confirmed");
            await article.getByLabel(/Asset evidence reference/).fill(`Asset ${deviceTag} on ${clientName}`);
          },
        },
        {
          title: "Deploy the agreed monitoring or management agent",
          fill: async (article) => {
            await article.getByLabel(/Monitoring or management state/).selectOption("confirmed_manually");
            await article.getByLabel(/Connector record or manual evidence/).fill("Manual agent install confirmed");
          },
        },
        {
          title: "Label the device",
          fill: async (article) => {
            await article.getByLabel(/Label outcome/).selectOption("not_printed_no_transport");
            await article.getByLabel(/Label code or template/).fill(deviceTag);
            await article.getByLabel(/Label evidence/).fill("No label printer available in E2E browser");
          },
        },
        {
          title: "Record access and credential checks",
          fill: async (article) => {
            await article.getByLabel(/Access check outcome/).selectOption("references_recorded");
            await article.getByLabel(/Secret or document reference/).fill("vault:device-handover-reference");
            await article.getByLabel(/Access evidence/).fill("Recorded reference only; no secret value");
          },
        },
      ];

      for (const step of steps) {
        const task = await poll(
          async () => {
            const inbox = await api<{ tasks: TaskView[] }>(
              `/workflow-tasks?status=open&subject_kind=asset&subject_id=${assetId}`,
            );
            return inbox.tasks.find((item) => item.title === step.title) ?? null;
          },
          (found) => found !== null,
          `task "${step.title}" created`,
        );
        expect(task).not.toBeNull();

        await authedPage.goto("/automations/tasks");
        const article = authedPage
          .locator("article")
          .filter({ has: authedPage.locator(`a[href="/assets/${assetId}"]`) })
          .filter({ hasText: step.title })
          .first();
        await expect(article).toBeVisible({ timeout: 30_000 });
        await step.fill(article);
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
          (item) => item.status === "completed",
          `task "${step.title}" completion recorded`,
        );
        expect(completed.status).toBe("completed");
      }

      const runs = await poll(
        () =>
          api<{ runs: RunView[] }>(`/workflows/runs?rule_id=${workflowId}&limit=10`),
        (page) => page.runs.some((item) => item.status === "succeeded"),
        "device onboarding run succeeded",
      );
      expect(runs.runs.some((item) => item.status === "succeeded")).toBe(true);

      // The asset page now shows the completed onboarding status.
      await authedPage.goto(`/assets/${assetId}`);
      const finalStatus = authedPage.getByTestId("device-onboarding-status");
      await expect(finalStatus).toBeVisible({ timeout: 30_000 });
      await expect(finalStatus).toContainText("Complete", { timeout: 15_000 });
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
