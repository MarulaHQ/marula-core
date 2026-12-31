// Shared formatting helpers for Wave 9 staff surfaces, extended by Wave 17
// lane 1 with the daily-landing time vocabulary (durations, due countdowns).

/** ISO 4217 minor-unit exponents that differ from 2 (mirrors the Rust table). */
const CURRENCY_EXPONENTS: Record<string, number> = {
  BIF: 0,
  CLP: 0,
  DJF: 0,
  GNF: 0,
  ISK: 0,
  JPY: 0,
  KMF: 0,
  KRW: 0,
  PYG: 0,
  RWF: 0,
  UGX: 0,
  UYI: 0,
  VND: 0,
  VUV: 0,
  XAF: 0,
  XOF: 0,
  XPF: 0,
  BHD: 3,
  IQD: 3,
  JOD: 3,
  KWD: 3,
  LYD: 3,
  OMR: 3,
  TND: 3,
  CLF: 4,
  UYW: 4,
};

/** Minor-unit exponent for an ISO 4217 currency; unknown codes fall back to 2. */
export function currencyExponent(currency: string): number {
  return CURRENCY_EXPONENTS[currency.toUpperCase()] ?? 2;
}

/** Minor-unit integer to the decimal text a money input edits (e.g. 1234 USD -> "12.34", 1234 KWD -> "1.234"). */
export function minorToMajorString(minor: number, currency: string): string {
  const exponent = currencyExponent(currency);
  return (minor / 10 ** exponent).toFixed(exponent);
}

/**
 * Decimal text a person typed to minor units for this currency (USD 12.34 ->
 * 1234, JPY 1234 -> 1234, KWD 1.234 -> 1234). Write paths pass the document
 * currency so the stored minor unit matches its display exponent.
 */
export function parseMajorToMinor(major: string | number, currency: string): number {
  const exponent = currencyExponent(currency);
  return Math.round(Number(major) * 10 ** exponent);
}

/** Native `step` attribute for a money input in this currency. */
export function currencyStep(currency: string): string {
  const exponent = currencyExponent(currency);
  return exponent === 0 ? "1" : `0.${"0".repeat(exponent - 1)}1`;
}

export function money(minor: number, currency: string): string {
  const exponent = currencyExponent(currency);
  const value = minor / 10 ** exponent;
  try {
    return new Intl.NumberFormat(undefined, {
      style: "currency",
      currency,
      minimumFractionDigits: exponent,
      maximumFractionDigits: exponent,
    }).format(value);
  } catch {
    return `${value.toFixed(exponent)} ${currency}`.trim();
  }
}

/** Minutes to a compact hours string ("6h 30m" / "45m" / "0m"). */
export function fmtMins(mins: number): string {
  if (!Number.isFinite(mins) || mins <= 0) return "0m";
  const h = Math.floor(mins / 60);
  const m = Math.round(mins % 60);
  if (h === 0) return `${m}m`;
  if (m === 0) return `${h}h`;
  return `${h}h ${m}m`;
}

/**
 * Compact relative countdown from `now` ("2d 4h", "3h", "overdue 5h").
 * `now` is injectable so callers and tests stay deterministic.
 */
export function dueLabel(
  iso: string,
  now: number = Date.now(),
): { text: string; overdue: boolean } {
  const due = new Date(iso).getTime();
  const diffMs = due - now;
  const mins = Math.round(Math.abs(diffMs) / 60_000);
  const d = Math.floor(mins / 1440);
  const h = Math.floor((mins % 1440) / 60);
  const span = d > 0 ? `${d}d ${h}h` : h > 0 ? `${h}h` : `${mins}m`;
  return diffMs < 0
    ? { text: `overdue ${span}`, overdue: true }
    : { text: span, overdue: false };
}

/** Which due bucket a deadline falls into, for the glanceable queue groups. */
export type DueBucket = "overdue" | "today" | "later" | "none";

export function dueBucket(
  iso: string | null | undefined,
  now: number = Date.now(),
): DueBucket {
  if (iso === null || iso === undefined) return "none";
  const t = new Date(iso).getTime();
  if (Number.isNaN(t)) return "none";
  if (t < now) return "overdue";
  // "Due today" = before the end of the caller's local day (23:59:59.999).
  const endOfDay = new Date(now);
  endOfDay.setHours(23, 59, 59, 999);
  return t <= endOfDay.getTime() ? "today" : "later";
}
