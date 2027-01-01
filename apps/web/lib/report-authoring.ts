// lib/report-authoring — the browser side of "describe a report".
//
// One leg, on one endpoint: `POST /api/v1/reports/author` (Wave 46 lane 3). The
// server drafts and validates; this module never validates a spec, never
// derives a shape and never invents a rule. Its whole job is:
//
//   * send the transcript and, when editing, the current spec + card;
//   * type the answer, including the refusal envelope the AI admission path
//     returns (`ai_features_disabled`, a cap, no allowlisted model, …);
//   * name the draft's status, which is client state and nothing else — the
//     Wave 46 plan gives this row no migration, so a draft is never a row;
//   * accept through the EXISTING definition routes. There is no second save
//     path: `POST /api/v1/report-definitions` for a new report,
//     `PUT /api/v1/report-definitions/{id}` for an edit, both re-validating on
//     the server exactly as they did before this lane existed. The card saves
//     with the spec (migration 0180), so the window, the refresh and the size
//     the reviewer approved are the ones the stored definition carries.
//
// Why fetch and not the generated client: the endpoint is not in the pinned
// OpenAPI snapshot yet (re-pinning boots the stack, which is a gate step, not a
// lane step). Until the pins move, the call rides `fetch` with locally typed
// shapes — the same posture `app/automations/ai-client.ts` already takes for the
// endpoints openapi-fetch cannot express. `acceptReportDraft` DOES use the typed
// client, because the save routes are pinned.

import type { components } from "@marula-core/sdk";
import { api, apiBaseUrl, loadTokens } from "./api";
import {
  WIDGET_ROWS_KEY,
  defaultPlacements,
  definitionWidgetId,
  encodeWidgets,
  readArrangement,
  type CardVocabulary,
  type WidgetPlacement,
} from "./dashboards";
import { friendlyMutationText } from "./error-copy";

export type ReportSpec = components["schemas"]["ReportSpec"];
export type CardSpec = components["schemas"]["CardSpec"];

/** The persisted dashboard grid holds at most this many widgets. */
export const MAX_DASHBOARD_PLACEMENTS = 16;

/** What one authoring request produces. Additive: `report` is the default. */
export type AuthoringTarget = "report" | "dashboard";

/** One typed author-time refusal, as `report_authoring` reports it. */
export interface ReportAuthoringIssue {
  /** Stable machine code: `unknown_column`, `invalid_card`, `not_json`, … */
  code: string;
  /** The offending spec or card member, when the server knows it. */
  path?: string;
  /** The dashboard card this issue belongs to, zero-based. */
  card_index?: number;
  message: string;
}

/** One structural change against the current draft; nothing is applied here. */
export interface ReportDiffEntry {
  op: "add" | "remove" | "change";
  /** `view`, `group_by/priority`, `measures/count`, `card/window_days`, … */
  path: string;
  before?: unknown;
  after?: unknown;
}

/** The draft the server validated. `shape` is derived server-side, never sent. */
export interface ReportDraft {
  name?: string;
  spec: ReportSpec;
  card: CardSpec;
  /** `chart` | `stat` | `table`. */
  shape: string;
  /** One sentence saying what the report shows, derived from the spec. */
  reads: string;
}

/**
 * One check that could not be passed, as the server reports it (Wave 64 lane
 * 5). `kind` reuses the card contract's own slugs where one exists
 * (`no_rows`, `no_headers`, `no_scalar`, `window_wider_than_refresh`, …), so a
 * reviewer reads one vocabulary for a registry refusal and a data failure.
 */
export interface DraftFinding {
  kind: string;
  /** The dashboard card this finding belongs to, zero-based. A report has none. */
  card_index?: number;
  message: string;
}

/** One verification round: what the model's answer produced. Round 0 is first. */
export interface VerificationAttempt {
  round: number;
  findings: DraftFinding[];
}

/**
 * What the data check did. `ran: false` means nothing was checked — that is not
 * the same as clean, and the row must never say it is.
 */
export interface DraftVerification {
  ran: boolean;
  /** The classes that were checked, in the server's words. */
  checked: string[];
  attempts: VerificationAttempt[];
  /** Findings a repair cleared. */
  repaired: DraftFinding[];
  /** Findings that survive; empty is the only clean answer. */
  findings: DraftFinding[];
}

/** One card of a described dashboard, with its effective (normalized) size. */
export interface DashboardCardDraft {
  /** Zero-based position in the model's `cards` array. */
  index: number;
  name?: string;
  spec: ReportSpec;
  card: CardSpec;
  shape: string;
  reads: string;
  diff: ReportDiffEntry[];
}

/** One normalized dashboard slot: a card reference plus its effective size. */
export interface DashboardPlacement {
  card_index: number;
  span: string;
  height: string;
}

/** The multi-card draft a dashboard-target authoring call returns. */
export interface DashboardDraft {
  /** Advisory draft label only; dashboards are not stored by name. */
  name?: string;
  reads: string;
  cards: DashboardCardDraft[];
  /** Normalized display order and slot sizes. */
  arrangement: DashboardPlacement[];
}

export interface AuthorReportResponse {
  valid: boolean;
  /** Always false, always present: the endpoint persists nothing. */
  saved: boolean;
  draft?: ReportDraft;
  dashboard?: DashboardDraft;
  issues: ReportAuthoringIssue[];
  diff: ReportDiffEntry[];
  tool_calls: { name: string; argument: string; outcome: string }[];
  usage: { prompt_tokens: number; completion_tokens: number; steps: number };
  model_info: { provider: string; model: string; resolution: string };
  catalogue: {
    views: number;
    shapes: number;
    rules: number;
    prompt_chars: number;
    max_cards?: number;
    max_steps?: number;
  };
  /** Absent on an answer from a server that predates the data check. */
  verification?: DraftVerification;
  error?: string;
}

/**
 * The current draft, when editing an existing report.
 *
 * `card` is optional because a definition may legitimately have no card. Without
 * one the server reports the card members as additions instead of inventing a
 * base.
 */
export interface CurrentDraft {
  id?: string;
  name?: string;
  spec: ReportSpec;
  card?: CardSpec;
}

export type AuthorOutcome =
  | { ok: true; result: AuthorReportResponse; latencyMs: number }
  | { ok: false; refusal: string; message: string };

/**
 * The draft row's status. Presentation state, derived from the answer — the
 * server has no status column to read because no draft is stored.
 */
export type DraftStatus =
  | "idle"
  | "drafting"
  | "ready"
  | "needs_fixes"
  | "refused"
  | "accepted"
  | "rejected";

/** The word the row prints next to its pill. Never a colour on its own. */
export const DRAFT_STATUS_LABEL: Record<DraftStatus, string> = {
  idle: "No draft",
  drafting: "Drafting",
  ready: "Ready to accept",
  needs_fixes: "Needs fixes",
  refused: "Not available",
  accepted: "Saved",
  rejected: "Discarded",
};

/** The pill tone for each status: success, attention, progress, neutral. */
export const DRAFT_STATUS_TONE: Record<
  DraftStatus,
  "progress" | "success" | "attention" | "neutral" | "resolved"
> = {
  idle: "neutral",
  drafting: "progress",
  ready: "success",
  needs_fixes: "attention",
  refused: "attention",
  accepted: "resolved",
  rejected: "neutral",
};

/** True only when the check ran and left nothing failing. */
export function verificationIsClean(verification: DraftVerification | null | undefined): boolean {
  return (
    verification !== null &&
    verification !== undefined &&
    verification.ran &&
    verification.findings.length === 0
  );
}

/**
 * Reads one answer into a status. `valid` alone is not enough: a refusal that
 * never reached the model (AI off, a cap) is a different state from a draft the
 * registry rejected, and the reviewer is told which. A draft the data check
 * could not draw — or never ran — lands on `needs_fixes`, never on `ready`.
 */
export function draftStatusOf(answer: AuthorReportResponse | null, refused: boolean): DraftStatus {
  if (refused) return "refused";
  if (answer === null) return "idle";
  if (
    answer.valid &&
    answer.draft !== undefined &&
    answer.issues.length === 0 &&
    verificationIsClean(answer.verification)
  ) {
    return "ready";
  }
  return "needs_fixes";
}

/** The same status rule for a dashboard-target answer. */
export function dashboardStatusOf(
  answer: AuthorReportResponse | null,
  refused: boolean,
): DraftStatus {
  if (refused) return "refused";
  if (answer === null) return "idle";
  if (
    answer.valid &&
    answer.dashboard !== undefined &&
    answer.issues.length === 0 &&
    verificationIsClean(answer.verification)
  ) {
    return "ready";
  }
  return "needs_fixes";
}

/** `+2 −1 ~3` for the row's meta line. Empty string when nothing changed. */
export function diffTally(diff: ReportDiffEntry[]): string {
  const count = (op: ReportDiffEntry["op"]) => diff.filter((d) => d.op === op).length;
  const parts: string[] = [];
  if (count("add") > 0) parts.push(`+${count("add")}`);
  if (count("remove") > 0) parts.push(`−${count("remove")}`);
  if (count("change") > 0) parts.push(`~${count("change")}`);
  return parts.join(" ");
}

/**
 * One line for the draft row: what was checked and in how many rounds.
 *
 * `ran: false` says so plainly, because an unchecked draft and a checked one
 * are different facts and the reviewer is owed the true one. The line never
 * claims a verdict the server did not report.
 */
export function verificationSummary(
  verification: DraftVerification,
  cards?: number,
): string {
  if (!verification.ran) return "Not checked: no data check ran for this draft.";
  const rounds = verification.attempts.length;
  const classes = verification.checked.length;
  const roundWords = rounds === 1 ? "1 round" : `${rounds} rounds`;
  const classWords = classes === 1 ? "1 class" : `${classes} classes`;
  const cardWords =
    cards === undefined ? "" : ` across ${cards} ${cards === 1 ? "card" : "cards"}`;
  if (verification.findings.length > 0) {
    return `Checked ${classWords}${cardWords} in ${roundWords}; ${verification.findings.length} still failing.`;
  }
  return `Checked ${classWords}${cardWords} in ${roundWords}; nothing failed.`;
}

function issueKey(code: string, cardIndex: number | undefined, message: string): string {
  return `${code}\u0000${cardIndex ?? ""}\u0000${message}`;
}

/**
 * Registry issues the verification block is not already showing.
 *
 * The server lists a surviving finding in `issues` as well, so a client that
 * reads only `issues` still tells the truth. When both are rendered the row
 * would print the same sentence twice, so the verification block owns them.
 * The key includes the card index because two cards can fail with the same
 * code and sentence.
 */
export function issuesOutsideVerification(
  issues: ReportAuthoringIssue[],
  verification: DraftVerification | null | undefined,
): ReportAuthoringIssue[] {
  if (verification === null || verification === undefined) return issues;
  const shown = new Set(
    [...verification.findings, ...verification.repaired].map((finding) =>
      issueKey(finding.kind, finding.card_index, finding.message),
    ),
  );
  return issues.filter(
    (issue) => !shown.has(issueKey(issue.code, issue.card_index, issue.message)),
  );
}

/** Structural issues that belong to one dashboard card. */
export function issuesForCard(
  issues: ReportAuthoringIssue[],
  cardIndex: number,
): ReportAuthoringIssue[] {
  return issues.filter((issue) => issue.card_index === cardIndex);
}

/** Findings that belong to one dashboard card. */
export function findingsForCard(findings: DraftFinding[], cardIndex: number): DraftFinding[] {
  return findings.filter((finding) => finding.card_index === cardIndex);
}

/** The refusal envelope the API returns for a typed AI refusal. */
interface RefusalShape {
  error?: { message?: unknown; reason?: unknown };
  message?: unknown;
  reason?: unknown;
}

function refusalOf(status: number, envelope: RefusalShape): AuthorOutcome & { ok: false } {
  const shape = envelope.error ?? envelope;
  const reason = typeof shape.reason === "string" ? shape.reason : undefined;
  const message =
    typeof shape.message === "string"
      ? shape.message
      : reason === "ai_features_disabled"
        ? "AI is switched off for this org."
        : "The draft did not come back.";
  const code = status === 403 ? (reason ?? "ai_refused") : status === 429 ? "rate_limited" : "request_failed";
  return { ok: false, refusal: code, message };
}

/**
 * Asks the server for a report draft from one transcript. Never saves.
 *
 * `current` is the report being edited; without it the answer diffs against
 * nothing, which is what a reviewer needs to read a fresh proposal.
 */
export async function authorReportDraft(args: {
  transcript: string;
  current?: CurrentDraft | null;
  target?: AuthoringTarget;
  signal?: AbortSignal;
}): Promise<AuthorOutcome> {
  const tokens = loadTokens();
  if (tokens === null) {
    return { ok: false, refusal: "auth", message: "Not signed in." };
  }
  const started = performance.now();
  let response: Response;
  try {
    response = await fetch(`${apiBaseUrl()}/api/v1/reports/author`, {
      method: "POST",
      headers: {
        "content-type": "application/json",
        accept: "application/json",
        authorization: `Bearer ${tokens.access_token}`,
      },
      signal: args.signal,
      body: JSON.stringify({
        surface_key: "general_chat",
        transcript: args.transcript,
        target: args.target ?? "report",
        spec: args.current?.spec ?? null,
        card: args.current?.card ?? null,
        name: args.current?.name ?? null,
      }),
    });
  } catch (error) {
    return {
      ok: false,
      refusal: "transport",
      message: error instanceof Error ? error.message : "The request did not complete.",
    };
  }
  if (!response.ok) {
    const body = (await response.json().catch(() => ({}))) as RefusalShape;
    return refusalOf(response.status, body);
  }
  const body = (await response.json().catch(() => null)) as AuthorReportResponse | null;
  if (body === null) {
    return { ok: false, refusal: "transport", message: "The answer was not JSON." };
  }
  return { ok: true, result: body, latencyMs: Math.round(performance.now() - started) };
}

export type AcceptOutcome =
  | { ok: true; id: string; created: boolean }
  | { ok: false; message: string };

let fallbackKeyCounter = 0;

function idempotencyKey(prefix: string): string {
  if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") {
    return crypto.randomUUID();
  }
  fallbackKeyCounter += 1;
  const random = Math.floor(Math.random() * 1_000_000_000);
  return `${prefix}-${Date.now()}-${fallbackKeyCounter}-${random}`;
}

/**
 * Saves an accepted draft through the EXISTING definition routes.
 *
 * A new report is a create; an edit is a full-replace PUT on the definition the
 * caller was editing. Both validate the spec and the card server-side before
 * storage, so a draft that arrived valid and is then saved cannot arrive invalid
 * by way of this function — it sends the spec and the card the server returned,
 * unmodified. The card is what makes the saved report keep its window, refresh
 * and size.
 */
export async function acceptReportDraft(args: {
  draft: ReportDraft;
  name: string;
  currentId?: string | null;
}): Promise<AcceptOutcome> {
  const name = args.name.trim() === "" ? (args.draft.name ?? "Untitled report") : args.name.trim();
  if (args.currentId !== undefined && args.currentId !== null && args.currentId !== "") {
    const { data, error } = await api.api.PUT("/api/v1/report-definitions/{id}", {
      params: { path: { id: args.currentId } },
      body: {
        name,
        spec: args.draft.spec,
        card: args.draft.card,
        idempotency_key: idempotencyKey("report-author"),
      },
    });
    if (error !== undefined || data === undefined) {
      return { ok: false, message: "This report could not be saved. Nothing was changed." };
    }
    return { ok: true, id: data.id, created: false };
  }
  const { data, error } = await api.api.POST("/api/v1/report-definitions", {
    body: {
      name,
      spec: args.draft.spec,
      card: args.draft.card,
      scope: "self",
      idempotency_key: idempotencyKey("report-author"),
    },
  });
  if (error !== undefined || data === undefined) {
    return { ok: false, message: "This report could not be saved. Nothing was created." };
  }
  return { ok: true, id: data.id, created: true };
}

/** One diff entry as a reviewer reads it: `view` → `group_by/priority`. */
export function diffPathParts(entry: ReportDiffEntry): { section: string; member: string } {
  const slash = entry.path.indexOf("/");
  if (slash === -1) return { section: entry.path, member: "" };
  return {
    section: entry.path.slice(0, slash),
    member: entry.path.slice(slash + 1),
  };
}

/** A value as one compact line. Never JSON.stringify's a whole object into a cell. */
export function diffValue(value: unknown): string {
  if (value === undefined || value === null) return "—";
  if (typeof value === "string") return value;
  if (typeof value === "number" || typeof value === "boolean") return String(value);
  if (Array.isArray(value)) return value.map((v) => diffValue(v)).join(", ");
  if (typeof value === "object") {
    const entries = Object.entries(value as Record<string, unknown>).filter(
      ([, v]) => v !== null && v !== undefined,
    );
    if (entries.length === 0) return "—";
    return entries.map(([k, v]) => `${k}: ${diffValue(v)}`).join(", ");
  }
  return String(value);
}

// ---------------------------------------------------------------------------
// Dashboard acceptance: existing definition + settings routes only
// ---------------------------------------------------------------------------

/** How the accepted cards land on the dashboard grid. */
export type DashboardAcceptMode = "add" | "replace";

export interface DashboardCreatedCard {
  cardIndex: number;
  id: string;
  name: string;
}

/**
 * Per-attempt idempotency state. Keys are generated once for the attempt and
 * kept across retries; created cards are skipped without resending.
 */
export interface DashboardAcceptAttempt {
  keys: Record<number, string>;
  created: Record<number, { id: string; name: string }>;
  /** The card whose save last hit a confirmed 409 name conflict. */
  conflictedCard: number | null;
  /**
   * A card whose save request may have committed without a response. Its
   * original name and key must replay unchanged until a response resolves it.
   */
  pendingUnconfirmed?: { cardIndex: number; name: string } | null;
  /**
   * True while an earlier settings write may have committed without a
   * response. Stays set across retries and preflight failures until a later
   * placement write succeeds.
   */
  placementUnconfirmed?: boolean;
}

export interface DashboardAcceptFailure {
  cardIndex: number;
  name: string;
  message: string;
  /** True only for a server-confirmed 409 name conflict. */
  conflict: boolean;
  /** True when the request may have committed but the response was lost. */
  ambiguous: boolean;
}

export type DashboardAcceptOutcomeKind =
  | "accepted"
  | "saved_unplaced"
  | "failed"
  | "placement_failed"
  | "preflight_failed";

export interface DashboardAcceptResult {
  outcome: DashboardAcceptOutcomeKind;
  attempt: DashboardAcceptAttempt;
  created: DashboardCreatedCard[];
  failed: DashboardAcceptFailure | null;
  notAttempted: Array<{ cardIndex: number; name: string }>;
  placementSaved: boolean;
  /** True when the settings write may have committed before its answer was lost. */
  placementUnconfirmed?: boolean;
  placements: WidgetPlacement[] | null;
  unplacedReason: "unreadable" | "no-vocabulary" | "full" | null;
  message: string;
}

/** Creates a fresh attempt with one stable key per card. */
export function createDashboardAttempt(dashboard: DashboardDraft): DashboardAcceptAttempt {
  const keys: Record<number, string> = {};
  for (const card of dashboard.cards) {
    keys[card.index] = idempotencyKey("dashboard-card");
  }
  return { keys, created: {}, conflictedCard: null, pendingUnconfirmed: null };
}

/**
 * Clears only the failed card's key after a confirmed 409 name conflict, so
 * a rename sends a new key and a new payload. A card that was already created
 * is never reset here.
 */
export function resetDashboardCardKey(
  attempt: DashboardAcceptAttempt,
  cardIndex: number,
): DashboardAcceptAttempt {
  if (attempt.created[cardIndex] !== undefined) return attempt;
  if (attempt.pendingUnconfirmed?.cardIndex === cardIndex) return attempt;
  const keys = { ...attempt.keys };
  delete keys[cardIndex];
  return {
    ...attempt,
    keys,
    conflictedCard: attempt.conflictedCard === cardIndex ? null : attempt.conflictedCard,
  };
}

function bodyReason(error: unknown): string | undefined {
  const record = error as
    | { reason?: unknown; error?: { reason?: unknown } }
    | null
    | undefined;
  const reason = record?.reason ?? record?.error?.reason;
  return typeof reason === "string" ? reason : undefined;
}

function bodyMessage(error: unknown): string | undefined {
  const record = error as
    | { message?: unknown; error?: { message?: unknown } }
    | null
    | undefined;
  const message = record?.message ?? record?.error?.message;
  return typeof message === "string" && message.trim() !== "" ? message : undefined;
}

async function readUserSettings() {
  try {
    return await api.api.GET("/api/v1/settings/user");
  } catch {
    return null;
  }
}

async function readReportDefinitions() {
  try {
    return await api.api.GET("/api/v1/report-definitions");
  } catch {
    return null;
  }
}

function placementsFromSettingsRows(
  rows: unknown,
  vocab: CardVocabulary,
): {
  status: "read" | "unset" | "unavailable";
  placements: WidgetPlacement[];
} {
  if (!Array.isArray(rows)) return { status: "unavailable", placements: [] };
  const stored = rows.find(
    (row) =>
      typeof row === "object" &&
      row !== null &&
      (row as { key?: unknown }).key === WIDGET_ROWS_KEY,
  ) as { value?: unknown } | undefined;
  if (stored === undefined) {
    return { status: "unset", placements: defaultPlacements(vocab) };
  }
  const read = readArrangement(stored.value, vocab);
  if (read.status === "read") return { status: "read", placements: read.placements };
  if (read.status === "unset") {
    return { status: "unset", placements: defaultPlacements(vocab) };
  }
  return { status: "unavailable", placements: [] };
}

/**
 * Saves an accepted dashboard draft through the EXISTING routes:
 *   - preflight: clean verification, valid unique names (<=200 chars), the
 *     16-widget cap, and a fresh read of the arrangement + saved reports;
 *   - sequential `POST /api/v1/report-definitions` per card in arrangement
 *     order with stable per-card idempotency keys;
 *   - one `PUT /api/v1/settings/user` for `dashboards.widgets` after every
 *     card exists (Add re-reads the arrangement and dedupes proposed ids so a
 *     retry or another tab's placement survives; Replace applies the proposed
 *     grid exactly);
 *   - partial failure stops before settings and reports created / failed /
 *     not-attempted cards. Calling again with the returned attempt resumes
 *     without duplicates, replays an unanswered card's original name and key,
 *     and after all cards exist performs only the settings PUT.
 */
export async function acceptDashboardDraft(args: {
  dashboard: DashboardDraft;
  names: Record<number, string>;
  mode: DashboardAcceptMode;
  attempt?: DashboardAcceptAttempt | null;
  vocabulary?: CardVocabulary | null;
  verification?: DraftVerification | null;
  issues?: ReportAuthoringIssue[];
}): Promise<DashboardAcceptResult> {
  const dashboard = args.dashboard;
  const vocab = args.vocabulary ?? null;
  const attempt: DashboardAcceptAttempt = args.attempt
    ? {
        keys: { ...args.attempt.keys },
        created: { ...args.attempt.created },
        conflictedCard: args.attempt.conflictedCard,
        pendingUnconfirmed: args.attempt.pendingUnconfirmed ?? null,
        placementUnconfirmed: args.attempt.placementUnconfirmed ?? false,
      }
    : createDashboardAttempt(dashboard);
  const createdList = (): DashboardCreatedCard[] => {
    const out: DashboardCreatedCard[] = [];
    for (const card of dashboard.cards) {
      const hit = attempt.created[card.index];
      if (hit !== undefined) out.push({ cardIndex: card.index, id: hit.id, name: hit.name });
    }
    return out;
  };
  const result = (
    outcome: DashboardAcceptOutcomeKind,
    message: string,
    extra: Partial<DashboardAcceptResult> = {},
  ): DashboardAcceptResult => ({
    outcome,
    attempt,
    created: createdList(),
    failed: null,
    notAttempted: [],
    placementSaved: false,
    placementUnconfirmed: attempt.placementUnconfirmed === true,
    placements: null,
    unplacedReason: null,
    message,
    ...extra,
  });
  const failPreflight = (message: string): DashboardAcceptResult =>
    result("preflight_failed", message);

  // --- preflight (no writes) ------------------------------------------------
  const preflight: string[] = [];
  if (!verificationIsClean(args.verification)) {
    preflight.push("The dashboard has not passed its data check.");
  }
  if ((args.issues?.length ?? 0) > 0) {
    preflight.push("The draft still has issues to fix.");
  }
  if (dashboard.cards.length === 0) preflight.push("The dashboard has no cards.");

  const cardByIndex = new Map<number, DashboardCardDraft>();
  for (const card of dashboard.cards) {
    if (cardByIndex.has(card.index)) {
      preflight.push(`Card ${card.index + 1} appears twice in the draft.`);
    }
    cardByIndex.set(card.index, card);
  }
  const ordered: Array<{ placement: DashboardPlacement; card: DashboardCardDraft }> = [];
  const seenArrangement = new Set<number>();
  for (const placement of dashboard.arrangement) {
    const card = cardByIndex.get(placement.card_index);
    if (card === undefined) {
      preflight.push(`The arrangement references a missing card (${placement.card_index + 1}).`);
      continue;
    }
    if (seenArrangement.has(placement.card_index)) {
      preflight.push(`Card ${placement.card_index + 1} is placed more than once.`);
      continue;
    }
    seenArrangement.add(placement.card_index);
    ordered.push({ placement, card });
  }
  for (const card of dashboard.cards) {
    if (!seenArrangement.has(card.index)) {
      preflight.push(`Card ${card.index + 1} is not placed in the arrangement.`);
    }
  }

  const names: Record<number, string> = {};
  const seenNames = new Map<string, number>();
  for (const card of dashboard.cards) {
    const pending =
      attempt.pendingUnconfirmed?.cardIndex === card.index
        ? attempt.pendingUnconfirmed.name
        : null;
    const trimmed = (pending ?? args.names[card.index] ?? "").trim();
    names[card.index] = trimmed;
    if (trimmed === "") {
      preflight.push(`Give card ${card.index + 1} a name.`);
    } else if ([...trimmed].length > 200) {
      preflight.push(`Card ${card.index + 1}'s name must be at most 200 characters.`);
    } else {
      const duplicate = seenNames.get(trimmed);
      if (duplicate !== undefined) {
        preflight.push(
          `Cards ${duplicate + 1} and ${card.index + 1} use the same name "${trimmed}". Every card needs a unique name.`,
        );
      } else {
        seenNames.set(trimmed, card.index);
      }
    }
  }
  if (vocab !== null) {
    for (const { placement, card } of ordered) {
      if (!vocab.spans.includes(placement.span) || !vocab.heights.includes(placement.height)) {
        preflight.push(`Card ${card.index + 1} uses a size this dashboard no longer lists.`);
      }
    }
  }
  if (preflight.length > 0) return failPreflight(preflight.join(" "));

  // Read the user's arrangement and saved definitions before writing anything.
  // An unreadable arrangement never blocks saving the reports; it only means
  // they cannot be placed. The two reads fail independently.
  const [settingsResult, definitionsResult] = await Promise.all([
    readUserSettings(),
    readReportDefinitions(),
  ]);
  if (
    definitionsResult === null ||
    definitionsResult.error !== undefined ||
    definitionsResult.data === undefined
  ) {
    return failPreflight(
      "Your saved reports could not be read before saving. Nothing was written.",
    );
  }
  let arrangementStatus: "read" | "unset" | "unavailable" = "unavailable";
  let existing: WidgetPlacement[] = [];
  if (vocab !== null) {
    const rows =
      settingsResult !== null && settingsResult.error === undefined
        ? settingsResult.data
        : undefined;
    const read = placementsFromSettingsRows(rows, vocab);
    arrangementStatus = read.status;
    existing = read.placements;
  }
  if (args.mode === "add" && arrangementStatus !== "unavailable") {
    const existingIds = new Set(existing.map((placement) => placement.id));
    const added = ordered.filter(({ card }) => {
      const saved = attempt.created[card.index];
      return saved === undefined || !existingIds.has(definitionWidgetId(saved.id));
    }).length;
    if (existing.length + added > MAX_DASHBOARD_PLACEMENTS) {
      return failPreflight(
        `Your dashboard already has ${existing.length} cards and this draft adds ${added}; the limit is ${MAX_DASHBOARD_PLACEMENTS}. Remove cards or choose Replace my dashboard. Nothing was saved.`,
      );
    }
  }

  // --- create each definition sequentially, in arrangement order ------------
  let failed: DashboardAcceptFailure | null = null;
  let stoppedAt = -1;
  for (let position = 0; position < ordered.length; position += 1) {
    const item = ordered[position];
    if (item === undefined) continue;
    const card = item.card;
    const name = names[card.index] ?? "";
    if (attempt.created[card.index] !== undefined) continue;
    let key = attempt.keys[card.index];
    if (key === undefined || key === "") {
      key = idempotencyKey("dashboard-card");
      attempt.keys[card.index] = key;
    }
    let postResult: {
      data?: { id: string };
      error?: unknown;
      response?: { status?: number };
    } | null = null;
    try {
      postResult = (await api.api.POST("/api/v1/report-definitions", {
        body: {
          name,
          spec: card.spec,
          card: card.card,
          scope: "self",
          idempotency_key: key,
        },
      })) as {
        data?: { id: string };
        error?: unknown;
        response?: { status?: number };
      };
    } catch {
      attempt.pendingUnconfirmed = { cardIndex: card.index, name };
      stoppedAt = position;
      failed = {
        cardIndex: card.index,
        name,
        conflict: false,
        ambiguous: true,
        message:
          "The network dropped before the server answered. Retry sends the same request, so a card that was already saved will not be duplicated.",
      };
      break;
    }
    if (postResult === null || postResult.error !== undefined || postResult.data === undefined) {
      const status = postResult.response?.status;
      const reason = bodyReason(postResult.error);
      const conflict = status === 409 && reason !== "idempotency_key_reused";
      // A timeout or server error may have committed before the response was
      // lost; keep the key/payload for the retry and lock the name.
      const ambiguous = status === undefined || status === 408 || status >= 500;
      const detail = bodyMessage(postResult.error);
      if (conflict) attempt.conflictedCard = card.index;
      if (ambiguous) {
        attempt.pendingUnconfirmed = { cardIndex: card.index, name };
      } else if (attempt.pendingUnconfirmed?.cardIndex === card.index) {
        attempt.pendingUnconfirmed = null;
      }
      stoppedAt = position;
      failed = {
        cardIndex: card.index,
        name,
        conflict,
        ambiguous,
        message: conflict
          ? `A saved report already uses the name "${name}". Rename this card, then retry; nothing was created for it.`
          : `The card could not be saved${detail === undefined ? "" : `: ${detail}`}.`,
      };
      break;
    }
    attempt.created[card.index] = { id: postResult.data.id, name };
    if (attempt.conflictedCard === card.index) attempt.conflictedCard = null;
    if (attempt.pendingUnconfirmed?.cardIndex === card.index) {
      attempt.pendingUnconfirmed = null;
    }
  }

  if (failed !== null) {
    const created = createdList();
    const notAttempted = ordered
      .slice(stoppedAt + 1)
      .map(({ card }) => ({ cardIndex: card.index, name: names[card.index] ?? "" }));
    return result(
      "failed",
      `Saved ${created.length} of ${ordered.length} reports before "${failed.name}" failed: ${failed.message}`
        + (notAttempted.length > 0
          ? ` Not attempted: ${notAttempted.map((entry) => entry.name || `Card ${entry.cardIndex + 1}`).join(", ")}.`
          : ""),
      { failed, notAttempted },
    );
  }

  const created = createdList();
  if (arrangementStatus === "unavailable" || vocab === null) {
    const reason = vocab === null ? "no-vocabulary" : "unreadable";
    return result(
      "saved_unplaced",
      `All ${created.length} reports were saved, but your dashboard arrangement could not be read, so they were not placed. Add them from the dashboard when it loads.`,
      { unplacedReason: reason },
    );
  }

  const proposed: WidgetPlacement[] = [];
  for (const { placement, card } of ordered) {
    const saved = attempt.created[card.index];
    if (saved === undefined) continue;
    proposed.push({
      id: definitionWidgetId(saved.id),
      size: { span: placement.span, height: placement.height },
    });
  }
  let placementBase = args.mode === "replace" ? [] : existing;
  if (args.mode === "add") {
    // Read the arrangement again after the creates so another tab's change is
    // kept and a retry after a lost settings response sees its own placements.
    const freshSettings = await readUserSettings();
    const rows =
      freshSettings !== null && freshSettings.error === undefined
        ? freshSettings.data
        : undefined;
    const fresh = placementsFromSettingsRows(rows, vocab);
    if (fresh.status === "unavailable") {
      return result(
        "saved_unplaced",
        `All ${created.length} reports were saved, but your dashboard arrangement could not be read, so they were not placed. Add them from the dashboard when it loads.`,
        { unplacedReason: "unreadable" },
      );
    }
    placementBase = fresh.placements;
  }
  const next =
    args.mode === "replace"
      ? proposed
      : [
          ...placementBase,
          ...proposed.filter(
            (placement) =>
              !placementBase.some((existing) => existing.id === placement.id),
          ),
        ];
  if (next.length > MAX_DASHBOARD_PLACEMENTS) {
    return result(
      "saved_unplaced",
      `All ${created.length} reports were saved, but adding them would pass the ${MAX_DASHBOARD_PLACEMENTS}-card dashboard limit, so they were not placed. Remove some cards, then add these from the dashboard.`,
      { unplacedReason: "full" },
    );
  }
  let placementError: string | null = null;
  let placementUnconfirmed = attempt.placementUnconfirmed === true;
  try {
    const putResult = await api.api.PUT("/api/v1/settings/user", {
      body: { key: WIDGET_ROWS_KEY, value: encodeWidgets(next) },
    });
    if (putResult.error !== undefined || putResult.response?.ok === false) {
      const status = putResult.response?.status;
      placementUnconfirmed =
        placementUnconfirmed ||
        status === undefined ||
        status === 408 ||
        status >= 500;
      placementError =
        bodyMessage(putResult.error) ??
        friendlyMutationText(putResult.error, "the server refused the change");
    }
  } catch (error) {
    placementUnconfirmed = true;
    placementError = friendlyMutationText(error, "the network dropped");
  }
  attempt.placementUnconfirmed = placementUnconfirmed;
  if (placementError !== null) {
    return result(
      "placement_failed",
      placementUnconfirmed
        ? `All ${created.length} reports were saved, but the dashboard update did not return an answer, so it may already have applied. Retry placement re-reads your dashboard and does not create the reports again.`
        : `All ${created.length} reports were saved, but the dashboard did not update — ${placementError}. Retry placement does not create the reports again.`,
      { placementUnconfirmed },
    );
  }
  attempt.placementUnconfirmed = false;
  return result(
    "accepted",
    `Saved ${created.length} report${created.length === 1 ? "" : "s"} and updated your dashboard.`,
    { placementSaved: true, placements: next, placementUnconfirmed: false },
  );
}
