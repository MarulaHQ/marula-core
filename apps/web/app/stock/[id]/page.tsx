// /stock/{id} — one stock item: quantities per location, serials
// where-they-are-now, the movement ledger, and the tool checkout state
// (Wave 32 lane 4).
//
// Purpose: the traceability surface for a single item. Every number here
// comes from a read model (on-hand, serials, movements, checkouts); the
// writes are the same envelope mutations the board uses — a movement through
// MovementDialog, thresholds per location, an edit, an archive, and a tool
// check-in.
//
// Non-purpose: no purchase receiving (PO detail owns that), no kit
// management or checkout creation (the tools board owns those).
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
  SurfaceFooter,
  Table,
  Td,
  Th,
  Tr,
} from "@marula-core/ui";
import { formatInTimeZone } from "@marula-core/ui";
import type { components } from "@marula-core/sdk";
import Link from "next/link";
import { useParams } from "next/navigation";
import { useCallback, useEffect, useMemo, useState, type ReactNode } from "react";

import { CheckInDialog } from "../../../components/stock/check-in-dialog";
import { MassField } from "../../../components/stock/mass-field";
import { MovementDialog, type MovementKind } from "../../../components/stock/movement-dialog";
import { ReverseUseDialog } from "../../../components/stock/reverse-use-dialog";
import {
  DueSoonMark,
  NeutralMark,
  OverdueMark,
  ReturnedMark,
} from "../../../components/assets-stock/ledger-marks";
import {
  RecordFrame,
  RecordRow,
  RecordSection,
  SummaryCard,
} from "../../../components/records/record-frame";
import { LabelPrintButton } from "../../../components/labels/label-print-button";
import { api, useRequireAuth } from "../../../lib/api";
import { runEnvelopeMutation } from "../../../lib/envelope-write";
import { rejectionText } from "../../../lib/error-copy";
import { money } from "../../../lib/format";
import {
  duePhrase,
  formatQtyMilli,
  formatSignedQty,
  movementLabel,
  parseQtyToMilli,
  reversalBlockedLabel,
  serialStatusLabel,
  serialStatusTone,
} from "../../../lib/stock-format";
import { useTimeFormat } from "../../../lib/use-time-format";
import { formatMassView, resolveMassEdit } from "../../../lib/mass";
import { useOrgWeightUnit } from "../../../lib/use-org-weight-unit";
import {
  getClients,
  getOrgUsers,
  useDirectoryInvalidation,
  useLatestRequest,
} from "../../../lib/directory-cache";

type StockItemView = components["schemas"]["StockItemView"];
type StockLocationView = components["schemas"]["StockLocationView"];
type StockMovementView = components["schemas"]["StockMovementView"] & {
  project_id?: string | null;
};
type StockSerialView = components["schemas"]["StockSerialView"];
type OnHandRow = components["schemas"]["OnHandRow"];
type ToolSerialWhereaboutsView = components["schemas"]["ToolSerialWhereaboutsView"];
type ToolCheckoutDetailResponse = components["schemas"]["ToolCheckoutDetailResponse"];

interface EditForm {
  name: string;
  sku: string;
  partNumber: string;
  unit: string;
  weight: string;
  isTool: boolean;
  active: boolean;
}

function idPrefix(id: string): string {
  return `${id.slice(0, 8)}…`;
}

function parseThresholdValue(text: string): number | null | "invalid" {
  const trimmed = text.trim();
  if (trimmed === "") return null;
  const parsed = parseQtyToMilli(trimmed);
  return parsed === null ? "invalid" : parsed;
}

export default function StockItemDetailPage(): ReactNode {
  const { timeZone } = useTimeFormat();
  const auth = useRequireAuth();
  const { unit: weightUnit, status: weightStatus } = useOrgWeightUnit(auth.status === "authed");
  const params = useParams<{ id: string }>();
  const itemId = params.id;

  const [item, setItem] = useState<StockItemView | null>(null);
  const [onHand, setOnHand] = useState<OnHandRow[]>([]);
  const [serials, setSerials] = useState<StockSerialView[]>([]);
  const [whereabouts, setWhereabouts] = useState<ToolSerialWhereaboutsView[]>([]);
  const [movements, setMovements] = useState<StockMovementView[]>([]);
  const [locations, setLocations] = useState<StockLocationView[]>([]);
  const [clients, setClients] = useState<{ id: string; name: string }[]>([]);
  const [ticketOptions, setTicketOptions] = useState<{ id: string; label: string }[]>([]);
  const [checkouts, setCheckouts] = useState<ToolCheckoutDetailResponse[]>([]);
  const [actorNames, setActorNames] = useState<Map<string, string>>(new Map());
  const [loadError, setLoadError] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const [movementOpen, setMovementOpen] = useState(false);
  const [movementKind, setMovementKind] = useState<MovementKind>("receive");
  const [reverseMovement, setReverseMovement] = useState<StockMovementView | null>(null);

  const [editOpen, setEditOpen] = useState(false);
  const [editBefore, setEditBefore] = useState<StockItemView | null>(null);
  const [form, setForm] = useState<EditForm>({ name: "", sku: "", partNumber: "", unit: "", weight: "", isTool: false, active: true });
  const [editWeightDirty, setEditWeightDirty] = useState(false);
  const [formError, setFormError] = useState<string | null>(null);
  const [formBusy, setFormBusy] = useState(false);

  const [thresholdRow, setThresholdRow] = useState<OnHandRow | null>(null);
  const [thresholdMin, setThresholdMin] = useState("");
  const [thresholdMax, setThresholdMax] = useState("");
  const [thresholdReorder, setThresholdReorder] = useState("");
  const [thresholdError, setThresholdError] = useState<string | null>(null);
  const [thresholdBusy, setThresholdBusy] = useState(false);

  const [checkinId, setCheckinId] = useState<string | null>(null);

  const { begin: beginActorNames, isCurrent: actorNamesCurrent } = useLatestRequest();
  const loadActorNames = useCallback(async () => {
    const token = beginActorNames();
    const names = new Map<string, string>();
    const me = await api.api.GET("/api/v1/me");
    if (me.data !== undefined) names.set(me.data.user_id, me.data.display_name);
    const dir = await getOrgUsers();
    if (dir.data !== undefined) {
      for (const member of dir.data.users) names.set(member.id, member.display_name);
    }
    if (actorNamesCurrent(token) && names.size > 0) setActorNames(names);
  }, [beginActorNames, actorNamesCurrent]);

  async function refresh(): Promise<void> {
    const itemRes = await api.api.GET("/api/v1/stock-items/{id}", { params: { path: { id: itemId } } });
    if (itemRes.data === undefined) {
      setLoadError("Could not load this stock item — try reloading.");
      return;
    }
    const loaded = itemRes.data;
    setItem(loaded);
    const [onHandRes, locationsRes, clientsRes, movementsRes, ticketsRes] = await Promise.all([
      api.api.GET("/api/v1/stock/on-hand", { params: { query: { item_id: itemId, limit: 200 } } }),
      api.api.GET("/api/v1/stock-locations", { params: { query: {} } }),
      getClients(),
      api.api.GET("/api/v1/stock-items/{id}/movements", {
        params: { path: { id: itemId }, query: { limit: 200 } },
      }),
      api.api.GET("/api/v1/tickets", { params: { query: { limit: 200 } } }),
    ]);
    setOnHand(onHandRes.data ?? []);
    setLocations(locationsRes.data ?? []);
    setClients((clientsRes.data ?? []).map((c) => ({ id: c.id, name: c.name })));
    setMovements((movementsRes.data ?? []) as StockMovementView[]);
    setTicketOptions(
      ((ticketsRes.data ?? []) as components["schemas"]["TicketWithFields"][])
        .filter((ticket) => ticket.category !== "closed")
        .map((ticket) => ({ id: ticket.id, label: `${ticket.number} · ${ticket.title}` })),
    );
    // Ledger "Who" reads as a person, not a uuid: the staff directory when
    // the viewer may read it, the caller's own name otherwise. A 403 only
    // means the id-prefix fallback stays.
    void loadActorNames();
    if (loaded.kind === "serialized") {
      const [serialsRes, whereRes] = await Promise.all([
        api.api.GET("/api/v1/stock-items/{id}/serials", {
          params: { path: { id: itemId }, query: { limit: 200 } },
        }),
        api.api.GET("/api/v1/stock-serials", {
          params: { query: { item_id: itemId, limit: 200 } },
        }),
      ]);
      setSerials(serialsRes.data ?? []);
      setWhereabouts(whereRes.data ?? []);
    } else {
      setSerials([]);
      setWhereabouts([]);
    }
    if (loaded.is_tool) {
      const checkoutsRes = await api.api.GET("/api/v1/tool-checkouts", {
        params: { query: { status: "open", limit: 200 } },
      });
      setCheckouts(
        (checkoutsRes.data ?? []).filter((row) =>
          row.lines.some((line) => line.stock_item_id === loaded.id),
        ),
      );
    } else {
      setCheckouts([]);
    }
  }

  useEffect(() => {
    if (auth.status !== "authed") return;
    void refresh();
  }, [auth.status, itemId]);

  useDirectoryInvalidation(
    "orgUsers",
    () => { void loadActorNames(); },
    auth.status === "authed",
  );

  const locationName = useMemo(() => {
    const map = new Map(locations.map((location) => [location.id, location.name]));
    return (id: string | null | undefined): string => {
      if (id == null) return "—";
      return map.get(id) ?? idPrefix(id);
    };
  }, [locations]);

  const clientName = useMemo(() => {
    const map = new Map(clients.map((client) => [client.id, client.name]));
    return (id: string | null | undefined): string => {
      if (id == null) return "—";
      return map.get(id) ?? idPrefix(id);
    };
  }, [clients]);

  const serialWhere = useMemo(
    () => new Map(whereabouts.map((row) => [row.id, row])),
    [whereabouts],
  );

  const serialLabels = useMemo(() => {
    const map: Record<string, string> = {};
    for (const serial of serials) map[serial.id] = serial.serial_number;
    return map;
  }, [serials]);

  const itemLabels = useMemo(() => {
    const map: Record<string, string> = {};
    if (item !== null) map[item.id] = item.name;
    return map;
  }, [item]);

  function openEdit(): void {
    if (item === null) return;
    setEditBefore(item);
    setForm({
      name: item.name,
      sku: item.sku ?? "",
      partNumber: item.part_number ?? "",
      unit: item.unit,
      weight: item.weight?.value ?? "",
      isTool: item.is_tool,
      active: item.active,
    });
    setEditWeightDirty(false);
    setFormError(null);
    setEditOpen(true);
  }

  async function saveEdit(): Promise<void> {
    const before = editBefore;
    if (before === null) return;
    setFormError(null);
    const name = form.name.trim();
    if (name === "") {
      setFormError("Name is required.");
      return;
    }
    const sku = form.sku.trim() === "" ? null : form.sku;
    const partNumber = form.partNumber.trim() === "" ? null : form.partNumber;
    const unit = form.unit.trim() === "" ? before.unit : form.unit.trim();
    // A prefilled MassView is already in the unit it was rendered with; use
    // that unit so an in-flight org-unit read can never parse kg/lb text as g.
    const editWeightUnit = before.weight?.unit ?? weightUnit;
    const weightEdit = resolveMassEdit(before.weight, form.weight, editWeightUnit, editWeightDirty);
    if (weightEdit.kind === "invalid") {
      setFormError(weightEdit.error);
      return;
    }
    setFormBusy(true);
    const result = await runEnvelopeMutation({
      describe: "Update stock item",
      entityId: before.id,
      buildBody: (base) => ({
        name,
        sku,
        part_number: partNumber,
        unit,
        active: form.active,
        ...(before.kind === "serialized" ? { is_tool: form.isTool } : {}),
        ...(weightEdit.kind === "set" ? { weight: weightEdit.input } : {}),
        ...(weightEdit.kind === "clear" ? { weight: null } : {}),
        ...base,
      }),
      optimistic: () =>
        setItem((cur) =>
          cur === null
            ? cur
            : {
                ...cur,
                name,
                sku,
                part_number: partNumber,
                unit,
                active: form.active,
                is_tool: before.kind === "serialized" ? form.isTool : cur.is_tool,
                updated_at: new Date().toISOString(),
              },
        ),
      revert: () => setItem(before),
      request: (client, body) =>
        client.PATCH("/api/v1/stock-items/{id}", {
          params: { path: { id: before.id } },
          body: body as components["schemas"]["UpdateStockItemRequest"],
        }),
      versions: (data) => [[data.id, data.mutation.version]],
    });
    setFormBusy(false);
    if (result.ok === false) {
      setFormError(rejectionText(result, "Could not save the item."));
      return;
    }
    setEditOpen(false);
    setNotice("Item saved.");
    await refresh();
  }

  async function setActive(active: boolean): Promise<void> {
    const current = item;
    if (current === null) return;
    setActionError(null);
    setBusy(true);
    const result = await runEnvelopeMutation({
      describe: active ? "Reactivate stock item" : "Archive stock item",
      entityId: current.id,
      buildBody: (base) => ({ active, ...base }),
      optimistic: () => setItem((cur) => (cur === null ? cur : { ...cur, active })),
      revert: () => setItem((cur) => (cur === null ? cur : { ...cur, active: current.active })),
      request: (client, body) =>
        client.PATCH("/api/v1/stock-items/{id}", {
          params: { path: { id: current.id } },
          body: body as components["schemas"]["UpdateStockItemRequest"],
        }),
      versions: (data) => [[data.id, data.mutation.version]],
    });
    setBusy(false);
    if (result.ok === false) {
      setActionError(
        `Could not ${active ? "reactivate" : "archive"} ${current.name}: ${rejectionText(result, "refused.")}`,
      );
      return;
    }
    setNotice(active ? "Item reactivated." : "Item archived.");
    await refresh();
  }

  function openThresholds(row: OnHandRow): void {
    setThresholdRow(row);
    setThresholdMin(row.min_qty_milli == null ? "" : formatQtyMilli(row.min_qty_milli, ""));
    setThresholdMax(row.max_qty_milli == null ? "" : formatQtyMilli(row.max_qty_milli, ""));
    setThresholdReorder(row.reorder_point_milli == null ? "" : formatQtyMilli(row.reorder_point_milli, ""));
    setThresholdError(null);
  }

  async function saveThresholds(): Promise<void> {
    const row = thresholdRow;
    if (row === null) return;
    setThresholdError(null);
    const min = parseThresholdValue(thresholdMin);
    const max = parseThresholdValue(thresholdMax);
    const reorder = parseThresholdValue(thresholdReorder);
    if (min === "invalid" || max === "invalid" || reorder === "invalid") {
      setThresholdError("Quantities must be numbers, or empty to clear a value.");
      return;
    }
    setThresholdBusy(true);
    const result = await runEnvelopeMutation({
      describe: "Set stock thresholds",
      buildBody: (base) => ({
        item_id: row.stock_item_id,
        location_id: row.stock_location_id,
        min_qty_milli: min,
        max_qty_milli: max,
        reorder_point_milli: reorder,
        ...base,
      }),
      optimistic: () => {},
      revert: () => {},
      request: (client, body) =>
        client.POST("/api/v1/stock/levels/thresholds", {
          body: body as components["schemas"]["ThresholdsRequest"],
        }),
    });
    setThresholdBusy(false);
    if (result.ok === false) {
      setThresholdError(rejectionText(result, "Could not save the thresholds."));
      return;
    }
    setThresholdRow(null);
    setNotice("Thresholds saved.");
    await refresh();
  }

  function serialWhereParts(serial: StockSerialView): ReactNode[] {
    const where = serialWhere.get(serial.id);
    const holder = where?.holder_user_id ?? null;
    const clientId = where?.client_id ?? serial.client_id ?? null;
    const locationId = serial.location_id ?? null;
    const location = where?.location_name ?? (locationId === null ? null : locationName(locationId));
    const parts: ReactNode[] = [];
    if (location !== null) parts.push(<span key="location">{location}</span>);
    if (holder !== null) {
      parts.push(
        <span key="holder">
          holder {actorNames.get(holder) ?? idPrefix(holder)}
        </span>,
      );
    }
    if (clientId !== null) {
      parts.push(
        <span key="client">
          client{" "}
          <Link href={`/clients/${clientId}`} style={{ color: "var(--m-status-info-fg)" }}>
            {clientName(clientId)}
          </Link>
        </span>,
      );
    }
    return parts;
  }

  async function recordCheckin(checkoutId: string): Promise<void> {
    setNotice(`Checkout ${idPrefix(checkoutId)} checked in.`);
    await refresh();
  }

  if (item === null && loadError === null) return <Spinner />;
  if (loadError !== null) return <EmptyState message={loadError} />;

  const itemValue = item as StockItemView;
  const serialized = itemValue.kind === "serialized";

  return (
    <div className="mx-auto grid w-full max-w-[1600px] gap-4 p-4 md:p-6">
      <RecordFrame
        context={
          <>
            <RecordSection label="Item">
              <p className="text-[16px] font-semibold">{itemValue.name}</p>
              <div className="mt-1.5 flex flex-wrap items-center gap-1.5">
                <Badge tone="neutral">{itemValue.kind}</Badge>
                <Badge tone="neutral">{itemValue.unit}</Badge>
                {itemValue.is_tool ? <Badge tone="neutral">tool</Badge> : null}
                {itemValue.active ? (
                  <ReturnedMark label="Active" testId="stock-detail-state" />
                ) : (
                  <NeutralMark label="Archived" testId="stock-detail-state" />
                )}
              </div>
            </RecordSection>

            <RecordSection label="Details">
              <RecordRow label="SKU">{itemValue.sku ?? "—"}</RecordRow>
              <RecordRow label="Part number">{itemValue.part_number ?? "—"}</RecordRow>
              <RecordRow label="Weight">{formatMassView(itemValue.weight)}</RecordRow>
              <RecordRow label="Last unit cost">
                {itemValue.last_unit_cost_minor == null
                  ? "—"
                  : money(itemValue.last_unit_cost_minor, itemValue.currency)}
              </RecordRow>
            </RecordSection>
          </>
        }
        content={
          <>
            {/* ---- breadcrumb and actions ---- */}
            <div className="flex flex-wrap items-center gap-2">
              <Link
                href="/stock"
                className="text-[13px] underline decoration-[var(--m-border)] underline-offset-2"
                style={{ color: "var(--m-text-secondary)" }}
              >
                Stock
              </Link>
              <span className="flex-1" />
              <LabelPrintButton purpose="stock_item" entityId={itemValue.id} entityLabel={itemValue.name} />
              <Button
                variant="secondary"
                onClick={() => {
                  setMovementKind("receive");
                  setMovementOpen(true);
                }}
                data-testid="stock-record-movement"
              >
                Record movement
              </Button>
              <Button
                variant="secondary"
                onClick={() => {
                  setMovementKind("consume");
                  setMovementOpen(true);
                }}
                data-testid="stock-dispatch"
              >
                Dispatch to ticket
              </Button>
              <Button variant="secondary" onClick={openEdit} data-testid="stock-edit">
                Edit
              </Button>
              {itemValue.active ? (
                <Button variant="ghost" disabled={busy} onClick={() => void setActive(false)} data-testid="stock-archive">
                  Archive
                </Button>
              ) : (
                <Button variant="ghost" disabled={busy} onClick={() => void setActive(true)} data-testid="stock-reactivate">
                  Reactivate
                </Button>
              )}
            </div>

            {/* ---- the title and its marks. This header does not change
                between sections, so the record never feels like it moved. ---- */}
            <div className="mt-2 m-ledger-header">
              <div className="m-ledger-title-row">
                <h1 className="m-ledger-title" data-testid="stock-detail-name">
                  {itemValue.name}
                </h1>
                <Badge tone="neutral">{itemValue.kind}</Badge>
                <Badge tone="neutral">{itemValue.unit}</Badge>
                {itemValue.is_tool ? <Badge tone="neutral">tool</Badge> : null}
                {itemValue.active ? (
                  <ReturnedMark label="Active" testId="stock-detail-state" />
                ) : (
                  <NeutralMark label="Archived" testId="stock-detail-state" />
                )}
              </div>
            </div>

      {actionError !== null && (
        <p className="text-xs" role="alert" style={{ color: "var(--m-status-danger-fg)" }} data-testid="stock-detail-error">
          {actionError}
        </p>
      )}
      {notice !== null && (
        <p className="text-xs" role="status" style={{ color: "var(--m-status-success-fg)" }} data-testid="stock-detail-notice">
          {notice}
        </p>
      )}

      <Card className="m-rise p-0" data-testid="stock-onhand-card">
        <div className="flex flex-wrap items-center justify-between gap-2 p-4 pb-2">
          <h2 className="text-sm font-semibold" style={{ color: "var(--m-text)" }}>
            Quantities per location
          </h2>
          <span className="text-xs" style={{ color: "var(--m-text-muted)" }}>
            min / reorder per row · low rows carry the warning tag
          </span>
        </div>
        <div className="overflow-x-auto">
          <Table data-testid="stock-onhand-table">
            <thead>
              <tr>
                <Th>Location</Th>
                <Th className="text-right">On hand</Th>
                <Th className="text-right">Min</Th>
                <Th className="text-right">Reorder</Th>
                <Th className="text-right">Max</Th>
                <Th>State</Th>
                <Th className="text-right">Actions</Th>
              </tr>
            </thead>
            <tbody>
              {onHand.map((row) => (
                <Tr key={row.stock_location_id} className="row-hover" data-testid={`stock-onhand-row-${row.stock_location_id}`}>
                  <Td>
                    <span style={{ color: "var(--m-text)" }}>{row.location_name}</span>
                    <span className="ml-1.5 text-xs" style={{ color: "var(--m-text-muted)" }}>
                      {row.location_kind}
                    </span>
                  </Td>
 <Td className="text-right text-sm tabular-nums" data-testid={`stock-onhand-qty-${row.stock_location_id}`}>
                    {formatQtyMilli(row.qty_milli, row.unit)}
                  </Td>
 <Td className="text-right text-sm tabular-nums" data-testid={`stock-onhand-min-${row.stock_location_id}`}>
                    {row.min_qty_milli == null ? "—" : formatQtyMilli(row.min_qty_milli, "")}
                  </Td>
 <Td className="text-right text-sm tabular-nums" data-testid={`stock-onhand-reorder-${row.stock_location_id}`}>
                    {row.reorder_point_milli == null ? "—" : formatQtyMilli(row.reorder_point_milli, "")}
                  </Td>
 <Td className="text-right text-sm tabular-nums">
                    {row.max_qty_milli == null ? "—" : formatQtyMilli(row.max_qty_milli, "")}
                  </Td>
                  <Td>
                    {row.low ? (
                      <Badge tone="warning">low</Badge>
                    ) : (
                      <Badge tone="success">ok</Badge>
                    )}
                  </Td>
                  <Td>
                    <div className="flex justify-end">
                      <Button
                        size="sm"
                        variant="secondary"
                        onClick={() => openThresholds(row)}
                        data-testid={`stock-thresholds-${row.stock_location_id}`}
                      >
                        Thresholds
                      </Button>
                    </div>
                  </Td>
                </Tr>
              ))}
              {onHand.length === 0 && (
                <Tr>
                  <Td>
                    <EmptyState message="No quantity rows yet. Record a receive movement to place this item somewhere." />
                  </Td>
                </Tr>
              )}
            </tbody>
          </Table>
        </div>
      </Card>

      {serialized && (
        <Card className="m-rise overflow-x-auto p-0" data-testid="stock-serials-card">
          <div className="p-4 pb-2">
            <h2 className="text-sm font-semibold" style={{ color: "var(--m-text)" }}>
              Serials — where each unit is now
            </h2>
          </div>
          <Table data-testid="stock-serials-table">
            <thead>
              <tr>
                <Th>Serial</Th>
                <Th>Status</Th>
                <Th>Where</Th>
                <Th>Due</Th>
                <Th className="text-right">Label</Th>
              </tr>
            </thead>
            <tbody>
              {serials.map((serial) => {
                const where = serialWhere.get(serial.id);
                const due = where?.due_at ?? where?.expected_return_at ?? null;
                const parts = serialWhereParts(serial);
                return (
                  <Tr key={serial.id} className="row-hover" data-testid={`stock-serial-row-${serial.id}`}>
                    <Td className="text-xs">{serial.serial_number}</Td>
                    <Td>
                      <Badge tone={serialStatusTone(serial.status)}>{serialStatusLabel(serial.status)}</Badge>
                    </Td>
                    <Td className="text-xs">
                      {parts.length === 0 ? (
                        <span style={{ color: "var(--m-text-muted)" }}>—</span>
                      ) : (
                        parts.map((part, index) => (
                          <span key={index}>
                            {index > 0 ? " · " : ""}
                            {part}
                          </span>
                        ))
                      )}
                    </Td>
                    <Td className="text-xs">
                      {due === null ? (
                        <span style={{ color: "var(--m-text-muted)" }}>—</span>
                      ) : (
                        <span className="flex items-center gap-1">
                          {duePhrase(due)}
                          {where?.overdue === true && <Badge tone="danger">overdue</Badge>}
                        </span>
                      )}
                    </Td>
                    <Td>
                      <div className="flex justify-end">
                        <LabelPrintButton
                          purpose="serialized_unit"
                          entityId={serial.id}
                          entityLabel={`${itemValue.name} · ${serial.serial_number}`}
                        />
                      </div>
                    </Td>
                  </Tr>
                );
              })}
              {serials.length === 0 && (
                <Tr>
                  <Td>
                    <EmptyState message="No serial units recorded for this item yet." />
                  </Td>
                </Tr>
              )}
            </tbody>
          </Table>
        </Card>
      )}

      {itemValue.is_tool && (
        <Card className="m-rise overflow-x-auto p-0" data-testid="stock-tool-checkouts-card">
          <div className="p-4 pb-2">
            <h2 className="text-sm font-semibold" style={{ color: "var(--m-text)" }}>
              Open checkouts
            </h2>
          </div>
          <Table data-testid="stock-tool-checkouts-table">
            <thead>
              <tr>
                <Th>Holder</Th>
                <Th className="text-right">Units out</Th>
                <Th>Due</Th>
                <Th className="text-right">Actions</Th>
              </tr>
            </thead>
            <tbody>
              {checkouts.map((row) => {
                const mine = row.lines.filter((line) => line.stock_item_id === itemValue.id);
                return (
                  <Tr key={row.checkout.id} className="row-hover" data-testid={`stock-checkout-${row.checkout.id}`}>
                    {/* The holder is a person, and the page already resolves
                        the org directory for the ledger's WHO column — the
                        checkout table reads the same names. */}
                    <Td className="text-xs">{actorNames.get(row.checkout.holder_user_id) ?? idPrefix(row.checkout.holder_user_id)}</Td>
 <Td className="text-right text-sm tabular-nums">{mine.length}</Td>
                    <Td className="text-xs">
                      <span className="flex items-center gap-1">
                        {duePhrase(row.checkout.due_at)}
                        {row.checkout.overdue && <Badge tone="danger">overdue</Badge>}
                      </span>
                    </Td>
                    <Td>
                      <div className="flex justify-end">
                        <Button
                          size="sm"
                          variant="secondary"
                          onClick={() => setCheckinId(row.checkout.id)}
                          data-testid={`stock-checkin-${row.checkout.id}`}
                        >
                          Check in
                        </Button>
                      </div>
                    </Td>
                  </Tr>
                );
              })}
              {checkouts.length === 0 && (
                <Tr>
                  <Td>
                    <EmptyState message="No open checkouts for this tool." />
                  </Td>
                </Tr>
              )}
            </tbody>
          </Table>
        </Card>
      )}

      <div className="m-ledger-card" data-testid="stock-ledger-card">
        <div className="m-ledger-table-wrap">
        <div className="m-ledger-subtitle" style={{ padding: "16px 16px 0" }}>
          <h2 className="m-ledger-title" style={{ fontSize: 16 }}>
            Movement history
          </h2>
        </div>
        <Table data-testid="stock-ledger-table">
          <thead>
            <tr>
              <Th>When</Th>
              <Th>Kind</Th>
              <Th className="text-right">Qty</Th>
              <Th>From → to</Th>
              <Th>Who</Th>
              <Th>Carrier / tracking</Th>
              <Th>Links</Th>
              <Th className="text-right">Cost</Th>
              <Th className="text-right">Action</Th>
            </tr>
          </thead>
          <tbody>
            {movements.map((movement) => (
              <Tr key={movement.id} className="row-hover" data-testid={`stock-ledger-row-${movement.id}`}>
                <Td className="whitespace-nowrap text-xs">{formatInTimeZone(movement.created_at, timeZone, "dayTime")}</Td>
                <Td className="text-xs">{movementLabel(movement.kind)}</Td>
 <Td className="text-right text-sm tabular-nums">
                  {formatSignedQty(movement.qty_milli, itemValue.unit)}
                </Td>
                <Td className="text-xs">
                  {locationName(movement.from_location_id)}
                  {" → "}
                  {locationName(movement.to_location_id)}
                </Td>
                <Td className="text-xs" title={movement.created_by ?? undefined}>
                  {movement.created_by == null
                    ? "—"
                    : (actorNames.get(movement.created_by) ?? idPrefix(movement.created_by))}
                </Td>
                <Td className="text-xs">
                  {movement.carrier == null && movement.tracking_ref == null ? (
                    <span style={{ color: "var(--m-text-muted)" }}>—</span>
                  ) : (
                    [movement.carrier, movement.tracking_ref].filter((part) => part != null).join(" · ")
                  )}
                </Td>
                <Td className="text-xs">
                  <span className="flex flex-wrap gap-1.5">
                    {movement.ticket_id != null && (
                      <Link
                        href={`/tickets/${movement.ticket_id}`}
                        style={{ color: "var(--m-status-info-fg)" }}
                        data-testid={`stock-ledger-ticket-${movement.id}`}
                      >
                        ticket
                      </Link>
                    )}
                    {movement.project_id != null && (
                      <Link
                        href={`/projects/${movement.project_id}`}
                        style={{ color: "var(--m-status-info-fg)" }}
                        data-testid={`stock-ledger-project-${movement.id}`}
                      >
                        project
                      </Link>
                    )}
                    {movement.client_id != null && (
                      <Link
                        href={`/clients/${movement.client_id}`}
                        style={{ color: "var(--m-status-info-fg)" }}
                        data-testid={`stock-ledger-client-${movement.id}`}
                      >
                        client
                      </Link>
                    )}
                    {movement.ticket_id == null &&
                      movement.project_id == null &&
                      movement.client_id == null && (
                        <span style={{ color: "var(--m-text-muted)" }}>—</span>
                      )}
                  </span>
                </Td>
 <Td className="text-right text-xs tabular-nums">
                  {movement.cost_minor == null ? (
                    <span style={{ color: "var(--m-text-muted)" }}>—</span>
                  ) : (
                    money(movement.cost_minor, movement.currency ?? itemValue.currency)
                  )}
                </Td>
                <Td className="text-right text-xs">
                  {movement.can_reverse ? (
                    <Button
                      size="sm"
                      variant="ghost"
                      onClick={() => setReverseMovement(movement)}
                      data-testid={`stock-reverse-${movement.id}`}
                    >
                      Reverse use
                    </Button>
                  ) : reversalBlockedLabel(movement) !== null ? (
                    <span
                      style={{ color: "var(--m-text-muted)" }}
                      data-testid={`stock-reverse-status-${movement.id}`}
                    >
                      {reversalBlockedLabel(movement)}
                    </span>
                  ) : (
                    <span style={{ color: "var(--m-text-muted)" }}>—</span>
                  )}
                </Td>
              </Tr>
            ))}
            {movements.length === 0 && (
              <Tr>
                <Td>
                  <EmptyState message="No movements yet. Record a receive to start the ledger." />
                </Td>
              </Tr>
            )}
          </tbody>
        </Table>
        </div>
        <SurfaceFooter
          shown={movements.length}
          noun="movement"
          className="m-ledger-footer"
          trailing={<span>newest first</span>}
        />
      </div>
            </>
        }
        summary={
          <>
            <p
              className="mb-1 text-[11px] font-semibold uppercase tracking-[0.08em]"
              style={{ color: "var(--m-text-muted)" }}
            >
              Right now
            </p>

            {/* The pack's summary column carries what needs attention, distilled
                from the same data the tables show — the projects record's
                Budget/Risk cards are the pattern. Low stock is BLUSH (running
                out of a consumable is attention, not breach); a genuinely
                overdue checkout is the only red here. Word and icon, never
                colour alone. */}
            <SummaryCard title="Attention">
              {(() => {
                const lowCount = onHand.filter((row) => row.low).length;
                if (lowCount > 0) {
                  return (
                    <DueSoonMark
                      label={`${lowCount} location${lowCount === 1 ? "" : "s"} at reorder point`}
                    />
                  );
                }
                return (
                  <span className="text-[13px]" style={{ color: "var(--m-text-muted)" }}>
                    Stock healthy at every location.
                  </span>
                );
              })()}
            </SummaryCard>

            {itemValue.is_tool && (
              <SummaryCard title="Checkouts">
                {(() => {
                  const openCount = checkouts.length;
                  const overdueCount = checkouts.filter((row) => row.checkout.overdue).length;
                  if (overdueCount > 0) {
                    return <OverdueMark label={`${overdueCount} overdue`} />;
                  }
                  if (openCount > 0) {
                    return (
                      <span className="text-[13px]" style={{ color: "var(--m-text-muted)" }}>
                        {openCount} open, nothing overdue.
                      </span>
                    );
                  }
                  return (
                    <span className="text-[13px]" style={{ color: "var(--m-text-muted)" }}>
                      No open checkouts.
                    </span>
                  );
                })()}
              </SummaryCard>
            )}
          </>
        }
      />

      <MovementDialog
        open={movementOpen}
        onOpenChange={setMovementOpen}
        items={[itemValue]}
        locations={locations}
        clients={clients}
        initialKind={movementKind}
        initialItemId={itemValue.id}
        ticketOptions={ticketOptions}
        scanSurface="stock-locations"
        onRecorded={() => {
          setNotice("Movement recorded.");
          void refresh();
        }}
      />

      <ReverseUseDialog
        open={reverseMovement !== null}
        onOpenChange={(open) => {
          if (!open) setReverseMovement(null);
        }}
        movementId={reverseMovement?.id ?? null}
        qtyLabel={
          reverseMovement === null
            ? undefined
            : formatSignedQty(Math.abs(reverseMovement.qty_milli), itemValue.unit)
        }
        itemName={itemValue.name}
        onReversed={() => {
          setReverseMovement(null);
          setNotice("Use reversed — the shelf and cost line are restored.");
          void refresh();
        }}
      />

      <CheckInDialog
        open={checkinId !== null}
        onOpenChange={(open) => {
          if (!open) setCheckinId(null);
        }}
        checkoutId={checkinId}
        locations={locations}
        serialLabels={serialLabels}
        itemLabels={itemLabels}
        onCheckedIn={(checkoutId) => void recordCheckin(checkoutId)}
      />

      <Dialog open={editOpen} onOpenChange={setEditOpen}>
        <DialogContent title={`Edit ${itemValue.name}`} data-testid="stock-edit-dialog">
          <div className="grid gap-3 overflow-auto p-1" style={{ maxHeight: "80vh" }}>
            <div className="grid gap-1">
              <Label htmlFor="stock-edit-name">Name</Label>
              <Input
                id="stock-edit-name"
                value={form.name}
                onChange={(e) => setForm({ ...form, name: e.target.value })}
                data-testid="stock-edit-name"
              />
            </div>
            <div className="grid grid-cols-1 gap-2 sm:grid-cols-3">
              <div className="grid gap-1">
                <Label htmlFor="stock-edit-sku">SKU</Label>
                <Input
                  id="stock-edit-sku"
                  value={form.sku}
                  onChange={(e) => setForm({ ...form, sku: e.target.value })}
                  data-testid="stock-edit-sku"
                />
              </div>
              <div className="grid gap-1">
                <Label htmlFor="stock-edit-part">Part number</Label>
                <Input
                  id="stock-edit-part"
                  value={form.partNumber}
                  onChange={(e) => setForm({ ...form, partNumber: e.target.value })}
                  data-testid="stock-edit-part"
                />
              </div>
              <div className="grid gap-1">
                <Label htmlFor="stock-edit-unit">Unit</Label>
                <Input
                  id="stock-edit-unit"
                  value={form.unit}
                  onChange={(e) => setForm({ ...form, unit: e.target.value })}
                  data-testid="stock-edit-unit"
                />
              </div>
            </div>
            <MassField
              id="stock-edit-weight"
              label="Per-unit weight"
              unit={editBefore?.weight?.unit ?? weightUnit}
              value={form.weight}
              onChange={(value) => {
                setForm({ ...form, weight: value });
                setEditWeightDirty(true);
              }}
              placeholder={editBefore?.weight?.unit ?? weightUnit}
              disabled={editBefore?.weight == null && weightStatus === "loading"}
              testId="stock-edit-weight"
              hint={
                editBefore?.weight == null && weightStatus === "error"
                  ? "Could not load the organisation weight unit; using g. Leave blank to keep no weight."
                  : "Leave blank to clear the weight. An untouched field keeps the recorded value."
              }
            />
            <label className="flex items-center gap-2 text-xs" style={{ color: "var(--m-text-secondary)" }}>
              <Checkbox
                checked={form.active}
                onCheckedChange={(value) => setForm({ ...form, active: value === true })}
                data-testid="stock-edit-active"
              />
              Active
            </label>
            {serialized && (
              <label className="flex items-center gap-2 text-xs" style={{ color: "var(--m-text-secondary)" }}>
                <Checkbox
                  checked={form.isTool}
                  onCheckedChange={(value) => setForm({ ...form, isTool: value === true })}
                  data-testid="stock-edit-is-tool"
                />
                Checkout-eligible tool
              </label>
            )}
            <FieldHint>{serialized ? "Flagging adds the item to the tools board. It must already be serialized." : "Kind stays as recorded."}</FieldHint>
            {formError !== null && <FieldError data-testid="stock-edit-error">{formError}</FieldError>}
            <DialogActions>
              <Button variant="secondary" onClick={() => setEditOpen(false)}>
                Cancel
              </Button>
              <Button disabled={formBusy} onClick={() => void saveEdit()} data-testid="stock-edit-save">
                {formBusy ? "Saving…" : "Save"}
              </Button>
            </DialogActions>
          </div>
        </DialogContent>
      </Dialog>

      <Dialog
        open={thresholdRow !== null}
        onOpenChange={(open) => {
          if (!open) setThresholdRow(null);
        }}
      >
        <DialogContent title="Location thresholds" data-testid="stock-thresholds-dialog">
          <div className="grid gap-3 overflow-auto p-1" style={{ maxHeight: "80vh" }}>
            {thresholdRow !== null && (
              <>
                <p className="text-sm" style={{ color: "var(--m-text-secondary)" }}>
                  {thresholdRow.location_name} · on hand {formatQtyMilli(thresholdRow.qty_milli, thresholdRow.unit)}.
                  Leave a field empty to clear that threshold.
                </p>
                <div className="grid grid-cols-1 gap-2 sm:grid-cols-3">
                  <div className="grid gap-1">
                    <Label htmlFor="threshold-min">Minimum</Label>
                    <Input
                      id="threshold-min"
                      inputMode="decimal"
                      value={thresholdMin}
                      onChange={(e) => setThresholdMin(e.target.value)}
                      data-testid="stock-threshold-min"
                    />
                  </div>
                  <div className="grid gap-1">
                    <Label htmlFor="threshold-reorder">Reorder point</Label>
                    <Input
                      id="threshold-reorder"
                      inputMode="decimal"
                      value={thresholdReorder}
                      onChange={(e) => setThresholdReorder(e.target.value)}
                      data-testid="stock-threshold-reorder"
                    />
                  </div>
                  <div className="grid gap-1">
                    <Label htmlFor="threshold-max">Maximum</Label>
                    <Input
                      id="threshold-max"
                      inputMode="decimal"
                      value={thresholdMax}
                      onChange={(e) => setThresholdMax(e.target.value)}
                      data-testid="stock-threshold-max"
                    />
                  </div>
                </div>
                <FieldHint>
                  The reorder point drives the low tag and the low-stock banner. The minimum sits below it.
                </FieldHint>
                {thresholdError !== null && <FieldError data-testid="stock-threshold-error">{thresholdError}</FieldError>}
                <DialogActions>
                  <Button variant="secondary" onClick={() => setThresholdRow(null)}>
                    Cancel
                  </Button>
                  <Button disabled={thresholdBusy} onClick={() => void saveThresholds()} data-testid="stock-threshold-save">
                    {thresholdBusy ? "Saving…" : "Save thresholds"}
                  </Button>
                </DialogActions>
              </>
            )}
          </div>
        </DialogContent>
      </Dialog>
    </div>
  );
}
