// The state list. One entry per baseline, one baseline per theme.
//
// A state is a ROUTE, a VIEWPORT and a PROOF. The proof is the assertion that
// runs after the page settles (`assert`): it is what makes the state a state
// rather than a screenshot of whatever happened to be on screen. Two of these
// proofs exist because the product's layout decisions are not plain media
// queries, and a width alone would not show whether the decision still holds:
//
//   - `workspace-classic-stacked` is captured at a viewport ABOVE the 767px CSS
//     breakpoint, because the classic workspace collapses its panes from the
//     box it measures (`PanelLayout` + ResizeObserver, `collapseBelowPx: 768`),
//     not from the viewport. The assertion reads `data-collapsed` off that box.
//   - `table-below-768` is the documented table decision (docs/theme.md): every
//     column stays, the surface scrolls sideways, the scroll container is its
//     own tab stop. The assertion checks all three, not just the width.
//
// Adding a state: give it an id that reads as what it shows, a viewport, a
// readiness selector that only exists once its real content is there, and an
// `assert` when a decision is what the state exists to prove. Never add a
// tolerance without a `reason`.
import { expect, type Page } from "@playwright/test";
import { DEMO_SERVICE_DESK_BOARD_ID, type DemoTicket } from "../../helpers/api";

export interface VisualFixtures {
  ticket: DemoTicket;
}

interface VisualStateBase {
  /** Baseline file name; also the test title. */
  id: string;
  width: number;
  height: number;
  /** Visible only once the real content has rendered (not a spinner). */
  ready: string;
  /** Interaction that puts the surface into the state being baselined. */
  act?: (page: Page) => Promise<void>;
  /** Readiness after `act`, when the state is a dialog or overlay. */
  afterAct?: string;
  /** What the state exists to prove. Runs before capture. */
  assert?: (page: Page) => Promise<void>;
  /** Extra elements to remove, beyond the suite-wide volatile markers. */
  hide?: readonly string[];
  /** Loosening the global zero-pixel budget needs a sentence. */
  tolerance?: { maxDiffPixels?: number; threshold?: number; reason: string };
  /** One line for the report annotation and the README table. */
  proves: string;
}

/** A state that needs a resolved ticket: its route reads the ticket, or its
 *  assertion reads the board's cards. The driver guarantees an open
 *  service-desk ticket exists (it selects one, or creates one when the board
 *  has none), so a stack with no open ticket cannot fail the eleven states
 *  that declare neither. */
export interface TicketVisualState extends VisualStateBase {
  requires: "ticket";
  path: (fixtures: VisualFixtures) => string;
}

/** A state whose assertion reads the invoice ledger. The driver guarantees at
 *  least one ledger row, creating one only when the org has no invoices. */
export interface InvoiceVisualState extends VisualStateBase {
  requires: "invoice";
  path: () => string;
}

/** A state whose route is fixed and whose assertion reads no staged row. */
export interface TicketlessVisualState extends VisualStateBase {
  requires?: undefined;
  path: () => string;
}

export type VisualState = TicketVisualState | InvoiceVisualState | TicketlessVisualState;

/** The rail's own width, in CSS pixels. */
async function railWidth(page: Page): Promise<number | undefined> {
  const box = await page.locator('[data-testid="nav-rail"]').boundingBox();
  return box?.width;
}

async function expectTable(page: Page): Promise<void> {
  await expect(page.locator("table").first()).toBeVisible();
  expect(await page.locator("tbody tr").count()).toBeGreaterThan(0);
}

export const VISUAL_STATES: readonly VisualState[] = [
  // ── Shell ─────────────────────────────────────────────────────────────────
  {
    id: "shell-wide",
    path: () => "/clients",
    width: 1440,
    height: 900,
    ready: '[data-testid="top-bar"]',
    proves: "The shell at desktop width: the collapsed rail at 64px, the top bar, and a staff list inside it.",
    assert: async (page) => {
      await expect(page.locator('[data-testid="nav-rail"]')).toHaveAttribute("data-collapsed", "true");
      expect(await railWidth(page)).toBe(64);
    },
  },
  {
    id: "shell-compact",
    path: () => "/clients",
    width: 700,
    height: 900,
    ready: '[data-testid="top-bar"]',
    proves: "The compact rail state below 768px (shell.css): the rail shrinks to 48px and its tiles to 40px.",
    assert: async (page) => {
      await expect(page.locator('[data-testid="nav-rail"]')).toHaveAttribute("data-collapsed", "true");
      expect(await railWidth(page)).toBe(48);
    },
  },
  {
    id: "shell-phone",
    path: () => "/clients",
    width: 390,
    height: 844,
    ready: '[data-testid="top-bar"]',
    proves: "The shell on a phone: the same compact-rail rule survives 390px.",
    assert: async (page) => {
      await expect(page.locator('[data-testid="nav-rail"]')).toHaveAttribute("data-collapsed", "true");
      expect(await railWidth(page)).toBe(48);
    },
  },

  // ── Boards ────────────────────────────────────────────────────────────────
  {
    id: "board-index-wide",
    path: () => "/boards",
    width: 1440,
    height: 900,
    ready: "table",
    proves: "The board index table at desktop width, with the seeded demo boards.",
    assert: async (page) => {
      await expect(page.getByRole("heading", { name: "Boards", exact: true })).toBeVisible();
      await expectTable(page);
    },
  },
  {
    id: "board-index-narrow",
    path: () => "/boards",
    width: 700,
    height: 900,
    ready: "table",
    proves: "The board index at 700px: still a table with its columns, not a stacked card list.",
    assert: async (page) => {
      await expectTable(page);
      await expect(page.getByRole("columnheader", { name: /Board/ }).first()).toBeVisible();
    },
  },
  {
    id: "board-kanban-wide",
    // The route is a fixed board, but the assertion reads its cards; the
    // fixture selects an open card or creates one on this same board, so the
    // count is a fact about the seeded org and not about an earlier flow.
    requires: "ticket",
    path: () => `/boards/${DEMO_SERVICE_DESK_BOARD_ID}`,
    width: 1440,
    height: 900,
    ready: '[data-testid="kanban-board"]',
    proves: "The kanban board with its status columns and seeded cards. Card countdown pills are hidden (see lib/visual.ts).",
    assert: async (page) => {
      expect(await page.locator('[data-testid^="kanban-column-"]').count()).toBeGreaterThan(0);
      expect(await page.locator('[data-testid^="kanban-card-"]').count()).toBeGreaterThan(0);
    },
  },

  // ── Ticket workspace ──────────────────────────────────────────────────────
  {
    id: "workspace-wide",
    requires: "ticket",
    path: (fixtures) => `/tickets/${fixtures.ticket.id}`,
    width: 1440,
    height: 900,
    ready: '[data-testid="wb-ticket-title"]',
    proves: "Workbench v2 at desktop: the context panel is persistent at >=1280px.",
    assert: async (page) => {
      await expect(page.locator('[data-testid="wb-context"]')).toBeVisible();
    },
  },
  {
    id: "workspace-compact",
    requires: "ticket",
    path: (fixtures) => `/tickets/${fixtures.ticket.id}`,
    width: 700,
    height: 900,
    ready: '[data-testid="wb-ticket-title"]',
    proves: "Workbench v2 at 700px: the context panel is not persistent; it is reachable from the compact header instead.",
    assert: async (page) => {
      await expect(page.locator('[data-testid="wb-context"]')).toHaveCount(0);
      await expect(page.locator('[data-testid="wb-open-context"]')).toBeVisible();
    },
  },
  {
    id: "workspace-classic-wide",
    requires: "ticket",
    path: (fixtures) => `/tickets/classic/${fixtures.ticket.id}`,
    width: 1440,
    height: 900,
    ready: ".marula-layout",
    proves: "The classic three-pane workspace above its collapse threshold: pane row, not a column.",
    assert: async (page) => {
      await expect(page.locator(".marula-layout")).not.toHaveAttribute("data-collapsed", "true");
    },
  },
  {
    id: "workspace-classic-stacked",
    requires: "ticket",
    path: (fixtures) => `/tickets/classic/${fixtures.ticket.id}`,
    // 820 is deliberately ABOVE the 767px CSS breakpoint. The pane row is
    // collapsed because the workspace's own box is under its 768px threshold,
    // which only a container measurement can decide.
    width: 820,
    height: 900,
    ready: ".marula-layout",
    proves: "The container-query state: panes stack at an 820px viewport because the workspace box is under 768px, not because the viewport is.",
    assert: async (page) => {
      // The premise, measured: the viewport really is above the CSS breakpoint.
      const viewport = page.viewportSize();
      expect(viewport?.width ?? 0).toBeGreaterThan(768);
      await expect(page.locator(".marula-layout")).toHaveAttribute("data-collapsed", "true");
    },
  },

  // ── Settings ──────────────────────────────────────────────────────────────
  {
    id: "settings-wide",
    path: () => "/settings/general",
    width: 1440,
    height: 900,
    ready: '[data-testid="org-base-currency"]',
    proves: "The settings shell and the General section at desktop width.",
    assert: async (page) => {
      await expect(page.getByRole("heading", { name: "General", exact: true })).toBeVisible();
    },
  },
  {
    id: "settings-narrow",
    path: () => "/settings/general",
    width: 700,
    height: 900,
    ready: '[data-testid="org-base-currency"]',
    proves: "The settings shell and the General form at 700px.",
    assert: async (page) => {
      await expect(page.getByRole("heading", { name: "General", exact: true })).toBeVisible();
    },
  },
  {
    id: "table-below-768",
    path: () => "/settings/ai",
    width: 700,
    height: 900,
    ready: '[data-testid="ai-master-card"]',
    proves: "The table decision (docs/theme.md): at 700px the grant matrix keeps every column, scrolls sideways, and its scroll container is its own tab stop.",
    assert: async (page) => {
      const region = page.getByRole("region", { name: "AI surface access" });
      await expect(region).toBeVisible();
      await expect(region).toHaveAttribute("tabindex", "0");
      await expect(region.locator("table")).toHaveCount(1);
      // Four columns stay four columns: no column is dropped to make the fit.
      await expect(region.locator("thead th")).toHaveCount(4);

      // The decision is "scrolls sideways", not "fits". A hidden overflow
      // would satisfy the checks above while clipping the last column, so the
      // computed overflow, the overflow distance and the reachable last
      // column are all asserted, then the scroll position is reset for the
      // capture.
      const overflow = await region.evaluate((element) => {
        const style = getComputedStyle(element);
        return {
          overflowX: style.overflowX,
          scrollWidth: element.scrollWidth,
          clientWidth: element.clientWidth,
        };
      });
      expect(overflow.overflowX).toMatch(/^(auto|scroll)$/);
      expect(overflow.scrollWidth).toBeGreaterThan(overflow.clientWidth);

      const exposed = await region.evaluate((element) => {
        const last = element.querySelector("thead th:last-child");
        if (last === null) return null;
        element.scrollLeft = element.scrollWidth;
        const regionBox = element.getBoundingClientRect();
        const lastBox = last.getBoundingClientRect();
        const revealed = lastBox.right <= regionBox.right + 1 && lastBox.left >= regionBox.left - 1;
        element.scrollLeft = 0;
        return { revealed, lastRight: lastBox.right, regionRight: regionBox.right };
      });
      expect(exposed, "the grant matrix has no header cells").not.toBeNull();
      expect(exposed?.revealed, "scrolling right does not expose the last column").toBe(true);
      // The capture must show the left edge, not wherever the probe left the
      // scroll container.
      expect(await region.evaluate((element) => element.scrollLeft)).toBe(0);
    },
  },

  // ── Dialog ────────────────────────────────────────────────────────────────
  {
    id: "dialog-cheatsheet",
    path: () => "/tickets",
    width: 1440,
    height: 900,
    ready: '[data-testid="top-bar"]',
    act: async (page) => {
      // The chord reads the user's shortcut profile; wait for it to load.
      await expect(page.locator('[data-testid="shortcut-profile-ready"]')).toBeAttached();
      await page.keyboard.press("?");
    },
    afterAct: '[data-testid="shortcut-cheatsheet"]',
    proves: "The shortcut cheat-sheet dialog over the ticket list, opened by the real chord.",
    assert: async (page) => {
      await expect(page.getByRole("dialog")).toBeVisible();
    },
  },

  // ── Money cluster ─────────────────────────────────────────────────────────
  {
    id: "money-wide",
    requires: "invoice",
    path: () => "/billing",
    width: 1440,
    height: 900,
    ready: '[data-testid="billing-candidates"]',
    proves: "The money cluster at desktop width: unbilled candidates and the invoice ledger.",
    assert: async (page) => {
      await expect(page.getByText("Unbilled candidates", { exact: true })).toBeVisible();
      // The candidates card is visible before the invoice read returns, so the
      // ledger table is awaited rather than counted once.
      await expect(page.getByTestId("billing-ledger").locator("table")).toBeVisible();
    },
  },
  {
    id: "money-narrow",
    requires: "invoice",
    path: () => "/billing",
    width: 700,
    height: 900,
    ready: '[data-testid="billing-candidates"]',
    proves: "The money cluster at 700px: the ledgers stay tables with their amount columns.",
    assert: async (page) => {
      await expectTable(page);
      await expect(page.getByRole("columnheader", { name: /Amount/ }).first()).toBeVisible();
    },
  },
];

/** Theme for a project name. Named here so the spec and the README agree. */
export function themeFor(projectName: string): "light" | "dark" {
  return projectName === "dark" ? "dark" : "light";
}
