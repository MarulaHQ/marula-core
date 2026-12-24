// /stock/ewaste — client e-waste custody.
//
// Purpose: receive a client's consignment with a signed intake sheet, read the
// weight balance per intake, record how each line left (recycled, destroyed,
// resold, returned, transferred), mark a data-bearing unit destroyed, and close
// the intake when the weight is accounted for.
//
// Non-purpose: no transport scheduling, no partner directory administration,
// no certificate upload (the document id and reference are what the record
// carries).

"use client";

import {
  Badge,
  Button,
  Card,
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
  SurfaceHeader,
  Table,
  Td,
  Th,
  Tr,
  formatDayKey,
} from "@marula-core/ui";
import type { components } from "@marula-core/sdk";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";

import { MassField } from "../../../components/stock/mass-field";
import { api, useRequireAuth } from "../../../lib/api";
import { runEnvelopeMutation } from "../../../lib/envelope-write";
import { rejectionText } from "../../../lib/error-copy";
import { showsEmptyRegister } from "../../../lib/list-view";
import { getClients } from "../../../lib/directory-cache";
import {
  formatCanonicalMass,
  formatMassView,
  parseWeightToNg,
} from "../../../lib/mass";
import { useOrgWeightUnit } from "../../../lib/use-org-weight-unit";

type Summary = components["schemas"]["IntakeSummaryView"];
type Detail = components["schemas"]["IntakeDetailResponse"];
type Line = components["schemas"]["EwasteIntakeLineView"];
type Client = components["schemas"]["Client"];

const PATHWAYS = [
  { value: "recycled", label: "Recycled" },
  { value: "destroyed", label: "Destroyed" },
  { value: "resold", label: "Resold" },
  { value: "returned_to_client", label: "Returned to client" },
  { value: "transferred_to_partner", label: "Transferred to a partner" },
] as const;

function todayIso(): string {
  const now = new Date();
  const month = String(now.getMonth() + 1).padStart(2, "0");
  const day = String(now.getDate()).padStart(2, "0");
  return `${now.getFullYear()}-${month}-${day}`;
}

type IntakeLineDraft = {
  category: string;
  lot_label: string;
  quantity: number;
  weightNg: bigint;
  data_bearing: boolean;
};

export default function EwastePage(): React.ReactNode {
  const auth = useRequireAuth();
  const { unit: weightUnit, status: weightStatus } = useOrgWeightUnit(auth.status === "authed");
  const [intakes, setIntakes] = useState<Summary[]>([]);
  const [clients, setClients] = useState<Client[]>([]);
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  const [createOpen, setCreateOpen] = useState(false);
  const [clientId, setClientId] = useState("");
  const [receivedBy, setReceivedBy] = useState("");
  const [reference, setReference] = useState("");
  const [destructionRequired, setDestructionRequired] = useState(false);
  const [notes, setNotes] = useState("");
  const [lines, setLines] = useState<IntakeLineDraft[]>([]);
  const [category, setCategory] = useState("");
  const [lotLabel, setLotLabel] = useState("");
  const [quantity, setQuantity] = useState("1");
  const [lineWeight, setLineWeight] = useState("");
  const [lineDataBearing, setLineDataBearing] = useState(false);
  const [createError, setCreateError] = useState<string | null>(null);
  const [createBusy, setCreateBusy] = useState(false);
  const createSession = useRef(0);

  const [detail, setDetail] = useState<Detail | null>(null);
  const [detailOpen, setDetailOpen] = useState(false);
  const detailSeq = useRef(0);
  const [detailBusy, setDetailBusy] = useState(false);
  const [detailError, setDetailError] = useState<string | null>(null);

  const [disposeLine, setDisposeLine] = useState<Line | null>(null);
  const [pathway, setPathway] = useState("recycled");
  const [disposedWeight, setDisposedWeight] = useState("");
  const [disposeDirty, setDisposeDirty] = useState(false);
  const [partner, setPartner] = useState("");
  const [certificate, setCertificate] = useState("");
  const [disposeBusy, setDisposeBusy] = useState(false);
  const [disposeError, setDisposeError] = useState<string | null>(null);
  const disposeSession = useRef(0);

  const requestSeq = useRef(0);

  const refresh = useCallback(async (): Promise<void> => {
    const seq = ++requestSeq.current;
    setLoadError(null);
    try {
      const [intakeRes, clientRes] = await Promise.all([
        api.api.GET("/api/v1/ewaste/intakes", { params: { query: {} } }),
        getClients(),
      ]);
      if (seq !== requestSeq.current) return;
      if (intakeRes.data === undefined) {
        setLoadError("Could not load the e-waste register — try reloading.");
        return;
      }
      setIntakes(intakeRes.data);
      setClients(clientRes.data ?? []);
    } catch {
      if (seq === requestSeq.current) {
        setLoadError("Could not load the e-waste register — try reloading.");
      }
    } finally {
      if (seq === requestSeq.current) setLoading(false);
    }
  }, []);

  useEffect(() => {
    if (auth.status !== "authed") return;
    setLoading(true);
    void refresh();
  }, [auth.status, refresh]);

  const clientName = useMemo(() => {
    const map = new Map(clients.map((c) => [c.id, c.name]));
    return (id: string): string => map.get(id) ?? id.slice(0, 8);
  }, [clients]);

  const openIntakes = intakes.filter((row) => row.intake.status === "open").length;
  const weightHeld = intakes.reduce(
    (sum, row) => sum + BigInt(row.remaining.weight_ng),
    0n,
  );

  const addLine = (): void => {
    setCreateError(null);
    const qty = Number(quantity);
    if (category.trim() === "") {
      setCreateError("A line needs a category.");
      return;
    }
    if (!Number.isInteger(qty) || qty < 1) {
      setCreateError("A line needs a whole quantity.");
      return;
    }
    if (weightStatus === "loading") {
      setCreateError("Wait for the weight unit to load before adding a line.");
      return;
    }
    const parsedWeight = parseWeightToNg(lineWeight, weightUnit);
    if (!parsedWeight.ok) {
      setCreateError(`Line weight in ${weightUnit}: ${parsedWeight.error}`);
      return;
    }
    setLines((prev) => [
      ...prev,
      {
        category: category.trim(),
        lot_label: lotLabel.trim(),
        quantity: qty,
        weightNg: parsedWeight.weightNg,
        data_bearing: lineDataBearing,
      },
    ]);
    setCategory("");
    setLotLabel("");
    setQuantity("1");
    setLineWeight("");
    setLineDataBearing(false);
  };

  const submitCreate = async (): Promise<void> => {
    const session = createSession.current;
    setCreateError(null);
    if (clientId === "") {
      setCreateError("Pick the client whose goods these are.");
      return;
    }
    if (receivedBy.trim() === "") {
      setCreateError("Name who received the consignment.");
      return;
    }
    setCreateBusy(true);
    const result = await runEnvelopeMutation({
      describe: "Receive e-waste",
      optimistic: () => {},
      revert: () => {},
      buildBody: (base) => ({
        client_id: clientId,
        received_by_name: receivedBy.trim(),
        reference: reference.trim() === "" ? null : reference.trim(),
        data_destruction_required: destructionRequired,
        notes: notes.trim() === "" ? null : notes.trim(),
        lines: lines.map((line) => ({
          line_kind: "lot",
          category: line.category,
          lot_label: line.lot_label === "" ? null : line.lot_label,
          quantity: line.quantity,
          weight: { weight_ng: line.weightNg.toString() },
          data_bearing: line.data_bearing,
        })),
        ...base,
      }),
      request: (client, body) =>
        client.POST("/api/v1/ewaste/intakes", {
          body: body as components["schemas"]["CreateIntakeRequest"],
        }),
    });
    if (!result.ok) {
      setCreateBusy(false);
      if (session === createSession.current) {
        setCreateError(rejectionText(result, "The intake was refused."));
      }
      return;
    }
    await refresh();
    if (session !== createSession.current) {
      setCreateBusy(false);
      return;
    }
    setCreateBusy(false);
    setCreateOpen(false);
    setLines([]);
    setReference("");
    setNotes("");
    setDestructionRequired(false);
    setNotice("Consignment received.");
  };

  /** Dismiss the dialog and invalidate any read still in flight. */
  const closeDetail = (): void => {
    detailSeq.current += 1;
    setDetailOpen(false);
    setDetail(null);
    setDetailError(null);
    setDetailBusy(false);
  };

  const openDetail = async (id: string): Promise<void> => {
    const seq = ++detailSeq.current;
    setDetailOpen(true);
    setDetailBusy(true);
    setDetailError(null);
    try {
      const res = await api.api.GET("/api/v1/ewaste/intakes/{id}", {
        params: { path: { id } },
      } satisfies { params: { path: { id: string } } });
      if (seq !== detailSeq.current) return; // a newer intake owns the dialog
      if (res.data === undefined) {
        setDetailError("Could not open that intake.");
        return;
      }
      setDetail(res.data);
    } catch {
      if (seq === detailSeq.current) setDetailError("Could not open that intake.");
    } finally {
      if (seq === detailSeq.current) setDetailBusy(false);
    }
  };

  const openDispose = (line: Line): void => {
    disposeSession.current += 1;
    setDisposeLine(line);
    setPathway("recycled");
    setDisposedWeight(line.remaining_weight.value);
    setDisposeDirty(false);
    setPartner("");
    setCertificate("");
    setDisposeError(null);
  };

  const submitDisposition = async (): Promise<void> => {
    const line = disposeLine;
    const current = detail;
    if (line === null || current === null) return;
    const session = disposeSession.current;
    const owner = detailSeq.current;
    const remaining = BigInt(line.remaining_weight.weight_ng);
    // The line's MassView carries the unit its remaining weight is displayed
    // in; use it rather than the org hook so a pending settings read cannot
    // reinterpret a kg/lb draft as grams.
    const disposeUnit = line.remaining_weight.unit;
    let weightInput: { weight_ng: string } | { value: string; unit: typeof disposeUnit };
    if (!disposeDirty) {
      if (remaining <= 0n) {
        setDisposeError("Nothing is left on this line.");
        return;
      }
      weightInput = { weight_ng: line.remaining_weight.weight_ng };
    } else if (disposedWeight.trim() === line.remaining_weight.value) {
      // Retyping or touching the prefilled display value without changing it
      // keeps the canonical amount; a pound display can round beyond one
      // nanogram and must not be reparsed.
      if (remaining <= 0n) {
        setDisposeError("Nothing is left on this line.");
        return;
      }
      weightInput = { weight_ng: line.remaining_weight.weight_ng };
    } else {
      const parsed = parseWeightToNg(disposedWeight, disposeUnit);
      if (!parsed.ok) {
        setDisposeError(`Disposition weight in ${disposeUnit}: ${parsed.error}`);
        return;
      }
      if (parsed.weightNg > remaining) {
        setDisposeError("That is more than this line has left.");
        return;
      }
      weightInput = { value: disposedWeight.trim(), unit: disposeUnit };
    }
    setDisposeBusy(true);
    const result = await runEnvelopeMutation({
      describe: "Record a disposition",
      optimistic: () => {},
      revert: () => {},
      buildBody: (base) => ({
        line_id: line.id,
        pathway,
        disposed_at: todayIso(),
        weight: weightInput,
        partner_name: partner.trim() === "" ? null : partner.trim(),
        certificate_reference: certificate.trim() === "" ? null : certificate.trim(),
        ...base,
      }),
      request: (client, body) =>
        client.POST("/api/v1/ewaste/intakes/{id}/dispositions", {
          params: { path: { id: current.intake.id } },
          body: body as components["schemas"]["RecordDispositionRequest"],
        }),
    });
    if (!result.ok) {
      setDisposeBusy(false);
      if (session === disposeSession.current) {
        setDisposeError(rejectionText(result, "The disposition was refused."));
      }
      return;
    }
    await refresh();
    if (session !== disposeSession.current) {
      setDisposeBusy(false);
      return;
    }
    if (owner === detailSeq.current) await openDetail(current.intake.id);
    setDisposeBusy(false);
    setDisposeLine(null);
    setNotice("Disposition recorded.");
  };

  const markDestroyed = async (line: Line): Promise<void> => {
    const current = detail;
    if (current === null) return;
    const owner = detailSeq.current;
    setDetailBusy(true);
    setDetailError(null);
    const result = await runEnvelopeMutation({
      describe: "Complete data destruction",
      optimistic: () => {},
      revert: () => {},
      buildBody: (base) => ({ ...base, status: "completed", document_id: null }),
      request: (client, body) =>
        client.POST("/api/v1/ewaste/intakes/{id}/lines/{line_id}/destruction", {
          params: { path: { id: current.intake.id, line_id: line.id } },
          body: body as components["schemas"]["SetDestructionRequest"],
        }),
    });
    if (!result.ok) {
      setDetailBusy(false);
      setDetailError(rejectionText(result, "Data destruction was refused."));
      return;
    }
    await refresh();
    if (owner !== detailSeq.current) {
      setDetailBusy(false);
      return;
    }
    await openDetail(current.intake.id);
    setNotice("Data destruction recorded.");
  };

  const closeIntake = async (): Promise<void> => {
    const current = detail;
    if (current === null) return;
    const owner = detailSeq.current;
    setDetailBusy(true);
    setDetailError(null);
    const result = await runEnvelopeMutation({
      describe: "Close the intake",
      entityId: current.intake.id,
      optimistic: () => {},
      revert: () => {},
      // The version the detail read returned is the one the close is
      // conditional on; the mutation cache is not seeded by a read.
      buildBody: (base) => ({ ...base, version: current.version }),
      request: (client, body) =>
        client.POST("/api/v1/ewaste/intakes/{id}/close", {
          params: { path: { id: current.intake.id } },
          body: body as components["schemas"]["CloseIntakeRequest"],
        }),
    });
    if (!result.ok) {
      setDetailBusy(false);
      setDetailError(rejectionText(result, "The intake cannot close yet."));
      return;
    }
    await refresh();
    if (owner !== detailSeq.current) {
      setDetailBusy(false);
      return;
    }
    await openDetail(current.intake.id);
    setNotice("Intake closed.");
  };

  if (auth.status === "loading") return <Spinner />;

  return (
    <div className="grid gap-4">
      <SurfaceHeader
        title="E-waste custody"
        description={`Client goods received and tracked to a way out: ${openIntakes} open in this view, ${formatCanonicalMass(weightHeld, weightUnit)} held here.`}
        actions={
          <Button
            onClick={() => {
              createSession.current += 1;
              setCreateOpen(true);
            }}
            data-testid="ewaste-new"
          >
            Receive a consignment
          </Button>
        }
      />

      {notice !== null ? (
        <p role="status" className="text-sm" style={{ color: "var(--m-status-success-fg)" }}>
          {notice}
        </p>
      ) : null}
      {loadError !== null ? <FieldError>{loadError}</FieldError> : null}
      {intakes.length >= 200 ? (
        <p className="text-xs" style={{ color: "var(--m-text-muted)" }}>
          Showing the 200 most recent. Older consignments are still on file and are not on this
          page.
        </p>
      ) : null}

      <Card>
        {loading ? (
          <div className="p-6">
            <Spinner />
          </div>
        ) : intakes.length === 0 ? (
          // A failed read is not an empty register: the error above says what
          // happened, and an "empty" claim under it would contradict it.
          showsEmptyRegister(intakes.length, loadError) ? (
            <EmptyState message="No consignments yet. Receive a client's e-waste to start the custody record." />
          ) : null
        ) : (
          // Below 768px the ledger keeps every column and scrolls sideways
          // (docs/theme.md, "Tables below 768px"). The scroll container is its
          // own tab stop so a keyboard can reach the columns a wheel cannot.
          // The focus ring is inset because the card clips an outward one.
          <div
            className="overflow-x-auto focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
            tabIndex={0}
            role="region"
            aria-label="Consignments"
          >
            <Table>
              <thead>
                <tr>
                  <Th>Client</Th>
                  <Th>Reference</Th>
                  <Th>Received</Th>
                  <Th className="text-right">Lines</Th>
                  <Th className="text-right">In</Th>
                  <Th className="text-right">Out</Th>
                  <Th className="text-right">Held</Th>
                  <Th>Status</Th>
                  <Th />
                </tr>
              </thead>
              <tbody>
                {intakes.map((row) => (
                  <Tr key={row.intake.id}>
                    <Td>{clientName(row.intake.client_id)}</Td>
                    <Td className="text-sm">{row.intake.reference ?? "—"}</Td>
                    <Td className="text-sm">{formatDayKey(row.intake.received_at.slice(0, 10), "day")}</Td>
                    <Td className="text-right tabular-nums text-sm">{row.line_count}</Td>
                    <Td className="text-right tabular-nums text-sm">{formatMassView(row.total_in)}</Td>
                    <Td className="text-right tabular-nums text-sm">{formatMassView(row.total_out)}</Td>
                    <Td className="text-right tabular-nums text-sm">{formatMassView(row.remaining)}</Td>
                    <Td>
                      <Badge tone={row.intake.status === "closed" ? "neutral" : "success"}>
                        {row.intake.status}
                      </Badge>
                    </Td>
                    <Td className="text-right">
                      <Button
                        variant="secondary"
                        disabled={detailBusy}
                        onClick={() => void openDetail(row.intake.id)}
                      >
                        Open
                      </Button>
                    </Td>
                  </Tr>
                ))}
              </tbody>
            </Table>
          </div>
        )}
      </Card>

      {/* Create */}
      <Dialog
        open={createOpen}
        onOpenChange={(open) => {
          if (open) createSession.current += 1;
          setCreateOpen(open);
          if (!open) setCreateError(null);
        }}
      >
        <DialogContent
          title="Receive a consignment"
          description="What the client handed over, line by line, with the weight the record will balance against."
        >
          <div className="grid gap-3 p-1">
            <div>
              <Label>Client</Label>
              <Select value={clientId} onValueChange={setClientId}>
                <SelectTrigger className="w-full" aria-label="E-waste client" data-testid="ewaste-client">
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
            <div className="flex gap-2">
              <div className="flex-1">
                <Label htmlFor="ew-received-by">Received by</Label>
                <Input
                  id="ew-received-by"
                  value={receivedBy}
                  onChange={(e) => setReceivedBy(e.target.value)}
                  placeholder="Name on the intake sheet"
                  data-testid="ewaste-received-by"
                />
              </div>
              <div className="flex-1">
                <Label htmlFor="ew-reference">Reference</Label>
                <Input
                  id="ew-reference"
                  value={reference}
                  onChange={(e) => setReference(e.target.value)}
                  data-testid="ewaste-reference"
                />
              </div>
            </div>
            <label className="flex items-center gap-2 text-sm">
              <input
                type="checkbox"
                checked={destructionRequired}
                onChange={(e) => setDestructionRequired(e.target.checked)}
                data-testid="ewaste-destruction-required"
              />
              The client requires data destruction before disposal
            </label>

            <div className="rounded-md border p-3" style={{ borderColor: "var(--m-border)" }}>
              <Label>Lines</Label>
              <p className="mt-1 text-xs" style={{ color: "var(--m-text-muted)" }}>
                One line per lot. The weights are what the balance closes against.
              </p>
              {lines.length > 0 ? (
                <ul className="mt-2 grid gap-1">
                  {lines.map((line, index) => (
                    <li key={`${line.category}-${index}`} className="flex items-center gap-2 text-xs">
                      <span className="min-w-0 flex-1 truncate">
                        {line.category}
                        {line.lot_label ? ` · ${line.lot_label}` : ""} · ×{line.quantity}
                      </span>
                      <span className="tabular-nums">{formatCanonicalMass(line.weightNg, weightUnit)}</span>
                      <Button
                        variant="ghost"
                        onClick={() => setLines((prev) => prev.filter((_, i) => i !== index))}
                        aria-label={`Remove ${line.category}`}
                      >
                        Remove
                      </Button>
                    </li>
                  ))}
                </ul>
              ) : null}
              <div className="mt-2 grid gap-2">
                <div className="flex gap-2">
                  <div className="flex-1">
                    <Input
                      aria-label="Line category"
                      placeholder="Category (laptop, monitor…)"
                      value={category}
                      onChange={(e) => setCategory(e.target.value)}
                      data-testid="ewaste-line-category"
                    />
                  </div>
                  <div className="w-40">
                    <Input
                      aria-label="Lot label"
                      placeholder="Lot label"
                      value={lotLabel}
                      onChange={(e) => setLotLabel(e.target.value)}
                    />
                  </div>
                </div>
                <div className="flex gap-2">
                  <div className="w-24">
                    <Input
                      aria-label="Quantity"
                      type="number"
                      min="1"
                      value={quantity}
                      onChange={(e) => setQuantity(e.target.value)}
                    />
                  </div>
                  <div className="w-36">
                    <MassField
                      id="ew-line-weight"
                      label="Weight"
                      unit={weightUnit}
                      value={lineWeight}
                      onChange={setLineWeight}
                      placeholder={weightUnit}
                      disabled={weightStatus === "loading"}
                      testId="ewaste-line-weight"
                      hint={
                        weightStatus === "error"
                          ? "Could not load the organisation weight unit; using g."
                          : undefined
                      }
                    />
                  </div>
                  <label className="flex flex-1 items-center gap-2 text-xs">
                    <input
                      type="checkbox"
                      checked={lineDataBearing}
                      onChange={(e) => setLineDataBearing(e.target.checked)}
                    />
                    Holds data
                  </label>
                  <Button variant="ghost" onClick={addLine}>
                    Add line
                  </Button>
                </div>
              </div>
            </div>
            <div>
              <Label htmlFor="ew-notes">Notes</Label>
              <Input id="ew-notes" value={notes} onChange={(e) => setNotes(e.target.value)} />
            </div>
            <FieldHint>The intake is a custody record: the goods never enter owned stock.</FieldHint>
            {createError !== null ? <FieldError>{createError}</FieldError> : null}
            <DialogActions>
              <Button variant="secondary" onClick={() => setCreateOpen(false)}>
                Cancel
              </Button>
              <Button disabled={createBusy} onClick={() => void submitCreate()} data-testid="ewaste-save">
                {createBusy ? "Receiving…" : "Receive"}
              </Button>
            </DialogActions>
          </div>
        </DialogContent>
      </Dialog>

      {/* Detail */}
      <Dialog
        open={detailOpen}
        onOpenChange={(open) => {
          if (!open) closeDetail();
        }}
      >
        <DialogContent title={detail === null ? "Consignment" : `Consignment ${detail.intake.reference ?? detail.intake.id.slice(0, 8)}`}>
          <div className="grid gap-3 overflow-auto p-1" style={{ maxHeight: "80vh" }}>
            {detail === null && detailError !== null ? <FieldError>{detailError}</FieldError> : null}
            {detail === null && detailError === null ? <Spinner /> : null}
            {detail !== null ? (
              <>
                <div className="flex flex-wrap gap-2 text-sm">
                  <Badge tone={detail.intake.status === "closed" ? "neutral" : "success"}>
                    {detail.intake.status}
                  </Badge>
                  <Badge tone="neutral">held {formatMassView(detail.balance.remaining)}</Badge>
                  <Badge tone="neutral">in {formatMassView(detail.balance.total_in)}</Badge>
                  <Badge tone="neutral">out {formatMassView(detail.balance.total_out)}</Badge>
                </div>
                <Table>
                  <thead>
                    <tr>
                      <Th>Line</Th>
                      <Th className="text-right">Weight</Th>
                      <Th className="text-right">Disposed</Th>
                      <Th>Destruction</Th>
                      <Th />
                    </tr>
                  </thead>
                  <tbody>
                    {detail.lines.map((line) => {
                      const left = BigInt(line.remaining_weight.weight_ng);
                      return (
                        <Tr key={line.id}>
                          <Td className="text-sm">
                            {line.category}
                            {line.lot_label ? ` · ${line.lot_label}` : ""}
                          </Td>
                          <Td className="text-right tabular-nums text-sm">{formatMassView(line.weight)}</Td>
                          <Td className="text-right tabular-nums text-sm">{formatMassView(line.disposed_weight)}</Td>
                          <Td className="text-sm">
                            {line.data_bearing ? (
                              <span className="inline-flex items-center gap-1.5">
                                <Badge tone={line.destruction_status === "completed" ? "success" : "warning"}>
                                  {line.destruction_status}
                                </Badge>
                                {line.destruction_status !== "completed" &&
                                detail.intake.status === "open" ? (
                                  <Button
                                    variant="ghost"
                                    disabled={detailBusy}
                                    onClick={() => void markDestroyed(line)}
                                  >
                                    Mark destroyed
                                  </Button>
                                ) : null}
                              </span>
                            ) : (
                              "—"
                            )}
                          </Td>
                          <Td className="text-right">
                            {left > 0n && detail.intake.status === "open" ? (
                              <Button variant="secondary" onClick={() => openDispose(line)}>
                                Dispose {formatMassView(line.remaining_weight)}
                              </Button>
                            ) : null}
                          </Td>
                        </Tr>
                      );
                    })}
                  </tbody>
                </Table>

                <div>
                  <Label>Dispositions</Label>
                  {detail.dispositions.length === 0 ? (
                    <p className="mt-1 text-xs" style={{ color: "var(--m-text-muted)" }}>
                      Nothing has left yet.
                    </p>
                  ) : (
                    <Table>
                      <thead>
                        <tr>
                          <Th>Day</Th>
                          <Th>Pathway</Th>
                          <Th>Partner</Th>
                          <Th>Certificate</Th>
                          <Th className="text-right">Weight</Th>
                        </tr>
                      </thead>
                      <tbody>
                        {detail.dispositions.map((d) => (
                          <Tr key={d.id}>
                            <Td className="text-sm">{formatDayKey(d.disposed_at, "day")}</Td>
                            <Td className="text-sm">{d.pathway.replaceAll("_", " ")}</Td>
                            <Td className="text-sm">{d.partner_name ?? "—"}</Td>
                            <Td className="text-sm">{d.certificate_reference ?? "—"}</Td>
                            <Td className="text-right tabular-nums text-sm">{formatMassView(d.weight)}</Td>
                          </Tr>
                        ))}
                      </tbody>
                    </Table>
                  )}
                </div>

                {detailError !== null ? <FieldError>{detailError}</FieldError> : null}
                <DialogActions>
                  <Button variant="secondary" onClick={closeDetail}>
                    Close
                  </Button>
                  {detail.intake.status === "open" ? (
                    <Button disabled={detailBusy} onClick={() => void closeIntake()} data-testid="ewaste-close">
                      {detailBusy ? "Closing…" : "Close the intake"}
                    </Button>
                  ) : null}
                </DialogActions>
              </>
            ) : (
              <Spinner />
            )}
          </div>
        </DialogContent>
      </Dialog>

      {/* Disposition */}
      <Dialog
        open={disposeLine !== null}
        onOpenChange={(open) => {
          if (!open) setDisposeLine(null);
        }}
      >
        <DialogContent
          title="Record a disposition"
          description={`How this weight left the building, in ${disposeLine?.remaining_weight.unit ?? weightUnit}.`}
        >
          <div className="grid gap-3 p-1">
            <div>
              <Label>Pathway</Label>
              <Select value={pathway} onValueChange={setPathway}>
                <SelectTrigger className="w-full" aria-label="Disposition pathway" data-testid="ewaste-pathway">
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  {PATHWAYS.map((p) => (
                    <SelectItem key={p.value} value={p.value}>
                      {p.label}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
            </div>
            <div className="flex gap-2">
              <div className="w-36">
                <MassField
                  id="ew-weight"
                  label="Weight"
                  unit={disposeLine?.remaining_weight.unit ?? weightUnit}
                  value={disposedWeight}
                  onChange={(value) => {
                    setDisposedWeight(value);
                    setDisposeDirty(true);
                  }}
                  testId="ewaste-dispose-weight"
                />
              </div>
              <div className="flex-1">
                <Label htmlFor="ew-partner">Partner (recycled or transferred)</Label>
                <Input id="ew-partner" value={partner} onChange={(e) => setPartner(e.target.value)} />
              </div>
            </div>
            <div>
              <Label htmlFor="ew-certificate">Certificate reference</Label>
              <Input
                id="ew-certificate"
                value={certificate}
                onChange={(e) => setCertificate(e.target.value)}
                placeholder="Required for recycled, destroyed and transferred"
                data-testid="ewaste-certificate"
              />
            </div>
            {disposeError !== null ? <FieldError>{disposeError}</FieldError> : null}
            <DialogActions>
              <Button variant="secondary" onClick={() => setDisposeLine(null)}>
                Cancel
              </Button>
              <Button disabled={disposeBusy} onClick={() => void submitDisposition()} data-testid="ewaste-dispose-save">
                {disposeBusy ? "Recording…" : "Record"}
              </Button>
            </DialogActions>
          </div>
        </DialogContent>
      </Dialog>
    </div>
  );
}
