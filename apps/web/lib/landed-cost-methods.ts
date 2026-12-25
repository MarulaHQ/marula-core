// Landed-cost split availability: which allocation methods a receipt's lines
// actually support, and the exact reason a disabled method is unavailable.
// Kept separate from the page so the method hints and the submit guard read the
// same answer.

export interface CostMethodLineInput {
  po_line_id: string;
  stock_unit?: string | null;
  weight?: { unit: string } | null;
  weight_unit?: string | null;
}

export interface CostMethodReceiptInput {
  id: string;
  lines: CostMethodLineInput[];
}

export interface CostMethodDetailInput {
  effective_weight_unit: string;
  lines: ReadonlyArray<{ id: string; description: string }>;
  receipts: ReadonlyArray<CostMethodReceiptInput>;
}

export interface CostMethodState {
  quantityReady: boolean;
  quantityReason: string;
  weightReady: boolean;
  weightReason: string;
  weightUnitLabel: string;
}

export function costMethodState(
  detail: CostMethodDetailInput | null,
  receiptId: string | null,
): CostMethodState {
  const empty: CostMethodState = {
    quantityReady: false,
    quantityReason: "there are no receipt lines",
    weightReady: false,
    weightReason: "there are no receipt lines",
    weightUnitLabel: "receipt unit",
  };
  if (detail === null || receiptId === null) return empty;
  const receipt = detail.receipts.find((candidate) => candidate.id === receiptId);
  if (receipt === undefined || receipt.lines.length === 0) return empty;
  const descriptionById = new Map(detail.lines.map((line) => [line.id, line.description]));
  const stockUnits = new Set<string>();
  let missingStockUnit = false;
  for (const line of receipt.lines) {
    if (line.stock_unit == null || line.stock_unit.trim() === "") missingStockUnit = true;
    else stockUnits.add(line.stock_unit);
  }
  const quantityReady = !missingStockUnit && stockUnits.size === 1;
  const quantityReason = missingStockUnit
    ? "a receipt line has no stock item unit"
    : stockUnits.size > 1
      ? `the receipt mixes ${Array.from(stockUnits).join(", ")}`
      : "";
  const missingWeight = receipt.lines.find((line) => line.weight == null);
  const weightUnits = Array.from(
    new Set(
      receipt.lines
        .map((line) => line.weight?.unit)
        .filter((unit): unit is string => unit != null),
    ),
  );
  const weightUnitLabel =
    weightUnits.length === 1
      ? (weightUnits[0] ?? detail.effective_weight_unit)
      : weightUnits.length > 1
        ? "mixed receipt units"
        : detail.effective_weight_unit;
  const weightReady = missingWeight === undefined;
  const missingWeightUnit = missingWeight?.weight_unit?.trim();
  const weightReason =
    missingWeight === undefined
      ? ""
      : `line "${descriptionById.get(missingWeight.po_line_id) ?? "a receipt line"}" has no weight in ${
          missingWeightUnit && missingWeightUnit !== ""
            ? missingWeightUnit
            : detail.effective_weight_unit
        }`;
  return { quantityReady, quantityReason, weightReady, weightReason, weightUnitLabel };
}
