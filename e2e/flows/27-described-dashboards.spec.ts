// Flow 27 — described dashboards and spoken input. A mocked on-device
// recognizer produces the transcript, the authoring endpoint is intercepted so
// the flow can assert the exact text-only request, and the reviewer sees a
// multi-card proposal with its checks before anything is saved.
import { expect, test } from "../helpers/harness";

const AUTHORED = {
  valid: true,
  saved: false,
  dashboard: {
    name: "Service desk overview",
    cards: [
      {
        card_index: 0,
        name: "Tickets by priority",
        spec: {
          view: "tickets",
          filters: [],
          group_by: ["priority"],
          measures: [{ agg: "count" }],
          viz: "bar",
        },
        card: {
          size: { span: "half", height: "regular" },
          window_days: 30,
          refresh: { every_minutes: 60, reach_days: 0 },
        },
        shape: "chart",
        reads: "A chart over tickets grouped by priority, showing a count of rows.",
        valid: true,
        issues: [],
        diff: [],
      },
      {
        card_index: 1,
        name: "Open ticket count",
        spec: {
          view: "tickets",
          filters: [],
          group_by: [],
          measures: [{ agg: "count" }],
          viz: "stat",
        },
        card: {
          size: { span: "third", height: "compact" },
          window_days: 30,
          refresh: { every_minutes: 60, reach_days: 0 },
        },
        shape: "stat",
        reads: "A stat over tickets, showing a count of rows.",
        valid: true,
        issues: [],
        diff: [],
      },
    ],
    arrangement: [
      { card_index: 0, span: "half", height: "regular" },
      { card_index: 1, span: "third", height: "compact" },
    ],
    arrangement_adjustments: [],
    valid: true,
  },
  issues: [],
  diff: [],
  tool_calls: [],
  usage: { prompt_tokens: 10, completion_tokens: 20, steps: 1 },
  model_info: { provider: "openai", model: "test", resolution: "test" },
  catalogue: { views: 1, shapes: 3, rules: 3, prompt_chars: 100 },
  verification: {
    ran: true,
    checked: [
      "the spec and card pass the same boundary the save and run routes use",
      "a chart has rows, a table has headers, a stat has a number",
    ],
    attempts: [{ round: 0, findings: [] }],
    repaired: [],
    findings: [],
  },
};

test("dashboards: spoken input becomes an editable request and a reviewed multi-card draft @surface:reports", async ({
  authedPage,
}) => {
  let authoredBody: Record<string, unknown> | null = null;
  await authedPage.addInitScript(() => {
    class FakeSpeechRecognition {
      lang = "";
      continuous = false;
      interimResults = false;
      processLocally = true;
      onresult: ((event: unknown) => void) | null = null;
      onerror: ((event: { error?: string }) => void) | null = null;
      onend: (() => void) | null = null;
      start() {}
      stop() {
        this.onend?.();
      }
      abort() {}
    }
    Object.defineProperty(FakeSpeechRecognition.prototype, "processLocally", {
      value: true,
      writable: true,
    });
    (window as unknown as Record<string, unknown>).SpeechRecognition = FakeSpeechRecognition;
    (window as unknown as Record<string, unknown>).__emitSpeech = (text: string) => {
      const recognition = (window as unknown as { __recognition?: FakeSpeechRecognition })
        .__recognition;
      const results = [Object.assign([{ transcript: text }], { isFinal: true })];
      recognition?.onresult?.({ resultIndex: 0, results });
    };
  });
  // Capture the instance after start() so the test can emit a final result.
  await authedPage.route("**/api/v1/reports/author", async (route) => {
    authoredBody = route.request().postDataJSON() as Record<string, unknown>;
    await route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify(AUTHORED),
    });
  });
  await authedPage.addInitScript(() => {
    const original = (window as unknown as Record<string, unknown>).SpeechRecognition as {
      new (): unknown;
    };
    const records = window as unknown as { __recognition?: unknown };
    const wrapped = function (this: unknown) {
      const instance = new original();
      records.__recognition = instance;
      return instance;
    };
    wrapped.prototype = original.prototype;
    Object.defineProperty(wrapped, "processLocally", { value: true });
    (window as unknown as Record<string, unknown>).SpeechRecognition = wrapped;
  });

  await authedPage.goto("/dashboards");
  await expect(authedPage.getByTestId("dashboard-describe-entry")).toBeVisible({
    timeout: 30_000,
  });
  await authedPage.getByTestId("dashboard-describe-entry").click();

  const box = authedPage.getByLabel("What should this dashboard show?");
  await expect(box).toBeVisible();
  await authedPage.getByTestId("dashboard-voice-talk").click();
  const card = authedPage.getByTestId("dashboard-voice-talk-card");
  await expect(card).toHaveAttribute("data-state", "listening");
  await authedPage.evaluate(() =>
    (window as unknown as { __emitSpeech: (text: string) => void }).__emitSpeech(
      "Service desk overview with tickets by priority and open count. ",
    ),
  );
  await expect(box).toHaveValue("Service desk overview with tickets by priority and open count.");
  await authedPage.getByTestId("dashboard-voice-stop").click();
  await expect(authedPage.getByTestId("dashboard-voice-stopped")).toHaveAttribute(
    "data-state",
    "stopped",
  );
  await expect(box).not.toHaveAttribute("readonly", "true");
  await box.fill("Service desk overview with tickets by priority and open count. Keep it to two cards.");

  await authedPage.getByRole("button", { name: "Generate a draft" }).click();
  const panel = authedPage.getByTestId("dashboard-draft-panel");
  await expect(panel).toHaveAttribute("data-status", "ready", { timeout: 15_000 });
  await expect(authedPage.getByTestId("dashboard-draft-card-0")).toContainText(
    "Tickets by priority",
  );
  await expect(authedPage.getByTestId("dashboard-draft-card-1")).toContainText(
    "Open ticket count",
  );
  await expect(panel).toContainText("nothing failed");
  await expect(authedPage.getByTestId("dashboard-accept-draft")).toBeEnabled();

  expect(authoredBody).not.toBeNull();
  expect(authoredBody?.target).toBe("dashboard");
  expect(authoredBody?.transcript).toContain("Keep it to two cards.");
  expect(Object.keys(authoredBody ?? {}).sort()).toEqual([
    "surface_key",
    "target",
    "transcript",
  ]);
  await expect(authedPage.locator("audio")).toHaveCount(0);
});
