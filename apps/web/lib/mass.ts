// Exact unit-aware mass helpers, matching the Rust contract in
// `crates/core-domain/src/mass.rs`. Canonical mass is integer nanograms and is
// handled only with BigInt — never placed in a JavaScript Number. Display
// values are decimal strings for reading; the API's `value` and `unit` are the
// display pair, `weight_ng` is the source of truth.

export type WeightUnit = "g" | "kg" | "lb";

export const NANOGRAMS_PER_GRAM = 1_000_000_000n;
export const NANOGRAMS_PER_KILOGRAM = 1_000_000_000_000n;
export const NANOGRAMS_PER_POUND = 453_592_370_000n;
export const MAX_NANOGRAMS = 9_223_372_036_854_775_807n;

export const MASS_UNITS: readonly WeightUnit[] = ["g", "kg", "lb"];
export const DEFAULT_MASS_UNIT: WeightUnit = "g";
export const ORG_WEIGHT_UNIT_KEY = "inventory.weight_unit";

export interface MassView {
  value: string;
  unit: WeightUnit;
  weight_ng: string;
}

export interface MassInput {
  value?: string;
  unit?: WeightUnit;
  weight_ng?: string;
}

export function isWeightUnit(value: unknown): value is WeightUnit {
  return value === "g" || value === "kg" || value === "lb";
}

/** The closed factor table; matches Rust's `WeightUnit::nanograms_per_unit`. */
export function nanogramsPerUnit(unit: WeightUnit): bigint {
  switch (unit) {
    case "g":
      return NANOGRAMS_PER_GRAM;
    case "kg":
      return NANOGRAMS_PER_KILOGRAM;
    case "lb":
      return NANOGRAMS_PER_POUND;
  }
}

function displayScale(unit: WeightUnit): number {
  switch (unit) {
    case "g":
      return 9;
    case "kg":
    case "lb":
      return 12;
  }
}

/** Reads the organisation weight unit from an org-settings value list. */
export function weightUnitFromSettings(
  rows: ReadonlyArray<{ key: string; value?: unknown }> | null | undefined,
): WeightUnit {
  const row = rows?.find((candidate) => candidate.key === ORG_WEIGHT_UNIT_KEY);
  return isWeightUnit(row?.value) ? row.value : DEFAULT_MASS_UNIT;
}

export type MassParseResult =
  | { ok: true; weightNg: bigint }
  | { ok: false; error: string };

function fail(error: string): MassParseResult {
  return { ok: false, error };
}

function positiveNanograms(weightNg: bigint): MassParseResult {
  if (weightNg <= 0n) return fail("Weight must be greater than zero.");
  if (weightNg > MAX_NANOGRAMS) return fail("Weight is out of range.");
  return { ok: true, weightNg };
}

/** Parses a positive decimal in `unit` to canonical nanograms, with Rust parity. */
export function parseWeightToNg(value: string, unit: WeightUnit): MassParseResult {
  const text = value.trim();
  if (text === "") return fail("Weight is required.");
  if (text.startsWith("+") || text.startsWith("-")) {
    return fail("Weight must be a positive number without a sign.");
  }
  if (text.includes("e") || text.includes("E")) {
    return fail("Weight must be a plain decimal, not an exponent.");
  }
  const parts = text.split(".");
  if (parts.length > 2) return fail("Weight is not a valid decimal.");
  const whole = parts[0] ?? "";
  const fraction = parts[1] ?? "";
  if (whole === "" || !/^\d+$/.test(whole)) return fail("Weight is not a valid decimal.");
  if (parts.length === 2 && (fraction === "" || !/^\d+$/.test(fraction))) {
    return fail("Weight is not a valid decimal.");
  }
  let end = fraction.length;
  while (end > 0 && fraction.charCodeAt(end - 1) === 48) end -= 1;
  const normalizedFraction = fraction.slice(0, end);
  if (normalizedFraction.length > 36) return fail("Weight is out of range.");
  const scaled = BigInt(`${whole}${normalizedFraction}`);
  if (scaled === 0n) return fail("Weight must be greater than zero.");
  const denominator = 10n ** BigInt(normalizedFraction.length);
  const numerator = scaled * nanogramsPerUnit(unit);
  if (numerator % denominator !== 0n) {
    return fail("Weight is more precise than one nanogram.");
  }
  return positiveNanograms(numerator / denominator);
}

/** Parses a canonical nanogram decimal string (integer only). */
export function parseWeightNg(text: string): MassParseResult {
  const trimmed = text.trim();
  if (trimmed === "") return fail("Weight is required.");
  if (!/^\d+$/.test(trimmed)) {
    return fail("Weight must be a positive whole number of nanograms.");
  }
  return positiveNanograms(BigInt(trimmed));
}

/** Formats canonical nanograms for display, rounding half up at display scale. */
export function formatWeightDisplay(weightNg: bigint, unit: WeightUnit): string {
  if (weightNg === 0n) return "0";
  const negative = weightNg < 0n;
  const magnitude = negative ? -weightNg : weightNg;
  const factor = nanogramsPerUnit(unit);
  const scaleDigits = displayScale(unit);
  const scale = 10n ** BigInt(scaleDigits);
  const whole = magnitude / factor;
  const remainder = magnitude % factor;
  let fraction = (remainder * scale + factor / 2n) / factor;
  let wholeValue = whole;
  if (fraction >= scale) {
    fraction -= scale;
    wholeValue += 1n;
  }
  const sign = negative ? "-" : "";
  if (fraction === 0n) return `${sign}${wholeValue}`;
  const fracText = fraction.toString().padStart(scaleDigits, "0").replace(/0+$/, "");
  return `${sign}${wholeValue}.${fracText}`;
}

/** Builds the lossless read shape for a canonical weight. */
export function massViewFromNg(weightNg: bigint, unit: WeightUnit): MassView {
  return {
    value: formatWeightDisplay(weightNg, unit),
    unit,
    weight_ng: weightNg.toString(),
  };
}

/** Renders a server mass read shape as "value unit" (or an em dash for null). */
export function formatMassView(mass: MassView | null | undefined): string {
  if (mass == null) return "—";
  return `${mass.value} ${mass.unit}`;
}

/** Renders a canonical value in an explicit unit as "value unit". */
export function formatCanonicalMass(weightNg: bigint | string, unit: WeightUnit): string {
  const canonical = typeof weightNg === "bigint" ? weightNg : BigInt(weightNg);
  return `${formatWeightDisplay(canonical, unit)} ${unit}`;
}

/**
 * A create-form weight: blank means "no weight", otherwise the parsed input
 * `{value, unit}` in the effective unit. Invalid text returns an error.
 */
export function parseMassDraft(
  draft: string,
  unit: WeightUnit,
): { ok: true; input: MassInput | null } | { ok: false; error: string } {
  if (draft.trim() === "") return { ok: true, input: null };
  const parsed = parseWeightToNg(draft, unit);
  if (!parsed.ok) return parsed;
  return { ok: true, input: { value: draft.trim(), unit } };
}

export type MassEditResult =
  | { kind: "unchanged" }
  | { kind: "clear" }
  | { kind: "set"; input: MassInput }
  | { kind: "invalid"; error: string };

/**
 * An edit form's tri-state weight result. An untouched field is UNCHANGED,
 * never a resend of its rounded display value; a touched empty field clears;
 * a touched value parses in the effective unit.
 */
export function resolveMassEdit(
  previous: MassView | null | undefined,
  draft: string,
  unit: WeightUnit,
  dirty: boolean,
): MassEditResult {
  if (!dirty) return { kind: "unchanged" };
  const trimmed = draft.trim();
  if (trimmed === "") return { kind: "clear" };
  // Check equality before parsing: a pound display can carry twelve decimals
  // that do not map back to a whole nanogram, so re-saving the untouched
  // display text must not be refused as sub-nanogram input.
  if (previous != null && previous.value === trimmed && previous.unit === unit) {
    return { kind: "unchanged" };
  }
  const parsed = parseWeightToNg(trimmed, unit);
  if (!parsed.ok) return { kind: "invalid", error: parsed.error };
  return { kind: "set", input: { value: trimmed, unit } };
}
