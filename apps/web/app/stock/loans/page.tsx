// /stock/loans — the client loan register (Wave 32 lane 4).
//
// Purpose: devices and tools that left stock on a client agreement, with the
// two writes of that flow: issue a loan from stock (a serialized item picks
// the physical unit), and return it with a per-line condition and a
// destination location for the stock-sourced units.
//
// Non-purpose: no tool checkouts (the tools board owns holders, not
// clients), no invoicing or lease billing (the contract/billing surfaces
// own money), no fleet asset editing.
"use client";

import {
  Badge,
  Button,
  Card,
  Checkbox,
  Dialog,
  DialogActions,
  DialogContent,
  EmptyState,
  FieldError,
  FieldHint,
  Input,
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
} from "@marula-core/ui";
import type { components } from "@marula-core/sdk";
import Link from "next/link";
import { useRouter } from "next/navigation";
import { useCallback, useEffect, useMemo, useState, type ReactNode } from "react";

import { LedgerSurface, type LedgerColumn } from "../../../components/assets-stock/ledger-surface";
import { LedgerRow } from "../../../components/assets-stock/ledger-row";
import { csvFileName, downloadCsv } from "../../../components/assets-stock/csv";
import {
  DueSoonMark,
  OverdueMark,
  ReturnIcon,
  ReturnedMark,
} from "../../../components/assets-stock/ledger-marks";
import { api, useRequireAuth } from "../../../lib/api";
import { runEnvelopeMutation } from "../../../lib/envelope-write";
import { rejectionText } from "../../../lib/error-copy";
import { dateInputValue } from "../../../lib/stock-format";
import { currencyStep, parseMajorToMinor } from "../../../lib/format";
import type { FilterClause } from "@marula-core/ui";
import { SurfaceSubnav } from "../../../components/shell/surface-subnav";
import { getClients, getStockItems } from "../../../lib/directory-cache";

type StockItemView = components["schemas"]["StockItemView"];
type StockLocationView = components["schemas"]["StockLocationView"];
type StockSerialView = components["schemas"]["StockSerialView"];
type ClientLoanDetailResponse = components["schemas"]["ClientLoanDetailResponse"];
type ClientLoanLineView = components["schemas"]["ClientLoanLineView"];

/** Due inside this window is "due soon" (blush); past it is overdue (red). */
const DUE_SOON_DAYS = 3;

const LOAN_VIEWS = [
  { id: "loans", label: "Loans" },
  { id: "ledger", label: "Ledger" },
  { id: "tools", label: "Tools" },
];

const LOAN_COLUMNS: LedgerColumn[] = [
  { key: "client", label: "Client", required: true },
  { key: "items", label: "Items" },
  { key: "out", label: "Out" },
  { key: "expected", label: "Expected return" },
  { key: "state", label: "State" },
  { key: "actions", label: "Actions", align: "right" },
];

const LOAN_FILTERS = [
  { key: "client", label: "Client" },
  { key: "status", label: "Status" },
  { key: "lease", label: "Lease" },
  { key: "due", label: "Due" },
  { key: "overdue", label: "Overdue" },
];

/** Whole days from today to a due date; negative once it has passed. */
function daysUntilDue(dueAt: string | null | undefined, now: Date): number {
  if (dueAt == null || dueAt === "") return Number.POSITIVE_INFINITY;
  const at = new Date(dueAt.length === 10 ? `${dueAt}T23:59:59` : dueAt);
  if (Number.isNaN(at.getTime())) return Number.POSITIVE_INFINITY;
  const startOfToday = new Date(now.getFullYear(), now.getMonth(), now.getDate());
  const startOfDue = new Date(at.getFullYear(), at.getMonth(), at.getDate());
  return Math.round((startOfDue.getTime() - startOfToday.getTime()) / 86_400_000);
}

/**
 * The loans severity test for this lane, in one place: a genuinely overdue
 * return is RED, a return coming due is BLUSH, a returned loan is GREEN, and
 * each state carries a word AND an icon, so colour is never the only signal
 * (the pack states this twice for loans, and once in the brief).
 */
function LoanDueState({
  loan,
  now,
}: {
  loan: components["schemas"]["ClientLoanView"];
  now: Date;
}): ReactNode {
  if (loan.status === "returned" || loan.returned_at != null) {
    return <ReturnedMark label="Returned" />;
  }
  if (loan.overdue) {
    const days = daysUntilDue(loan.expected_return_at, now);
    return (
      <OverdueMark
        label={days === 0 ? "Overdue today" : `Overdue ${Math.abs(days)}d`}
        testId={`loans-overdue-${loan.id}`}
      />
    );
  }
  const days = daysUntilDue(loan.expected_return_at, now);
  if (days <= DUE_SOON_DAYS) {
    return (
      <DueSoonMark
        label={days === 0 ? "Due today" : days === 1 ? "Due tomorrow" : `Due in ${days}d`}
        testId={`loans-due-soon-${loan.id}`}
      />
    );
  }
  return (
    <span style={{ color: "var(--m-text-secondary)" }}>
      {Number.isFinite(days) ? `Due in ${days}d` : "No return date"}
    </span>
  );
}

const CONDITIONS = [
  { value: "good", label: "Good" },
  { value: "fair", label: "Fair" },
  { value: "damaged", label: "Damaged" },
] as const;

/** Where a returned unit goes; empty = back to the class it was issued from. */
const RETURN_DISPOSITIONS = [
  { value: "issued", label: "Back where it came from" },
  { value: "sale_stock", label: "Sale stock" },
  { value: "pool", label: "Rental pool" },
  { value: "refurbishment", label: "Refurbishment" },
  { value: "ewaste", label: "E-waste" },
] as const;

interface LoanItemRow {
  key: number;
  itemId: string;
  serialId: string;
}

function idPrefix(id: string): string {
  return `${id.slice(0, 8)}…`;
}

export default function StockLoansPage(): ReactNode {
  const auth = useRequireAuth();

  const [loans, setLoans] = useState<ClientLoanDetailResponse[] | null>(null);
  const [items, setItems] = useState<StockItemView[]>([]);
  const [locations, setLocations] = useState<StockLocationView[]>([]);
  const [clients, setClients] = useState<{ id: string; name: string }[]>([]);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  const [clientFilter, setClientFilter] = useState("");
  const [statusFilter, setStatusFilter] = useState<"all" | "open" | "returned">("all");
  const [overdueOnly, setOverdueOnly] = useState(false);
  const [clauses, setClauses] = useState<FilterClause[]>([]);
  const [selected, setSelected] = useState<string[]>([]);
  const router = useRouter();

  const [issueOpen, setIssueOpen] = useState(false);
  const [issueClientId, setIssueClientId] = useState("");
  const [issueExpected, setIssueExpected] = useState(dateInputValue(7));
  const [issueRows, setIssueRows] = useState<LoanItemRow[]>([{ key: 1, itemId: "", serialId: "" }]);
  const [issueNextKey, setIssueNextKey] = useState(2);
  const [issueSerialOptions, setIssueSerialOptions] = useState<Record<number, StockSerialView[]>>({});
  const [issueAgreement, setIssueAgreement] = useState("");
  const [isLease, setIsLease] = useState(false);
  const [leaseCycle, setLeaseCycle] = useState("monthly");
  const [leaseCost, setLeaseCost] = useState("");
  const [leaseCurrency, setLeaseCurrency] = useState("USD");
  const [issueNotes, setIssueNotes] = useState("");
  const [issueError, setIssueError] = useState<string | null>(null);
  const [issueBusy, setIssueBusy] = useState(false);

  const [returnLoan, setReturnLoan] = useState<ClientLoanDetailResponse | null>(null);
  const [returnDispositions, setReturnDispositions] = useState<Record<string, string>>({});
  const [returnDamage, setReturnDamage] = useState<Record<string, string>>({});
  const [returnDamageNote, setReturnDamageNote] = useState<Record<string, string>>({});
  const [returnConditions, setReturnConditions] = useState<Record<string, string>>({});
  const [returnNotes, setReturnNotes] = useState("");
  const [returnLocationId, setReturnLocationId] = useState("");
  const [returnError, setReturnError] = useState<string | null>(null);
  const [returnBusy, setReturnBusy] = useState(false);

  const refresh = useCallback(async (): Promise<void> => {
    const loansRes = await api.api.GET("/api/v1/client-loans", {
      params: {
        query: {
          status: statusFilter === "all" ? undefined : statusFilter,
          client_id: clientFilter === "" ? undefined : clientFilter,
          overdue_only: overdueOnly ? true : undefined,
          limit: 500,
        },
      },
    });
    if (loansRes.data === undefined) {
      setLoadError("Could not load the loan register — try reloading.");
      return;
    }
    setLoans(loansRes.data);
    const [itemsRes, locationsRes, clientsRes] = await Promise.all([
      getStockItems({ limit: 500 }),
      api.api.GET("/api/v1/stock-locations", { params: { query: {} } }),
      getClients(),
    ]);
    setItems(itemsRes.data ?? []);
    setLocations(locationsRes.data ?? []);
    setClients((clientsRes.data ?? []).map((client) => ({ id: client.id, name: client.name })));
  }, [clientFilter, statusFilter, overdueOnly]);

  useEffect(() => {
    if (auth.status !== "authed") return;
    void refresh();
  }, [auth.status, refresh]);

  const clientName = useMemo(() => {
    const map = new Map(clients.map((client) => [client.id, client.name]));
    return (id: string | null | undefined): string => (id == null ? "—" : (map.get(id) ?? idPrefix(id)));
  }, [clients]);

  const itemName = useMemo(() => {
    const map = new Map(items.map((item) => [item.id, item.name]));
    return (id: string | null | undefined): string => (id == null ? "—" : (map.get(id) ?? idPrefix(id)));
  }, [items]);

  const openLines = useMemo(
    () => (returnLoan === null ? [] : returnLoan.lines.filter((line) => line.returned_at == null)),
    [returnLoan],
  );
  const returnNeedsLocation = openLines.some((line) => line.from_stock);

  function summaryOf(detail: ClientLoanDetailResponse): string {
    const count = detail.lines.length;
    const names: string[] = [];
    for (const line of detail.lines) {
      if (line.stock_item_id != null) {
        const name = itemName(line.stock_item_id);
        if (!names.includes(name)) names.push(name);
      }
    }
    const noun = count === 1 ? "item" : "items";
    if (names.length === 0) return `${count} ${noun}`;
    return `${count} ${noun} — ${names.slice(0, 2).join(", ")}${names.length > 2 ? ` +${names.length - 2}` : ""}`;
  }

  function openIssue(): void {
    setIssueClientId(clientFilter);
    setIssueExpected(dateInputValue(7));
    setIssueRows([{ key: 1, itemId: "", serialId: "" }]);
    setIssueNextKey(2);
    setIssueSerialOptions({});
    setIssueAgreement("");
    setIsLease(false);
    setLeaseCycle("monthly");
    setLeaseCost("");
    setLeaseCurrency("USD");
    setIssueNotes("");
    setIssueError(null);
    setIssueOpen(true);
  }

  function loadIssueSerials(row: LoanItemRow, itemId: string): void {
    if (itemId === "") return;
    void (async () => {
      const { data } = await api.api.GET("/api/v1/stock-items/{id}/serials", {
        params: { path: { id: itemId }, query: { status: "in_stock", limit: 100 } },
      });
      setIssueSerialOptions((cur) => ({ ...cur, [row.key]: data ?? [] }));
    })();
  }

  function setIssueRow(key: number, patch: Partial<LoanItemRow>): void {
    setIssueRows((cur) => cur.map((row) => (row.key === key ? { ...row, ...patch } : row)));
  }

  async function submitIssue(): Promise<void> {
    setIssueError(null);
    if (issueClientId === "") {
      setIssueError("Pick a client.");
      return;
    }
    if (issueExpected === "") {
      setIssueError("Pick an expected return date.");
      return;
    }
    const chosen = issueRows.filter((row) => row.itemId !== "");
    if (chosen.length === 0) {
      setIssueError("Add at least one stock item.");
      return;
    }
    const missingSerial = chosen.find((row) => {
      const item = items.find((candidate) => candidate.id === row.itemId);
      return item?.kind === "serialized" && row.serialId === "";
    });
    if (missingSerial !== undefined) {
      setIssueError(`Pick the serial unit for ${itemName(missingSerial.itemId)}.`);
      return;
    }
    const leaseCostMinor =
      isLease && leaseCost.trim() !== ""
        ? parseMajorToMinor(leaseCost, leaseCurrency)
        : null;
    if (isLease && leaseCost.trim() !== "" && (leaseCostMinor === null || Number.isNaN(leaseCostMinor))) {
      setIssueError("Lease cost must be a number.");
      return;
    }
    setIssueBusy(true);
    const result = await runEnvelopeMutation({
      describe: "Issue client loan",
      buildBody: (base) => ({
        client_id: issueClientId,
        expected_return_at: issueExpected,
        items: chosen.map((row) => ({
          stock_item_id: row.itemId,
          serial_id: row.serialId === "" ? null : row.serialId,
        })),
        agreement_ref: issueAgreement.trim() === "" ? null : issueAgreement.trim(),
        is_lease: isLease,
        lease_cycle: isLease ? leaseCycle : null,
        lease_cost_minor: leaseCostMinor,
        lease_currency: isLease ? leaseCurrency : null,
        notes: issueNotes.trim() === "" ? null : issueNotes,
        ...base,
      }),
      optimistic: () => {},
      revert: () => {},
      request: (client, body) =>
        client.POST("/api/v1/client-loans", { body: body as components["schemas"]["IssueLoanRequest"] }),
      versions: (data) => [[data.loan.id, data.mutation.version]],
    });
    setIssueBusy(false);
    if (result.ok === false) {
      setIssueError(rejectionText(result, "The loan was refused."));
      return;
    }
    setIssueOpen(false);
    setNotice("Loan issued.");
    await refresh();
  }

  function openReturn(detail: ClientLoanDetailResponse): void {
    setReturnLoan(detail);
    setReturnDispositions({});
    setReturnDamage({});
    setReturnDamageNote({});
    const conditions: Record<string, string> = {};
    for (const line of detail.lines) {
      if (line.returned_at == null) conditions[line.id] = "good";
    }
    setReturnConditions(conditions);
    setReturnNotes("");
    setReturnLocationId("");
    setReturnError(null);
  }

  function lineLabel(line: ClientLoanLineView): string {
    const item = line.stock_item_id == null ? "stock item" : itemName(line.stock_item_id);
    if (line.serial_id == null) return item;
    return `${item} · serial ${idPrefix(line.serial_id)}`;
  }

  async function submitReturn(): Promise<void> {
    const detail = returnLoan;
    if (detail === null) return;
    setReturnError(null);
    if (openLines.length === 0) {
      setReturnError("Every device on this loan is already back.");
      return;
    }
    if (returnNeedsLocation && returnLocationId === "") {
      setReturnError("Pick where the stock-sourced units land.");
      return;
    }
    const damageCurrency = detail.loan.lease_currency ?? "USD";
    const badDamage = openLines.find((line) => {
      const raw = returnDamage[line.id];
      if (raw === undefined || raw.trim() === "") return false;
      const minor = parseMajorToMinor(raw, damageCurrency);
      return !Number.isFinite(minor) || minor <= 0;
    });
    if (badDamage !== undefined) {
      setReturnError("A damage charge must be a positive amount.");
      return;
    }
    const noteWithoutCharge = openLines.find((line) => {
      const note = (returnDamageNote[line.id] ?? "").trim();
      const amount = (returnDamage[line.id] ?? "").trim();
      return note !== "" && amount === "";
    });
    if (noteWithoutCharge !== undefined) {
      setReturnError("A damage note needs a damage charge; the note is stored with the charge.");
      return;
    }
    setReturnBusy(true);
    const result = await runEnvelopeMutation({
      describe: "Return client loan",
      entityId: detail.loan.id,
      buildBody: (base) => ({
        lines: openLines.map((line) => {
          const rawDamage = returnDamage[line.id] ?? "";
          const damage =
            rawDamage.trim() === ""
              ? null
              : parseMajorToMinor(rawDamage, damageCurrency);
          const disposition = returnDispositions[line.id] ?? "issued";
          const note = (returnDamageNote[line.id] ?? "").trim();
          return {
            line_id: line.id,
            return_condition: returnConditions[line.id] ?? null,
            disposition: disposition === "issued" ? null : disposition,
            damage_charge_minor: damage,
            damage_note: note === "" ? null : note,
          };
        }),
        notes: returnNotes.trim() === "" ? null : returnNotes,
        to_location_id: returnLocationId === "" ? null : returnLocationId,
        ...base,
      }),
      optimistic: () => {},
      revert: () => {},
      request: (client, body) =>
        client.POST("/api/v1/client-loans/{id}/return", {
          params: { path: { id: detail.loan.id } },
          body: body as components["schemas"]["ReturnLoanRequest"],
        }),
      versions: (data) => [[data.loan.id, data.mutation.version]],
    });
    setReturnBusy(false);
    if (result.ok === false) {
      setReturnError(rejectionText(result, "The return was refused."));
      return;
    }
    setReturnLoan(null);
    setNotice("Loan returned.");
    await refresh();
  }

  if (loans === null && loadError === null) return <Spinner />;

  const list = loans ?? [];
  const now = new Date();
  const overdueCount = list.filter((detail) => detail.loan.overdue).length;
  const dueSoonCount = list.filter(
    (detail) => !detail.loan.overdue && detail.loan.status === "open" && daysUntilDue(detail.loan.expected_return_at, now) <= DUE_SOON_DAYS,
  ).length;
  const filterOverdueOnly = clauses.some((clause) => clause.field === "overdue" && clause.value === "yes");
  const dueSoonOnly = clauses.some((clause) => clause.field === "due" && clause.value === "soon");
  const rows = list.filter((detail) => {
    if (filterOverdueOnly && !detail.loan.overdue) return false;
    if (dueSoonOnly && (detail.loan.overdue || daysUntilDue(detail.loan.expected_return_at, now) > DUE_SOON_DAYS)) return false;
    for (const clause of clauses) {
      if (clause.field === "client" && detail.loan.client_id !== clause.value) return false;
      if (clause.field === "status" && detail.loan.status !== clause.value) return false;
      if (clause.field === "lease" && (clause.value === "yes") !== detail.loan.is_lease) return false;
    }
    return true;
  });

  return (
    <>
      {/* The write feedback the board asks for: an issued loan, a completed
          return, a rejected one. Set by every mutation path; the surface's
          own footer proves the write, the words here name it. */}
      {notice !== null && (
        <p className="text-xs" role="status" style={{ color: "var(--m-status-success-fg)" }} data-testid="loans-notice">
          {notice}
        </p>
      )}
      <LedgerSurface
      surface="stock-loans"
      testId="loans-ledger"
      title="Client loans"
      subnav={<SurfaceSubnav setId="stock-tools" />}
      subtitle="Devices and tools that left stock on a client agreement. Returns land back in a chosen location."
      shortcuts={[
        {
          key: "overdue",
          label: "Overdue",
          count: overdueCount,
          tone: "red",
          active: filterOverdueOnly,
          onClick: () =>
            setClauses((cur) =>
              cur.some((clause) => clause.field === "overdue")
                ? cur.filter((clause) => clause.field !== "overdue")
                : [...cur, { id: "overdue", field: "overdue", op: "eq", value: "yes" }],
            ),
        },
        {
          key: "due-soon",
          label: "Due soon",
          count: dueSoonCount,
          tone: "blush",
          active: dueSoonOnly,
          onClick: () =>
            setClauses((cur) =>
              cur.some((clause) => clause.field === "due")
                ? cur.filter((clause) => clause.field !== "due")
                : [...cur, { id: "due", field: "due", op: "eq", value: "soon" }],
            ),
        },
      ]}
      headerAction={
        <Button onClick={openIssue} data-testid="loans-issue-open">
          Issue loan
        </Button>
      }
      views={LOAN_VIEWS}
      activeView="loans"
      onViewChange={(id) => {
        if (id === "ledger") router.push("/stock");
        if (id === "tools") router.push("/stock/tools");
      }}
      columns={LOAN_COLUMNS}
      filterFields={LOAN_FILTERS}
      filterClauses={clauses}
      onFilterChange={setClauses}
      rowCount={rows.length}
      rowsShown={rows.length}
      onExport={(request) => {
        const stamp = new Date().toISOString().slice(0, 10);
        downloadCsv(
          csvFileName("client-loans", stamp),
          request.columns,
          rows.map((detail) => ({
            client: clientName(detail.loan.client_id),
            items: summaryOf(detail),
            out: detail.loan.out_at.slice(0, 10),
            expected: detail.loan.expected_return_at,
            state: detail.loan.overdue ? "overdue" : detail.loan.status,
            lease: detail.loan.is_lease ? "lease" : "",
          })),
        );
      }}
      selectedIds={selected}
      onToggleRow={(id, isSelected) =>
        setSelected((cur) => (isSelected ? [...cur, id] : cur.filter((row) => row !== id)))
      }
      onToggleAll={(isSelected) => setSelected(isSelected ? rows.map((d) => d.loan.id) : [])}
      allSelected={rows.length > 0 && selected.length === rows.length}
      someSelected={selected.length > 0 && selected.length < rows.length}
      bulkActions={[
        {
          key: "return",
          label: "Return",
          icon: <ReturnIcon />,
          disabled: selected.length !== 1,
          title: "Record the return of one loan",
          onClick: () => {
            const only = rows.find((detail) => detail.loan.id === selected[0]);
            if (only != null) openReturn(only);
          },
        },
      ]}
      onClearSelection={() => setSelected([])}
      emptyMessage={
        clauses.length > 0
          ? "No loans match these filters."
          : "No loans out. Issue a loan to send stock to a client."
      }
      errorMessage={actionError}
    >
      {(columns) =>
        rows.map((detail) => (
          <LedgerRow
            key={detail.loan.id}
            id={detail.loan.id}
            selected={selected.includes(detail.loan.id)}
            selectable
            onToggle={(rowId, isSelected) =>
              setSelected((cur) => (isSelected ? [...cur, rowId] : cur.filter((id) => id !== rowId)))
            }
            columns={columns}
            selectLabel={`Select the loan for ${clientName(detail.loan.client_id)}`}
            testId={`loans-row-${detail.loan.id}`}
            cells={{
              client: (
                <span className="flex items-center gap-1.5">
                  <Link href={`/clients/${detail.loan.client_id}`} style={{ color: "var(--m-text)" }}>
                    {clientName(detail.loan.client_id)}
                  </Link>
                  {detail.loan.is_lease ? <Badge tone="neutral">lease</Badge> : null}
                </span>
              ),
              items: summaryOf(detail),
              out: (
 <span className="text-xs tabular-nums" style={{ color: "var(--m-text-secondary)" }}>
                  {detail.loan.out_at.slice(0, 10)}
                </span>
              ),
              expected: (
 <span className="text-xs tabular-nums" style={{ color: "var(--m-text-secondary)" }}>
                  {detail.loan.expected_return_at.slice(0, 10)}
                </span>
              ),
              state: <LoanDueState loan={detail.loan} now={now} />,
              actions:
                detail.loan.status === "open" ? (
                  <Button
                    size="sm"
                    variant="secondary"
                    onClick={() => openReturn(detail)}
                    data-testid={`loans-return-${detail.loan.id}`}
                  >
                    Return
                  </Button>
                ) : (
                  <ReturnedMark label="Returned" testId={`loans-returned-${detail.loan.id}`} />
                ),
            }}
          />
        ))
      }
    </LedgerSurface>
      <Dialog open={issueOpen} onOpenChange={setIssueOpen}>
        <DialogContent title="Issue loan" data-testid="loans-issue-dialog">
          <div className="grid gap-3 overflow-auto p-1" style={{ maxHeight: "80vh" }}>
            <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
              <div className="grid gap-1">
                <Label htmlFor="loan-client">Client</Label>
                <Select value={issueClientId} onValueChange={setIssueClientId}>
                  <SelectTrigger id="loan-client" data-testid="loans-issue-client">
                    <SelectValue placeholder="Pick a client" />
                  </SelectTrigger>
                  <SelectContent>
                    {clients.map((client) => (
                      <SelectItem key={client.id} value={client.id}>
                        {client.name}
                      </SelectItem>
                    ))}
                  </SelectContent>
                </Select>
              </div>
              <div className="grid gap-1">
                <Label htmlFor="loan-expected">Expected return</Label>
                <Input
                  id="loan-expected"
                  type="date"
                  value={issueExpected}
                  onChange={(e) => setIssueExpected(e.target.value)}
                  data-testid="loans-issue-expected"
                />
              </div>
            </div>

            <div className="grid gap-2">
              {issueRows.map((row, index) => {
                const item = items.find((candidate) => candidate.id === row.itemId);
                const serialized = item?.kind === "serialized";
                return (
                  <div
                    key={row.key}
                    className="grid gap-2 border p-2"
                    style={{ borderColor: "var(--m-border)" }}
                    data-testid={`loans-issue-item-row-${row.key}`}
                  >
                    <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
                      <div className="grid gap-1">
                        <Label htmlFor={`loan-item-${row.key}`}>Stock item {index + 1}</Label>
                        <Select
                          value={row.itemId}
                          onValueChange={(value) => {
                            setIssueRow(row.key, { itemId: value, serialId: "" });
                            loadIssueSerials(row, value);
                          }}
                        >
                          <SelectTrigger id={`loan-item-${row.key}`} data-testid={`loans-issue-item-${row.key}`}>
                            <SelectValue placeholder="Pick a stock item" />
                          </SelectTrigger>
                          <SelectContent>
                            {items.map((candidate) => (
                              <SelectItem key={candidate.id} value={candidate.id}>
                                {candidate.name}
                                {candidate.kind === "serialized" ? " (serialized)" : ""}
                              </SelectItem>
                            ))}
                          </SelectContent>
                        </Select>
                      </div>
                      {serialized && (
                        <div className="grid gap-1">
                          <Label htmlFor={`loan-serial-${row.key}`}>Serial unit</Label>
                          <Select value={row.serialId} onValueChange={(value) => setIssueRow(row.key, { serialId: value })}>
                            <SelectTrigger id={`loan-serial-${row.key}`} data-testid={`loans-issue-serial-${row.key}`}>
                              <SelectValue placeholder="Pick an in-stock unit" />
                            </SelectTrigger>
                            <SelectContent>
                              {(issueSerialOptions[row.key] ?? []).map((serial) => (
                                <SelectItem key={serial.id} value={serial.id}>
                                  {serial.serial_number}
                                </SelectItem>
                              ))}
                            </SelectContent>
                          </Select>
                        </div>
                      )}
                    </div>
                    <div className="flex justify-end">
                      <Button
                        size="sm"
                        variant="ghost"
                        disabled={issueRows.length === 1}
                        onClick={() => setIssueRows((cur) => cur.filter((candidate) => candidate.key !== row.key))}
                        data-testid={`loans-issue-remove-${row.key}`}
                      >
                        Remove
                      </Button>
                    </div>
                  </div>
                );
              })}
              <Button
                size="sm"
                variant="secondary"
                className="w-fit"
                onClick={() => {
                  setIssueRows((cur) => [...cur, { key: issueNextKey, itemId: "", serialId: "" }]);
                  setIssueNextKey((key) => key + 1);
                }}
                data-testid="loans-issue-add-item"
              >
                Add item
              </Button>
            </div>

            <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
              <div className="grid gap-1">
                <Label htmlFor="loan-agreement">Agreement ref (optional)</Label>
                <Input
                  id="loan-agreement"
                  value={issueAgreement}
                  onChange={(e) => setIssueAgreement(e.target.value)}
                  data-testid="loans-issue-agreement"
                />
              </div>
              <div className="grid gap-1">
                <Label htmlFor="loan-notes">Notes</Label>
                <Input
                  id="loan-notes"
                  value={issueNotes}
                  onChange={(e) => setIssueNotes(e.target.value)}
                  data-testid="loans-issue-notes"
                />
              </div>
            </div>

            <label className="flex items-center gap-2 text-xs" style={{ color: "var(--m-text-secondary)" }}>
              <Checkbox
                checked={isLease}
                onCheckedChange={(value) => setIsLease(value === true)}
                data-testid="loans-issue-lease"
              />
              Lease terms
            </label>
            {isLease && (
              <div className="grid grid-cols-1 gap-2 sm:grid-cols-3">
                <div className="grid gap-1">
                  <Label htmlFor="loan-cycle">Cycle</Label>
                  <Select value={leaseCycle} onValueChange={setLeaseCycle}>
                    <SelectTrigger id="loan-cycle" data-testid="loans-issue-lease-cycle">
                      <SelectValue />
                    </SelectTrigger>
                    <SelectContent>
                      <SelectItem value="monthly">Monthly</SelectItem>
                      <SelectItem value="quarterly">Quarterly</SelectItem>
                      <SelectItem value="annual">Annual</SelectItem>
                    </SelectContent>
                  </Select>
                </div>
                <div className="grid gap-1">
                  <Label htmlFor="loan-cost">Cost (major)</Label>
                  <Input
                    id="loan-cost"
                    inputMode="decimal"
                    value={leaseCost}
                    onChange={(e) => setLeaseCost(e.target.value)}
                    data-testid="loans-issue-lease-cost"
                  />
                </div>
                <div className="grid gap-1">
                  <Label htmlFor="loan-currency">Currency</Label>
                  <Input
                    id="loan-currency"
                    value={leaseCurrency}
                    maxLength={3}
                    onChange={(e) => setLeaseCurrency(e.target.value.toUpperCase())}
                    data-testid="loans-issue-lease-currency"
                  />
                </div>
              </div>
            )}
            <FieldHint>A serialized stock item needs its physical unit picked before the loan can go out.</FieldHint>

            {issueError !== null && <FieldError data-testid="loans-issue-error">{issueError}</FieldError>}
            <DialogActions>
              <Button variant="secondary" onClick={() => setIssueOpen(false)}>
                Cancel
              </Button>
              <Button disabled={issueBusy} onClick={() => void submitIssue()} data-testid="loans-issue-save">
                {issueBusy ? "Issuing…" : "Issue loan"}
              </Button>
            </DialogActions>
          </div>
        </DialogContent>
      </Dialog>

      <Dialog
        open={returnLoan !== null}
        onOpenChange={(open) => {
          if (!open) setReturnLoan(null);
        }}
      >
        <DialogContent title="Return loan" data-testid="loans-return-dialog">
          <div className="grid gap-3 overflow-auto p-1" style={{ maxHeight: "80vh" }}>
            {returnLoan !== null && (
              <>
                <p className="text-sm" style={{ color: "var(--m-text-secondary)" }}>
                  {clientName(returnLoan.loan.client_id)} · {openLines.length} unit
                  {openLines.length === 1 ? "" : "s"} still out
                </p>
                <div className="grid gap-2">
                  {openLines.map((line) => (
                    <div
                      key={line.id}
                      className="grid gap-1 border p-2"
                      style={{ borderColor: "var(--m-border)" }}
                      data-testid={`loans-return-line-${line.id}`}
                    >
                      <p className="text-sm font-medium" style={{ color: "var(--m-text)" }}>
                        {lineLabel(line)}
                        {line.from_stock && (
                          <Badge tone="neutral" className="ml-1.5 text-xs">
                            from stock
                          </Badge>
                        )}
                      </p>
                      <div className="grid gap-1">
                        <Label htmlFor={`return-disposition-${line.id}`}>Where it goes</Label>
                        <Select
                          value={returnDispositions[line.id] ?? "issued"}
                          onValueChange={(value) =>
                            setReturnDispositions((cur) => ({ ...cur, [line.id]: value }))
                          }
                        >
                          <SelectTrigger
                            id={`return-disposition-${line.id}`}
                            aria-label={`Disposition for ${lineLabel(line)}`}
                            data-testid={`loans-return-disposition-${line.id}`}
                          >
                            <SelectValue />
                          </SelectTrigger>
                          <SelectContent>
                            {RETURN_DISPOSITIONS.map((disposition) => (
                              <SelectItem key={disposition.value} value={disposition.value}>
                                {disposition.label}
                              </SelectItem>
                            ))}
                          </SelectContent>
                        </Select>
                      </div>
                      {returnLoan.loan.is_lease ? (
                        <div className="flex gap-2">
                          <div className="w-32">
                            <Label htmlFor={`return-damage-${line.id}`}>
                              Damage charge{returnLoan.loan.lease_currency ? ` (${returnLoan.loan.lease_currency})` : ""}
                            </Label>
                            <Input
                              id={`return-damage-${line.id}`}
                              type="number"
                              min="0"
                              step={currencyStep(returnLoan.loan.lease_currency ?? "USD")}
                              value={returnDamage[line.id] ?? ""}
                              onChange={(e) =>
                                setReturnDamage((cur) => ({ ...cur, [line.id]: e.target.value }))
                              }
                              data-testid={`loans-return-damage-${line.id}`}
                            />
                          </div>
                          <div className="flex-1">
                            <Label htmlFor={`return-damage-note-${line.id}`}>Damage note</Label>
                            <Input
                              id={`return-damage-note-${line.id}`}
                              value={returnDamageNote[line.id] ?? ""}
                              onChange={(e) =>
                                setReturnDamageNote((cur) => ({ ...cur, [line.id]: e.target.value }))
                              }
                              data-testid={`loans-return-damage-note-${line.id}`}
                            />
                          </div>
                        </div>
                      ) : null}
                      <div className="grid gap-1">
                        <Label htmlFor={`return-condition-${line.id}`}>Condition</Label>
                        <Select
                          value={returnConditions[line.id] ?? "good"}
                          onValueChange={(value) =>
                            setReturnConditions((cur) => ({ ...cur, [line.id]: value }))
                          }
                        >
                          <SelectTrigger
                            id={`return-condition-${line.id}`}
                            aria-label={`Condition for ${lineLabel(line)}`}
                            data-testid={`loans-return-condition-${line.id}`}
                          >
                            <SelectValue />
                          </SelectTrigger>
                          <SelectContent>
                            {CONDITIONS.map((condition) => (
                              <SelectItem key={condition.value} value={condition.value}>
                                {condition.label}
                              </SelectItem>
                            ))}
                          </SelectContent>
                        </Select>
                      </div>
                    </div>
                  ))}
                </div>
                <div className="grid gap-1">
                  <Label htmlFor="return-location">
                    Return to location{returnNeedsLocation ? "" : " (optional)"}
                  </Label>
                  <Select value={returnLocationId} onValueChange={setReturnLocationId}>
                    <SelectTrigger id="return-location" data-testid="loans-return-location">
                      <SelectValue placeholder="Pick a location" />
                    </SelectTrigger>
                    <SelectContent>
                      {locations.map((location) => (
                        <SelectItem key={location.id} value={location.id}>
                          {location.name}
                        </SelectItem>
                      ))}
                    </SelectContent>
                  </Select>
                  <FieldHint>
                    {returnNeedsLocation
                      ? "Stock-sourced units need a location to land in."
                      : "Only stock-sourced units ride the ledger. A location is optional here."}
                  </FieldHint>
                </div>
                <div className="grid gap-1">
                  <Label htmlFor="return-notes">Notes</Label>
                  <Input
                    id="return-notes"
                    value={returnNotes}
                    onChange={(e) => setReturnNotes(e.target.value)}
                    data-testid="loans-return-notes"
                  />
                </div>
                {returnError !== null && <FieldError data-testid="loans-return-error">{returnError}</FieldError>}
                <DialogActions>
                  <Button variant="secondary" onClick={() => setReturnLoan(null)}>
                    Cancel
                  </Button>
                  <Button disabled={returnBusy || openLines.length === 0} onClick={() => void submitReturn()} data-testid="loans-return-save">
                    {returnBusy ? "Returning…" : "Return loan"}
                  </Button>
                </DialogActions>
              </>
            )}
          </div>
        </DialogContent>
      </Dialog>
    </>
  );
}