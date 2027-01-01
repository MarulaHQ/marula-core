"use client";
/**
 * TranscriptPanel — the shared "describe it" composer for reports and
 * dashboards. It owns the editable text, the on-device voice control and the
 * character count; the server owns validation and the draft.
 *
 * The text field is the one input the authoring endpoint receives. Voice only
 * appends text locally; audio is never recorded, stored or sent anywhere.
 */
import { Button, Spinner } from "@marula-core/ui";
import { Field, Textarea } from "@marula-core/ui/kit";
import { useState } from "react";
import { VoiceInput } from "../ai/voice-input";

export interface TranscriptPanelProps {
  value: string;
  onChange: (next: string) => void;
  onGenerate: () => void;
  busy: boolean;
  /** The transcript was cleared or never filled: Generate stays off, not dead. */
  disabled: boolean;
  surface?: "report" | "dashboard";
}

export function TranscriptPanel({
  value,
  onChange,
  onGenerate,
  busy,
  disabled,
  surface = "report",
}: TranscriptPanelProps) {
  const [talking, setTalking] = useState(false);
  const isDashboard = surface === "dashboard";
  const prefix = isDashboard ? "dashboard-voice" : "report-voice";

  // Generate stays off while the microphone is open, so busy and talking cannot
  // race; the VoiceInput cleanup aborts when the panel unmounts.
  return (
    <section
      aria-label={isDashboard ? "Describe the dashboard" : "Describe the report"}
      className="grid gap-3"
    >
      <Field
        label={isDashboard ? "What should this dashboard show?" : "What should this report answer?"}
        hint={
          isDashboard
            ? "Name the few numbers or charts you want to scan first, and any grouping or period that matters. You can type or talk."
            : "Write it as you would say it — the data it reads, what it groups by, what it counts, and how far back it looks. You can type or talk."
        }
      >
        <Textarea
          value={value}
          onChange={(event) => onChange(event.target.value)}
          placeholder={
            isDashboard
              ? "A service desk overview: open tickets by priority, SLA compliance and workload by technician."
              : "Tickets opened this month by priority, as a bar chart."
          }
          rows={4}
          className="h-auto min-h-[92px]"
          disabled={busy}
          readOnly={talking}
          aria-readonly={talking || undefined}
        />
      </Field>

      <VoiceInput
        surface="report"
        prefix={prefix}
        value={value}
        onChange={onChange}
        active={talking}
        onActiveChange={setTalking}
        disabled={busy}
        subject={isDashboard ? "dashboard" : "report"}
        placeholder={
          isDashboard
            ? "Say the cards you want to see and which one matters most."
            : "Say the view, the grouping, the measure and the chart you want."
        }
        hint={
          isDashboard
            ? "Audio is turned into text on this device and discarded. Edit the words before generating."
            : "Audio is turned into text on this device and discarded. Edit the words before generating."
        }
        unsupportedMode="notice"
      />

      <div className="flex flex-wrap items-center gap-3">
        <Button
          variant="primary"
          onClick={onGenerate}
          disabled={disabled || busy || talking}
        >
          {busy ? <Spinner /> : null} Generate a draft
        </Button>
        <span className="text-[12px] tabular-nums text-muted-foreground">
          {value.trim().length} characters
        </span>
        <span className="text-[12px] text-muted-foreground">
          A draft is validated against the same registry the builder saves through.
          Nothing is stored until you accept it.
        </span>
      </div>
    </section>
  );
}
