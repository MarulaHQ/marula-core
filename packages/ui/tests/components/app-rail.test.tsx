/**
 * AppRail row geometry (issue 305). An expanded rail is one column: every
 * `[data-slot="rail-item"]` fills it, so a leaf destination and a grouped one
 * share a width and a left edge. Before this test the leaf rows fell back to
 * content width and the parent's `justify-center` indented Today and Settings
 * against every other row. Collapsed rows keep their square tile.
 */
import { describe, expect, it } from "vitest";
import { render } from "@testing-library/react";
import { AppRail, RailItem } from "../../src/kit/ui/app-rail";

function row(): HTMLElement {
  const { container } = render(
    <AppRail expanded>
      <RailItem asChild icon={<span />} label="Today" href="/today">
        <a href="/today">Today</a>
      </RailItem>
    </AppRail>,
  );
  return container.querySelector('[data-slot="rail-item"]') as HTMLElement;
}

describe("RailItem width", () => {
  it("fills the expanded rail and starts at the left edge", () => {
    const item = row();
    expect(item.className).toContain("w-full");
    expect(item.className).toContain("justify-start");
  });

  it("keeps the square tile when collapsed", () => {
    const { container } = render(
      <AppRail expanded={false}>
        <RailItem asChild icon={<span />} label="Today" href="/today">
          <a href="/today">Today</a>
        </RailItem>
      </AppRail>,
    );
    const item = container.querySelector('[data-slot="rail-item"]') as HTMLElement;
    expect(item.className).toContain("w-11");
    expect(item.className).not.toContain("w-full");
  });
});
