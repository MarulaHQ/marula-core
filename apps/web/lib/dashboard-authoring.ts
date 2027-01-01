// Browser orchestration for accepting a multi-card dashboard draft through
// the EXISTING routes: POST/DELETE report-definitions, then one PUT of the
// per-user `dashboards.widgets` setting. No batch save endpoint, no draft
// storage. A known create failure rolls back created definitions; once all
// definitions exist, a placement failure keeps them and can be retried without
// creating duplicates.

import type { components } from "@marula-core/sdk";
import { api } from "./api";
import {
  WIDGET_ROWS_KEY,
  addPlacement,
  defaultPlacements,
  definitionWidgetId,
  encodeWidgets,
  isCardSize,
  readArrangement,
  type CardVocabulary,
  type WidgetPlacement,
} from "./dashboards";
import { envelopeOf, friendlyMutationText } from "./error-copy";
import type {
  AuthorReportResponse,
  CardSpec,
  DashboardCardDraft,
  DashboardDraft,
  DraftFinding,
  DraftVerification,
  ReportAuthoringIssue,
  ReportSpec,
} from "./report-authoring";

export type DashboardAcceptMode = "add" | "replace";

export type CreatedDashboardCard = {
  id: string;
  name: string;
  card_index: number;
  spec: ReportSpec;
  card: CardSpec;
};

export type DashboardAcceptFailureStage = "preflight" | "create" | "unknown" | "placement";

export type DashboardAcceptSuccess = {
  ok: true;
  cards: CreatedDashboardCard[];
  placements: WidgetPlacement[];
  keys: string[];
};

export type DashboardAcceptFailure = {
  ok: false;
  stage: DashboardAcceptFailureStage;
  message: string;
  cards: CreatedDashboardCard[];
  remaining: { id: string; name: string }[];
  keys: string[];
};

export type DashboardAcceptOutcome = DashboardAcceptSuccess | DashboardAcceptFailure;

type DefinitionList = components["schemas"]["ReportDefinitionList"];
type DefinitionRow = DefinitionList["definitions"][number];

let keyCounter = 0;
function makeKey(prefix: string): string {
  if (typeof crypto !== "undefined" && crypto.randomUUID) return crypto.randomUUID();
  keyCounter += 1;
  return `${prefix}-${Date.now()}-${keyCounter}`;
}

function normalizeNames(draft: DashboardDraft, names: string[]): string[] | null {
  if (names.length !== draft.cards.length) return null;
  const trimmed = names.map((name) => name.trim());
  if (trimmed.some((name) => name === "" || name.length > 200)) return null;
  if (new Set(trimmed).size !== trimmed.length) return null;
  return trimmed;
}

function validArrangement(draft: DashboardDraft): boolean {
  if (draft.arrangement.length !== draft.cards.length) return false;
  const expected = new Set(draft.cards.map((card) => card.card_index));
  const seen = new Set<number>();
  for (const placement of draft.arrangement) {
    if (!expected.has(placement.card_index) || seen.has(placement.card_index)) return false;
    seen.add(placement.card_index);
  }
  return seen.size === expected.size;
}

function expectedPlacements(
  draft: DashboardDraft,
  cards: CreatedDashboardCard[],
  vocabulary: CardVocabulary,
): WidgetPlacement[] | null {
  const byIndex = new Map(cards.map((card) => [card.card_index, card]));
  const placements: WidgetPlacement[] = [];
  for (const placement of draft.arrangement) {
    const card = byIndex.get(placement.card_index);
    if (card === undefined) return null;
    const size = { span: placement.span, height: placement.height };
    if (!isCardSize(vocabulary, size)) return null;
    placements.push({ id: definitionWidgetId(card.id), size });
  }
  return placements;
}

async function readDefinitions(): Promise<DefinitionRow[] | null> {
  try {
    const { data, error } = await api.api.GET("/api/v1/report-definitions");
    if (error !== undefined || data === undefined) return null;
    return data.definitions as DefinitionRow[];
  } catch {
    return null;
  }
}

async function fetchUserSettings() {
  try {
    return await api.api.GET("/api/v1/settings/user");
  } catch {
    return null;
  }
}

async function postDefinition(body: {
  name: string;
  spec: ReportSpec;
  card: CardSpec;
  scope: "self";
  idempotency_key: string;
}) {
  try {
    return await api.api.POST("/api/v1/report-definitions", { body });
  } catch {
    return null;
  }
}

async function readCurrentPlacements(
  vocabulary: CardVocabulary,
): Promise<{ ok: true; placements: WidgetPlacement[] } | { ok: false; message: string }> {
  const result = await fetchUserSettings();
  if (result === null || result.error !== undefined || result.data === undefined) {
    return { ok: false, message: "Your dashboard arrangement could not be read. Nothing was saved." };
  }
  const stored = (result.data ?? []).find((row) => row.key === WIDGET_ROWS_KEY);
  if (stored === undefined) {
    return { ok: true, placements: defaultPlacements(vocabulary) };
  }
  const read = readArrangement(stored.value, vocabulary);
  if (read.status === "read") return { ok: true, placements: read.placements };
  if (read.status === "unset") return { ok: true, placements: defaultPlacements(vocabulary) };
  return {
    ok: false,
    message:
      "Your saved dashboard arrangement could not be read, so it was not overwritten. Nothing was saved.",
  };
}

function samePlacement(a: WidgetPlacement, b: WidgetPlacement): boolean {
  return (
    a.id === b.id && a.size.span === b.size.span && a.size.height === b.size.height
  );
}

function alreadyPlaced(
  current: WidgetPlacement[],
  expected: WidgetPlacement[],
  mode: DashboardAcceptMode,
): boolean {
  if (expected.length === 0) return true;
  if (mode === "replace") {
    return (
      current.length === expected.length &&
      expected.every((placement, index) => {
        const at = current[index];
        return at !== undefined && samePlacement(at, placement);
      })
    );
  }
  return expected.every((placement) =>
    current.some((existing) => samePlacement(existing, placement)),
  );
}

function nextPlacements(
  current: WidgetPlacement[],
  expected: WidgetPlacement[],
  mode: DashboardAcceptMode,
  vocabulary: CardVocabulary,
): WidgetPlacement[] | null {
  if (mode === "replace") return expected;
  let next = [...current];
  for (const placement of expected) {
    const existingIndex = next.findIndex((existing) => existing.id === placement.id);
    if (existingIndex >= 0) {
      const existing = next[existingIndex];
      if (existing !== undefined && !samePlacement(existing, placement)) {
        // The report is already on the grid at another size: apply the
        // accepted size explicitly instead of trying to add it as missing.
        next = next.map((item, index) =>
          index === existingIndex ? { ...item, size: placement.size } : item,
        );
      }
      continue;
    }
    const added = addPlacement(next, placement.id, placement.size, vocabulary);
    if (added === null) return null;
    next = added;
  }
  return next;
}

async function writePlacements(next: WidgetPlacement[]): Promise<string | null> {
  try {
    const res = await api.api.PUT("/api/v1/settings/user", {
      body: { key: WIDGET_ROWS_KEY, value: encodeWidgets(next) },
    });
    if (res.error !== undefined) {
      return friendlyMutationText(res.error, "the server refused the dashboard change");
    }
    return null;
  } catch {
    return "the network dropped before the dashboard answered";
  }
}

/**
 * Accept a validated dashboard draft. All names and settings are checked
 * before the first write. Definitions are created sequentially; a known
 * failure rolls the created ones back. The arrangement is written once after
 * every definition exists, and a placement failure can be retried through
 * `retryDashboardPlacement` with the same definition ids.
 */
export async function acceptDashboardDraft(args: {
  draft: DashboardDraft;
  names: string[];
  mode: DashboardAcceptMode;
  vocabulary: CardVocabulary;
  /** True only when the server answer's data check actually ran clean. */
  verifiedClean: boolean;
  idempotencyKeys?: string[];
  onProgress?: (message: string) => void;
}): Promise<DashboardAcceptOutcome> {
  const { draft, mode, vocabulary } = args;
  const keys =
    args.idempotencyKeys !== undefined && args.idempotencyKeys.length === draft.cards.length
      ? args.idempotencyKeys
      : draft.cards.map((_, index) => makeKey(`dashboard-${index}`));
  const failure = (
    stage: DashboardAcceptFailureStage,
    detail: string,
    cards: CreatedDashboardCard[] = [],
    remaining: { id: string; name: string }[] = [],
    resultKeys: string[] = keys,
  ): DashboardAcceptOutcome => ({
    ok: false,
    stage,
    message: detail,
    cards,
    remaining,
    keys: resultKeys,
  });

  if (!args.verifiedClean) {
    return failure(
      "preflight",
      "The server did not confirm a clean data check for this dashboard. Generate it again before saving.",
    );
  }
  if (!draft.valid || !draft.cards.every((card) => card.valid) || !validArrangement(draft)) {
    return failure("preflight", "This draft is not valid enough to save. Generate it again or fix the cards first.");
  }
  const names = normalizeNames(draft, args.names);
  if (names === null) {
    return failure("preflight", "Give every card a different name before saving.");
  }

  const definitions = await readDefinitions();
  if (definitions === null) {
    return failure("preflight", "Saved reports could not be checked for name conflicts. Nothing was saved.");
  }
  const existingNames = new Set(definitions.map((row) => row.name));
  const conflicting = names
    .map((name, index) => ({ name, index }))
    .filter(({ name }) => existingNames.has(name));
  const resolved = new Map<number, CreatedDashboardCard>();
  if (conflicting.length > 0) {
    if (args.idempotencyKeys === undefined) {
      return failure(
        "preflight",
        `A saved report is already named “${conflicting[0]?.name}”. Rename that card first.`,
      );
    }
    // A retry with preserved keys may be looking at a report created by its
    // own lost create response. Replay the original request first so the
    // server's idempotency gate resolves it before calling it a conflict.
    for (const { name, index } of conflicting) {
      const card = draft.cards[index];
      if (card === undefined) continue;
      let res = null;
      for (let attempt = 0; attempt < 2; attempt += 1) {
        res = await postDefinition({
          name,
          spec: card.spec,
          card: card.card,
          scope: "self",
          idempotency_key: keys[index] ?? makeKey(`dashboard-${index}`),
        });
        if (res !== null) break;
      }
      if (res === null) {
        return failure(
          "unknown",
          `Could not confirm whether card ${index + 1} (${name}) was created. The dashboard was not changed; check Reports before trying again.`,
          [...resolved.values()],
          [],
          keys,
        );
      }
      if (res.error !== undefined || res.data === undefined) {
        return failure(
          "preflight",
          `A saved report is already named “${name}”. Rename that card first.`,
          [...resolved.values()],
          [],
          keys,
        );
      }
      resolved.set(index, {
        id: res.data.id,
        name,
        card_index: card.card_index,
        spec: card.spec,
        card: card.card,
      });
    }
  }
  const before = await readCurrentPlacements(vocabulary);
  if (!before.ok) return failure("preflight", before.message);

  const createdByIndex = new Map<number, CreatedDashboardCard>();
  for (const card of resolved.values()) createdByIndex.set(card.card_index, card);
  const createdList = (): CreatedDashboardCard[] =>
    [...createdByIndex.values()].sort((a, b) => a.card_index - b.card_index);
  const rollback = async (): Promise<{ id: string; name: string }[]> => {
    const remaining: { id: string; name: string }[] = [];
    for (const card of createdList().reverse()) {
      try {
        const res = await api.api.DELETE("/api/v1/report-definitions/{id}", {
          params: { path: { id: card.id } },
        });
        if (res.error !== undefined) remaining.push({ id: card.id, name: card.name });
      } catch {
        remaining.push({ id: card.id, name: card.name });
      }
    }
    return remaining.reverse();
  };

  for (let index = 0; index < draft.cards.length; index += 1) {
    const card = draft.cards[index];
    const name = names[index];
    if (card === undefined || name === undefined) continue;
    if (resolved.has(index)) continue;
    args.onProgress?.(
      `Saving report ${index + 1} of ${draft.cards.length}: ${name}`,
    );
    let res = null;
    for (let attempt = 0; attempt < 2; attempt += 1) {
      res = await postDefinition({
        name,
        spec: card.spec,
        card: card.card,
        scope: "self",
        idempotency_key: keys[index] ?? makeKey(`dashboard-${index}`),
      });
      if (res !== null) break;
    }
    const createdNow = createdList();
    if (res === null) {
      const remaining = await rollback();
      const suffix =
        remaining.length > 0
          ? ` These reports remain in Reports: ${remaining.map((row) => row.name).join(", ")}.`
          : "";
      // Earlier rolled-back cards must use fresh keys on another accept: their
      // old keys replay deleted definitions. Keep only the uncertain card's
      // key so a committed create replays instead of duplicating.
      const retryKeys = keys.map((key, cardIndex) =>
        cardIndex === index ? key : makeKey(`dashboard-${cardIndex}-retry`),
      );
      return failure(
        "unknown",
        `Could not confirm whether card ${index + 1} (${name}) was created. The dashboard was not changed; check Reports before trying again.${suffix}`,
        remaining.map((row) => {
          const found = createdNow.find((saved) => saved.id === row.id);
          return found ?? { id: row.id, name: row.name, card_index: -1, spec: card.spec, card: card.card };
        }),
        remaining,
        retryKeys,
      );
    }
    if (res.error !== undefined || res.data === undefined) {
      const reason = friendlyMutationText(
        res.error ?? "the server refused the report",
        "the report could not be created",
      );
      const remaining = await rollback();
      const suffix =
        remaining.length > 0
          ? ` These reports could not be removed: ${remaining.map((row) => `${row.name} (${row.id})`).join(", ")}. The dashboard was not changed.`
          : " The dashboard was not changed.";
      // The refused card was not created; rolled-back cards were deleted. A
      // later accept starts with fresh keys so no deleted definition replays.
      const retryKeys = keys.map((_, cardIndex) => makeKey(`dashboard-${cardIndex}-retry`));
      return failure(
        "create",
        `Card ${index + 1} (${name}) could not be saved: ${reason}.${suffix}`,
        remaining.map((row) => {
          const found = createdNow.find((saved) => saved.id === row.id);
          return found ?? { id: row.id, name: row.name, card_index: -1, spec: card.spec, card: card.card };
        }),
        remaining,
        retryKeys,
      );
    }
    createdByIndex.set(card.card_index, {
      id: res.data.id,
      name,
      card_index: card.card_index,
      spec: card.spec,
      card: card.card,
    });
  }

  const created = createdList();
  args.onProgress?.(
    `Placing ${created.length} report${created.length === 1 ? "" : "s"} on your dashboard`,
  );
  const after = await readCurrentPlacements(vocabulary);
  if (!after.ok) {
    return failure(
      "placement",
      `${created.length} report${created.length === 1 ? "" : "s"} saved. Your dashboard could not be read right now, so it was not changed. You can retry placing them from this panel.`,
      created,
    );
  }
  const expected = expectedPlacements(draft, created, vocabulary);
  if (expected === null) {
    return failure(
      "placement",
      `${created.length} report${created.length === 1 ? "" : "s"} saved. Their sizes could not be placed on the current dashboard grid. You can still add them from Add widget.`,
      created,
    );
  }
  const next = nextPlacements(after.placements, expected, mode, vocabulary);
  if (next === null) {
    return failure(
      "placement",
      `${created.length} report${created.length === 1 ? "" : "s"} saved. Their sizes did not fit the dashboard grid, so the dashboard was not changed.`,
      created,
    );
  }
  const writeError = await writePlacements(next);
  if (writeError !== null) {
    return failure(
      "placement",
      `${created.length} report${created.length === 1 ? "" : "s"} saved, but the dashboard was not changed — ${writeError}. Retry placing them without creating duplicates.`,
      created,
    );
  }
  return { ok: true, cards: created, placements: next, keys };
}

/**
 * Retry only the dashboard setting write for definitions already created.
 * Re-reads the arrangement first and succeeds without a write when the target
 * placement is already present, so a retry after a lost success response is
 * safe too.
 */
export async function retryDashboardPlacement(args: {
  draft: DashboardDraft;
  cards: CreatedDashboardCard[];
  mode: DashboardAcceptMode;
  vocabulary: CardVocabulary;
  keys?: string[];
  onProgress?: (message: string) => void;
}): Promise<DashboardAcceptOutcome> {
  const keys = args.keys ?? [];
  const failure = (detail: string): DashboardAcceptOutcome => ({
    ok: false,
    stage: "placement",
    message: detail,
    cards: args.cards,
    remaining: [],
    keys,
  });
  const expected = expectedPlacements(args.draft, args.cards, args.vocabulary);
  if (expected === null) {
    return failure("The saved reports could not be mapped onto the current dashboard grid.");
  }
  args.onProgress?.("Retrying the dashboard placement with the saved reports");
  const current = await readCurrentPlacements(args.vocabulary);
  if (!current.ok) return failure(current.message);
  if (alreadyPlaced(current.placements, expected, args.mode)) {
    return { ok: true, cards: args.cards, placements: current.placements, keys };
  }
  const next = nextPlacements(current.placements, expected, args.mode, args.vocabulary);
  if (next === null) return failure("The saved reports did not fit the dashboard grid.");
  const writeError = await writePlacements(next);
  if (writeError !== null) {
    return failure(
      `Your dashboard did not save — ${writeError}. The reports already exist, so retry placing them without creating duplicates.`,
    );
  }
  return { ok: true, cards: args.cards, placements: next, keys };
}

/** The card shape both surfaces derive from a spec's viz and dimensions. */
export function cardShapeOf(spec: ReportSpec): string {
  if (spec.viz === "table") return "table";
  if (spec.viz === "stat") return "stat";
  return (spec.group_by?.length ?? 0) === 0 ? "table" : "chart";
}

function editedCardReads(spec: ReportSpec, card: CardSpec): string {
  const shape = cardShapeOf(spec);
  const measures = spec.measures
    .map((measure) =>
      measure.agg === "count" && (measure.column ?? "") === ""
        ? "count of rows"
        : `${measure.agg} of ${measure.column ?? "rows"}`,
    )
    .join(", ");
  const grouped =
    spec.group_by === undefined || spec.group_by.length === 0
      ? ""
      : ` grouped by ${spec.group_by.map((column) => column.replace(/_/g, " ")).join(" and ")}`;
  return `A ${shape} over ${spec.view.replace(/_/g, " ")}${grouped}, showing ${measures}. It spans the last ${card.window_days} days.`;
}

export type DashboardCardCheck =
  | { ok: true; findings: []; issues: [] }
  | {
      ok: false;
      message: string;
      findings: DraftFinding[];
      issues: ReportAuthoringIssue[];
    };

/**
 * Re-verifies one edited dashboard card through the same inline run and card
 * contract the authoring verifier uses. Nothing is saved: the server runs the
 * edited spec + card, and a card the contract cannot draw comes back typed
 * (`card_contract` with its failure slug).
 */
export async function verifyDashboardCardEdit(args: {
  spec: ReportSpec;
  card: CardSpec;
}): Promise<DashboardCardCheck> {
  const now = new Date();
  const to = now.toISOString().slice(0, 10);
  const days = Math.max(1, Math.trunc(args.card.window_days || 1));
  const start = new Date(
    Date.UTC(now.getUTCFullYear(), now.getUTCMonth(), now.getUTCDate() - (days - 1)),
  );
  const from = start.toISOString().slice(0, 10);
  try {
    const { data, error } = await api.api.POST("/api/v1/reports/run-spec", {
      body: { spec: args.spec, card: args.card, from, to, limit: 200 },
    });
    if (error === undefined && data !== undefined) {
      return { ok: true, findings: [], issues: [] };
    }
    const envelope = envelopeOf(error);
    const details = (envelope.details ?? {}) as Record<string, unknown>;
    const reason = envelope.reason ?? "validation_failed";
    const kind =
      reason === "card_contract"
        ? typeof details.failure === "string"
          ? details.failure
          : "card_contract"
        : reason === "validation_failed"
          ? "invalid_spec"
          : reason;
    const message =
      envelope.message !== undefined &&
      !envelope.message.trim().startsWith("{") &&
      !envelope.message.includes("\n")
        ? envelope.message
        : friendlyMutationText(
            error,
            "The edited card did not pass the server check.",
          );
    return {
      ok: false,
      message,
      findings: [{ kind, message }],
      issues: [{ code: kind, path: "spec", message }],
    };
  } catch (error) {
    const message = friendlyMutationText(
      error,
      "The edited card could not be checked. Try again.",
    );
    return {
      ok: false,
      message,
      findings: [{ kind: "check_failed", message }],
      issues: [{ code: "check_failed", path: "spec", message }],
    };
  }
}

/**
 * Applies one re-verified card back into the dashboard answer. The card keeps
 * its stored size/window/refresh and takes the edited spec; its strength is
 * the re-run check, never the pre-edit `valid` flag.
 */
export function applyDashboardCardEdit(args: {
  answer: AuthorReportResponse;
  cardIndex: number;
  spec: ReportSpec;
  check: DashboardCardCheck;
}): AuthorReportResponse {
  const draft = args.answer.dashboard;
  if (draft === undefined) return args.answer;
  const existing = draft.cards.find((card) => card.card_index === args.cardIndex);
  if (existing === undefined) return args.answer;
  const findings: DraftFinding[] = args.check.findings.map((finding) => ({
    ...finding,
    card_index: args.cardIndex,
  }));
  const otherFindings = (args.answer.verification?.findings ?? []).filter(
    (finding) => finding.card_index !== args.cardIndex,
  );
  const combined = [...otherFindings, ...findings];
  const updatedCard: DashboardCardDraft = {
    ...existing,
    spec: args.spec,
    shape: cardShapeOf(args.spec),
    reads: editedCardReads(args.spec, existing.card),
    valid: args.check.ok,
    issues: args.check.ok
      ? []
      : args.check.issues.map((issue) => ({
          ...issue,
          card_index: args.cardIndex,
        })),
    diff: [],
  };
  const cards = draft.cards.map((card) =>
    card.card_index === args.cardIndex ? updatedCard : card,
  );
  const updatedDraft: DashboardDraft = {
    ...draft,
    cards,
    valid: cards.every((card) => card.valid),
  };
  const remainingIssues = args.answer.issues.filter(
    (issue) => issue.card_index !== args.cardIndex,
  );
  const issues = args.check.ok
    ? remainingIssues
    : [...remainingIssues, ...updatedCard.issues];
  const previous = args.answer.verification;
  const verification: DraftVerification = {
    ran: true,
    checked:
      previous !== undefined && previous.checked.length > 0
        ? previous.checked
        : [
            "the spec and card pass the same boundary",
            "the card can be drawn from real rows",
          ],
    attempts: [{ round: 0, findings: combined }],
    repaired: previous?.repaired ?? [],
    findings: combined,
  };
  return {
    ...args.answer,
    valid: updatedDraft.valid && combined.length === 0,
    dashboard: updatedDraft,
    issues,
    verification,
  };
}
