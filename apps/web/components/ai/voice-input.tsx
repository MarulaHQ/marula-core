"use client";
/**
 * The one on-device voice control used by quoting, workflows, reports and
 * dashboards. Audio is never recorded, stored or uploaded: the browser's local
 * recognizer returns text and this component merges it into the editable field.
 *
 * States: idle, listening, paused, stopping, stopped, error, unsupported.
 * Callers can hide the trigger where an unsupported browser should offer no
 * control (quoting), explain it after a click (workflow), or show a truthful
 * inline notice (reports and dashboards).
 */
import { Button, Spinner } from "@marula-core/ui";
import { Icon } from "@marula-core/ui/kit";
import { useCallback, useEffect, useRef, useState } from "react";
import {
  classifySpeechError,
  localSpeechRecognitionCtor,
  probeLocalSpeech,
  SPEECH_UNSUPPORTED_MESSAGE,
  speechFailureMessage,
  type SpeechRecognitionLike,
} from "../../lib/on-device-speech";

export type VoiceSurface = "quote" | "workflow" | "report";
export type VoiceUnsupportedMode = "hide" | "explain" | "notice";
type VoicePhase =
  | "idle"
  | "listening"
  | "paused"
  | "stopping"
  | "stopped"
  | "error"
  | "unsupported";

const SKIN = {
  quote: {
    card: "m-dsc-talk",
    head: "m-dsc-talk-head",
    chip: "m-dsc-chip m-dsc-chip-gold",
    clock: "m-dsc-talk-clock",
    wave: "m-dsc-wave",
    transcript: "m-dsc-transcript",
    dim: "m-dsc-dim",
    hint: "m-dsc-hint",
  },
  workflow: {
    card: "wf-ai-talk",
    head: "wf-ai-talk-head",
    chip: "wf-ai-chip gold",
    clock: "wf-ai-clock",
    wave: "wf-ai-wave",
    transcript: "wf-ai-transcript",
    dim: "wf-ai-dim",
    hint: "wf-ai-hint",
  },
  report: {
    card: "grid gap-3 rounded-[16px] border p-4",
    head: "flex flex-wrap items-center gap-2",
    chip: "inline-flex items-center gap-1 rounded-full px-2.5 py-1 text-[12px] font-semibold bg-[var(--m-surface-2)] text-[var(--m-text-secondary)]",
    clock: "ml-auto font-mono text-[12px] tabular-nums text-muted-foreground",
    wave: "flex h-6 items-end gap-1",
    transcript: "min-h-10 text-[13px] leading-[1.5] text-foreground",
    dim: "text-muted-foreground",
    hint: "text-[12px] leading-[1.5] text-muted-foreground",
  },
} as const;

function mergeSpeech(base: string, spoken: string): string {
  const words = spoken.trim();
  if (words === "") return base;
  return base.trim() === "" ? words : `${base.trimEnd()}\n\n${words}`;
}

function clock(seconds: number): string {
  const minutes = Math.floor(seconds / 60)
    .toString()
    .padStart(2, "0");
  const rest = (seconds % 60).toString().padStart(2, "0");
  return `${minutes}:${rest}`;
}

export interface VoiceInputProps {
  surface: VoiceSurface;
  /** Test-id prefix: describe, workflow-ai, report-voice. */
  prefix: string;
  value: string;
  onChange: (next: string) => void;
  active: boolean;
  onActiveChange: (active: boolean) => void;
  disabled?: boolean;
  subject?: string;
  transcriptTestId?: string;
  placeholder?: string;
  hint?: string;
  unsupportedMode?: VoiceUnsupportedMode;
}

export function VoiceInput({
  surface,
  prefix,
  value,
  onChange,
  active,
  onActiveChange,
  disabled = false,
  subject = surface === "quote" ? "quote" : surface === "workflow" ? "workflow" : "report",
  transcriptTestId,
  placeholder = "Say it the way you would tell a colleague.",
  hint = "Say it in your own words. You can edit any word before generating.",
  unsupportedMode = "notice",
}: VoiceInputProps): React.JSX.Element | null {
  const skin = SKIN[surface];
  const [ctor] = useState(() => localSpeechRecognitionCtor());
  const [phase, setPhase] = useState<VoicePhase>("idle");
  const [finalText, setFinalText] = useState("");
  const [interim, setInterim] = useState("");
  const [seconds, setSeconds] = useState(0);
  const [failure, setFailure] = useState<string | null>(null);
  const subjectRef = useRef(subject);
  const valueRef = useRef(value);
  const onChangeRef = useRef(onChange);
  const onActiveChangeRef = useRef(onActiveChange);
  const baseRef = useRef(value);
  const lastEmittedRef = useRef(value);
  // The exact pieces the last emit appended: the base it used and the speech
  // segment (including the separator) it added. Reconciliation removes only
  // that appended segment from an external update, never a matching word
  // inside the original prompt.
  const emittedBaseRef = useRef("");
  const emittedSegmentRef = useRef("");
  const finalRef = useRef("");
  const recognitionRef = useRef<SpeechRecognitionLike | null>(null);
  const finishRef = useRef(false);
  const cancelledRef = useRef(false);
  const finishedRef = useRef(false);
  const endedRef = useRef(false);
  const pausingRef = useRef(false);

  subjectRef.current = subject;
  valueRef.current = value;
  onChangeRef.current = onChange;
  onActiveChangeRef.current = onActiveChange;

  // An external edit can land while dictation is open (an upload appends text
  // to the prompt, or the user types). Rebase the voice pass onto that latest
  // value instead of rebuilding from the activation snapshot. If the external
  // value still contains the exact output our last emit produced, remove only
  // the speech segment that emit appended, so the next emit appends it once
  // more after the external text. Matching the whole prior output first avoids
  // mistaking the same words in the original prompt for dictated speech.
  if (active && value !== lastEmittedRef.current) {
    let nextBase = value;
    const priorOutput = lastEmittedRef.current;
    const segment = emittedSegmentRef.current;
    if (segment !== "") {
      const priorAt = value.lastIndexOf(priorOutput);
      if (priorAt >= 0) {
        const segmentStart = priorAt + emittedBaseRef.current.length;
        nextBase =
          value.slice(0, segmentStart) +
          value.slice(segmentStart + segment.length);
      }
    }
    baseRef.current = nextBase;
    lastEmittedRef.current = value;
  }

  const emitCurrent = useCallback(() => {
    const base = baseRef.current;
    const spoken = finalRef.current.trim();
    const basePart = base.trim() === "" ? "" : base.trimEnd();
    const segment = spoken === "" ? "" : basePart === "" ? spoken : `\n\n${spoken}`;
    const next = mergeSpeech(base, finalRef.current);
    if (next !== lastEmittedRef.current) {
      emittedBaseRef.current = basePart;
      emittedSegmentRef.current = segment;
      lastEmittedRef.current = next;
      onChangeRef.current(next);
    }
  }, []);

  const complete = useCallback(() => {
    finishedRef.current = true;
    finishRef.current = false;
    pausingRef.current = false;
    setInterim("");
    setPhase("stopped");
    emitCurrent();
    onActiveChangeRef.current(false);
  }, [emitCurrent]);

  useEffect(() => {
    if (!active) return;
    baseRef.current = valueRef.current;
    lastEmittedRef.current = valueRef.current;
    emittedBaseRef.current = "";
    emittedSegmentRef.current = "";
    finalRef.current = "";
    cancelledRef.current = false;
    finishedRef.current = false;
    endedRef.current = false;
    pausingRef.current = false;
    finishRef.current = false;
    setFinalText("");
    setInterim("");
    setFailure(null);
    setSeconds(0);

    if (ctor === null) {
      setPhase("error");
      setFailure(speechFailureMessage("unavailable", subjectRef.current));
      return;
    }

    let disposed = false;
    setPhase("listening");
    const language = typeof navigator === "undefined" ? "en-US" : navigator.language;
    void probeLocalSpeech(ctor, language).then((probe) => {
      if (disposed || cancelledRef.current) return;
      if (probe === "unavailable") {
        setPhase("error");
        setFailure(speechFailureMessage("language", subjectRef.current));
        return;
      }
      let recognition: SpeechRecognitionLike;
      try {
        recognition = new ctor();
      } catch {
        setPhase("error");
        setFailure(speechFailureMessage("unavailable", subjectRef.current));
        return;
      }
      recognition.lang = language;
      recognition.continuous = true;
      recognition.interimResults = true;
      recognition.processLocally = true;
      recognition.onresult = (event) => {
        let settled = finalRef.current;
        let pending = "";
        for (let index = event.resultIndex; index < event.results.length; index += 1) {
          const result = event.results[index];
          if (result === undefined) continue;
          const words = result[0]?.transcript ?? "";
          if (result.isFinal) settled += `${words.trim()} `;
          else pending += words;
        }
        finalRef.current = settled;
        setFinalText(settled);
        setInterim(pending);
        emitCurrent();
      };
      recognition.onerror = (event) => {
        if (cancelledRef.current || finishRef.current) return;
        setInterim("");
        setPhase("error");
        setFailure(
          speechFailureMessage(classifySpeechError(event?.error), subjectRef.current),
        );
        emitCurrent();
      };
      recognition.onend = () => {
        endedRef.current = true;
        setInterim("");
        if (finishRef.current) {
          complete();
          return;
        }
        if (pausingRef.current) {
          pausingRef.current = false;
        }
      };
      recognitionRef.current = recognition;
      try {
        recognition.start();
      } catch {
        setPhase("error");
        setFailure(speechFailureMessage("recognizer", subjectRef.current));
      }
    });

    return () => {
      disposed = true;
      if (recognitionRef.current !== null) {
        try {
          recognitionRef.current.abort();
        } catch {
          // Already stopped.
        }
        recognitionRef.current = null;
      }
    };
  }, [active, ctor, complete, emitCurrent]);

  useEffect(() => {
    if (phase !== "listening") return;
    const timer = window.setInterval(() => setSeconds((valueNow) => valueNow + 1), 1_000);
    return () => window.clearInterval(timer);
  }, [phase]);

  const finish = useCallback(() => {
    const recognition = recognitionRef.current;
    if (recognition === null || endedRef.current || finishedRef.current) {
      complete();
      return;
    }
    finishRef.current = true;
    setPhase("stopping");
    try {
      recognition.stop();
    } catch {
      finishRef.current = false;
      complete();
    }
  }, [complete]);

  const pause = useCallback(() => {
    const recognition = recognitionRef.current;
    if (recognition === null || phase !== "listening") return;
    setPhase("paused");
    pausingRef.current = true;
    try {
      recognition.stop();
    } catch {
      pausingRef.current = false;
    }
  }, [phase]);

  const resume = useCallback(() => {
    const recognition = recognitionRef.current;
    if (recognition === null || phase !== "paused") return;
    pausingRef.current = false;
    endedRef.current = false;
    setPhase("listening");
    try {
      recognition.start();
    } catch {
      setPhase("error");
      setFailure(speechFailureMessage("recognizer", subjectRef.current));
    }
  }, [phase]);

  const cancel = useCallback(() => {
    cancelledRef.current = true;
    if (recognitionRef.current !== null) {
      try {
        recognitionRef.current.abort();
      } catch {
        // Already stopped.
      }
    }
    finalRef.current = "";
    lastEmittedRef.current = baseRef.current;
    emittedBaseRef.current = "";
    emittedSegmentRef.current = "";
    onChangeRef.current(baseRef.current);
    setInterim("");
    setFinalText("");
    setFailure(null);
    setPhase("idle");
    onActiveChangeRef.current(false);
  }, []);

  const closeAfterFailure = useCallback(() => {
    cancelledRef.current = true;
    if (recognitionRef.current !== null) {
      try {
        recognitionRef.current.abort();
      } catch {
        // Already stopped.
      }
      recognitionRef.current = null;
    }
    setInterim("");
    setPhase("stopped");
    emitCurrent();
    onActiveChangeRef.current(false);
  }, [emitCurrent]);

  if (!active) {
    if (ctor === null && unsupportedMode === "hide") return null;
    if (ctor === null && unsupportedMode === "notice" && phase !== "stopped") {
      return (
        <p
          className={skin.hint}
          role="status"
          data-testid={`${prefix}-unsupported`}
          data-state="unsupported"
        >
          {SPEECH_UNSUPPORTED_MESSAGE}
        </p>
      );
    }
    return (
      <div className="flex flex-wrap items-center gap-2">
        <Button
          variant="secondary"
          size="sm"
          disabled={disabled}
          onClick={() => onActiveChange(true)}
          data-testid={`${prefix}-talk`}
        >
          <Icon name="mic" size={15} /> Talk
        </Button>
        {phase === "stopped" ? (
          <p
            className={skin.hint}
            role="status"
            data-state="stopped"
            data-testid={`${prefix}-stopped`}
          >
            Stopped. The words are in the box; edit them before generating.
          </p>
        ) : null}
      </div>
    );
  }

  const statusWord =
    phase === "error"
      ? "Not listening"
      : phase === "paused"
        ? "Paused"
        : phase === "stopping"
          ? "Stopping"
          : "Listening";

  return (
    <div
      className={skin.card}
      role="group"
      aria-label={`Voice input for ${subject}`}
      data-testid={`${prefix}-talk-card`}
      data-state={phase}
    >
      <div className={skin.head}>
        <span className={skin.chip}>
          <Icon name="mic" size={13} /> {statusWord}
        </span>
        <span className={skin.hint}>Audio is turned into text, then discarded</span>
        <span className={skin.clock} aria-hidden="true">
          {clock(seconds)}
        </span>
      </div>
      {failure === null ? (
        <div className={skin.wave} aria-hidden="true">
          {Array.from({ length: 12 }, (_, index) => (
            <i
              key={index}
              className={
                surface === "report"
                  ? "w-1 rounded-full bg-[var(--m-primary)] opacity-70"
                  : undefined
              }
              style={
                surface === "report"
                  ? { height: `${8 + ((index * 7) % 17)}px` }
                  : undefined
              }
            />
          ))}
        </div>
      ) : null}
      <p
        className={skin.transcript}
        aria-live="polite"
        data-testid={transcriptTestId ?? `${prefix}-transcript`}
      >
        {failure !== null ? (
          <span className={skin.dim}>Nothing is recording. Your words stay on your device.</span>
        ) : (
          <>
            {finalText}
            <span className={skin.dim}>{interim}</span>
            {finalText === "" && interim === "" ? (
              <span className={skin.dim}>{placeholder}</span>
            ) : null}
          </>
        )}
      </p>
      {failure !== null ? (
        <p
          className={skin.hint}
          role="alert"
          data-testid={`${prefix}-talk-failure`}
        >
          {failure}
        </p>
      ) : (
        <p className={skin.hint}>{hint}</p>
      )}
      {failure !== null ? (
        <div className="flex items-center gap-2">
          <Button size="sm" variant="secondary" onClick={closeAfterFailure}>
            Back to typing
          </Button>
        </div>
      ) : (
        <div className="flex flex-wrap items-center gap-2">
          <Button
            size="sm"
            variant="secondary"
            onClick={phase === "paused" ? resume : pause}
            disabled={phase === "stopping"}
          >
            <Icon name={phase === "paused" ? "play" : "pause"} size={15} />
            {phase === "paused" ? "Resume" : "Pause"}
          </Button>
          <Button size="sm" variant="ghost" onClick={cancel}>
            Cancel
          </Button>
          <span className="flex-1" />
          <Button
            size="sm"
            variant="primary"
            onClick={finish}
            disabled={phase === "stopping"}
            data-testid={`${prefix}-stop`}
          >
            {phase === "stopping" ? <Spinner /> : <Icon name="stop" size={15} />}{" "}
            {phase === "stopping" ? "Finishing the words…" : "Stop and review"}
          </Button>
        </div>
      )}
    </div>
  );
}
