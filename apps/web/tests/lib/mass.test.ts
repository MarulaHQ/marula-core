import { describe, expect, it } from "vitest";
import {
  DEFAULT_MASS_UNIT,
  MAX_NANOGRAMS,
  NANOGRAMS_PER_GRAM,
  NANOGRAMS_PER_KILOGRAM,
  NANOGRAMS_PER_POUND,
  formatCanonicalMass,
  formatMassView,
  formatWeightDisplay,
  massViewFromNg,
  parseMassDraft,
  parseWeightNg,
  parseWeightToNg,
  resolveMassEdit,
  weightUnitFromSettings,
} from "../../lib/mass";

describe("mass — exact BigInt conversions", () => {
  it("uses the same factor table as the Rust domain", () => {
    expect(NANOGRAMS_PER_GRAM).toBe(1_000_000_000n);
    expect(NANOGRAMS_PER_KILOGRAM).toBe(1_000_000_000_000n);
    expect(NANOGRAMS_PER_POUND).toBe(453_592_370_000n);
    expect(DEFAULT_MASS_UNIT).toBe("g");
  });

  it("round-trips one pound through kg and g exactly", () => {
    const pound = parseWeightToNg("1", "lb");
    expect(pound).toEqual({ ok: true, weightNg: 453_592_370_000n });
    if (!pound.ok) return;
    expect(formatWeightDisplay(pound.weightNg, "lb")).toBe("1");
    expect(formatWeightDisplay(pound.weightNg, "kg")).toBe("0.45359237");
    expect(formatWeightDisplay(pound.weightNg, "g")).toBe("453.59237");
    expect(parseWeightToNg("0.45359237", "kg")).toEqual({
      ok: true,
      weightNg: 453_592_370_000n,
    });
    expect(parseWeightToNg("453.59237", "g")).toEqual({
      ok: true,
      weightNg: 453_592_370_000n,
    });
  });

  it("keeps fractional values exact and refuses sub-nanogram values", () => {
    expect(parseWeightToNg("1.5", "kg")).toEqual({
      ok: true,
      weightNg: 1_500_000_000_000n,
    });
    expect(parseWeightToNg("0.5", "lb")).toEqual({
      ok: true,
      weightNg: 226_796_185_000n,
    });
    expect(formatWeightDisplay(1_500_000_000_000n, "kg")).toBe("1.5");
    expect(formatWeightDisplay(1_500_000_000_000n, "g")).toBe("1500");
    const small = parseWeightToNg("0.0000000001", "g");
    expect(small.ok).toBe(false);
    if (!small.ok) expect(small.error).toContain("nanogram");
    expect(parseWeightToNg("0.000000001", "g")).toEqual({ ok: true, weightNg: 1n });
    expect(parseWeightNg("9223372036854775808")).toEqual(
      expect.objectContaining({ ok: false }),
    );
    expect(parseWeightNg("9223372036854775807")).toEqual({
      ok: true,
      weightNg: MAX_NANOGRAMS,
    });
    expect(parseWeightToNg("1.000000000000000000000000000", "kg")).toEqual({
      ok: true,
      weightNg: NANOGRAMS_PER_KILOGRAM,
    });
    expect(parseWeightToNg("453.592370000000000000000000", "g")).toEqual({
      ok: true,
      weightNg: 453_592_370_000n,
    });
    expect(parseMassDraft("1.000000000000000000000000000", "kg")).toEqual({
      ok: true,
      input: { value: "1.000000000000000000000000000", unit: "kg" },
    });
  });

  it("refuses malformed input with the Rust parser's rules", () => {
    for (const bad of ["", " ", "-1", "+1", "0", "0.0", "1e3", "1E3", "1.2.3", "abc", ".5", "1."]) {
      expect(parseWeightToNg(bad, "g").ok, bad).toBe(false);
    }
    for (const bad of ["", "-1", "1.5", "1e3", "abc"]) {
      expect(parseWeightNg(bad).ok, bad).toBe(false);
    }
  });

  it("formats display values deterministically and keeps canonical separate", () => {
    expect(formatWeightDisplay(0n, "g")).toBe("0");
    expect(formatWeightDisplay(1n, "g")).toBe("0.000000001");
    expect(formatWeightDisplay(1n, "kg")).toBe("0.000000000001");
    expect(formatWeightDisplay(1n, "lb")).toBe("0.000000000002");
    expect(formatWeightDisplay(453_592_370_000n, "lb")).toBe("1");
    const view = massViewFromNg(1_500_000_000n, "g");
    expect(view).toEqual({ value: "1.5", unit: "g", weight_ng: "1500000000" });
    expect(formatMassView(view)).toBe("1.5 g");
    expect(formatMassView(null)).toBe("—");
    expect(formatCanonicalMass("1500000000000", "kg")).toBe("1.5 kg");
  });

  it("reads the organisation unit out of settings values", () => {
    expect(
      weightUnitFromSettings([{ key: "inventory.weight_unit", value: "kg" }]),
    ).toBe("kg");
    expect(
      weightUnitFromSettings([{ key: "inventory.weight_unit", value: "oz" }]),
    ).toBe("g");
    expect(weightUnitFromSettings(undefined)).toBe("g");
  });
});

describe("mass — dirty-field behaviour", () => {
  const previous = massViewFromNg(1_500_000_000n, "g");

  it("does not resend an untouched rounded display value", () => {
    expect(resolveMassEdit(previous, "1.500000000", "g", false)).toEqual({
      kind: "unchanged",
    });
  });

  it("sends only a touched value, and clears on a touched empty field", () => {
    expect(resolveMassEdit(previous, "2", "g", true)).toEqual({
      kind: "set",
      input: { value: "2", unit: "g" },
    });
    expect(resolveMassEdit(previous, "1.5", "g", true)).toEqual({ kind: "unchanged" });
    expect(resolveMassEdit(previous, "", "g", true)).toEqual({ kind: "clear" });
    expect(resolveMassEdit(previous, "nope", "g", true)).toEqual(
      expect.objectContaining({ kind: "invalid" }),
    );
  });

  it("maps a blank create draft to no weight and rejects invalid text", () => {
    expect(parseMassDraft("", "kg")).toEqual({ ok: true, input: null });
    expect(parseMassDraft(" 2.5 ", "kg")).toEqual({
      ok: true,
      input: { value: "2.5", unit: "kg" },
    });
    expect(parseMassDraft("0", "kg").ok).toBe(false);
  });

  it("keeps an unchanged pound display value instead of failing as sub-nanogram", () => {
    const pounds = massViewFromNg(500_000_000_000n, "lb");
    expect(pounds.value).not.toBe("1");
    const edited = resolveMassEdit(pounds, pounds.value, "lb", true);
    expect(edited).toEqual({ kind: "unchanged" });
    const grown = resolveMassEdit(massViewFromNg(1_000_000_000n, "lb"), "1", "lb", true);
    expect(grown).toEqual({ kind: "set", input: { value: "1", unit: "lb" } });
  });
});
