"use client";
/**
 * DashboardDraftRow — one described dashboard, reviewed card by card.
 *
 * The workbook language matches the report DraftRow: status pill, server
 * read-back, verification summary, structural diff, per-card issues and
 * findings, and explicit accept/edit/reject decisions. The layout preview is
 * placeholders only — no report query runs until the cards are accepted and
 * the dashboard loads.
 */
import { Button, Card, CardContent, CardHeader, Input, Spinner } from "@marula-core/ui";
import { Banner, Icon, Pill } from "@marula-core/ui/kit";
import { useId } from "react";
import { encodeSpecToQuery } from "../../lib/report-spec-codec";
import {
  DRAFT_STATUS_LABEL,
  DRAFT_STATUS_TONE,
  diffTally,
  findingsForCard,
  issuesOutsideVerification,
  verificationSummary,
  type DashboardAcceptMode,
  type DashboardAcceptResult,
  type DashboardCardDraft,
  type DashboardDraft,
  type DraftFinding,
  type DraftStatus,
  type DraftVerification,
  type ReportAuthoringIssue,
} from "../../lib/report-authoring";
import { DiffList } from "./diff-list";
import { FindingList } from "./draft-row";

const EMPTY_VERIFICATION: DraftVerification = {
  ran: false,
  checked: [],
  attempts: [],
  repaired: [],
  findings: [],
};

const SPAN_COLUMNS: Record<string, number> = {
  quarter: 3,
  third: 4,
  half: 6,
  full: 12,
};

const HEIGHT_CLASS: Record<string, string> = {
  compact: "min-h-[64px]",
  regular: "min-h-[104px]",
  tall: "min-h-[148px]",
};

export interface DashboardDraftRowProps {
  status: DraftStatus;
  dashboard: DashboardDraft | null;
  issues: ReportAuthoringIssue[];
  verification: DraftVerification | null;
  names: Record<number, string>;
  onNameChange: (cardIndex: number, next: string) => void;
  mode: DashboardAcceptMode;
  onModeChange: (mode: DashboardAcceptMode) => void;
  onAccept: () => void;
  onReject: () => void;
  accepting?: boolean;
  acceptResult?: DashboardAcceptResult | null;
  refusalMessage?: string | null;
}

export function DashboardDraftRow({
  status,
  dashboard,
  issues,
  verification,
  names,
  onNameChange,
  mode,
  onModeChange,
  onAccept,
  onReject,
  accepting = false,
  acceptResult = null,
  refusalMessage = null,
}: DashboardDraftRowProps) {
  const modeName = useId();
  const shownVerification = verification ?? EMPTY_VERIFICATION;
  const registryIssues = issuesOutsideVerification(issues, verification);
  const cardByIndex = new Map<number, DashboardCardDraft>();
  for (const card of dashboard?.cards ?? []) cardByIndex.set(card.index, card);
  const cardlessIssues = registryIssues.filter(
    (issue) => issue.card_index === undefined || !cardByIndex.has(issue.card_index),
  );
  const totalDiff = (dashboard?.cards ?? []).flatMap((card) => card.diff);
  const title =
    dashboard?.name !== undefined && dashboard.name.trim() !== ""
      ? dashboard.name
      : dashboard === null
        ? "Untitled dashboard"
        : "Described dashboard";
  const accepted =
    acceptResult?.outcome === "accepted" ||
    acceptResult?.outcome === "saved_unplaced";
  const canAccept =
    status === "ready" && dashboard !== null && !accepting && !accepted;
  const pendingUnconfirmed = acceptResult?.attempt.pendingUnconfirmed ?? null;
  const acceptLabel =
    acceptResult?.outcome === "placement_failed" ||
    (acceptResult?.placementUnconfirmed === true && pendingUnconfirmed === null)
      ? "Retry placement"
      : acceptResult?.outcome === "failed" ||
          (acceptResult?.outcome === "preflight_failed" &&
            pendingUnconfirmed !== null)
        ? "Retry saving"
        : "Accept and save";
  const hasSavedCards =
    (acceptResult?.created.length ?? 0) > 0 && !accepted;
  const hasAttemptedSaves =
    hasSavedCards ||
    acceptResult?.failed?.ambiguous === true ||
    pendingUnconfirmed !== null;

  return (
    <Card
      className="animate-[m-rise_120ms_cubic-bezier(0.2,0,0,1)] overflow-hidden motion-reduce:animate-none"
      data-testid="dashboard-draft-row"
      data-status={status}
    >
      <CardHeader className="flex flex-wrap items-start justify-between">
        <div className="min-w-0 flex-1">
          <div className="flex flex-wrap items-center gap-2">
            <Icon name="grid" size={16} />
            <h2 className="min-w-0 truncate text-[15px] font-semibold">{title}</h2>
            <Pill tone={DRAFT_STATUS_TONE[status]} dot>
              {DRAFT_STATUS_LABEL[status]}
            </Pill>
            {totalDiff.length > 0 ? (
              <span className="font-mono text-[12px] tabular-nums text-muted-foreground">
                {diffTally(totalDiff)}
              </span>
            ) : null}
            {dashboard !== null ? (
              <span className="font-mono text-[12px] tabular-nums text-muted-foreground">
                {dashboard.cards.length} card{dashboard.cards.length === 1 ? "" : "s"}
              </span>
            ) : null}
          </div>
          {dashboard !== null ? (
            <p className="mt-1.5 max-w-[68ch] text-[13px] leading-[1.5] text-muted-foreground">
              {dashboard.reads}
            </p>
          ) : null}
          {status === "refused" && refusalMessage ? (
            <p role="alert" className="mt-1.5 text-[13px] font-medium text-mc-st-breach-fg">
              {refusalMessage}
            </p>
          ) : null}
        </div>
      </CardHeader>

      {dashboard !== null ? (
        <CardContent className="grid gap-2">
          <div className="flex flex-wrap items-baseline gap-x-2 gap-y-1">
            <h3 className="text-[11px] font-semibold uppercase tracking-[.06em] text-muted-foreground">
              What the check found
            </h3>
            <span
              className="font-mono text-[12px] tabular-nums text-muted-foreground"
              data-testid="dashboard-verification-summary"
            >
              {verificationSummary(shownVerification, dashboard.cards.length)}
            </span>
          </div>
          {shownVerification.ran && shownVerification.checked.length > 0 ? (
            <details className="group">
              <summary className="cursor-pointer text-[12px] text-muted-foreground">
                What was checked
              </summary>
              <ul className="mt-1 grid gap-1">
                {shownVerification.checked.map((check) => (
                  <li
                    key={check}
                    className="grid grid-cols-[14px_minmax(0,1fr)] items-baseline gap-2 text-[12px] leading-[1.5] text-muted-foreground"
                  >
                    <span className="text-mc-green-text">
                      <Icon name="check" size={13} />
                    </span>
                    <span className="min-w-0">{check}</span>
                  </li>
                ))}
              </ul>
            </details>
          ) : null}
        </CardContent>
      ) : null}

      {dashboard !== null && dashboard.arrangement.length > 0 ? (
        <CardContent className="grid gap-2">
          <h3 className="text-[11px] font-semibold uppercase tracking-[.06em] text-muted-foreground">
            Layout preview
          </h3>
          <div
            className="grid grid-cols-12 gap-2"
            data-testid="dashboard-layout-preview"
            aria-label="Proposed dashboard layout"
          >
            {dashboard.arrangement.map((slot) => {
              const card = cardByIndex.get(slot.card_index);
              if (card === undefined) return null;
              const columns = SPAN_COLUMNS[slot.span] ?? 6;
              const cardName =
                (names[card.index] ?? card.name ?? "").trim() ||
                `Card ${slot.card_index + 1}`;
              return (
                <div
                  key={slot.card_index}
                  data-testid="dashboard-layout-slot"
                  data-card-index={slot.card_index}
                  className={`grid gap-1 rounded-[12px] border p-2.5 ${
                    HEIGHT_CLASS[slot.height] ?? "min-h-[104px]"
                  }`}
                  style={{
                    gridColumn: `span ${columns} / span ${columns}`,
                    borderColor: "var(--m-border)",
                    background: "var(--m-surface-2)",
                  }}
                >
                  <div className="flex items-center justify-between gap-2">
                    <span className="font-mono text-[11px] text-muted-foreground">
                      Card {slot.card_index + 1}
                    </span>
                    <span className="rounded-full bg-muted px-2 py-0.5 font-mono text-[10px] text-muted-foreground">
                      {slot.span} / {slot.height}
                    </span>
                  </div>
                  <span className="truncate text-[13px] font-medium">{cardName}</span>
                  <span className="font-mono text-[11px] uppercase tracking-[.04em] text-muted-foreground">
                    {card.shape}
                  </span>
                  <span className="line-clamp-2 text-[11px] leading-[1.4] text-muted-foreground">
                    {card.reads}
                  </span>
                </div>
              );
            })}
          </div>
          <p className="text-[12px] text-muted-foreground">
            Placeholders only — no report queries run until you accept and open the
            dashboard.
          </p>
        </CardContent>
      ) : null}

      {cardlessIssues.length > 0 ? (
        <CardContent className="grid gap-2">
          <h3 className="text-[11px] font-semibold uppercase tracking-[.06em] text-muted-foreground">
            Dashboard issues
          </h3>
          <IssueList issues={cardlessIssues} />
        </CardContent>
      ) : null}

      {dashboard !== null
        ? dashboard.arrangement.map((slot) => {
            const card = cardByIndex.get(slot.card_index);
            if (card === undefined) return null;
            const cardNumber = card.index + 1;
            const cardIssues = registryIssues.filter(
              (issue) => issue.card_index === card.index,
            );
            const failing = findingsForCard(
              shownVerification.findings,
              card.index,
            );
            const repaired = findingsForCard(
              shownVerification.repaired,
              card.index,
            );
            const size = card.card.size ?? { span: slot.span, height: slot.height };
            return (
              <div
                key={card.index}
                className="grid gap-2.5 border-t px-5 py-4"
                style={{ borderColor: "var(--m-border)" }}
                data-testid={`dashboard-card-section-${card.index}`}
              >
                <div className="grid gap-2.5">
                  <div className="flex flex-wrap items-start justify-between gap-2">
                    <div className="min-w-0 flex-1">
                      <div className="flex flex-wrap items-center gap-2">
                        <h3 className="text-[13px] font-semibold">
                          Card {cardNumber}
                        </h3>
                        <span className="font-mono text-[11px] text-muted-foreground">
                          {card.shape}
                        </span>
                        <span className="font-mono text-[11px] text-muted-foreground">
                          {card.card.window_days}d ·{" "}
                          {card.card.refresh?.every_minutes ?? 60}m ·{" "}
                          {size.span} / {size.height}
                        </span>
                      </div>
                      <p className="mt-1 max-w-[68ch] text-[12px] leading-[1.5] text-muted-foreground">
                        {card.reads}
                      </p>
                    </div>
                    <a
                      className="text-[12px] font-semibold underline underline-offset-2"
                      href={`/reports?spec=${encodeSpecToQuery(card.spec, undefined, card.card)}`}
                      target="_blank"
                      rel="noreferrer"
                      data-testid={`dashboard-card-edit-${card.index}`}
                    >
                      Edit in report builder
                    </a>
                  </div>

                  <label className="grid gap-1">
                    <span className="text-[11px] font-semibold uppercase tracking-[.06em] text-muted-foreground">
                      Saved report name for card {cardNumber}
                    </span>
                    <Input
                      value={names[card.index] ?? card.name ?? ""}
                      onChange={(event) =>
                        onNameChange(card.index, event.target.value)
                      }
                      placeholder="Name this report"
                      aria-label={`Card ${cardNumber} name`}
                      disabled={
                        accepting ||
                        acceptResult?.attempt.created[card.index] !== undefined ||
                        pendingUnconfirmed?.cardIndex === card.index ||
                        (acceptResult?.failed?.ambiguous === true &&
                          acceptResult.failed.cardIndex === card.index)
                      }
                    />
                  </label>

                  {cardIssues.length > 0 ? (
                    <div className="grid gap-1.5">
                      <h4 className="text-[11px] font-semibold uppercase tracking-[.06em] text-muted-foreground">
                        What the registry refused for this card
                      </h4>
                      <IssueList issues={cardIssues} />
                    </div>
                  ) : null}

                  {repaired.length > 0 ? (
                    <FindingList
                      title="Repaired before this dashboard was offered"
                      findings={repaired}
                      tone="repaired"
                    />
                  ) : null}
                  {failing.length > 0 ? (
                    <FindingList
                      title="What the data could not fill for this card"
                      findings={failing}
                      tone="failing"
                    />
                  ) : null}

                  {card.diff.length > 0 ? <DiffList diff={card.diff} /> : null}
                </div>
              </div>
            );
          })
        : null}

      {acceptResult !== null ? (
        <CardContent className="grid gap-2">
          {acceptResult.outcome === "accepted" ? (
            <Banner icon={<Icon name="check" size={14} />}>
              {acceptResult.message}{" "}
              <a
                className="font-semibold underline underline-offset-2"
                href="/dashboards"
              >
                Open the dashboard
              </a>
            </Banner>
          ) : acceptResult.outcome === "saved_unplaced" ? (
            <Banner icon={<Icon name="info" size={14} />}>
              {acceptResult.message}
            </Banner>
          ) : (
            <Banner
              icon={
                <Icon
                  name={
                    acceptResult.outcome === "failed" ||
                    acceptResult.outcome === "placement_failed"
                      ? "alert"
                      : "info"
                  }
                  size={14}
                />
              }
            >
              {acceptResult.message}
            </Banner>
          )}

          {acceptResult.failed === null && pendingUnconfirmed !== null ? (
            <p className="text-[12px] text-mc-attn-fg">
              The save for{" "}
              <span className="font-medium">
                {pendingUnconfirmed.name ||
                  `Card ${pendingUnconfirmed.cardIndex + 1}`}
              </span>{" "}
              did not return an answer. Retry sends the original request first;
              confirm it before renaming or discarding.
            </p>
          ) : null}

          {hasSavedCards && acceptResult.outcome !== "accepted" ? (
            <div className="grid gap-1 text-[12px]">
              <span className="font-semibold text-muted-foreground">
                Reports already saved
              </span>
              <ul className="grid gap-1">
                {acceptResult.created.map((card) => (
                  <li key={card.id} className="flex flex-wrap items-baseline gap-2">
                    <span className="font-medium">{card.name}</span>
                    <span className="font-mono text-[11px] text-muted-foreground">
                      {card.id}
                    </span>
                  </li>
                ))}
              </ul>
            </div>
          ) : null}

          {acceptResult.failed !== null ? (
            <div className="grid gap-1 text-[12px]">
              <span className="font-semibold text-mc-attn-fg">
                Failed: {acceptResult.failed.name}
              </span>
              <span className="text-muted-foreground">{acceptResult.failed.message}</span>
              {acceptResult.failed.conflict ? (
                <span className="text-muted-foreground">
                  Rename this card above; its save key resets for the new name.
                </span>
              ) : null}
              {acceptResult.failed.ambiguous ? (
                <span className="text-muted-foreground">
                  Retry sends the same request first; a card that was already saved
                  will not be duplicated. If you discard instead, check Saved
                  reports for it.
                </span>
              ) : null}
              {acceptResult.notAttempted.length > 0 ? (
                <span className="text-muted-foreground">
                  Not attempted:{" "}
                  {acceptResult.notAttempted
                    .map((entry) => entry.name || `Card ${entry.cardIndex + 1}`)
                    .join(", ")}
                  .
                </span>
              ) : null}
            </div>
          ) : null}

          {acceptResult.placementUnconfirmed === true ? (
            <p className="text-[12px] text-muted-foreground">
              {acceptResult.outcome === "placement_failed"
                ? "Your dashboard update did not return an answer, so it may already have applied. Retrying placement reads your dashboard first and does not create reports again."
                : "An earlier dashboard update did not return an answer, so it may already have applied. Retrying placement reads your dashboard first and does not create reports again."}
            </p>
          ) : acceptResult.outcome === "placement_failed" ? (
            <p className="text-[12px] text-muted-foreground">
              Retrying placement writes only your dashboard arrangement. The saved reports above are not created again.
            </p>
          ) : null}
        </CardContent>
      ) : null}

      {dashboard !== null && !accepted ? (
        <CardContent className="grid gap-3">
          <fieldset className="grid gap-1.5">
            <legend className="text-[11px] font-semibold uppercase tracking-[.06em] text-muted-foreground">
              Place on my dashboard
            </legend>
            <label className="flex items-start gap-2 text-[13px]">
              <input
                type="radio"
                name={modeName}
                checked={mode === "add"}
                onChange={() => onModeChange("add")}
                disabled={accepting}
                className="mt-0.5"
              />
              <span>
                <span className="font-medium">Add to my dashboard</span>
                <span className="block text-[12px] text-muted-foreground">
                  Keeps your current cards and appends these in the order above.
                </span>
              </span>
            </label>
            <label className="flex items-start gap-2 text-[13px]">
              <input
                type="radio"
                name={modeName}
                checked={mode === "replace"}
                onChange={() => onModeChange("replace")}
                disabled={accepting}
                className="mt-0.5"
              />
              <span>
                <span className="font-medium">Replace my dashboard</span>
                <span className="block text-[12px] text-muted-foreground">
                  Replaces your current arrangement with these cards. Saved reports
                  are not deleted.
                </span>
              </span>
            </label>
          </fieldset>

          <div className="flex flex-wrap items-center gap-2">
            {!accepted ? (
              <Button variant="ghost" onClick={onReject} disabled={accepting}>
                {hasAttemptedSaves ? "Discard draft" : "Reject"}
              </Button>
            ) : null}
            {!accepted ? (
              <Button
                variant="primary"
                onClick={onAccept}
                disabled={!canAccept}
                data-testid="dashboard-accept"
              >
                {accepting ? <Spinner /> : null} {acceptLabel}
              </Button>
            ) : null}
          </div>

          {status !== "ready" && dashboard !== null && !accepted ? (
            <p className="text-[12px] text-muted-foreground">
              Accept is off until the dashboard has a clean data check and no
              remaining issues.
            </p>
          ) : null}
        </CardContent>
      ) : null}

      {status === "refused" ? (
        <CardContent className="flex flex-wrap items-center gap-2">
          <p className="text-[12px] text-muted-foreground">
            Dismiss this answer or reword the transcript and generate again.
          </p>
          <Button variant="ghost" size="sm" onClick={onReject}>
            Dismiss
          </Button>
        </CardContent>
      ) : null}
    </Card>
  );
}

function IssueList({ issues }: { issues: ReportAuthoringIssue[] }) {
  return (
    <ul className="grid gap-1.5">
      {issues.map((issue) => (
        <li
          key={`${issue.code}:${issue.card_index ?? ""}:${issue.path ?? ""}:${issue.message}`}
          className="grid grid-cols-[16px_minmax(0,1fr)] items-baseline gap-2 text-[13px] leading-[1.5]"
        >
          <span className="text-mc-attn-fg">
            <Icon name="alert" size={14} />
          </span>
          <span className="min-w-0">
            <span className="font-mono text-[12px] text-muted-foreground">
              {issue.code}
            </span>
            {issue.path ? (
              <>
                {" · "}
                <span className="font-medium">{issue.path}</span>
              </>
            ) : null}
            <span className="block text-muted-foreground">{issue.message}</span>
          </span>
        </li>
      ))}
    </ul>
  );
}

/** Exported for tests that need to know the empty verification wording. */
export const DASHBOARD_NOT_CHECKED_SUMMARY = verificationSummary(
  EMPTY_VERIFICATION,
  0,
);

export type { DraftFinding };
