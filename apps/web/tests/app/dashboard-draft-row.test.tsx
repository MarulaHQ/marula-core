// DashboardDraftRow: the multi-card review surface.
//
// Purpose: pin the structure a reviewer relies on — dashboard read-back,
// layout preview in arrangement order with no queries, per-card name/read-back/
// diff/issues/findings, the edit-in-report-builder link, explicit "Not checked"
// state, and the partial/placement failure panels with their retry labels.
//
// Non-purpose: the accept orchestration (dashboard-accept.test.ts) and the
// voice composer (reports-transcript-voice.test.tsx).

import { describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { DashboardDraftRow } from "../../components/reports/dashboard-draft-row";
import { decodeSpecFromQuery } from "../../lib/report-spec-codec";
import type {
  DashboardAcceptResult,
  DashboardDraft,
  DraftStatus,
  DraftVerification,
  ReportAuthoringIssue,
  ReportSpec,
} from "../../lib/report-authoring";

const SPEC = {
  view: "tickets",
  filters: [],
  group_by: ["priority"],
  measures: [{ agg: "count" }],
  viz: "bar",
} as unknown as ReportSpec;

const CARD = {
  size: { span: "half", height: "regular" },
  window_days: 30,
  refresh: { every_minutes: 60, reach_days: 0 },
};

const DASHBOARD = {
  name: "Ops overview",
  reads: "A dashboard of 2 cards — Open tickets: A chart over tickets. Total tickets: A stat over tickets.",
  cards: [
    {
      index: 0,
      name: "Open tickets",
      spec: SPEC,
      card: CARD,
      shape: "chart",
      reads: "A chart over tickets grouped by priority, showing a count of rows.",
      diff: [{ op: "add", path: "view", after: "tickets" }],
    },
    {
      index: 1,
      name: "Total tickets",
      spec: SPEC,
      card: { ...CARD, size: { span: "third", height: "compact" } },
      shape: "stat",
      reads: "A stat over tickets, showing a count of rows.",
      diff: [{ op: "add", path: "group_by/priority", after: "priority" }],
    },
  ],
  arrangement: [
    { card_index: 1, span: "third", height: "compact" },
    { card_index: 0, span: "half", height: "regular" },
  ],
} as unknown as DashboardDraft;

const CLEAN: DraftVerification = {
  ran: true,
  checked: ["a chart has rows", "a stat has a number"],
  attempts: [{ round: 0, findings: [] }],
  repaired: [],
  findings: [],
};

function renderRow(overrides: Partial<Parameters<typeof DashboardDraftRow>[0]> = {}) {
  const props: Parameters<typeof DashboardDraftRow>[0] = {
    status: "ready" as DraftStatus,
    dashboard: DASHBOARD,
    issues: [],
    verification: CLEAN,
    names: { 0: "Open tickets", 1: "Total tickets" },
    onNameChange: vi.fn(),
    mode: "add",
    onModeChange: vi.fn(),
    onAccept: vi.fn(),
    onReject: vi.fn(),
    ...overrides,
  };
  render(<DashboardDraftRow {...props} />);
  return props;
}

describe("DashboardDraftRow", () => {
  it("shows the dashboard read-back, layout preview in arrangement order, and per-card sections", () => {
    renderRow();

    expect(screen.getByTestId("dashboard-draft-row")).toHaveAttribute("data-status", "ready");
    expect(screen.getByText("Ops overview")).toBeInTheDocument();
    expect(screen.getByText(DASHBOARD.reads)).toBeInTheDocument();
    expect(screen.getByTestId("dashboard-verification-summary")).toHaveTextContent(
      "Checked 2 classes across 2 cards in 1 round; nothing failed.",
    );

    const preview = screen.getByTestId("dashboard-layout-preview");
    const slots = within(preview).getAllByTestId("dashboard-layout-slot");
    expect(slots.map((slot) => slot.getAttribute("data-card-index"))).toEqual(["1", "0"]);
    expect(slots[0]).toHaveTextContent("Total tickets");
    expect(slots[0]).toHaveTextContent("third / compact");
    expect(slots[1]).toHaveTextContent("Open tickets");
    expect(screen.getByText(/no report queries run/i)).toBeInTheDocument();

    // Per-card sections follow arrangement order and carry their own read-back
    // and diff.
    const section1 = screen.getByTestId("dashboard-card-section-1");
    const section0 = screen.getByTestId("dashboard-card-section-0");
    expect(section1.compareDocumentPosition(section0)).toBe(
      Node.DOCUMENT_POSITION_FOLLOWING,
    );
    expect(within(section0).getByText("A chart over tickets grouped by priority, showing a count of rows.")).toBeInTheDocument();
    expect(within(section1).getByText("A stat over tickets, showing a count of rows.")).toBeInTheDocument();
    expect(screen.getAllByRole("region", { name: "Changes against the current draft" })).toHaveLength(2);

    const edit = within(section1).getByTestId("dashboard-card-edit-1");
    expect(edit).toHaveTextContent("Edit in report builder");
    const href = edit.getAttribute("href");
    expect(href).toMatch(/^\/reports\?spec=/);
    const encoded = new URL(href ?? "", "http://localhost").searchParams.get("spec");
    expect(decodeSpecFromQuery(encoded)?.card).toEqual({
      size: { span: "third", height: "compact" },
      window_days: 30,
      refresh: { every_minutes: 60, reach_days: 0 },
    });
    expect(edit).toHaveAttribute("target", "_blank");
  });

  it("disables name edits and actions while acceptance is in progress", () => {
    renderRow({ accepting: true });
    expect(screen.getByLabelText("Card 1 name")).toBeDisabled();
    expect(screen.getByLabelText("Card 2 name")).toBeDisabled();
    expect(screen.getByTestId("dashboard-accept")).toBeDisabled();
    expect(screen.getByRole("button", { name: "Reject" })).toBeDisabled();
  });

  it("shows per-card issues and findings, dedupes matching issue copies, and keeps card-less issues top-level", () => {
    const finding = {
      kind: "no_rows",
      card_index: 0,
      message: "Card 1's chart has no rows at this window.",
    };
    const issues: ReportAuthoringIssue[] = [
      { code: "unknown_column", path: "cards[1].group_by", card_index: 1, message: "Card 2: unknown column" },
      { code: "no_rows", path: "cards[0]", card_index: 0, message: finding.message },
      { code: "invalid_arrangement", path: "arrangement[0].card", message: "Dashboard level issue." },
    ];
    renderRow({
      status: "needs_fixes",
      issues,
      verification: {
        ran: true,
        checked: ["a chart has rows"],
        attempts: [{ round: 0, findings: [finding] }],
        repaired: [],
        findings: [finding],
      },
    });

    expect(within(screen.getByTestId("dashboard-card-section-1")).getByText("Card 2: unknown column")).toBeInTheDocument();
    // The matching issue copy is owned by the verification block and printed once.
    expect(screen.getAllByText(finding.message)).toHaveLength(1);
    expect(screen.getByText("What the data could not fill for this card")).toBeInTheDocument();
    expect(screen.getByText("Dashboard level issue.")).toBeInTheDocument();
    expect(screen.getByTestId("dashboard-accept")).toBeDisabled();
  });

  it("prints the explicit Not checked summary when the check did not run and keeps Accept off", () => {
    renderRow({
      status: "needs_fixes",
      verification: { ran: false, checked: [], attempts: [], repaired: [], findings: [] },
    });
    expect(screen.getByTestId("dashboard-verification-summary")).toHaveTextContent(
      "Not checked: no data check ran for this draft.",
    );
    expect(screen.getByTestId("dashboard-accept")).toBeDisabled();
  });

  it("edits card names, changes placement mode, and accepts when clean", () => {
    const props = renderRow();
    const nameInput = screen.getByLabelText("Card 1 name");
    fireEvent.change(nameInput, { target: { value: "Open P1 tickets" } });
    expect(props.onNameChange).toHaveBeenCalledWith(0, "Open P1 tickets");

    fireEvent.click(screen.getByLabelText(/Replace my dashboard/));
    expect(props.onModeChange).toHaveBeenCalledWith("replace");
    expect(screen.getByLabelText(/Add to my dashboard/)).toBeChecked();

    const accept = screen.getByTestId("dashboard-accept");
    expect(accept).toBeEnabled();
    fireEvent.click(accept);
    expect(props.onAccept).toHaveBeenCalledTimes(1);

    fireEvent.click(screen.getByRole("button", { name: "Reject" }));
    expect(props.onReject).toHaveBeenCalledTimes(1);
  });

  it("shows a partial create failure with created, failed and not-attempted cards and a retry label", () => {
    const partial: DashboardAcceptResult = {
      outcome: "failed",
      attempt: { keys: { 0: "k0", 1: "k1" }, created: { 1: { id: "def-1", name: "Total tickets" } }, conflictedCard: 0 },
      created: [{ cardIndex: 1, id: "def-1", name: "Total tickets" }],
      failed: {
        cardIndex: 0,
        name: "Open tickets",
        message: 'A saved report already uses the name "Open tickets". Rename this card, then retry; nothing was created for it.',
        conflict: true,
        ambiguous: false,
      },
      notAttempted: [],
      placementSaved: false,
      placements: null,
      unplacedReason: null,
      message: 'Saved 1 of 2 reports before "Open tickets" failed.',
    };
    renderRow({ acceptResult: partial });
    expect(screen.getByText(/Reports already saved/)).toBeInTheDocument();
    expect(screen.getAllByText("Total tickets").length).toBeGreaterThan(0);
    expect(screen.getByText(/Failed: Open tickets/)).toBeInTheDocument();
    expect(screen.getByText(/its save key resets/i)).toBeInTheDocument();
    expect(screen.getByLabelText("Card 2 name")).toBeDisabled();
    expect(screen.getByLabelText("Card 1 name")).toBeEnabled();
    expect(screen.getByTestId("dashboard-accept")).toHaveTextContent("Retry saving");
  });

  it("shows a placement failure with a placement-only retry action", () => {
    const placementFailed: DashboardAcceptResult = {
      outcome: "placement_failed",
      attempt: {
        keys: { 0: "k0", 1: "k1" },
        created: {
          0: { id: "def-open", name: "Open tickets" },
          1: { id: "def-total", name: "Total tickets" },
        },
        conflictedCard: null,
      },
      created: [
        { cardIndex: 0, id: "def-open", name: "Open tickets" },
        { cardIndex: 1, id: "def-total", name: "Total tickets" },
      ],
      failed: null,
      notAttempted: [],
      placementSaved: false,
      placements: null,
      unplacedReason: null,
      message:
        "All 2 reports were saved, but the dashboard did not update — the server refused the change. Retry placement does not create the reports again.",
    };
    renderRow({ acceptResult: placementFailed });
    expect(screen.getByText(/All 2 reports were saved, but the dashboard did not update/)).toBeInTheDocument();
    expect(screen.getByText(/Retrying placement writes only your dashboard arrangement/)).toBeInTheDocument();
    expect(screen.getByTestId("dashboard-accept")).toHaveTextContent("Retry placement");
  });

  it("states an unconfirmed placement may already have applied", () => {
    const placementFailed: DashboardAcceptResult = {
      outcome: "placement_failed",
      attempt: {
        keys: { 0: "k0", 1: "k1" },
        created: {
          0: { id: "def-open", name: "Open tickets" },
          1: { id: "def-total", name: "Total tickets" },
        },
        conflictedCard: null,
      },
      created: [
        { cardIndex: 0, id: "def-open", name: "Open tickets" },
        { cardIndex: 1, id: "def-total", name: "Total tickets" },
      ],
      failed: null,
      notAttempted: [],
      placementSaved: false,
      placementUnconfirmed: true,
      placements: null,
      unplacedReason: null,
      message:
        "All 2 reports were saved, but the dashboard update did not return an answer, so it may already have applied.",
    };
    renderRow({ acceptResult: placementFailed });
    expect(screen.getAllByText(/may already have applied/i).length).toBeGreaterThan(0);
    expect(
      screen.getByText(/Retrying placement reads your dashboard first/i),
    ).toBeInTheDocument();
    expect(screen.getByTestId("dashboard-accept")).toHaveTextContent("Retry placement");
  });

  it("shows the saved note and stops offering Accept after success", () => {
    const accepted: DashboardAcceptResult = {
      outcome: "accepted",
      attempt: {
        keys: { 0: "k0", 1: "k1" },
        created: {
          0: { id: "def-open", name: "Open tickets" },
          1: { id: "def-total", name: "Total tickets" },
        },
        conflictedCard: null,
      },
      created: [
        { cardIndex: 0, id: "def-open", name: "Open tickets" },
        { cardIndex: 1, id: "def-total", name: "Total tickets" },
      ],
      failed: null,
      notAttempted: [],
      placementSaved: true,
      placements: [],
      unplacedReason: null,
      message: "Saved 2 reports and updated your dashboard.",
    };
    renderRow({ status: "accepted", acceptResult: accepted });
    expect(screen.getByText(/Saved 2 reports and updated your dashboard/)).toBeInTheDocument();
    expect(screen.getByRole("link", { name: "Open the dashboard" })).toHaveAttribute(
      "href",
      "/dashboards",
    );
    expect(screen.queryByTestId("dashboard-accept")).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /Reject|Discard/ })).not.toBeInTheDocument();
    cleanup();
  });
});
