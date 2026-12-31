// Flow 24 — Wave 46 surfaces: dashboard card sizing, and the report authoring
// draft row. Both are new in the same group, and neither had a browser pass.
//
// What this proves, and what it does not. A card's span and height are controls
// read from the server's catalogue, and the choice survives a reload through the
// per-user settings row — that is the whole persistence loop, not a DOM
// assertion. The authoring page offers typed input and an on-device voice
// control (never remote speech, audio or file capture); a generate call
// reaches the real endpoint, and this stack configures no provider, so the
// honest outcome is a typed "not available" answer rather than a draft, and
// the row must say which. A mocked on-device recognizer proves the spoken
// transcript reaches the editable box and the authoring request.
import { expect, test } from "../helpers/harness";

test("dashboards: a card's size is a control and it survives a reload @surface:reports", async ({ authedPage }) => {
  await authedPage.goto("/dashboards");

  const grid = authedPage.getByTestId("dashboard-grid");
  await expect(grid).toBeVisible({ timeout: 30_000 });

  // The read-only notice is the one state where there is nothing to size.
  await expect(authedPage.getByTestId("dashboard-readonly")).toHaveCount(0);

  const card = grid.locator("[data-widget-id]").first();
  await expect(card).toBeVisible();

  const title = await card.getByRole("heading").first().innerText();
  const before = await card.getAttribute("data-card-height");

  await card.getByRole("button", { name: `Size and position for ${title}` }).click();
  const panel = card.getByRole("radiogroup", { name: `${title} card height` });
  await expect(panel).toBeVisible();

  // "Tall" is the tallest height the catalogue publishes today. Choosing it by
  // its visible label keeps this independent of the slug behind it.
  const tall = panel.getByRole("radio", { name: "Tall" });
  await expect(tall).toBeVisible();

  // The write is asynchronous: wait for the settings PUT rather than racing the
  // reload against it, and fail loudly if the server refused the arrangement.
  const put = authedPage.waitForResponse(
    (res) =>
      res.url().includes("/api/v1/settings/user") && res.request().method() === "PUT",
  );
  await tall.click();
  expect((await put).status()).toBeLessThan(400);

  await expect(card).toHaveAttribute("data-card-height", "tall");
  expect(before).not.toBe("tall");
  await expect(authedPage.getByTestId("dashboard-save-error")).toHaveCount(0);

  // The stored arrangement, not the in-memory one: a reload re-reads settings.
  await authedPage.reload();
  const reloaded = authedPage.getByTestId("dashboard-grid").locator("[data-widget-id]").first();
  await expect(reloaded).toHaveAttribute("data-card-height", "tall", { timeout: 30_000 });

  // Put it back so the run leaves the demo org as it found it.
  await reloaded.getByRole("button", { name: `Size and position for ${title}` }).click();
  await reloaded
    .getByRole("radiogroup", { name: `${title} card height` })
    .getByRole("radio", { name: "Regular" })
    .click();
  await expect(reloaded).toHaveAttribute("data-card-height", "regular");
});

test("report authoring: typed or spoken transcript, and a refusal is stated rather than faked @surface:reports", async ({
  authedPage,
}) => {
  await authedPage.goto("/reports/author");

  const box = authedPage.getByRole("textbox").first();
  await expect(box).toBeVisible({ timeout: 30_000 });

  // No audio or file capture affordance; the voice control is either the typed
  // unavailable state or the on-device Talk control.
  await expect(authedPage.locator("audio")).toHaveCount(0);
  await expect(authedPage.locator("input[type=file]")).toHaveCount(0);
  const voice = authedPage.getByTestId("transcript-voice");
  await expect(voice).toBeVisible();
  await expect(voice).toHaveAttribute("data-state", /^(idle|unsupported)$/);

  const generate = authedPage.getByRole("button", { name: /Generate/i }).first();
  await expect(generate).toBeDisabled();

  await box.fill("Tickets per client this quarter, as a bar chart, refreshed daily.");
  await expect(generate).toBeEnabled();
  await generate.click();

  // One of two honest endings: a draft row with its status, or a typed refusal.
  // This stack holds no provider credential, so the refusal is the expected one.
  const row = authedPage.getByTestId("report-draft-row");
  // The row appears while the call is in flight ("drafting"); wait for a
  // terminal status before reading it, or the assertion races the answer.
  await expect(row).toHaveAttribute(
    "data-status",
    /^(refused|ready|needs_fixes)$/,
    { timeout: 60_000 },
  );

  const status = await row.getAttribute("data-status");
  if (status === "refused") {
    // The admission path answered. Since the close-out lane an AI refusal is
    // its own typed state above the row (reason plus remedy); any other
    // refusal keeps the row's alert. Either way it is stated and not empty.
    const gate = authedPage.getByTestId("ai-gate-notice");
    const inRow = row.getByRole("alert");
    const refusal = gate.or(inRow).first();
    await expect(refusal).toBeVisible();
    await expect(refusal).not.toBeEmpty();
  } else {
    expect(status).toMatch(/^(ready|needs_fixes)$/);
    await expect(row.getByRole("heading").first()).toBeVisible();
  }
});

test("report authoring: on-device speech becomes editable text and reaches the authoring request @surface:reports", async ({
  authedPage,
}) => {
  await authedPage.addInitScript(() => {
    const scope = window as unknown as Record<string, unknown>;
    let active = false;
    let instance: { onresult?: ((event: unknown) => void) | null } | null = null;
    scope.__speechNetworkCalls = 0;
    scope.__speechProcessLocally = null;
    scope.__mediaRecorderUsed = false;
    const originalFetch = window.fetch.bind(window);
    window.fetch = (...args: Parameters<typeof fetch>) => {
      if (active) {
        scope.__speechNetworkCalls = (scope.__speechNetworkCalls as number) + 1;
      }
      return originalFetch(...args);
    };
    class UploadCapture {
      constructor() {
        scope.__mediaRecorderUsed = true;
      }
    }
    scope.MediaRecorder = UploadCapture;
    class MockRecognition {
      lang = "";
      continuous = false;
      interimResults = false;
      processLocally = false;
      onresult: ((event: unknown) => void) | null = null;
      onerror: ((event: unknown) => void) | null = null;
      onend: (() => void) | null = null;
      constructor() {
        instance = this;
      }
      start() {
        active = true;
        scope.__speechProcessLocally = this.processLocally;
      }
      stop() {
        active = false;
        this.onend?.();
      }
      abort() {
        active = false;
      }
    }
    Object.defineProperty(MockRecognition.prototype, "processLocally", {
      value: false,
      writable: true,
      configurable: true,
    });
    scope.SpeechRecognition = MockRecognition;
    scope.__emitSpeech = (text: string) => {
      if (instance === null || typeof instance.onresult !== "function") return;
      const result = Object.assign([{ transcript: text }], { isFinal: true });
      instance.onresult({ resultIndex: 0, results: [result] });
    };
  });

  await authedPage.goto("/reports/author");
  await expect(authedPage.locator("audio")).toHaveCount(0);
  await expect(authedPage.locator("input[type=file]")).toHaveCount(0);

  const spoken = "Tickets by priority this month, as a bar chart.";
  await authedPage.getByTestId("transcript-voice").click();
  await expect(authedPage.getByTestId("transcript-voice-status")).toHaveAttribute(
    "data-state",
    "listening",
  );
  await authedPage.evaluate((text) => {
    (window as unknown as { __emitSpeech: (value: string) => void }).__emitSpeech(text);
  }, spoken);
  const box = authedPage.getByRole("textbox").first();
  await expect(box).toHaveValue(spoken);

  // The speech stays editable before Generate.
  const edited = `${spoken} `;
  await box.fill(edited);
  await authedPage.getByTestId("transcript-voice-stop").click();
  await expect(authedPage.getByTestId("transcript-voice-status")).toHaveAttribute(
    "data-state",
    "stopped",
  );

  const requests: Array<Record<string, unknown>> = [];
  await authedPage.route("**/api/v1/reports/author", async (route) => {
    requests.push(route.request().postDataJSON() as Record<string, unknown>);
    await route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify({
        valid: true,
        saved: false,
        draft: {
          name: "Spoken tickets",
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
        },
        issues: [],
        diff: [],
        tool_calls: [],
        usage: { prompt_tokens: 1, completion_tokens: 1, steps: 1 },
        model_info: { provider: "test", model: "test", resolution: "requested" },
        catalogue: { views: 1, shapes: 3, rules: 3, prompt_chars: 100 },
        verification: {
          ran: true,
          checked: ["a chart has rows"],
          attempts: [{ round: 0, findings: [] }],
          repaired: [],
          findings: [],
        },
      }),
    });
  });
  await authedPage.getByRole("button", { name: "Generate a draft" }).click();
  await expect(authedPage.getByTestId("report-draft-row")).toHaveAttribute(
    "data-status",
    "ready",
    { timeout: 30_000 },
  );
  expect(requests).toHaveLength(1);
  expect(requests[0]?.transcript).toBe(edited);
  expect(requests[0]?.target).toBe("report");

  const speechState = await authedPage.evaluate(() => {
    const scope = window as unknown as Record<string, unknown>;
    return {
      network: scope.__speechNetworkCalls,
      mediaRecorder: scope.__mediaRecorderUsed,
    };
  });
  expect(speechState).toEqual({ network: 0, mediaRecorder: false });
  expect(
    await authedPage.evaluate(
      () => (window as unknown as Record<string, unknown>).__speechProcessLocally,
    ),
  ).toBe(true);
});

test("dashboards: Describe a dashboard opens a multi-card review without writing @surface:reports", async ({
  authedPage,
}) => {
  const requests: Array<Record<string, unknown>> = [];
  const writes: string[] = [];
  authedPage.on("request", (request) => {
    const path = new URL(request.url()).pathname;
    if (
      (request.method() === "POST" && path.endsWith("/api/v1/report-definitions")) ||
      (request.method() === "PUT" && path.endsWith("/api/v1/settings/user"))
    ) {
      writes.push(`${request.method()} ${path}`);
    }
  });
  await authedPage.route("**/api/v1/reports/author", async (route) => {
    requests.push(route.request().postDataJSON() as Record<string, unknown>);
    const spec = {
      view: "tickets",
      filters: [],
      group_by: ["priority"],
      measures: [{ agg: "count" }],
      viz: "bar",
    };
    const card = {
      size: { span: "half", height: "regular" },
      window_days: 30,
      refresh: { every_minutes: 60, reach_days: 0 },
    };
    await route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify({
        valid: true,
        saved: false,
        dashboard: {
          name: "Ops overview",
          reads: "A dashboard of 2 cards — Open tickets: chart. Total tickets: stat.",
          cards: [
            {
              index: 0,
              name: "Open tickets",
              spec,
              card,
              shape: "chart",
              reads: "A chart over tickets grouped by priority, showing a count of rows.",
              diff: [{ op: "add", path: "view", after: "tickets" }],
            },
            {
              index: 1,
              name: "Total tickets",
              spec,
              card: { ...card, size: { span: "third", height: "compact" } },
              shape: "stat",
              reads: "A stat over tickets, showing a count of rows.",
              diff: [{ op: "add", path: "view", after: "tickets" }],
            },
          ],
          arrangement: [
            { card_index: 0, span: "half", height: "regular" },
            { card_index: 1, span: "third", height: "compact" },
          ],
        },
        issues: [],
        diff: [],
        tool_calls: [],
        usage: { prompt_tokens: 1, completion_tokens: 1, steps: 1 },
        model_info: { provider: "test", model: "test", resolution: "requested" },
        catalogue: {
          views: 1,
          shapes: 3,
          rules: 3,
          prompt_chars: 100,
          max_cards: 8,
          max_steps: 24,
        },
        verification: {
          ran: true,
          checked: ["a chart has rows", "a stat has a number"],
          attempts: [{ round: 0, findings: [] }],
          repaired: [],
          findings: [],
        },
      }),
    });
  });

  await authedPage.goto("/dashboards");
  await expect(authedPage.getByTestId("dashboard-describe-entry")).toBeVisible({
    timeout: 30_000,
  });
  await authedPage.getByTestId("dashboard-describe-dashboard-entry").click();
  const box = authedPage.getByLabel("What should this dashboard answer?");
  await expect(box).toBeVisible();
  await expect(authedPage.locator("audio")).toHaveCount(0);
  await expect(authedPage.locator("input[type=file]")).toHaveCount(0);

  await box.fill("Open tickets and a total ticket count.");
  await authedPage.getByRole("button", { name: "Generate a draft" }).click();
  const row = authedPage.getByTestId("dashboard-draft-row");
  await expect(row).toHaveAttribute("data-status", "ready", { timeout: 30_000 });
  await expect(row.getByTestId("dashboard-layout-preview")).toBeVisible();
  await expect(row.getByTestId("dashboard-layout-preview")).toContainText(
    "Open tickets",
  );
  await expect(row.getByTestId("dashboard-card-section-0")).toBeVisible();
  await expect(row.getByTestId("dashboard-card-section-1")).toBeVisible();
  await expect(row.getByTestId("dashboard-card-edit-0")).toHaveAttribute(
    "href",
    /^\/reports\?spec=/,
  );
  expect(requests).toHaveLength(1);
  expect(requests[0]?.target).toBe("dashboard");
  expect(requests[0]?.transcript).toBe("Open tickets and a total ticket count.");
  expect(writes).toEqual([]);
});

test("a described schedule becomes fields, and a cadence the route cannot express is refused @surface:reports", async ({
  authedPage,
}) => {
  await authedPage.goto("/reports");
  await authedPage.getByRole("tab", { name: /Schedules/ }).click();

  const phrase = authedPage.getByLabel("In your own words");
  await expect(phrase).toBeVisible({ timeout: 30_000 });

  // A phrase the wire shape cannot carry is refused with a reason, not bent
  // into the nearest cadence: weekly is one weekday, never "every other".
  await phrase.fill("every other Tuesday at 09:00");
  await authedPage.getByRole("button", { name: "Read it" }).click();
  await expect(authedPage.getByText(/never every other week/i)).toBeVisible();

  // A phrase it can read becomes an editable sentence.
  await phrase.fill("every Monday at 09:00");
  await authedPage.getByRole("button", { name: "Read it" }).click();
  await expect(authedPage.getByText("Every Monday at 09:00").first()).toBeVisible();

  // Taking the proposal fills the existing form — the one route that saves.
  await authedPage.getByRole("button", { name: "Use this schedule" }).click();
  // The dialog is the writer, and the proposal also has a Weekday field: scope
  // the assertion to the dialog or it matches both.
  const dialog = authedPage.getByRole("dialog");
  await expect(dialog.getByLabel("Weekday")).toBeVisible({ timeout: 15_000 });
  await expect(dialog.getByLabel("Time of day")).toHaveValue("09:00");
});
