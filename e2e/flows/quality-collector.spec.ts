// Collector unit proof: the layout checks against hand-built pages.
//
// No stack, no network, no seeded record. `page.setContent` renders one
// deliberate defect at a time, and the test asserts the collector names it.
// This is where the acceptance case "a 1200px panel at 768 fails" lives, so it
// runs on every quality pass without needing an overflow to exist in the app.
import { test, expect } from "@playwright/test";
import { collectLayout } from "../quality/layout";
import { installQuarantine } from "../helpers/quarantine";

installQuarantine(test);

test.describe("layout collector", { tag: "@surface:sweep" }, () => {
  test("a 1200px panel at 768 is a page overflow", async ({ page }) => {
    await page.setViewportSize({ width: 768, height: 1024 });
    await page.setContent(`<style>html,body{margin:0;padding:0}</style><main><div style="width:1200px;height:40px">wide</div></main>`);
    const findings = await collectLayout(page, { width: 768, height: 1024 });
    const overflow = findings.find((f) => f.check === "page-overflow-x");
    expect(overflow, JSON.stringify(findings)).toBeTruthy();
    expect(overflow!.message).toMatch(/432px/);
    expect(overflow!.severity).toBe("error");
  });

  test("an sr-only 1×1 link is not a collapsed control", async ({ page }) => {
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.setContent(`
      <main>
        <a href="#main" class="sr-only" style="position:absolute;width:1px;height:1px;overflow:hidden;clip:rect(0,0,0,0)">Skip to content</a>
      </main>`);
    const findings = await collectLayout(page, { width: 1440, height: 900 });
    expect(findings.filter((f) => f.check === "zero-size-control")).toEqual([]);
  });

  test("a 35×20 link at 390 is a warning, not a blocking finding", async ({ page }) => {
    await page.setViewportSize({ width: 390, height: 844 });
    await page.setContent(`
      <main><a href="/legal" style="display:inline-block;width:35px;height:20px">Terms</a></main>`);
    const findings = await collectLayout(page, { width: 390, height: 844 });
    const touch = findings.find((f) => f.check === "touch-target-small");
    expect(touch).toBeTruthy();
    expect(touch!.severity).toBe("warn");
  });

  test("a closed drawer parked off-canvas is not content past the viewport", async ({ page }) => {
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.setContent(`
      <main>
        <div style="position:fixed;left:-400px;top:0;width:360px;height:600px">
          <button style="width:100px;height:40px">Menu</button>
        </div>
      </main>`);
    const findings = await collectLayout(page, { width: 1440, height: 900 });
    expect(findings.filter((f) => f.check === "element-past-viewport")).toEqual([]);
  });
});
