"use client";

// Shared pieces for the analytics report panels (issue 419-issue 422): filter fields,
// summary metrics, state blocks and the table frame. Every colour is a
// --m-* token; the table frame matches the /reports and /reports/analytics
// data-surface shape.

import {
  Button,
  Card,
  FieldHint,
  Input,
  Label,
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
  Spinner,
} from "@marula-core/ui";
import type { ReactNode } from "react";
import { InsightState } from "../../insight/insight-state";

/** Radix Select forbids an empty-string item value, so "all" is represented
 * by this sentinel and translated back to "" at the field boundary. */
export const ALL_VALUE = "__all__";

export interface SelectOption {
  value: string;
  label: string;
}

export function SelectField({
  id,
  label,
  value,
  onChange,
  options,
  hint,
  disabled,
}: {
  id: string;
  label: string;
  value: string;
  onChange: (value: string) => void;
  options: readonly SelectOption[];
  hint?: string;
  disabled?: boolean;
}): React.JSX.Element {
  const selectValue = value === "" ? ALL_VALUE : value;
  return (
    <div className="grid gap-1">
      <Label htmlFor={id}>{label}</Label>
      <Select
        value={selectValue}
        onValueChange={(next: string) => onChange(next === ALL_VALUE ? "" : next)}
        disabled={disabled}
      >
        <SelectTrigger id={id} className="w-full">
          <SelectValue />
        </SelectTrigger>
        <SelectContent>
          {options.map((option) => {
            const itemValue = option.value === "" ? ALL_VALUE : option.value;
            return (
              <SelectItem key={itemValue} value={itemValue}>
                {option.label}
              </SelectItem>
            );
          })}
        </SelectContent>
      </Select>
      {hint !== undefined ? <FieldHint>{hint}</FieldHint> : null}
    </div>
  );
}

export function DateField({
  id,
  label,
  value,
  onChange,
  hint,
}: {
  id: string;
  label: string;
  value: string;
  onChange: (value: string) => void;
  hint?: string;
}): React.JSX.Element {
  return (
    <div className="grid gap-1">
      <Label htmlFor={id}>{label}</Label>
      <Input
        id={id}
        type="date"
        value={value}
        onChange={(event) => onChange(event.target.value)}
      />
      {hint !== undefined ? <FieldHint>{hint}</FieldHint> : null}
    </div>
  );
}

export function TextField({
  id,
  label,
  value,
  onChange,
  placeholder,
  hint,
  type = "text",
  maxLength,
  min,
  max,
  inputMode,
}: {
  id: string;
  label: string;
  value: string;
  onChange: (value: string) => void;
  placeholder?: string;
  hint?: string;
  type?: "text" | "number";
  maxLength?: number;
  min?: number;
  max?: number;
  inputMode?: "text" | "numeric" | "decimal";
}): React.JSX.Element {
  return (
    <div className="grid gap-1">
      <Label htmlFor={id}>{label}</Label>
      <Input
        id={id}
        type={type}
        value={value}
        maxLength={maxLength}
        min={min}
        max={max}
        inputMode={inputMode}
        placeholder={placeholder}
        onChange={(event) => onChange(event.target.value)}
      />
      {hint !== undefined ? <FieldHint>{hint}</FieldHint> : null}
    </div>
  );
}

export function ServiceTypeField({
  id,
  label,
  value,
  onChange,
  serviceTypes,
  hint,
}: {
  id: string;
  label: string;
  value: string;
  onChange: (value: string) => void;
  serviceTypes: readonly { slug: string; label: string }[];
  hint?: string;
}): React.JSX.Element {
  // Free text with category suggestions: reports also carry non-category
  // buckets (`uncategorized`, legacy work types, expense/cost_line/credit).
  const listId = `${id}-service-types`;
  return (
    <div className="grid gap-1">
      <Label htmlFor={id}>{label}</Label>
      <Input
        id={id}
        type="text"
        list={listId}
        value={value}
        placeholder="All service types"
        onChange={(event) => onChange(event.target.value)}
      />
      <datalist id={listId}>
        {serviceTypes.map((serviceType) => (
          <option key={serviceType.slug} value={serviceType.slug}>
            {serviceType.label}
          </option>
        ))}
      </datalist>
      {hint !== undefined ? <FieldHint>{hint}</FieldHint> : null}
    </div>
  );
}

export function FilterCard({
  label,
  onReset,
  resetDisabled,
  note,
  children,
}: {
  label: string;
  onReset: () => void;
  resetDisabled?: boolean;
  note?: string;
  children: ReactNode;
}): React.JSX.Element {
  return (
    <Card className="grid gap-3 p-4">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h2
          className="text-[12px] font-semibold uppercase tracking-[0.06em]"
          style={{ color: "var(--m-text-muted)" }}
        >
          {label}
        </h2>
        <Button variant="ghost" size="sm" onClick={onReset} disabled={resetDisabled}>
          Reset filters
        </Button>
      </div>
      <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-4">{children}</div>
      {note !== undefined ? (
        <p className="text-[12px]" style={{ color: "var(--m-text-muted)" }}>
          {note}
        </p>
      ) : null}
    </Card>
  );
}

export function MetricsGrid({ children }: { children: ReactNode }): React.JSX.Element {
  return (
    <div
      className="grid gap-2"
      style={{ gridTemplateColumns: "repeat(auto-fit, minmax(10rem, 1fr))" }}
    >
      {children}
    </div>
  );
}

/** One summary block, drawn the way the scorecard metrics are. */
export function MetricCard({
  label,
  value,
  hint,
}: {
  label: string;
  value: string;
  hint?: string;
}): React.JSX.Element {
  return (
    <div
      className="min-w-0 rounded-[12px] p-3"
      style={{ border: "1px solid var(--m-border)", background: "var(--m-surface)" }}
    >
      <div
        className="text-[12px] font-semibold uppercase tracking-[0.06em]"
        style={{ color: "var(--m-text-muted)" }}
      >
        {label}
      </div>
      <div
        className="mt-1 text-[18px] font-semibold tabular-nums"
        style={{ color: "var(--m-text)" }}
      >
        {value}
      </div>
      {hint !== undefined ? (
        <div className="mt-0.5 text-[12px]" style={{ color: "var(--m-text-muted)" }}>
          {hint}
        </div>
      ) : null}
    </div>
  );
}

/** Coverage / unconverted caveats from the report payloads. */
export function StatusNote({
  title,
  items,
}: {
  title: string;
  items: readonly string[];
}): React.JSX.Element | null {
  if (items.length === 0) return null;
  return (
    <div
      role="status"
      className="grid gap-1 rounded-[var(--m-radius-control)] px-3 py-2 text-[13px]"
      style={{
        background: "var(--m-status-warning-bg)",
        color: "var(--m-status-warning-fg)",
      }}
    >
      <p className="font-semibold">{title}</p>
      <ul className="grid gap-1" style={{ margin: 0, paddingLeft: 18 }}>
        {items.map((item, index) => (
          <li key={`${index}-${item}`}>{item}</li>
        ))}
      </ul>
    </div>
  );
}

export function InlineAlert({ children }: { children: ReactNode }): React.JSX.Element {
  return (
    <div
      role="alert"
      className="rounded-[var(--m-radius-control)] px-3 py-2 text-[13px] font-medium"
      style={{
        background: "var(--m-status-danger-bg)",
        color: "var(--m-status-danger-fg)",
      }}
    >
      {children}
    </div>
  );
}

export function LoadingPanel({ label }: { label: string }): React.JSX.Element {
  return (
    <div className="flex justify-center p-6">
      <Spinner label={label} />
    </div>
  );
}

export function ErrorPanel({
  title,
  message,
  onRetry,
}: {
  title: string;
  message: string;
  onRetry: () => void;
}): React.JSX.Element {
  return (
    <InsightState
      tone="error"
      title={title}
      hint={message}
      primary={
        <Button variant="primary" size="sm" onClick={onRetry}>
          Try again
        </Button>
      }
    />
  );
}

export function EmptyPanel({
  title,
  hint,
  action,
}: {
  title: string;
  hint: string;
  action?: ReactNode;
}): React.JSX.Element {
  return <InsightState title={title} hint={hint} primary={action} />;
}

/** Keyboard-reachable horizontal scroll frame for a data table. */
export function TableFrame({
  label,
  children,
}: {
  label: string;
  children: ReactNode;
}): React.JSX.Element {
  return (
    <div
      role="region"
      aria-label={label}
      tabIndex={0}
      className="overflow-x-auto rounded-[16px] border"
      style={{ borderColor: "var(--m-border)", background: "var(--m-surface)" }}
    >
      {children}
    </div>
  );
}

