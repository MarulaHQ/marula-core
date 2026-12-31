// /billing/credit-notes — credit-note ledger (Wave 11 lane 10 close-out of
// the p11-backend-gaps credit-note REST, migration 0058).
//
// Purpose: issue / apply / refund / void credit notes against invoices,
// with the honest lifecycle: only `issued` and `void` are stored states —
// applied / partially applied / fully applied are DERIVED from the
// counters (applied_minor, refunded_minor, remaining). The detail drawer
// shows the application ledger (GET /{id}). Actions are owner/admin
// commercial actions (`financial:read` gate); mutations ride the
// instant-first envelope and reconcile from the typed responses.
// Rejections (insufficient remaining, not payable, has allocations,
// version conflicts) render inline with their typed reason.
// Non-purpose: no external payment-provider refund — the `none` provider
// keeps every receipt a ledger entry.
"use client";

import { rejectionText } from "../../../lib/error-copy";
import { ErrorNote } from "../../../components/knowledge/ledger";
import {
  Badge,
  Button,
  Card,
  Checkbox,
  ColumnChooser,
  DataToolbar,
  DensitySwitch,
  Dialog,
  DialogActions,
  DialogContent,
  EmptyState,
  ExportControl,
  FilterChips,
  FilterTrigger,
  Input,
  Kbd,
  Label,
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
  Spinner,
  Table,
  Td,
  Th,
  Tr,
  ViewSwitch,
  applyDensity,
  type FilterClause,
} from "@marula-core/ui";
import { LocalTime } from "../../../components/local-time";
import type { components } from "@marula-core/sdk";
import Link from "next/link";
import { useSearchParams } from "next/navigation";
import { Suspense, useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from "react";

import { api, useRequireAuth } from "../../../lib/api";
import { runEnvelopeMutation, isUnsupportedEndpoint } from "../../../lib/envelope-write";
import {
  currencyStep,
  minorToMajorString,
  money,
  parseMajorToMinor,
} from "../../../lib/format";
import { perCurrencySum } from "../../../lib/money-summary";
import { downloadRowsCsv } from "../../../lib/csv-download";
import {
  creditLinesMatchTotal,
  creditLinesTotal,
  isUuid,
} from "../../../lib/credit-lines";
import { useDataSurfacePrefs } from "../../../lib/data-surface-prefs";
import {
  MoneyCard,
  MoneyHeader,
  MoneyPillTag,
  MoneyStatPill,
} from "../../../components/money";
import { getClients } from "../../../lib/directory-cache";
import { MassField } from "../../../components/stock/mass-field";
import { parseWeightToNg } from "../../../lib/mass";
import { useOrgWeightUnit } from "../../../lib/use-org-weight-unit";

type CreditNote = components["schemas"]["CreditNote"];
type CreditNoteDetail = components["schemas"]["CreditNoteDetail"];
type Client = components["schemas"]["Client"];
type Invoice = components["schemas"]["Invoice"];

const VIEW_FINANCIALS = "financial:read";

/** What a corrected line names; the stored vocabulary. */
const LINE_SOURCES = [
  { value: "ticket_cost_line", label: "Ticket cost line" },
  { value: "ticket_expense", label: "Ticket expense" },
  { value: "rental_charge", label: "Rental charge" },
  { value: "contract_line", label: "Contract line" },
] as const;

/** What came back, when the correction returns goods. `none` = a service credit. */
const LINE_DISPOSITIONS = [
  { value: "none", label: "Nothing came back (service)" },
  { value: "sale_stock", label: "Back to sale stock" },
  { value: "pool", label: "Back to the rental pool" },
  { value: "refurbishment", label: "For refurbishment" },
  { value: "parts", label: "Used for parts" },
  { value: "ewaste", label: "To e-waste" },
] as const;

type CreditLineDraft = import("../../../lib/credit-lines").CreditLineDraft;

/** Lifecycle is derived, never stored (only issued | void exist). */
function lifecycleOf(note: CreditNote): { label: string; tone: "success" | "warning" | "danger" | "neutral" } {
  if (note.status === "void") return { label: "void", tone: "danger" };
  const remaining = note.total_minor - note.applied_minor - note.refunded_minor;
  if (remaining <= 0) return { label: "fully used", tone: "neutral" };
  if (note.applied_minor > 0 || note.refunded_minor > 0) return { label: "partially used", tone: "warning" };
  return { label: "open credit", tone: "success" };
}

interface CreditColumnDef {
  key: string;
  label: string;
  required?: boolean;
}

/** The credit ledger's columns, in the pack's order (pack §9: a credit note is
 *  "a ledger, and a detail that links back to the invoice it credits"). */
const CREDIT_COLUMNS: readonly CreditColumnDef[] = [
  { key: "number", label: "Number", required: true },
  { key: "client", label: "Client" },
  { key: "lifecycle", label: "Lifecycle" },
  { key: "invoice", label: "Against invoice" },
  { key: "total", label: "Total" },
  { key: "usage", label: "Usage" },
  { key: "remaining", label: "Remaining" },
];

const CREDIT_FILTER_FIELDS = [
  { key: "number", label: "Number" },
  { key: "client", label: "Client" },
  { key: "invoice", label: "Against invoice" },
];

export default function CreditNotesPage() {
  return (
    <Suspense fallback={null}>
      <CreditNotesInner />
    </Suspense>
  );
}

function CreditNotesInner() {
  const auth = useRequireAuth();
  const params = useSearchParams();
  const prefillClient = params.get("client") ?? "";
  const prefillInvoice = params.get("invoice") ?? "";
  const canSee = (auth.me?.permissions ?? []).includes(VIEW_FINANCIALS) ?? false;
  const { unit: weightUnit, status: weightStatus } = useOrgWeightUnit(auth.status === "authed");

  const [notes, setNotes] = useState<CreditNote[] | null>(null);
  const [clients, setClients] = useState<Client[]>([]);
  const [invoices, setInvoices] = useState<Invoice[]>([]);
  const [stockLocations, setStockLocations] = useState<
    components["schemas"]["StockLocationView"][]
  >([]);
  const [stockLocationsError, setStockLocationsError] = useState<string | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);

  const [clientFilter, setClientFilter] = useState<string>("all");
  const [lifecycle, setLifecycle] = useState<"all" | "open" | "used" | "void">("all");
  const [clauses, setClauses] = useState<FilterClause[]>([]);
  // One builder, two controls: the chips' `+ Add filter` and the Filter
  // trigger open it, so the page owns the open state.
  const [filterOpen, setFilterOpen] = useState(false);
  const prefs = useDataSurfacePrefs();
  const savedColumns = useMemo(() => prefs.view("credit-notes").columns, [prefs]);
  const [columns, setColumns] = useState(() =>
    CREDIT_COLUMNS.map((c) => {
      const stored = savedColumns.find((x) => x.key === c.key);
      return {
        key: c.key,
        label: c.label,
        visible: stored?.visible ?? true,
        required: c.required,
      };
    }),
  );
  useEffect(() => {
    if (!prefs.ready) return;
    setColumns(
      CREDIT_COLUMNS.map((c) => {
        const stored = savedColumns.find((x) => x.key === c.key);
        return {
          key: c.key,
          label: c.label,
          visible: stored?.visible ?? true,
          required: c.required,
        };
      }),
    );
  }, [prefs.ready, savedColumns]);
  const shownColumns = columns.filter((c) => c.visible);

  // Issue dialog
  const [issueOpen, setIssueOpen] = useState(false);
  const [issueClientId, setIssueClientId] = useState("");
  const [issueInvoiceId, setIssueInvoiceId] = useState<string>("none");
  const [issueTotal, setIssueTotal] = useState("");
  const [issueCurrency, setIssueCurrency] = useState("USD");
  const [issueFxRate, setIssueFxRate] = useState("");
  const [issueReason, setIssueReason] = useState("");
  const [issueBusy, setIssueBusy] = useState(false);
  const [issueError, setIssueError] = useState<string | null>(null);
  const [issueLines, setIssueLines] = useState<CreditLineDraft[]>([]);
  const [lineKind, setLineKind] = useState("ticket_cost_line");
  const [lineSource, setLineSource] = useState("");
  const [lineDescription, setLineDescription] = useState("");
  const [lineAmount, setLineAmount] = useState("");
  const [lineDisposition, setLineDisposition] = useState("none");
  const [lineLocation, setLineLocation] = useState("");
  const [lineCondition, setLineCondition] = useState("");
  const [lineStoresData, setLineStoresData] = useState("");
  const [lineWipeRef, setLineWipeRef] = useState("");
  const [lineWeight, setLineWeight] = useState("");
  const [lineDataBearing, setLineDataBearing] = useState(false);
  const [lineDataDestruction, setLineDataDestruction] = useState(false);

  // Money action dialog (apply / refund)
  const [action, setAction] = useState<{ kind: "apply" | "refund"; note: CreditNote } | null>(null);
  const [actionAmount, setActionAmount] = useState("");
  const [actionInvoice, setActionInvoice] = useState("");
  const [actionNotes, setActionNotes] = useState("");
  const [actionBusy, setActionBusy] = useState(false);
  const [actionError, setActionError] = useState<string | null>(null);

  // Detail drawer
  const [detail, setDetail] = useState<CreditNoteDetail | null>(null);
  const [detailLoading, setDetailLoading] = useState(false);
  const [rowNote, setRowNote] = useState<string | null>(null);

  const refresh = useCallback(async () => {
    const [n, c, i, locs] = await Promise.all([
      api.api.GET("/api/v1/credit-notes"),
      getClients(),
      api.api.GET("/api/v1/invoices"),
      api.api.GET("/api/v1/stock-locations", { params: { query: {} } }),
    ]);
    if (n.error !== undefined || n.data === undefined) {
      setLoadError("Failed to load credit notes.");
      return;
    }
    setNotes(n.data);
    if (c.data !== undefined) setClients(c.data);
    if (i.data !== undefined) setInvoices(i.data);
    if (locs.data !== undefined) {
      setStockLocations(locs.data);
      setStockLocationsError(null);
    } else {
      setStockLocationsError("Could not load stock locations — retry before restocking sale stock.");
    }
    setLoadError(null);
  }, []);

  async function reloadStockLocations(): Promise<void> {
    const locs = await api.api.GET("/api/v1/stock-locations", { params: { query: {} } });
    if (locs.data !== undefined) {
      setStockLocations(locs.data);
      setStockLocationsError(null);
    } else {
      setStockLocationsError("Could not load stock locations — retry before restocking sale stock.");
    }
  }

  useEffect(() => {
    if (auth.status === "authed" && canSee) void refresh();
  }, [auth.status, canSee, refresh]);

  // Deep-link prefill from the invoice detail ("Issue credit note"): scope
  // the ledger to the client and open the issue dialog with the invoice
  // preselected once the client list has loaded.
  const [prefilled, setPrefilled] = useState(false);
  useEffect(() => {
    if (prefilled || clients.length === 0 || prefillClient === "") return;
    if (!clients.some((c) => c.id === prefillClient)) return;
    setPrefilled(true);
    setClientFilter(prefillClient);
    setIssueClientId(prefillClient);
    if (prefillInvoice !== "") {
      setIssueInvoiceId(prefillInvoice);
      setIssueOpen(true);
    }
  }, [clients, prefillClient, prefillInvoice, prefilled]);

  const clientName = useCallback(
    (id: string | null | undefined) =>
      id == null ? "—" : (clients.find((c) => c.id === id)?.name ?? id.slice(0, 8)),
    [clients],
  );

  const clientInvoices = useMemo(
    () =>
      invoices.filter(
        (i) =>
          i.client_id === (action?.note.client_id ?? issueClientId) &&
          i.status !== "void" &&
          (issueInvoiceId === "none" ? true : i.currency === (action?.note.currency ?? issueCurrency)),
      ),
    [invoices, action, issueClientId, issueInvoiceId, issueCurrency],
  );

  // The request inherits the invoice's currency, so the line labels, the
  // amount scale and the mismatch message all read the same currency.
  const issueLineCurrency = useMemo(() => {
    if (issueInvoiceId === "none") return issueCurrency;
    return invoices.find((i) => i.id === issueInvoiceId)?.currency ?? issueCurrency;
  }, [issueInvoiceId, invoices, issueCurrency]);

  const previousIssueLineCurrency = useRef(issueLineCurrency);
  useEffect(() => {
    if (previousIssueLineCurrency.current === issueLineCurrency) return;
    previousIssueLineCurrency.current = issueLineCurrency;
    setIssueLines([]);
  }, [issueLineCurrency]);

  const addIssueLine = () => {
    setIssueError(null);
    const amount = parseMajorToMinor(lineAmount, issueLineCurrency);
    if (lineSource.trim() === "" || lineDescription.trim() === "") {
      setIssueError("A corrected line needs the row it corrects and a description.");
      return;
    }
    if (!isUuid(lineSource)) {
      setIssueError("The source is the id of the row this line corrects.");
      return;
    }
    if (!Number.isFinite(amount) || amount <= 0) {
      setIssueError("A corrected line carries a positive amount.");
      return;
    }
    const disposition = lineDisposition === "none" ? null : lineDisposition;
    if (disposition === "sale_stock" && lineLocation === "") {
      setIssueError("Choose the location the credited goods return to.");
      return;
    }
    if (disposition === "pool") {
      if (lineStoresData === "") {
        setIssueError("Answer whether the returned unit stores data.");
        return;
      }
      if (lineStoresData === "true" && lineWipeRef.trim() === "") {
        setIssueError("Record the data-wipe reference before returning it to the pool.");
        return;
      }
    }
    let weightNg: string | null = null;
    if (disposition === "ewaste" && lineWeight.trim() !== "") {
      if (weightStatus === "loading") {
        setIssueError("Wait for the organization weight unit to load before entering a weight.");
        return;
      }
      const parsed = parseWeightToNg(lineWeight, weightUnit);
      if (!parsed.ok) {
        setIssueError(parsed.error);
        return;
      }
      weightNg = parsed.weightNg.toString();
    }
    const dataBearing = disposition === "ewaste" && lineDataBearing;
    const dataDestruction = disposition === "ewaste" && lineDataDestruction;
    if (dataDestruction && !dataBearing) {
      setIssueError("Turn on Contains data before requiring data destruction.");
      return;
    }
    setIssueLines((prev) => [
      ...prev,
      {
        source_kind: lineKind,
        source_id: lineSource.trim(),
        description: lineDescription.trim(),
        amount_minor: amount,
        physical: disposition !== null,
        disposition,
        location_id: disposition === "sale_stock" ? lineLocation : null,
        condition_grade: disposition === "pool" && lineCondition !== "" ? lineCondition : null,
        stores_data: disposition === "pool" ? lineStoresData === "true" : null,
        data_wipe_ref:
          disposition === "pool" && lineStoresData === "true" ? lineWipeRef.trim() : null,
        weight_ng: weightNg,
        data_bearing: dataBearing,
        data_destruction_required: dataDestruction,
      },
    ]);
    setLineSource("");
    setLineDescription("");
    setLineAmount("");
    setLineDisposition("none");
    setLineLocation("");
    setLineCondition("");
    setLineStoresData("");
    setLineWipeRef("");
    setLineWeight("");
    setLineDataBearing(false);
    setLineDataDestruction(false);
  };

  const issueLinesTotal = creditLinesTotal(issueLines);

  const issue = async () => {
    setIssueBusy(true);
    setIssueError(null);
    const total = parseMajorToMinor(issueTotal, issueLineCurrency);
    if (!Number.isFinite(total) || total <= 0) {
      setIssueError("Credit value must be greater than zero.");
      setIssueBusy(false);
      return;
    }
    if (issueInvoiceId === "none" && !/^[A-Z]{3}$/.test(issueCurrency)) {
      setIssueError("Free-standing credits need a 3-letter currency code.");
      setIssueBusy(false);
      return;
    }
    if (issueLines.length > 0 && !creditLinesMatchTotal(issueLines, total)) {
      setIssueError(
        "The corrected lines must sum to the credit value: " +
          `${money(issueLinesTotal, issueLineCurrency)} against ${money(total, issueLineCurrency)}.`,
      );
      setIssueBusy(false);
      return;
    }
    const hasPhysical = issueLines.some((line) => line.physical);
    const result = await runEnvelopeMutation<
      components["schemas"]["IssueCreditNoteRequest"],
      components["schemas"]["CreditNoteMutationResponse"]
    >({
      describe: "Issue credit note",
      optimistic: () => undefined,
      revert: () => undefined,
      buildBody: (base) => ({
        idempotency_key: base.idempotency_key,
        client_id: issueClientId,
        invoice_id: issueInvoiceId === "none" ? null : issueInvoiceId,
        currency: issueInvoiceId === "none" ? issueCurrency.toUpperCase() : null,
        fx_rate:
          issueInvoiceId === "none" && issueFxRate.trim() !== ""
            ? issueFxRate.trim()
            : null,
        total_minor: total,
        reason: issueReason.trim() === "" ? null : issueReason.trim(),
        lines: issueLines.map((line) => ({
          source_kind: line.source_kind,
          source_id: line.source_id,
          invoice_line_id: null,
          description: line.description,
          quantity_minutes: 0,
          amount_minor: line.amount_minor,
          base_amount_minor: null,
          physical: line.physical,
          disposition: line.disposition,
          location_id: line.location_id ?? null,
          condition_grade: line.condition_grade ?? null,
          data_wipe_ref: line.data_wipe_ref ?? null,
          stores_data: line.disposition === "pool" ? (line.stores_data ?? null) : null,
          weight: line.weight_ng != null ? { weight_ng: line.weight_ng } : null,
          weight_g: null,
          data_bearing: line.disposition === "ewaste" ? (line.data_bearing ?? false) : null,
          data_destruction_required:
            line.disposition === "ewaste" ? (line.data_destruction_required ?? false) : null,
        })),
      }),
      request: (client, body) =>
        hasPhysical
          ? client.POST("/api/v1/credit-notes/physical", { body })
          : client.POST("/api/v1/credit-notes", { body }),
    });
    setIssueBusy(false);
    if (!result.ok) {
      // An older API instance answers the physical path with an empty 404/405.
      // runEnvelopeMutation turns every non-2xx into a failure (including an
      // empty body), and isUnsupportedEndpoint maps that unstructured answer
      // to the upgrade message without clearing the draft.
      const unsupportedPhysical = hasPhysical && isUnsupportedEndpoint(result);
      setIssueError(
        unsupportedPhysical
          ? "This server does not support physical credit dispositions yet. Nothing was saved — retry after the API has been updated."
          : rejectionText(result, "The credit note was rejected."),
      );
      return;
    }
    setIssueOpen(false);
    setIssueTotal("");
    setIssueFxRate("");
    setIssueReason("");
    setIssueLines([]);
    void refresh();
  };

  const openAction = (kind: "apply" | "refund", note: CreditNote) => {
    setAction({ kind, note });
    setActionAmount("");
    setActionInvoice("");
    setActionNotes("");
    setActionError(null);
  };

  // Money-correctness: a voided note carries no usable credit — the raw
  // counter difference must never re-materialize as spendable balance.
  const remainingOf = (note: CreditNote) =>
    note.status === "void"
      ? 0
      : note.total_minor - note.applied_minor - note.refunded_minor;

  const runAction = async () => {
    if (action === null) return;
    const amount = parseMajorToMinor(actionAmount, action.note.currency);
    const remaining = remainingOf(action.note);
    if (!Number.isFinite(amount) || amount <= 0 || amount > remaining) {
      setActionError(`Amount must be between 0 and ${money(remaining, action.note.currency)}.`);
      return;
    }
    if (action.kind === "apply" && actionInvoice === "") {
      setActionError("Pick the invoice to apply the credit to.");
      return;
    }
    setActionBusy(true);
    setActionError(null);
    const before = notes ?? [];
    const result = await runEnvelopeMutation<
      components["schemas"]["ApplyCreditNoteRequest"] | components["schemas"]["RefundCreditNoteRequest"],
      components["schemas"]["CreditNoteAllocationResponse"]
    >({
      describe: action.kind === "apply" ? "Apply credit" : "Refund credit",
      entityId: action.note.id,
      optimistic: () =>
        setNotes((prev) =>
          (prev ?? []).map((n) =>
            n.id === action.note.id
              ? {
                  ...n,
                  applied_minor: action.kind === "apply" ? n.applied_minor + amount : n.applied_minor,
                  refunded_minor: action.kind === "refund" ? n.refunded_minor + amount : n.refunded_minor,
                }
              : n,
          ),
        ),
      revert: () => setNotes(before),
      buildBody: (base) =>
        action.kind === "apply"
          ? { idempotency_key: base.idempotency_key, amount_minor: amount, invoice_id: actionInvoice }
          : { idempotency_key: base.idempotency_key, amount_minor: amount, notes: actionNotes.trim() === "" ? null : actionNotes.trim() },
      request: (client, body) =>
        action.kind === "apply"
          ? client.POST("/api/v1/credit-notes/{id}/apply", {
              params: { path: { id: action.note.id } },
              body: body as components["schemas"]["ApplyCreditNoteRequest"],
            })
          : client.POST("/api/v1/credit-notes/{id}/refund", {
              params: { path: { id: action.note.id } },
              body: body as components["schemas"]["RefundCreditNoteRequest"],
            }),
    });
    setActionBusy(false);
    if (!result.ok) {
      setActionError(rejectionText(result, "The action was rejected."));
      return;
    }
    setAction(null);
    setRowNote(action.kind === "apply" ? "Credit applied — the invoice gained a paired payment receipt." : "Credit refunded back out.");
    void refresh();
  };

  const voidNote = async (note: CreditNote) => {
    const before = notes ?? [];
    const result = await runEnvelopeMutation<
      components["schemas"]["VoidCreditNoteRequest"],
      components["schemas"]["CreditNoteMutationResponse"]
    >({
      describe: "Void credit note",
      entityId: note.id,
      optimistic: () => setNotes((prev) => (prev ?? []).map((n) => (n.id === note.id ? { ...n, status: "void" as const } : n))),
      revert: () => setNotes(before),
      buildBody: (base) => ({ idempotency_key: base.idempotency_key }),
      request: (client, body) =>
        client.POST("/api/v1/credit-notes/{id}/void", { params: { path: { id: note.id } }, body }),
    });
    if (!result.ok) {
      setRowNote(
        result.message?.includes("has allocations")
          ? "This credit has allocations — only a fully unallocated credit can be voided."
          : (rejectionText(result, "The void was rejected.")),
      );
      return;
    }
    setRowNote("Credit note voided.");
    void refresh();
  };

  const openDetail = async (note: CreditNote) => {
    setDetailLoading(true);
    const { data } = await api.api.GET("/api/v1/credit-notes/{id}", { params: { path: { id: note.id } } });
    setDetailLoading(false);
    if (data !== undefined) setDetail(data);
  };

  if (auth.status !== "authed") return null;

  if (!canSee) {
    return (
      <div className="mx-auto grid w-full max-w-[1400px] gap-6 p-4 md:p-6">
        <h1 className="text-lg font-semibold">Credit notes</h1>
        <Card>
          <EmptyState message="Credit notes are a financial surface — available to roles with financial visibility." />
        </Card>
      </div>
    );
  }

  const openCredits = (notes ?? []).filter((n) => n.status === "issued");
  const remainingTotal = perCurrencySum(
    openCredits.map((n) => ({
      currency: n.currency as string,
      amount: n.total_minor - n.applied_minor - n.refunded_minor,
    })),
  );
  const usedUp = (notes ?? []).filter(
    (n) => n.status === "issued" && remainingOf(n) <= 0,
  );

  const filteredNotes = (notes ?? []).filter((n) => {
    if (clientFilter !== "all" && n.client_id !== clientFilter) return false;
    if (lifecycle === "open" && !(n.status === "issued" && remainingOf(n) > 0)) return false;
    if (lifecycle === "used" && !(n.status === "issued" && remainingOf(n) <= 0)) return false;
    if (lifecycle === "void" && n.status !== "void") return false;
    for (const clause of clauses) {
      const raw =
        clause.field === "number"
          ? n.number
          : clause.field === "client"
            ? clientName(n.client_id)
            : (n.issued_against_invoice_id ?? "free-standing");
      const has = raw.toLowerCase().includes((clause.value ?? "").toLowerCase());
      if (clause.op === "eq" && !has) return false;
      if (clause.op === "is_set" && raw.trim() === "") return false;
      if (clause.op === "is_not_set" && raw.trim() !== "") return false;
    }
    return true;
  });

  const exportCredits = (): void => {
    downloadRowsCsv(
      "credit-notes.csv",
      shownColumns.map((c) => c.label),
      filteredNotes.map((n) =>
        shownColumns.map((c) => {
          switch (c.key) {
            case "number":
              return n.number;
            case "client":
              return clientName(n.client_id);
            case "lifecycle":
              return lifecycleOf(n).label;
            case "invoice":
              return n.issued_against_invoice_id ?? "free-standing";
            case "total":
              return money(n.total_minor, n.currency);
            case "usage":
              return `${money(n.applied_minor, n.currency)} applied · ${money(n.refunded_minor, n.currency)} refunded`;
            case "remaining":
              return money(remainingOf(n), n.currency);
            default:
              return "";
          }
        }),
      ),
    );
  };

  return (
    <div className="mx-auto grid w-full max-w-[1400px] gap-6 p-4 md:p-6">
      <MoneyHeader
        title="Credit notes"
        stats={
          <div
            style={{ display: "flex", gap: 8, alignItems: "center" }}
            data-testid="credit-stat-strip"
          >
            <MoneyStatPill
              label="Open credits"
              count={openCredits.length}
              tone="gold"
              pressed={lifecycle === "open"}
              onClick={() => setLifecycle(lifecycle === "open" ? "all" : "open")}
              testId="credit-stat-open"
            />
            <MoneyStatPill
              label="Used up"
              count={usedUp.length}
              tone="bark"
              pressed={lifecycle === "used"}
              onClick={() => setLifecycle(lifecycle === "used" ? "all" : "used")}
              testId="credit-stat-used"
            />
          </div>
        }
        actions={
          <div className="flex items-center gap-2">
          <Button
            onClick={() => {
              setIssueOpen(true);
              setIssueError(null);
            }}
            data-testid="issue-credit-note"
          >
            Issue credit note
          </Button>
          </div>
        }
      />

      <DataToolbar
        label="Credit note ledger controls"
        views={
          <ViewSwitch
            label="Views"
            activeId={lifecycle}
            onChange={(id) => setLifecycle(id as "all" | "open" | "used" | "void")}
            views={[
              { id: "all", label: "All", hint: String((notes ?? []).length) },
              { id: "open", label: "Open", hint: String(openCredits.length) },
              { id: "used", label: "Used up", hint: String(usedUp.length) },
              { id: "void", label: "Void", hint: String((notes ?? []).filter((n) => n.status === "void").length) },
            ]}
          />
        }
        chips={
          <>
            {/* The client pick is a filter, so it lives on the filter row. In
                the header's action slot it pushed the primary action onto its
                own line, four pixels past the row's width. */}
            <Select value={clientFilter} onValueChange={setClientFilter}>
              <SelectTrigger style={{ width: 192 }} aria-label="Filter by client">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                <SelectItem value="all">All clients</SelectItem>
                {clients.map((c) => (
                  <SelectItem key={c.id} value={c.id}>
                    {c.name}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
            <FilterChips
              fields={CREDIT_FILTER_FIELDS}
              clauses={clauses}
              onChange={(next) => {
                setClauses(next);
                void prefs.save("credit-notes", {
                  columns: columns.map((c) => ({ key: c.key, visible: c.visible })),
                  filters: next,
                });
              }}
              onAdd={() => setFilterOpen(true)}
            />
          </>
        }
        filter={
          <FilterTrigger
            fields={CREDIT_FILTER_FIELDS}
            clauses={clauses}
            onChange={(next) => {
              setClauses(next);
              void prefs.save("credit-notes", {
                columns: columns.map((c) => ({ key: c.key, visible: c.visible })),
                filters: next,
              });
            }}
            open={filterOpen}
            onOpenChange={setFilterOpen}
          />
        }
        columns={
          <ColumnChooser
            columns={columns.map((c) => ({
              key: c.key,
              label: c.label,
              visible: c.visible,
              required: c.required,
            }))}
            onChange={(next) => {
              const merged = next.map((n) => {
                const def = CREDIT_COLUMNS.find((d) => d.key === n.key);
                return { key: n.key, label: def?.label ?? n.key, visible: n.visible, required: def?.required };
              });
              setColumns(merged);
              void prefs.save("credit-notes", {
                columns: merged.map((c) => ({ key: c.key, visible: c.visible })),
                filters: clauses,
              });
            }}
          />
        }
        export={
          <ExportControl
            columns={shownColumns.map((c) => c.label)}
            rowCount={filteredNotes.length}
            filters={clauses}
            onExport={exportCredits}
            formats={["csv"]}
          />
        }
      />

      {rowNote !== null ? (
        <p role="status" className="text-[13px]" style={{ color: "var(--m-text-secondary)" }}>
          {rowNote}
        </p>
      ) : null}

      {loadError !== null ? (
        <ErrorNote>{loadError}</ErrorNote>
      ) : notes === null ? (
        <Card>
          <div className="flex justify-center p-6">
            <Spinner />
          </div>
        </Card>
      ) : filteredNotes.length === 0 ? (
        <Card>
          <EmptyState message="No credit notes yet. Issue one against an invoice or as free-standing credit for a client." />
        </Card>
      ) : (
        <MoneyCard testId="credit-ledger">
          <div className="m-money-bar">
            <span>
              <b>{filteredNotes.length}</b> {filteredNotes.length === 1 ? "note" : "notes"} ·{" "}
              <b>{remainingTotal.value}</b> remaining{" "}
              <span style={{ color: "var(--m-text-muted)" }}>
                {remainingTotal.currency ?? "single-currency roll-up only"}
              </span>
            </span>
          </div>
          <div style={{ overflowX: "auto" }}>
          <Table>
            <thead>
              <tr>
                {shownColumns.map((column) => (
                  <Th
                    key={column.key}
                    columnKey={column.key}
                    className={
                      column.key === "total" || column.key === "remaining" ? "text-right" : undefined
                    }
                  >
                    {column.label}
                  </Th>
                ))}
                <Th className="text-right">Actions</Th>
              </tr>
            </thead>
            <tbody>
              {filteredNotes.map((note) => {
                const life = lifecycleOf(note);
                const remaining = remainingOf(note);
                const total = note.total_minor;
                const appliedPct = total > 0 ? Math.min(100, Math.round((note.applied_minor / total) * 100)) : 0;
                const refundedPct = total > 0 ? Math.min(100 - appliedPct, Math.round((note.refunded_minor / total) * 100)) : 0;
                return (
                  <Tr key={note.id} className="row-hover">
                    {shownColumns.map((column) => {
                      switch (column.key) {
                        case "number":
                          return (
 <Td key={column.key} className="text-[13px] font-medium tabular-nums">
                              <button
                                type="button"
                                style={{
                                  cursor: "pointer",
                                  border: "none",
                                  background: "transparent",
                                  padding: 0,
                                  textDecoration: "underline",
                                  textUnderlineOffset: 2,
                                }}
                                onClick={() => void openDetail(note)}
                              >
                                {note.number}
                              </button>
                            </Td>
                          );
                        case "client":
                          return (
                            <Td key={column.key} className="text-[13px]">
                              {clientName(note.client_id)}
                            </Td>
                          );
                        case "lifecycle":
                          return (
                            <Td key={column.key}>
                              <MoneyPillTag
                                pill={{
                                  label: life.label,
                                  family:
                                    life.tone === "success"
                                      ? "green"
                                      : life.tone === "warning"
                                        ? "gold"
                                        : "neutral",
                                }}
                                testId={`credit-status-${note.number}`}
                              />
                            </Td>
                          );
                        case "invoice":
                          return (
                            <Td key={column.key} className="text-[12px]">
                              {note.issued_against_invoice_id != null ? (
                                <Link
                                  href={`/billing/${note.issued_against_invoice_id}`}
                                  style={{ color: "var(--m-accent-text)" }}
                                >
                                  invoice →
                                </Link>
                              ) : (
                                <span style={{ color: "var(--m-text-muted)" }}>free-standing</span>
                              )}
                            </Td>
                          );
                        case "total":
                          return (
 <Td key={column.key} className="text-right text-[12px] tabular-nums">
                              {money(note.total_minor, note.currency)}
                            </Td>
                          );
                        case "usage":
                          return (
                            <Td key={column.key}>
                              {/* Applied is canopy, refunded is a hairline of
                                  neutral: both spend credit, neither is an alarm. */}
                              <div
                                aria-hidden="true"
                                className="flex h-1.5 w-24 overflow-hidden rounded-full"
                                style={{ background: "var(--m-border)" }}
                              >
                                <span
                                  style={{ width: `${appliedPct}%`, background: "var(--m-status-success-fg)" }}
                                />
                                <span
                                  style={{ width: `${refundedPct}%`, background: "var(--m-bark)" }}
                                />
                              </div>
                              <span
 className="text-[11px] tabular-nums"
                                style={{ color: "var(--m-text-muted)" }}
                              >
                                applied {money(note.applied_minor, note.currency)} · refunded{" "}
                                {money(note.refunded_minor, note.currency)}
                              </span>
                            </Td>
                          );
                        case "remaining":
                          return (
                            <Td
                              key={column.key}
 className="text-right text-[12px] font-medium tabular-nums"
                            >
                              {money(remaining, note.currency)}
                            </Td>
                          );
                        default:
                          return <Td key={column.key} />;
                      }
                    })}
                    <Td className="text-right">
                      <div className="flex justify-end gap-1">
                        <Button size="sm" variant="ghost" disabled={remaining <= 0} onClick={() => openAction("apply", note)}>
                          Apply
                        </Button>
                        <Button size="sm" variant="ghost" disabled={remaining <= 0} onClick={() => openAction("refund", note)}>
                          Refund
                        </Button>
                        {note.status === "issued" ? (
                          <Button size="sm" variant="ghost" onClick={() => void voidNote(note)}>
                            Void
                          </Button>
                        ) : null}
                      </div>
                    </Td>
                  </Tr>
                );
              })}
            </tbody>
          </Table>
          </div>
        </MoneyCard>
      )}

      <footer className="m-money-foot">
        <span className="m-money-foot-sp" />
        <DensitySwitch
          value={prefs.density}
          onChange={(step) => {
            applyDensity(step);
            void prefs.setDensity(step);
          }}
        />
        <Kbd>C</Kbd>
        <span>issue a credit note</span>
      </footer>

      {/* Issue dialog */}
      <Dialog open={issueOpen} onOpenChange={(o) => { setIssueOpen(o); if (!o) { setIssueError(null); setIssueLines([]); setIssueFxRate(""); } }}>
        <DialogContent
          title="Issue credit note"
          description="Against an invoice (inherits its currency) or as free-standing client credit."
        >
          <div className="grid gap-3 p-4">
            <div>
              <Label>Client</Label>
              <Select value={issueClientId} onValueChange={(v) => { setIssueClientId(v); setIssueInvoiceId("none"); }}>
                <SelectTrigger className="w-full" aria-label="Credit note client">
                  <SelectValue placeholder="Pick a client" />
                </SelectTrigger>
                <SelectContent>
                  {clients.map((c) => (
                    <SelectItem key={c.id} value={c.id}>
                      {c.name}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
            </div>
            <div>
              <Label>Against invoice (optional)</Label>
              <Select value={issueInvoiceId} onValueChange={setIssueInvoiceId}>
                <SelectTrigger className="w-full" aria-label="Invoice to credit against">
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  <SelectItem value="none">Free-standing credit</SelectItem>
                  {invoices
                    .filter((i) => i.client_id === issueClientId && i.status !== "void")
                    .map((i) => (
                      <SelectItem key={i.id} value={i.id}>
                        {i.number} · {i.status} · {money(i.total_minor - i.total_paid_minor, i.currency)} due
                      </SelectItem>
                    ))}
                </SelectContent>
              </Select>
            </div>
            <div className="flex gap-2">
              <div className="flex-1">
                <Label htmlFor="cn-total">Credit value</Label>
                <Input
                  id="cn-total"
                  type="number"
                  min="0"
                  step={currencyStep(issueLineCurrency)}
                  placeholder={minorToMajorString(0, issueLineCurrency)}
                  value={issueTotal}
                  onChange={(e) => setIssueTotal(e.target.value)}
                />
              </div>
              <div className="w-20">
                <Label htmlFor="cn-currency">Currency</Label>
                <Input
                  id="cn-currency"
                  maxLength={3}
                  value={issueInvoiceId === "none" ? issueCurrency : "…"}
                  disabled={issueInvoiceId !== "none"}
                  onChange={(e) => setIssueCurrency(e.target.value.toUpperCase())}
                />
              </div>
            </div>
            {issueInvoiceId === "none" ? (
              <div>
                <Label htmlFor="cn-fx-rate">FX rate to base currency (foreign credits)</Label>
                <Input
                  id="cn-fx-rate"
                  inputMode="decimal"
                  placeholder="1.000000000000"
                  value={issueFxRate}
                  onChange={(e) => setIssueFxRate(e.target.value)}
                />
                <p className="mt-1 text-[12px]" style={{ color: "var(--m-text-muted)" }}>
                  Base-currency major units per one credit unit. Required for a free-standing
                  foreign-currency credit; leave blank for the organization base currency.
                </p>
              </div>
            ) : null}
            <div>
              <Label htmlFor="cn-reason">Reason (optional)</Label>
              <Input id="cn-reason" value={issueReason} onChange={(e) => setIssueReason(e.target.value)} placeholder="Goodwill credit — missed SLA" />
            </div>
            <div className="rounded-md border p-3" style={{ borderColor: "var(--m-border)" }}>
              <div className="flex items-center justify-between gap-2">
                <Label>Corrected lines (optional)</Label>
                <span className="text-[12px] tabular-nums" style={{ color: issueLines.length > 0 && issueLinesTotal !== parseMajorToMinor(issueTotal, issueLineCurrency) ? "var(--m-status-warning-fg)" : "var(--m-text-muted)" }}>
                  {money(issueLinesTotal, issueLineCurrency)}
                </span>
              </div>
              <p className="mt-1 text-[12px]" style={{ color: "var(--m-text-muted)" }}>
                Name the row each line corrects. The lines must sum to the credit value, and a
                line that returns goods names where they went.
              </p>
              {issueLines.length > 0 ? (
                <ul className="mt-2 grid gap-1">
                  {issueLines.map((line, index) => (
                    <li key={`${line.source_id}-${index}`} className="flex items-center gap-2 text-[12px]">
                      <Badge tone="neutral">{LINE_SOURCES.find((k) => k.value === line.source_kind)?.label ?? line.source_kind}</Badge>
                      <span className="min-w-0 flex-1 truncate">{line.description}</span>
                      {line.disposition !== null ? <Badge tone="neutral">{line.disposition}</Badge> : null}
                      <span className="tabular-nums">{money(line.amount_minor, issueLineCurrency)}</span>
                      <Button variant="ghost" onClick={() => setIssueLines((prev) => prev.filter((_, i) => i !== index))} aria-label={`Remove line ${line.description}`}>
                        Remove
                      </Button>
                    </li>
                  ))}
                </ul>
              ) : null}
              <div className="mt-2 grid gap-2">
                <div className="flex gap-2">
                  <div className="w-44">
                    <Select value={lineKind} onValueChange={setLineKind}>
                      <SelectTrigger className="w-full" aria-label="Line source kind">
                        <SelectValue />
                      </SelectTrigger>
                      <SelectContent>
                        {LINE_SOURCES.map((k) => (
                          <SelectItem key={k.value} value={k.value}>
                            {k.label}
                          </SelectItem>
                        ))}
                      </SelectContent>
                    </Select>
                  </div>
                  <Input aria-label="Line source id" placeholder="Row id" value={lineSource} onChange={(e) => setLineSource(e.target.value)} />
                </div>
                <div className="flex gap-2">
                  <Input aria-label="Line description" placeholder="What is corrected" value={lineDescription} onChange={(e) => setLineDescription(e.target.value)} />
                  <div className="w-28">
                    <Input aria-label="Line amount" type="number" min="0" step={currencyStep(issueLineCurrency)} placeholder={minorToMajorString(0, issueLineCurrency)} value={lineAmount} onChange={(e) => setLineAmount(e.target.value)} />
                  </div>
                </div>
                <div className="flex items-end gap-2">
                  <div className="flex-1">
                    <Select
                      value={lineDisposition}
                      onValueChange={(value) => {
                        setLineDisposition(value);
                        if (value !== "sale_stock") setLineLocation("");
                        if (value !== "pool") {
                          setLineCondition("");
                          setLineStoresData("");
                          setLineWipeRef("");
                        }
                        if (value !== "ewaste") {
                          setLineWeight("");
                          setLineDataBearing(false);
                          setLineDataDestruction(false);
                        }
                      }}
                    >
                      <SelectTrigger className="w-full" aria-label="What came back">
                        <SelectValue />
                      </SelectTrigger>
                      <SelectContent>
                        {LINE_DISPOSITIONS.map((d) => (
                          <SelectItem key={d.value} value={d.value}>
                            {d.label}
                          </SelectItem>
                        ))}
                      </SelectContent>
                    </Select>
                  </div>
                  <Button variant="ghost" onClick={addIssueLine}>
                    Add line
                  </Button>
                </div>
                {lineDisposition === "sale_stock" ? (
                  <div className="grid gap-1">
                    <Label htmlFor="credit-line-location">Restock location</Label>
                    <Select value={lineLocation} onValueChange={setLineLocation}>
                      <SelectTrigger id="credit-line-location" data-testid="credit-line-location">
                        <SelectValue placeholder="Pick a stock location" />
                      </SelectTrigger>
                      <SelectContent>
                        {stockLocations
                          .filter((location) => location.active)
                          .map((location) => (
                            <SelectItem key={location.id} value={location.id}>
                              {location.name}
                            </SelectItem>
                          ))}
                      </SelectContent>
                    </Select>
                    {stockLocationsError !== null ? (
                      <div
                        className="flex items-center gap-2 text-xs"
                        role="alert"
                        data-testid="credit-line-locations-error"
                      >
                        <span style={{ color: "var(--m-status-danger-fg)" }}>
                          {stockLocationsError}
                        </span>
                        <Button
                          size="sm"
                          variant="secondary"
                          onClick={() => void reloadStockLocations()}
                          data-testid="credit-line-locations-retry"
                        >
                          Retry locations
                        </Button>
                      </div>
                    ) : null}
                  </div>
                ) : null}
                {lineDisposition === "pool" ? (
                  <div className="grid gap-2">
                    <div className="grid gap-1">
                      <Label htmlFor="credit-line-condition">Condition</Label>
                      <Select value={lineCondition} onValueChange={setLineCondition}>
                        <SelectTrigger
                          id="credit-line-condition"
                          data-testid="credit-line-condition"
                        >
                          <SelectValue placeholder="Choose the returned unit's condition" />
                        </SelectTrigger>
                        <SelectContent>
                          <SelectItem value="good">Good</SelectItem>
                          <SelectItem value="fair">Fair</SelectItem>
                          <SelectItem value="damaged">Damaged</SelectItem>
                        </SelectContent>
                      </Select>
                    </div>
                    <div className="grid gap-1">
                      <Label htmlFor="credit-line-stores-data">
                        Does the unit store data?
                      </Label>
                      <Select value={lineStoresData} onValueChange={setLineStoresData}>
                        <SelectTrigger
                          id="credit-line-stores-data"
                          data-testid="credit-line-stores-data"
                        >
                          <SelectValue placeholder="Choose yes or no" />
                        </SelectTrigger>
                        <SelectContent>
                          <SelectItem value="true">Yes — wipe required</SelectItem>
                          <SelectItem value="false">No</SelectItem>
                        </SelectContent>
                      </Select>
                    </div>
                    {lineStoresData === "true" ? (
                      <div className="grid gap-1">
                        <Label htmlFor="credit-line-wipe-ref">Data wipe reference</Label>
                        <Input
                          id="credit-line-wipe-ref"
                          value={lineWipeRef}
                          onChange={(event) => setLineWipeRef(event.target.value)}
                          maxLength={200}
                          placeholder="Wipe certificate or ticket ref"
                          data-testid="credit-line-wipe-ref"
                        />
                      </div>
                    ) : null}
                  </div>
                ) : null}
                {lineDisposition === "ewaste" ? (
                  <div className="grid gap-2">
                    <MassField
                      id="credit-line-weight"
                      label="E-waste weight (optional; defaults to the item weight)"
                      unit={weightUnit}
                      value={lineWeight}
                      onChange={setLineWeight}
                      placeholder={weightUnit}
                      disabled={weightStatus === "loading"}
                      testId="credit-line-weight"
                    />
                    <label className="flex w-fit cursor-pointer items-center gap-2 text-sm">
                      <Checkbox
                        checked={lineDataBearing}
                        onCheckedChange={(next) => {
                          const on = next === true;
                          setLineDataBearing(on);
                          if (!on) setLineDataDestruction(false);
                        }}
                        aria-label="Contains data"
                        data-testid="credit-line-data-bearing"
                      />
                      <span>Contains data</span>
                    </label>
                    {lineDataBearing ? (
                      <label className="flex w-fit cursor-pointer items-center gap-2 text-sm">
                        <Checkbox
                          checked={lineDataDestruction}
                          onCheckedChange={(next) => setLineDataDestruction(next === true)}
                          aria-label="Destroy data before disposal"
                          data-testid="credit-line-data-destruction"
                        />
                        <span>Destroy data before disposal</span>
                      </label>
                    ) : null}
                  </div>
                ) : null}
              </div>
            </div>
            {issueError !== null ? (
              <p role="alert" className="text-[13px]" style={{ color: "var(--m-status-danger-fg)" }}>
                {issueError}
              </p>
            ) : null}
            <DialogActions>
              <Button variant="ghost" onClick={() => setIssueOpen(false)}>
                Cancel
              </Button>
              <Button variant="primary" onClick={() => void issue()} disabled={issueBusy || issueClientId === ""}>
                {issueBusy ? <Spinner /> : null} Issue
              </Button>
            </DialogActions>
          </div>
        </DialogContent>
      </Dialog>

      {/* Apply / refund dialog */}
      <Dialog open={action !== null} onOpenChange={(o) => { if (!o) { setAction(null); setActionError(null); } }}>
        <DialogContent
          title={action?.kind === "apply" ? "Apply credit to an invoice" : "Refund credit back out"}
          description={
            action?.kind === "apply"
              ? "The move pairs an invoice payment receipt (provider credit_note) with the credit-side ledger entry."
              : "Money moves back out; the credit's remaining balance shrinks."
          }
        >
          <div className="grid gap-3 p-4">
            {action !== null ? (
              <>
                <p className="text-[13px]">
                  {action.note.number} · remaining {money(remainingOf(action.note), action.note.currency)}
                </p>
                {action.kind === "apply" ? (
                  <div>
                    <Label>Invoice (same client + currency)</Label>
                    <Select value={actionInvoice} onValueChange={setActionInvoice}>
                      <SelectTrigger className="w-full" aria-label="Invoice to apply credit to">
                        <SelectValue placeholder="Pick an invoice" />
                      </SelectTrigger>
                      <SelectContent>
                        {clientInvoices
                          .filter((i) => i.currency === action.note.currency)
                          .map((i) => (
                            <SelectItem key={i.id} value={i.id}>
                              {i.number} · {i.status} · {money(i.total_minor - i.total_paid_minor, i.currency)} due
                            </SelectItem>
                          ))}
                      </SelectContent>
                    </Select>
                  </div>
                ) : (
                  <div>
                    <Label htmlFor="cn-refund-notes">Notes (optional)</Label>
                    <Input id="cn-refund-notes" value={actionNotes} onChange={(e) => setActionNotes(e.target.value)} />
                  </div>
                )}
                <div>
                  <Label htmlFor="cn-amount">Amount ({action.note.currency})</Label>
                  <Input id="cn-amount" type="number" min="0" step={currencyStep(action.note.currency)} placeholder={minorToMajorString(0, action.note.currency)} value={actionAmount} onChange={(e) => setActionAmount(e.target.value)} />
                </div>
              </>
            ) : null}
            {actionError !== null ? (
              <p role="alert" className="text-[13px]" style={{ color: "var(--m-status-danger-fg)" }}>
                {actionError}
              </p>
            ) : null}
            <DialogActions>
              <Button variant="ghost" onClick={() => setAction(null)}>
                Cancel
              </Button>
              <Button variant="primary" onClick={() => void runAction()} disabled={actionBusy}>
                {actionBusy ? <Spinner /> : null} {action?.kind === "apply" ? "Apply" : "Refund"}
              </Button>
            </DialogActions>
          </div>
        </DialogContent>
      </Dialog>

      {/* Detail drawer */}
      <Dialog open={detail !== null} onOpenChange={(o) => { if (!o) setDetail(null); }}>
        <DialogContent title={detail !== null ? `Credit note ${detail.number}` : "Credit note"}>
          <div className="grid gap-3 p-4">
            {detailLoading || detail === null ? (
              <Spinner />
            ) : (
              <>
                <div className="flex flex-wrap gap-2 text-[13px]">
                  <Badge tone={lifecycleOf(detail).tone}>{lifecycleOf(detail).label}</Badge>
                  <Badge>{money(detail.total_minor, detail.currency)}</Badge>
                  <Badge tone="neutral">applied {money(detail.applied_minor, detail.currency)}</Badge>
                  <Badge tone="neutral">refunded {money(detail.refunded_minor, detail.currency)}</Badge>
                  <Badge tone="neutral">remaining {money(detail.remaining_minor, detail.currency)}</Badge>
                </div>
                {detail.reason != null ? (
                  <p className="text-[13px]" style={{ color: "var(--m-text-secondary)" }}>
                    {detail.reason}
                  </p>
                ) : null}
                {detail.lines.length > 0 ? (
                  <div>
                    <Label>Corrected lines</Label>
                    <Table>
                      <thead>
                        <tr>
                          <Th>Corrects</Th>
                          <Th>What</Th>
                          <Th>Came back</Th>
                          <Th className="text-right">Amount</Th>
                        </tr>
                      </thead>
                      <tbody>
                        {detail.lines.map((line) => (
                          <Tr key={line.id}>
                            <Td className="text-[12px]">{LINE_SOURCES.find((k) => k.value === line.source_kind)?.label ?? line.source_kind}</Td>
                            <Td className="text-[12px]">{line.description}</Td>
                            <Td className="text-[12px]">{line.disposition ?? "—"}</Td>
                            <Td className="text-right tabular-nums text-[12px]">{money(line.amount_minor, detail.currency)}</Td>
                          </Tr>
                        ))}
                      </tbody>
                    </Table>
                  </div>
                ) : null}
                <div>
                  <Label>Application ledger</Label>
                  {detail.applications.length === 0 ? (
                    <p className="mt-1 text-[12px]" style={{ color: "var(--m-text-muted)" }}>
                      No applications yet.
                    </p>
                  ) : (
                    <Table>
                      <thead>
                        <tr>
                          <Th>When</Th>
                          <Th>Invoice</Th>
                          <Th className="text-right">Amount</Th>
                        </tr>
                      </thead>
                      <tbody>
                        {detail.applications.map((app) => (
                          <Tr key={app.id}>
                            <Td className="text-[12px]"><LocalTime value={app.created_at} kind="datetime" /></Td>
                            <Td className="text-[12px]">
                              <Link href={`/billing/${app.invoice_id}`} className="underline decoration-[var(--m-border)] underline-offset-2">
                                invoice
                              </Link>
                            </Td>
                            <Td className="text-right tabular-nums text-[12px]">{money(app.amount_minor, detail.currency)}</Td>
                          </Tr>
                        ))}
                      </tbody>
                    </Table>
                  )}
                </div>
              </>
            )}
            <DialogActions>
              <Button variant="ghost" onClick={() => setDetail(null)}>
                Close
              </Button>
            </DialogActions>
          </div>
        </DialogContent>
      </Dialog>
    </div>
  );
}
