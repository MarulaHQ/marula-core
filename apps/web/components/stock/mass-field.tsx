"use client";

// Reusable weight entry: a decimal input plus the effective unit, so every
// surface labels its weight field with the unit the value is entered in.
// Styling stays in each surface's grid; this owns only the input semantics.

import { Input, Label } from "@marula-core/ui";
import type { WeightUnit } from "../../lib/mass";

export function MassField({
  id,
  label = "Weight",
  unit,
  value,
  onChange,
  placeholder,
  disabled,
  testId,
  hint,
}: {
  id: string;
  label?: string;
  unit: WeightUnit;
  value: string;
  onChange: (value: string) => void;
  placeholder?: string;
  disabled?: boolean;
  testId?: string;
  hint?: string;
}): React.ReactNode {
  return (
    <div className="grid gap-1">
      <Label htmlFor={id}>
        {label} ({unit})
      </Label>
      <Input
        id={id}
        inputMode="decimal"
        value={value}
        placeholder={placeholder ?? unit}
        disabled={disabled}
        onChange={(event) => onChange(event.target.value)}
        data-testid={testId}
      />
      {hint !== undefined ? (
        <p className="text-xs" style={{ color: "var(--m-text-muted)" }}>
          {hint}
        </p>
      ) : null}
    </div>
  );
}
