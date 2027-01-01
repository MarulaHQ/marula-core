"use client";
/**
 * DescribeDashboardPanel — "describe it" → a reviewed multi-card dashboard.
 *
 * One request (`target: "dashboard"`) returns the normalized cards and
 * arrangement; review happens card by card, and accepting writes through the
 * EXISTING report-definition and settings routes only. Partial saves are
 * reported honestly: nothing is written to the arrangement until every report
 * definition exists, and a placement failure can be retried without creating
 * duplicate reports.
 */
import { Callout, Icon } from "@marula-core/ui/kit";
import { useCallback, useEffect, useState } from "react";
import { aiGateCopy } from "../../lib/error-copy";
import type { CardVocabulary } from "../../lib/dashboards";
import {
  acceptDashboardDraft,
  authorReportDraft,
  createDashboardAttempt,
  dashboardStatusOf,
  resetDashboardCardKey,
  type AuthorReportResponse,
  type DashboardAcceptAttempt,
  type DashboardAcceptMode,
  type DashboardAcceptResult,
  type DraftStatus,
} from "../../lib/report-authoring";
import { AiGateNotice } from "./ai-gate-notice";
import { DashboardDraftRow } from "./dashboard-draft-row";
import { TranscriptPanel } from "./transcript-panel";

export interface DescribeDashboardPanelProps {
  vocabulary?: CardVocabulary | null;
  onDashboardAccepted?: (result: DashboardAcceptResult) => void;
  onOpenDashboard?: () => void;
  /** Lets the dialog owner block closing while a save request is in flight. */
  onAcceptingChange?: (accepting: boolean) => void;
}

export function DescribeDashboardPanel({
  vocabulary = null,
  onDashboardAccepted,
  onOpenDashboard,
  onAcceptingChange,
}: DescribeDashboardPanelProps) {
  const [transcript, setTranscript] = useState("");
  const [status, setStatus] = useState<DraftStatus>("idle");
  const [answer, setAnswer] = useState<AuthorReportResponse | null>(null);
  const [refusal, setRefusal] = useState<{ code: string; message: string } | null>(
    null,
  );
  const [names, setNames] = useState<Record<number, string>>({});
  const [mode, setMode] = useState<DashboardAcceptMode>("add");
  const [attempt, setAttempt] = useState<DashboardAcceptAttempt | null>(null);
  const [accepting, setAccepting] = useState(false);
  const [acceptResult, setAcceptResult] = useState<DashboardAcceptResult | null>(
    null,
  );
  const [rejectedCreated, setRejectedCreated] = useState<
    DashboardAcceptResult["created"]
  >([]);
  const [rejectedUnconfirmed, setRejectedUnconfirmed] = useState<string | null>(
    null,
  );
  const [rejectedPlacementUnconfirmed, setRejectedPlacementUnconfirmed] =
    useState(false);
  const acceptedOutcome =
    acceptResult?.outcome === "accepted" ||
    acceptResult?.outcome === "saved_unplaced";
  const unfinishedSave =
    !acceptedOutcome &&
    ((acceptResult?.created.length ?? 0) > 0 ||
      acceptResult?.failed != null ||
      acceptResult?.outcome === "failed" ||
      acceptResult?.outcome === "placement_failed" ||
      (attempt?.pendingUnconfirmed ?? null) !== null);

  useEffect(() => {
    onAcceptingChange?.(accepting);
  }, [accepting, onAcceptingChange]);

  useEffect(
    () => () => {
      onAcceptingChange?.(false);
    },
    [onAcceptingChange],
  );

  const generate = useCallback(async () => {
    if (unfinishedSave) return;
    setStatus("drafting");
    setRefusal(null);
    setAcceptResult(null);
    setRejectedCreated([]);
    setRejectedUnconfirmed(null);
    setRejectedPlacementUnconfirmed(false);
    setAttempt(null);
    setAnswer(null);
    const outcome = await authorReportDraft({
      transcript,
      target: "dashboard",
    });
    if (!outcome.ok) {
      setRefusal({ code: outcome.refusal, message: outcome.message });
      setStatus("refused");
      return;
    }
    setAnswer(outcome.result);
    const initialNames: Record<number, string> = {};
    for (const card of outcome.result.dashboard?.cards ?? []) {
      initialNames[card.index] = card.name ?? "";
    }
    setNames(initialNames);
    setAttempt(
      outcome.result.dashboard !== undefined
        ? createDashboardAttempt(outcome.result.dashboard)
        : null,
    );
    setStatus(dashboardStatusOf(outcome.result, false));
  }, [transcript, unfinishedSave]);

  const onNameChange = useCallback(
    (cardIndex: number, next: string) => {
      if (accepting) return;
      // A card already created in this attempt keeps its saved name; an
      // ambiguous failure keeps the same payload for its retry.
      if (attempt?.created[cardIndex] !== undefined) return;
      if (attempt?.pendingUnconfirmed?.cardIndex === cardIndex) return;
      if (
        acceptResult?.failed?.ambiguous === true &&
        acceptResult.failed.cardIndex === cardIndex
      ) {
        return;
      }
      setNames((previous) => ({ ...previous, [cardIndex]: next }));
      if (
        acceptResult?.failed?.conflict === true &&
        acceptResult.failed.cardIndex === cardIndex &&
        attempt !== null
      ) {
        setAttempt(resetDashboardCardKey(attempt, cardIndex));
      }
    },
    [acceptResult, accepting, attempt],
  );

  const accept = useCallback(async () => {
    if (answer?.dashboard === undefined) return;
    setAccepting(true);
    const currentAttempt = attempt ?? createDashboardAttempt(answer.dashboard);
    const result = await acceptDashboardDraft({
      dashboard: answer.dashboard,
      names,
      mode,
      attempt: currentAttempt,
      vocabulary,
      verification: answer.verification ?? null,
      issues: answer.issues,
    });
    setAccepting(false);
    setAttempt(result.attempt);
    setAcceptResult(result);
    if (result.outcome === "accepted" || result.outcome === "saved_unplaced") {
      setStatus("accepted");
      onDashboardAccepted?.(result);
    }
  }, [
    answer,
    attempt,
    names,
    mode,
    vocabulary,
    onDashboardAccepted,
  ]);

  const reject = useCallback(() => {
    const created = acceptResult?.created ?? [];
    if (created.length > 0) {
      setRejectedCreated(created);
    }
    const failed = acceptResult?.failed;
    const pending = attempt?.pendingUnconfirmed ?? null;
    setRejectedUnconfirmed(
      failed?.ambiguous === true
        ? failed.name || `Card ${failed.cardIndex + 1}`
        : pending !== null
          ? pending.name || `Card ${pending.cardIndex + 1}`
          : null,
    );
    setRejectedPlacementUnconfirmed(
      acceptResult?.outcome === "placement_failed" &&
        acceptResult.placementUnconfirmed === true,
    );
    setAnswer(null);
    setRefusal(null);
    setAttempt(null);
    setAcceptResult(null);
    setStatus("rejected");
  }, [acceptResult, attempt]);

  const showRow = status !== "idle" && status !== "rejected";
  const noAiGate =
    refusal !== null && aiGateCopy(refusal.code) !== null;

  return (
    <div className="grid gap-4">
      <TranscriptPanel
        subject="dashboard"
        value={transcript}
        onChange={setTranscript}
        onGenerate={() => void generate()}
        busy={status === "drafting" || accepting}
        disabled={transcript.trim() === "" || unfinishedSave}
      />

      {unfinishedSave ? (
        <p role="status" className="text-[12px] text-muted-foreground">
          Finish saving this draft, retry it, or discard it before describing
          another.
        </p>
      ) : null}

      {status === "refused" && refusal !== null && noAiGate ? (
        <AiGateNotice
          reason={refusal.code}
          message={refusal.message}
          surface="dashboards"
        />
      ) : null}

      {showRow ? (
        <DashboardDraftRow
          status={status}
          dashboard={answer?.dashboard ?? null}
          issues={answer?.issues ?? []}
          verification={answer?.verification ?? null}
          names={names}
          onNameChange={onNameChange}
          mode={mode}
          onModeChange={setMode}
          onAccept={() => void accept()}
          onReject={reject}
          accepting={accepting}
          acceptResult={acceptResult}
          refusalMessage={noAiGate ? null : (refusal?.message ?? null)}
        />
      ) : null}

      {status === "rejected" ? (
        <Callout
          data-testid="dashboard-rejected-note"
          icon={<Icon name="info" size={14} />}
        >
          {rejectedCreated.length > 0 || rejectedUnconfirmed !== null ? (
            <>
              This draft is gone.
              {rejectedCreated.length > 0 ? (
                <>
                  {" "}
                  {rejectedCreated.length} report
                  {rejectedCreated.length === 1 ? " was" : "s were"} already saved
                  before you dismissed it:{" "}
                  <span className="font-medium">
                    {rejectedCreated.map((card) => card.name).join(", ")}
                  </span>
                  .
                </>
              ) : null}
              {rejectedUnconfirmed !== null ? (
                <>
                  {" "}
                  The save for{" "}
                  <span className="font-medium">{rejectedUnconfirmed}</span> did
                  not return an answer, so a report with that name may also
                  exist. Check the saved reports list before trying again.
                </>
              ) : null}{" "}
              {rejectedPlacementUnconfirmed
                ? "The dashboard update did not return an answer, so your dashboard may already include these cards; check it before adding them again."
                : "Your dashboard arrangement was not changed."}
            </>
          ) : (
            <>
              The draft is gone. Nothing was stored, so there is nothing to undo.
              Describe it again, or open the dashboard.
            </>
          )}
          {onOpenDashboard !== undefined ? (
            <>
              {" "}
              <button
                type="button"
                className="font-semibold underline underline-offset-2"
                onClick={onOpenDashboard}
              >
                Open the dashboard
              </button>
            </>
          ) : null}
        </Callout>
      ) : null}
    </div>
  );
}
