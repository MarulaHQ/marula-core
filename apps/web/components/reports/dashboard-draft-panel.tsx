"use client";
/**
 * DashboardDraftPanel — describe a dashboard, then review a multi-card
 * proposal before anything is saved. Reuses the shared report composer and
 * verification vocabulary, and follows the workflow proposal pattern: one
 * assistant surface, plain read-back, findings per card, and an explicit
 * accept that writes only through the existing routes.
 */
import { Button, Dialog, DialogContent, Input, Spinner } from "@marula-core/ui";
import { Callout, Icon, Pill } from "@marula-core/ui/kit";
import { useCallback, useState } from "react";
import {
  acceptDashboardDraft,
  applyDashboardCardEdit,
  retryDashboardPlacement,
  verifyDashboardCardEdit,
  type CreatedDashboardCard,
  type DashboardAcceptFailure,
  type DashboardAcceptMode,
  type DashboardAcceptOutcome,
} from "../../lib/dashboard-authoring";
import type { components } from "@marula-core/sdk";
import type { CardVocabulary, WidgetPlacement } from "../../lib/dashboards";
import { friendlyMutationText } from "../../lib/error-copy";
import {
  DRAFT_STATUS_LABEL,
  DRAFT_STATUS_TONE,
  authorDashboardDraft,
  dashboardDraftStatusOf,
  diffTally,
  verificationSummary,
  type AuthorReportResponse,
  type DashboardCardDraft,
  type DashboardDraft,
  type DraftFinding,
  type DraftStatus,
  type DraftVerification,
  type ReportSpec,
} from "../../lib/report-authoring";
import { AiGateNotice } from "./ai-gate-notice";
import { DiffList } from "./diff-list";
import { TranscriptPanel } from "./transcript-panel";
import { cardHeightClass, cardSpanClass } from "../dashboards/card-size-control";
import { ReportBuilder } from "../report-builder";

export interface DashboardDraftRecovery {
  answer: AuthorReportResponse;
  draft: DashboardDraft;
  names: string[];
  mode: DashboardAcceptMode;
  failure: DashboardAcceptFailure;
  keys?: string[];
  status: DraftStatus;
}

export interface DashboardDraftPanelProps {
  vocabulary: CardVocabulary;
  /** The report catalog the embedded builder edits a card against. */
  builderCatalog?: components["schemas"]["CatalogView"][] | null;
  currentPlacementCount: number;
  onAccepted: (result: {
    cards: CreatedDashboardCard[];
    placements: WidgetPlacement[];
    mode: DashboardAcceptMode;
  }) => void;
  onOpenDashboard?: () => void;
  onOpenReports?: () => void;
  /** Unresolved placement state kept by the dialog host across remounts. */
  initialRecovery?: DashboardDraftRecovery | null;
  onRecoveryChange?: (recovery: DashboardDraftRecovery | null) => void;
}

function findingList(
  title: string,
  findings: DraftFinding[],
  tone: "failing" | "repaired",
): React.JSX.Element | null {
  if (findings.length === 0) return null;
  return (
    <div className="grid gap-1.5">
      <h4 className="text-[11px] font-semibold uppercase tracking-[.06em] text-muted-foreground">
        {title}
      </h4>
      <ul className="grid gap-1.5">
        {findings.map((finding, index) => (
          <li
            key={`${finding.kind}:${finding.card_index ?? ""}:${finding.message}:${index}`}
            className="grid grid-cols-[16px_minmax(0,1fr)] items-baseline gap-2 text-[12px] leading-[1.5]"
          >
            <span className={tone === "failing" ? "text-mc-attn-fg" : "text-mc-green-text"}>
              <Icon name={tone === "failing" ? "alert" : "check"} size={13} />
            </span>
            <span className="min-w-0">
              <span className="font-mono text-[11px] text-muted-foreground">{finding.kind}</span>
              {finding.card_index !== undefined ? (
                <span className="font-mono text-[11px] text-muted-foreground">
                  {" · card "}
                  {finding.card_index + 1}
                </span>
              ) : null}
              <span className="block">{finding.message}</span>
            </span>
          </li>
        ))}
      </ul>
    </div>
  );
}

function issuesForCard(
  card: DashboardCardDraft,
  verification: DraftVerification | null,
): DashboardCardDraft["issues"] {
  const shown = new Set(
    [
      ...(verification?.findings ?? []),
      ...(verification?.repaired ?? []),
    ]
      .filter((finding) => finding.card_index === card.card_index)
      .map((finding) => finding.message),
  );
  return card.issues.filter((issue) => !shown.has(issue.message));
}

function IssueList({
  issues,
}: {
  issues: AuthorReportResponse["issues"];
}): React.JSX.Element | null {
  if (issues.length === 0) return null;
  return (
    <div className="grid gap-1">
      <h4 className="text-[11px] font-semibold uppercase tracking-[.06em] text-muted-foreground">
        What the registry refused
      </h4>
      <ul className="grid gap-1 text-[12px]">
        {issues.map((issue) => (
          <li key={`${issue.code}:${issue.path ?? ""}:${issue.message}`}>
            <span className="font-mono text-[11px] text-muted-foreground">{issue.code}</span>
            {issue.card_index !== undefined ? ` · card ${issue.card_index + 1}` : ""}
            <span className="block text-muted-foreground">{issue.message}</span>
          </li>
        ))}
      </ul>
    </div>
  );
}

function CardReview({
  card,
  name,
  nameDisabled,
  onName,
  verification,
  onEdit,
  editDisabled,
}: {
  card: DashboardCardDraft;
  name: string;
  nameDisabled: boolean;
  onName: (value: string) => void;
  verification: DraftVerification | null;
  onEdit: () => void;
  editDisabled: boolean;
}): React.JSX.Element {
  const findings = (verification?.findings ?? []).filter(
    (finding) => finding.card_index === card.card_index,
  );
  const issues = issuesForCard(card, verification);
  const size = card.card.size;
  const span = size?.span ?? "half";
  const height = size?.height ?? "regular";
  const refresh = card.card.refresh?.every_minutes ?? 60;
  return (
    <article
      className="grid content-start gap-2 rounded-[16px] border p-4"
      style={{ borderColor: "var(--m-border)", background: "var(--m-surface)" }}
      data-testid={`dashboard-draft-card-${card.card_index}`}
      data-valid={card.valid && findings.length === 0}
    >
      <div className="flex flex-wrap items-start justify-between gap-2">
        <label className="grid min-w-[160px] flex-1 gap-1">
          <span className="text-[11px] font-semibold uppercase tracking-[.06em] text-muted-foreground">
            Card {card.card_index + 1}
          </span>
          <Input
            value={name}
            onChange={(event) => onName(event.target.value)}
            disabled={nameDisabled}
            aria-label={`Card ${card.card_index + 1} name`}
            data-testid={`dashboard-draft-name-${card.card_index}`}
          />
        </label>
        <div className="flex items-center gap-3">
          <Button
            variant="ghost"
            size="sm"
            className="text-[12px] font-semibold underline underline-offset-2"
            onClick={onEdit}
            disabled={editDisabled}
            data-testid={`dashboard-card-edit-${card.card_index}`}
          >
            Edit in builder
          </Button>
          <Pill tone={card.valid && findings.length === 0 ? "success" : "attention"} dot>
            {card.valid && findings.length === 0 ? "Checked" : "Needs fixes"}
          </Pill>
        </div>
      </div>
      <p className="text-[13px] leading-[1.5] text-muted-foreground">{card.reads}</p>
      <dl className="flex flex-wrap gap-x-3 gap-y-1 text-[11px] text-muted-foreground">
        <div>
          <dt className="inline font-semibold uppercase tracking-[.06em]">Shape </dt>
          <dd className="inline font-mono">{card.shape}</dd>
        </div>
        <div>
          <dt className="inline font-semibold uppercase tracking-[.06em]">Size </dt>
          <dd className="inline font-mono">
            {span} / {height}
          </dd>
        </div>
        <div>
          <dt className="inline font-semibold uppercase tracking-[.06em]">Window </dt>
          <dd className="inline font-mono">{card.card.window_days}d</dd>
        </div>
        <div>
          <dt className="inline font-semibold uppercase tracking-[.06em]">Refresh </dt>
          <dd className="inline font-mono">{refresh}m</dd>
        </div>
      </dl>
      {issues.length > 0 ? (
        <div className="grid gap-1">
          <h4 className="text-[11px] font-semibold uppercase tracking-[.06em] text-muted-foreground">
            What the registry refused
          </h4>
          <ul className="grid gap-1 text-[12px] leading-[1.5]">
            {issues.map((issue) => (
              <li key={`${issue.code}:${issue.path ?? ""}:${issue.message}`} className="flex gap-1.5">
                <span className="text-mc-attn-fg">
                  <Icon name="alert" size={13} />
                </span>
                <span>
                  <span className="font-mono text-[11px] text-muted-foreground">{issue.code}</span>
                  {issue.path ? ` · ${issue.path}` : ""}
                  <span className="block text-muted-foreground">{issue.message}</span>
                </span>
              </li>
            ))}
          </ul>
        </div>
      ) : null}
      {findingList("What the data check could not fill", findings, "failing")}
      {card.diff.length > 0 ? (
        <details className="text-[12px]">
          <summary className="cursor-pointer text-muted-foreground">
            Review card changes ({diffTally(card.diff)})
          </summary>
          <div className="mt-2">
            <DiffList diff={card.diff} />
          </div>
        </details>
      ) : null}
    </article>
  );
}

export function DashboardDraftPanel({
  vocabulary,
  builderCatalog = null,
  currentPlacementCount,
  onAccepted,
  onOpenDashboard,
  onOpenReports,
  initialRecovery = null,
  onRecoveryChange,
}: DashboardDraftPanelProps): React.JSX.Element {
  const [transcript, setTranscript] = useState("");
  const [status, setStatus] = useState<DraftStatus>(initialRecovery?.status ?? "idle");
  const [answer, setAnswer] = useState<AuthorReportResponse | null>(
    initialRecovery?.answer ?? null,
  );
  const [refusal, setRefusal] = useState<{ code: string; message: string } | null>(null);
  const [names, setNames] = useState<string[]>(initialRecovery?.names ?? []);
  const [mode, setMode] = useState<DashboardAcceptMode>(initialRecovery?.mode ?? "add");
  const [accepting, setAccepting] = useState(false);
  const [acceptError, setAcceptError] = useState<string | null>(
    initialRecovery?.failure.message ?? null,
  );
  const [failure, setFailure] = useState<DashboardAcceptFailure | null>(
    initialRecovery?.failure ?? null,
  );
  const [progress, setProgress] = useState<string | null>(null);
  const [keys, setKeys] = useState<string[] | undefined>(initialRecovery?.keys);
  const [recovery, setRecovery] = useState<DashboardDraftRecovery | null>(initialRecovery);
  const [accepted, setAccepted] = useState<{
    cards: CreatedDashboardCard[];
    mode: DashboardAcceptMode;
  } | null>(null);
  const [editTarget, setEditTarget] = useState<{
    cardIndex: number;
    spec: ReportSpec;
    nonce: number;
  } | null>(null);
  const [editBusy, setEditBusy] = useState(false);
  const [editError, setEditError] = useState<string | null>(null);

  const draft: DashboardDraft | null = answer?.dashboard ?? null;
  const verification = answer?.verification ?? null;
  const hasSavedReports = failure !== null && failure.cards.length > 0;
  const canAccept =
    status === "ready" &&
    draft !== null &&
    answer?.valid === true &&
    draft.cards.every((card) => card.valid) &&
    verification !== null &&
    verification.ran &&
    verification.findings.length === 0 &&
    !accepting &&
    !hasSavedReports &&
    names.length === draft.cards.length &&
    names.every((name) => name.trim() !== "") &&
    new Set(names.map((name) => name.trim())).size === names.length;

  const rememberRecovery = useCallback(
    (next: DashboardDraftRecovery | null) => {
      setRecovery(next);
      onRecoveryChange?.(next);
    },
    [onRecoveryChange],
  );

  const generate = useCallback(async () => {
    if (hasSavedReports || accepting || status === "drafting") return;
    setEditTarget(null);
    setEditError(null);
    setStatus("drafting");
    setRefusal(null);
    setAcceptError(null);
    setFailure(null);
    setAccepted(null);
    setAnswer(null);
    setKeys(undefined);
    rememberRecovery(null);
    const outcome = await authorDashboardDraft({ transcript });
    if (!outcome.ok) {
      setRefusal({ code: outcome.refusal, message: outcome.message });
      setStatus("refused");
      return;
    }
    setAnswer(outcome.result);
    setNames(outcome.result.dashboard?.cards.map((card) => card.name) ?? []);
    setStatus(dashboardDraftStatusOf(outcome.result, false));
  }, [accepting, hasSavedReports, rememberRecovery, status, transcript]);

  const reject = useCallback(() => {
    if (hasSavedReports) return;
    setEditTarget(null);
    setEditError(null);
    setAnswer(null);
    setRefusal(null);
    setAcceptError(null);
    setFailure(null);
    setKeys(undefined);
    setAccepted(null);
    rememberRecovery(null);
    setStatus("rejected");
  }, [hasSavedReports, rememberRecovery]);

  const applyAccepted = useCallback(
    (outcome: Extract<DashboardAcceptOutcome, { ok: true }>, acceptedMode: DashboardAcceptMode) => {
      setAccepted({ cards: outcome.cards, mode: acceptedMode });
      setFailure(null);
      setAcceptError(null);
      setStatus("accepted");
      rememberRecovery(null);
      onAccepted({ cards: outcome.cards, placements: outcome.placements, mode: acceptedMode });
    },
    [onAccepted, rememberRecovery],
  );

  const verifiedClean =
    answer?.valid === true &&
    verification !== null &&
    verification.ran &&
    verification.findings.length === 0;

  const accept = useCallback(async () => {
    if (draft === null || answer?.valid !== true || status === "drafting" || !canAccept) return;
    setAccepting(true);
    setAcceptError(null);
    setProgress("Preparing the dashboard accept");
    try {
      const outcome = await acceptDashboardDraft({
        draft,
        names,
        mode,
        vocabulary,
        verifiedClean,
        idempotencyKeys: keys,
        onProgress: setProgress,
      });
      if (outcome.ok) {
        applyAccepted(outcome, mode);
        return;
      }
      // Unknown creates and placement retries keep their retry keys. Once a
      // key is being preserved, a later preflight failure must keep it too.
      const nextKeys =
        outcome.stage === "unknown" || outcome.stage === "placement" || keys !== undefined
          ? outcome.keys
          : undefined;
      setKeys(nextKeys);
      setFailure(outcome);
      setAcceptError(outcome.message);
      if (outcome.stage === "placement" || outcome.cards.length > 0 || keys !== undefined) {
        const nextRecovery: DashboardDraftRecovery = {
          answer,
          draft,
          names,
          mode,
          failure: outcome,
          keys: nextKeys,
          status,
        };
        setRecovery(nextRecovery);
        onRecoveryChange?.(nextRecovery);
      }
    } catch (error) {
      setAcceptError(
        friendlyMutationText(error, "The dashboard accept did not finish. Try again."),
      );
    } finally {
      setAccepting(false);
      setProgress(null);
    }
  }, [
    answer,
    applyAccepted,
    canAccept,
    draft,
    keys,
    mode,
    names,
    onRecoveryChange,
    status,
    verifiedClean,
    vocabulary,
  ]);

  const openEditor = useCallback(
    (card: DashboardCardDraft) => {
      if (accepting || status === "accepted" || hasSavedReports) return;
      setEditError(null);
      setEditTarget({ cardIndex: card.card_index, spec: card.spec, nonce: Date.now() });
    },
    [accepting, hasSavedReports, status],
  );

  const returnEditedCard = useCallback(
    async (spec: ReportSpec) => {
      if (editTarget === null || answer === null || draft === null) return;
      const card = draft.cards.find((item) => item.card_index === editTarget.cardIndex);
      if (card === undefined) return;
      setEditBusy(true);
      setEditError(null);
      try {
        const check = await verifyDashboardCardEdit({ spec, card: card.card });
        const updated = applyDashboardCardEdit({
          answer,
          cardIndex: editTarget.cardIndex,
          spec,
          check,
        });
        setAnswer(updated);
        setStatus(dashboardDraftStatusOf(updated, false));
        if (check.ok) {
          setKeys(undefined);
          setFailure(null);
          setAcceptError(null);
          setEditTarget(null);
        } else {
          setEditError(check.message);
        }
      } catch (error) {
        setEditError(
          friendlyMutationText(error, "The edited card could not be checked. Try again."),
        );
      } finally {
        setEditBusy(false);
      }
    },
    [answer, draft, editTarget],
  );

  const retryPlacement = useCallback(async () => {
    if (recovery === null || recovery.failure.cards.length === 0) return;
    setAccepting(true);
    setAcceptError(null);
    setProgress("Retrying the dashboard placement");
    try {
      const outcome = await retryDashboardPlacement({
        draft: recovery.draft,
        cards: recovery.failure.cards,
        mode: recovery.mode,
        vocabulary,
        keys: recovery.failure.keys,
        onProgress: setProgress,
      });
      if (outcome.ok) {
        applyAccepted(outcome, recovery.mode);
        return;
      }
      setFailure(outcome);
      setAcceptError(outcome.message);
      const nextRecovery: DashboardDraftRecovery = {
        ...recovery,
        failure: outcome,
        keys: outcome.keys,
      };
      setRecovery(nextRecovery);
      onRecoveryChange?.(nextRecovery);
    } catch (error) {
      setAcceptError(
        friendlyMutationText(error, "The placement retry did not finish. Try again."),
      );
    } finally {
      setAccepting(false);
      setProgress(null);
    }
  }, [applyAccepted, onRecoveryChange, recovery, vocabulary]);

  const showRow = status !== "idle" && status !== "rejected";
  const orderedCards =
    draft === null
      ? []
      : draft.arrangement
          .map((placement) => draft.cards.find((card) => card.card_index === placement.card_index))
          .filter((card): card is DashboardCardDraft => card !== undefined);

  return (
    <div className="grid gap-4">
      <TranscriptPanel
        surface="dashboard"
        value={transcript}
        onChange={setTranscript}
        onGenerate={() => void generate()}
        busy={status === "drafting" || accepting}
        disabled={transcript.trim() === "" || hasSavedReports}
      />

      {status === "refused" && refusal !== null ? (
        <AiGateNotice reason={refusal.code} message={refusal.message} surface="dashboards" />
      ) : null}

      {showRow && draft === null && answer !== null ? (
        <section
          className="grid gap-4 rounded-[16px] border p-4"
          style={{ borderColor: "var(--m-border)", background: "var(--m-surface-2)" }}
          data-testid="dashboard-draft-panel"
          data-status={status}
        >
          <header className="flex flex-wrap items-start justify-between gap-2">
            <div className="min-w-0">
              <div className="flex flex-wrap items-center gap-2">
                <Icon name="layers" size={16} />
                <h2 className="text-[15px] font-semibold">No dashboard draft</h2>
                <Pill tone={DRAFT_STATUS_TONE[status]} dot>
                  {DRAFT_STATUS_LABEL[status]}
                </Pill>
              </div>
              <p className="mt-1 text-[13px] leading-[1.5] text-muted-foreground">
                The answer did not come back as a dashboard draft. Nothing was stored.
              </p>
            </div>
          </header>
          {answer.error !== undefined ? (
            <Callout icon={<Icon name="alert" size={14} />}>{answer.error}</Callout>
          ) : null}
          <IssueList issues={answer.issues} />
          <div className="flex justify-end">
            <Button variant="ghost" onClick={reject}>
              Dismiss
            </Button>
          </div>
        </section>
      ) : null}

      {showRow && draft !== null ? (
        <section
          className="grid gap-4 rounded-[16px] border p-4"
          style={{ borderColor: "var(--m-border)", background: "var(--m-surface-2)" }}
          data-testid="dashboard-draft-panel"
          data-status={status}
        >
          <header className="flex flex-wrap items-start justify-between gap-2">
            <div className="min-w-0">
              <div className="flex flex-wrap items-center gap-2">
                <Icon name="layers" size={16} />
                <h2 className="text-[15px] font-semibold">
                  {draft.name ?? "Proposed dashboard"}
                </h2>
                <Pill tone={DRAFT_STATUS_TONE[status]} dot>
                  {DRAFT_STATUS_LABEL[status]}
                </Pill>
              </div>
              <p className="mt-1 text-[13px] leading-[1.5] text-muted-foreground">
                {draft.cards.length} card{draft.cards.length === 1 ? "" : "s"} checked against the
                same report registry and real data path as the builders.
                {verification !== null ? ` ${verificationSummary(verification)}` : ""}
              </p>
            </div>
          </header>

          {verification !== null && !verification.ran ? (
            <Callout icon={<Icon name="alert" size={14} />}>
              Not checked: the data check did not run, so this draft is not ready to accept.
            </Callout>
          ) : null}

          {verification !== null ? (
            <div className="grid gap-2">
              {verification.checked.length > 0 ? (
                <details className="text-[12px]">
                  <summary className="cursor-pointer text-muted-foreground">
                    What was checked
                  </summary>
                  <ul className="mt-1 grid list-disc gap-1 pl-4 text-muted-foreground">
                    {verification.checked.map((check) => (
                      <li key={check}>{check}</li>
                    ))}
                  </ul>
                </details>
              ) : null}
              {findingList(
                "Repaired before this draft was offered",
                verification.repaired,
                "repaired",
              )}
            </div>
          ) : null}

          {answer !== null ? <IssueList issues={answer.issues} /> : null}

          {draft.arrangement_adjustments.length > 0 ? (
            <Callout icon={<Icon name="info" size={14} />}>
              <span className="block text-[12px] font-semibold">Order adjusted</span>
              <ul className="mt-1 grid list-disc gap-1 pl-4 text-[12px]">
                {draft.arrangement_adjustments.map((adjustment, index) => (
                  <li key={`${adjustment.kind}:${adjustment.card_index ?? "global"}:${index}`}>
                    {adjustment.message}
                  </li>
                ))}
              </ul>
            </Callout>
          ) : null}

          <div className="grid gap-3">
            <h3 className="text-[11px] font-semibold uppercase tracking-[.06em] text-muted-foreground">
              Arrangement preview — in display order
            </h3>
            <div
              className="grid grid-cols-12 items-start gap-3"
              data-testid="dashboard-draft-preview"
            >
              {orderedCards.map((card) => {
                const placement = draft.arrangement.find(
                  (item) => item.card_index === card.card_index,
                );
                return (
                  <div
                    key={card.card_index}
                    className={`min-w-0 ${placement !== undefined ? cardSpanClass(placement.span) : "col-span-12"}`}
                  >
                    <div className={placement !== undefined ? cardHeightClass(placement.height) : ""}>
                      <CardReview
                        card={card}
                        name={names[card.card_index] ?? ""}
                        nameDisabled={status === "accepted" || accepting || hasSavedReports}
                        onName={(value) =>
                          setNames((current) =>
                            current.map((item, index) =>
                              index === card.card_index ? value : item,
                            ),
                          )
                        }
                        verification={verification}
                        onEdit={() => openEditor(card)}
                        editDisabled={
                          status === "accepted" || accepting || hasSavedReports
                        }
                      />
                    </div>
                  </div>
                );
              })}
            </div>
          </div>

          {status !== "accepted" ? (
            <div className="grid gap-2 rounded-[12px] border p-3" style={{ borderColor: "var(--m-border)" }}>
              <fieldset className="grid gap-1.5">
                <legend className="text-[11px] font-semibold uppercase tracking-[.06em] text-muted-foreground">
                  When I accept
                </legend>
                <label className="flex items-start gap-2 text-[13px]">
                  <input
                    type="radio"
                    name="dashboard-accept-mode"
                    checked={mode === "add"}
                    onChange={() => setMode("add")}
                    disabled={accepting || hasSavedReports}
                    className="mt-0.5"
                  />
                  <span>
                    <strong>Add to dashboard</strong> — keep the current cards and append these{" "}
                    {draft.cards.length} in this order.
                  </span>
                </label>
                {currentPlacementCount > 0 ? (
                  <label className="flex items-start gap-2 text-[13px]">
                    <input
                      type="radio"
                      name="dashboard-accept-mode"
                      checked={mode === "replace"}
                      onChange={() => setMode("replace")}
                      disabled={accepting || hasSavedReports}
                      className="mt-0.5"
                    />
                    <span>
                      <strong>Replace dashboard</strong> — put only these cards on the layout. Saved
                      reports are not deleted.
                    </span>
                  </label>
                ) : null}
              </fieldset>
            </div>
          ) : null}

          {acceptError !== null ? (
            <div role="alert" className="grid gap-2">
              <Callout icon={<Icon name="alert" size={14} />}>{acceptError}</Callout>
              <div className="flex flex-wrap gap-2">
                {failure !== null &&
                failure.stage === "placement" &&
                failure.cards.length > 0 ? (
                  <Button
                    variant="secondary"
                    size="sm"
                    onClick={() => void retryPlacement()}
                    disabled={accepting}
                    data-testid="dashboard-retry-placement"
                  >
                    {accepting ? <Spinner /> : null} Retry placing reports
                  </Button>
                ) : null}
                {onOpenReports !== undefined && failure !== null ? (
                  <Button variant="ghost" size="sm" onClick={onOpenReports}>
                    Review reports
                  </Button>
                ) : null}
              </div>
            </div>
          ) : null}

          {accepted !== null ? (
            <Callout icon={<Icon name="check" size={14} />}>
              <span className="block text-[13px] font-medium">
                Saved {accepted.cards.length} report{accepted.cards.length === 1 ? "" : "s"} and{" "}
                {accepted.mode === "replace" ? "replaced the dashboard layout." : "added them to your dashboard."}
              </span>
              <span className="mt-1 block text-[12px] text-muted-foreground">
                {accepted.cards.map((card) => card.name).join(", ")}
              </span>
              <div className="mt-2 flex flex-wrap gap-2">
                {onOpenDashboard !== undefined ? (
                  <Button variant="secondary" size="sm" onClick={onOpenDashboard}>
                    Open dashboard
                  </Button>
                ) : null}
                {onOpenReports !== undefined ? (
                  <Button variant="secondary" size="sm" onClick={onOpenReports}>
                    Open Reports to edit them
                  </Button>
                ) : null}
              </div>
            </Callout>
          ) : null}

          {accepting && progress !== null ? (
            <p role="status" className="text-[12px] text-muted-foreground">
              {progress}
            </p>
          ) : null}

          {status !== "accepted" && !hasSavedReports ? (
            <div className="flex flex-wrap items-center justify-end gap-2">
              <Button variant="ghost" onClick={reject} disabled={accepting}>
                Reject
              </Button>
              <Button
                variant="primary"
                onClick={() => void accept()}
                disabled={!canAccept}
                data-testid="dashboard-accept-draft"
              >
                {accepting ? <Spinner /> : null} Accept and save {draft.cards.length} report
                {draft.cards.length === 1 ? "" : "s"}
              </Button>
            </div>
          ) : null}
        </section>
      ) : null}

      {status === "rejected" ? (
        <Callout icon={<Icon name="info" size={14} />}>
          The dashboard draft is gone. Nothing was stored, so there is nothing to undo. Describe it
          again when you are ready.
        </Callout>
      ) : null}

      <Dialog
        open={editTarget !== null}
        onOpenChange={(next) => {
          if (!next && editBusy) return;
          if (!next) setEditTarget(null);
        }}
      >
        <DialogContent
          title={
            editTarget === null
              ? "Edit card in builder"
              : `Edit card ${editTarget.cardIndex + 1} in builder`
          }
          description="Change the card's report in the existing builder, then return it to the dashboard draft. The server re-checks the edited card before it can be accepted."
          width={1040}
        >
          {editTarget !== null ? (
            <div className="max-h-[min(78vh,760px)] overflow-y-auto p-4">
              <ReportBuilder
                key={`${editTarget.cardIndex}:${editTarget.nonce}`}
                catalog={builderCatalog}
                editingDef={null}
                canPublish={false}
                onSaved={() => {}}
                onCancelEdit={() => {
                  if (!editBusy) setEditTarget(null);
                }}
                runToken={null}
                seedSpec={{
                  spec: editTarget.spec,
                  nonce: editTarget.nonce,
                }}
                returnToDraft={{
                  label: "Use this card in the draft",
                  busy: editBusy,
                  error: editError,
                  onReturn: (spec) => void returnEditedCard(spec),
                  onCancel: () => {
                    if (!editBusy) setEditTarget(null);
                  },
                }}
              />
            </div>
          ) : null}
        </DialogContent>
      </Dialog>
    </div>
  );
}
