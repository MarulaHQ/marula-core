// The comparator self-test: proves the pixel comparison without a stack.
//
// Two committed pages, one committed baseline. The reference render must match
// the baseline; the clone, moved one pixel, must NOT. Both run in the same
// project, at the same viewport, through the same `toHaveScreenshot` path the
// real state specs use — so a comparator setting that stops measuring pixels
// (a tolerance loosened to fit a flake, a missing mask, a `scale` change) fails
// here instead of quietly blessing a moved shell.
//
// Run: pnpm e2e:visual:self-test
// Write the baseline (reference page only; the shifted case self-skips while
// updating so it can never become the baseline):
//   pnpm e2e:visual:self-test --update-snapshots
import { expect, test } from "@playwright/test";
import { readFileSync } from "node:fs";
import * as path from "node:path";

const fixture = (name: string): string => readFileSync(path.join(__dirname, name), "utf8");

const REFERENCE = fixture("fixture.html");
const SHIFTED = fixture("fixture-shifted.html");
const NAME = "comparator-grid.png";

test("the committed fixture matches its baseline", async ({ page }) => {
  await page.setContent(REFERENCE, { waitUntil: "load" });
  await expect(page).toHaveScreenshot(NAME);
});

test("a clone shifted by one pixel fails the comparison", async ({ page }, testInfo) => {
  // Updating the baseline must write the reference render, never this one.
  const updating = testInfo.config.updateSnapshots;
  test.skip(
    updating === "all" || updating === "changed" || updating === "missing",
    "baseline update run: only the reference writes",
  );

  await page.setContent(SHIFTED, { waitUntil: "load" });

  // Catch the rejection instead of `test.fail()`: an expected-failure marker
  // would also accept a missing baseline or a browser that never rendered.
  // The message has to be the comparator's own verdict.
  const failure = await expect(page)
    .toHaveScreenshot(NAME)
    .then(
      () => null,
      (error: unknown) => error as Error,
    );

  expect(
    failure,
    "the 1px-shifted clone matched the baseline: the comparator is not comparing pixels",
  ).not.toBeNull();
  expect(failure?.message ?? "").toContain("are different");
});
