"use client";
/**
 * TranscriptPanel — the "describe it" composer.
 *
 * One free-text field, named as the sentence it wants, plus the one button
 * that starts a draft and an on-device voice control. Speech is turned into
 * text in the browser (`processLocally`) and discarded; a browser without
 * on-device recognition shows the reason instead of a dead button. A draft is
 * never stored until accepted.
 */
import { Button, Spinner } from "@marula-core/ui";
import { Field, Icon, Textarea } from "@marula-core/ui/kit";
import { useEffect, useId, useMemo, useRef, useState } from "react";
import {
  localSpeechRecognitionCtor,
  speechLanguage,
  type SpeechRecognitionCtor,
  type SpeechRecognitionLike,
} from "../../lib/speech";

const MAX_TRANSCRIPT_CHARS = 8000;
const STOP_FALLBACK_MS = 1500;

export interface TranscriptPanelProps {
  value: string;
  onChange: (next: string) => void;
  onGenerate: () => void;
  busy: boolean;
  /** The transcript was cleared or never filled: Generate stays off, not dead. */
  disabled: boolean;
  /** Which surface the composer describes; changes only the copy. */
  subject?: "report" | "dashboard";
}

type VoiceState =
  | "idle"
  | "listening"
  | "paused"
  | "stopped"
  | "unsupported"
  | "permission"
  | "language"
  | "error";

function joinWords(base: string, addition: string): string {
  if (addition === "") return base;
  if (base === "") return addition;
  return /\s$/.test(base) ? `${base}${addition}` : `${base} ${addition}`;
}

function compose(base: string, finalText: string, interim: string): string {
  let text = joinWords(base, finalText.trim());
  text = joinWords(text, interim.trim());
  return text;
}

function voiceStatusWord(state: VoiceState, stopping: boolean): string {
  switch (state) {
    case "listening":
      return stopping ? "Finishing the words…" : "Listening";
    case "paused":
      return "Paused";
    case "stopped":
      return "Stopped";
    case "unsupported":
      return "Unavailable";
    case "permission":
      return "Microphone blocked";
    case "language":
      return "Language unavailable";
    case "error":
      return "Not listening";
    default:
      return "Ready";
  }
}

export function TranscriptPanel({
  value,
  onChange,
  onGenerate,
  busy,
  disabled,
  subject = "report",
}: TranscriptPanelProps) {
  const voiceHintId = useId();
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  const speakable = useMemo<SpeechRecognitionCtor | null>(
    () => localSpeechRecognitionCtor(),
    [],
  );
  const [voiceState, setVoiceState] = useState<VoiceState>(
    speakable === null ? "unsupported" : "idle",
  );
  const [starting, setStarting] = useState(false);
  const [stopping, setStopping] = useState(false);
  const [interim, setInterim] = useState("");
  const [voiceMessage, setVoiceMessage] = useState<string | null>(null);

  const onChangeRef = useRef(onChange);
  onChangeRef.current = onChange;
  const valueRef = useRef(value);
  valueRef.current = value;
  const recognitionRef = useRef<SpeechRecognitionLike | null>(null);
  const baseRef = useRef(value);
  const finalsRef = useRef("");
  const interimRef = useRef("");
  const finishRef = useRef(false);
  const pauseStopRef = useRef(false);
  const cancelledRef = useRef(false);
  const failedRef = useRef(false);
  const fallbackTimerRef = useRef<number | null>(null);
  const mountedRef = useRef(true);
  const generationRef = useRef(0);
  const startingRef = useRef(false);

  const clearFallback = () => {
    if (fallbackTimerRef.current !== null) {
      window.clearTimeout(fallbackTimerRef.current);
      fallbackTimerRef.current = null;
    }
  };

  const commitWithoutInterim = () => {
    const committed = compose(baseRef.current, finalsRef.current, "");
    baseRef.current = committed;
    finalsRef.current = "";
    interimRef.current = "";
    setInterim("");
    onChangeRef.current(committed);
  };

  const finishNow = (focusTextarea = true) => {
    clearFallback();
    finishRef.current = false;
    pauseStopRef.current = false;
    recognitionRef.current = null;
    setStopping(false);
    commitWithoutInterim();
    if (!failedRef.current && !cancelledRef.current) {
      setVoiceState("stopped");
      setVoiceMessage(null);
    }
    if (focusTextarea) textareaRef.current?.focus();
  };

  const beginSession = (base: string) => {
    if (speakable === null) return;
    clearFallback();
    baseRef.current = base;
    finalsRef.current = "";
    interimRef.current = "";
    setInterim("");
    failedRef.current = false;
    cancelledRef.current = false;
    finishRef.current = false;
    pauseStopRef.current = false;
    setStopping(false);
    const recognition = new speakable();
    recognition.lang = speechLanguage();
    recognition.continuous = true;
    recognition.interimResults = true;
    recognition.processLocally = true;
    recognition.onresult = (event) => {
      if (recognitionRef.current !== recognition) return;
      let finalText = "";
      let pending = "";
      for (let index = 0; index < event.results.length; index += 1) {
        const result = event.results[index];
        if (result === undefined) continue;
        const words = (result[0]?.transcript ?? "").trim();
        if (words === "") continue;
        if (result.isFinal) finalText = joinWords(finalText, words);
        else pending = joinWords(pending, words);
      }
      finalsRef.current = finalText;
      interimRef.current = pending;
      setInterim(pending);
      onChangeRef.current(compose(baseRef.current, finalText, pending));
    };
    recognition.onerror = (event) => {
      if (recognitionRef.current !== recognition) return;
      const code = event?.error ?? "";
      if (code === "no-speech") {
        // Silence is not a failure: drop the interim words and let the
        // recogniser continue or end normally.
        const restored = compose(baseRef.current, finalsRef.current, "");
        interimRef.current = "";
        setInterim("");
        onChangeRef.current(restored);
        return;
      }
      failedRef.current = true;
      clearFallback();
      setStopping(false);
      commitWithoutInterim();
      if (code === "not-allowed" || code === "service-not-allowed" || code === "audio-capture") {
        setVoiceState("permission");
        setVoiceMessage(
          "Microphone access is blocked. Allow the microphone for this site, or type instead — nothing you said left this browser.",
        );
      } else if (code === "language-not-supported" || code === "language-unavailable") {
        setVoiceState("language");
        setVoiceMessage(
          "This browser has no on-device speech pack for your language yet. Type instead.",
        );
      } else {
        setVoiceState("error");
        setVoiceMessage(
          `Speech recognition stopped${code === "" ? "" : ` (${code})`}. Type instead — nothing you said left this browser.`,
        );
      }
    };
    recognition.onend = () => {
      if (recognitionRef.current !== recognition) return;
      recognitionRef.current = null;
      if (failedRef.current || cancelledRef.current) {
        recognitionRef.current = null;
        return;
      }
      if (finishRef.current) {
        finishNow();
        return;
      }
      if (pauseStopRef.current) {
        pauseStopRef.current = false;
        commitWithoutInterim();
        setVoiceState("paused");
        return;
      }
      finishNow();
    };
    recognitionRef.current = recognition;
    try {
      recognition.start();
      setVoiceState("listening");
      setVoiceMessage(null);
    } catch {
      recognitionRef.current = null;
      setVoiceState("error");
      setVoiceMessage(
        "Speech recognition could not start. Type instead — nothing you said left this browser.",
      );
    }
  };

  const start = async () => {
    if (speakable === null || busy || startingRef.current) return;
    const generation = generationRef.current + 1;
    generationRef.current = generation;
    startingRef.current = true;
    setStarting(true);
    setVoiceMessage(null);
    const lang = speechLanguage();
    try {
      if (typeof speakable.available === "function") {
        try {
          const status = await speakable.available({ langs: [lang], processLocally: true });
          if (!mountedRef.current || generationRef.current !== generation) return;
          if (status === "unavailable") {
            setVoiceState("language");
            setVoiceMessage(
              "This browser has no on-device speech pack for your language yet. Type instead.",
            );
            return;
          }
        } catch {
          // The probe is advisory: a failed start still reports its own error.
        }
      }
      if (!mountedRef.current || generationRef.current !== generation) return;
      beginSession(valueRef.current);
    } finally {
      if (generationRef.current === generation) {
        startingRef.current = false;
        if (mountedRef.current) setStarting(false);
      }
    }
  };

  const pause = () => {
    const recognition = recognitionRef.current;
    if (recognition === null || voiceState !== "listening") return;
    pauseStopRef.current = true;
    try {
      recognition.stop();
    } catch {
      pauseStopRef.current = false;
      commitWithoutInterim();
      setVoiceState("paused");
    }
  };

  const resume = () => {
    if (speakable === null) return;
    // A paused session has committed its finalized words into baseRef, so the
    // resumed recogniser starts from that text without replaying old results.
    baseRef.current = compose(baseRef.current, finalsRef.current, "");
    finalsRef.current = "";
    beginSession(baseRef.current);
  };

  const stop = () => {
    if (voiceState === "paused") {
      finishNow();
      return;
    }
    const recognition = recognitionRef.current;
    if (recognition === null) {
      finishNow();
      return;
    }
    finishRef.current = true;
    pauseStopRef.current = false;
    cancelledRef.current = false;
    setStopping(true);
    clearFallback();
    fallbackTimerRef.current = window.setTimeout(() => {
      const current = recognitionRef.current;
      if (current !== null) {
        try {
          current.abort();
        } catch {
          // The recogniser already ended.
        }
      }
      finishNow();
    }, STOP_FALLBACK_MS);
    try {
      recognition.stop();
    } catch {
      finishNow();
    }
  };

  const cancel = () => {
    generationRef.current += 1;
    cancelledRef.current = true;
    clearFallback();
    const recognition = recognitionRef.current;
    recognitionRef.current = null;
    if (recognition !== null) {
      try {
        recognition.abort();
      } catch {
        // Nothing left to stop.
      }
    }
    finishRef.current = false;
    pauseStopRef.current = false;
    failedRef.current = false;
    finalsRef.current = "";
    interimRef.current = "";
    setInterim("");
    setStopping(false);
    setVoiceState("idle");
    setVoiceMessage(null);
    // Cancel discards the utterance; the text as it stood before speech (plus
    // any edits typed during it) stays in the box.
    onChangeRef.current(baseRef.current);
    textareaRef.current?.focus();
  };

  // Unmount releases the microphone and ignores a late end event / probe.
  useEffect(() => {
    const mounted = mountedRef;
    mounted.current = true;
    return () => {
      mounted.current = false;
      generationRef.current += 1;
      cancelledRef.current = true;
      if (fallbackTimerRef.current !== null) {
        window.clearTimeout(fallbackTimerRef.current);
        fallbackTimerRef.current = null;
      }
      const recognition = recognitionRef.current;
      recognitionRef.current = null;
      if (recognition !== null) {
        try {
          recognition.abort();
        } catch {
          // Already stopped.
        }
      }
    };
  }, []);

  // A panel action (Generate or Accept) turns busy on: release the microphone
  // and settle any in-flight start so speech cannot keep writing into the box
  // behind the request. A paused session has no live recognizer and stays paused.
  useEffect(() => {
    if (!busy) return;
    if (startingRef.current) {
      generationRef.current += 1;
      startingRef.current = false;
      setStarting(false);
    }
    const recognition = recognitionRef.current;
    if (recognition === null) return;
    recognitionRef.current = null;
    try {
      recognition.abort();
    } catch {
      // Already stopped.
    }
    finishNow(false);
  }, [busy]);

  const handleType = (next: string) => {
    onChange(next);
    if (voiceState === "listening") {
      // Editing while listening makes the edited text the new base and drops
      // the interim words; restart the recogniser on the new base unless a
      // Stop or Pause transition is already pending.
      baseRef.current = next;
      finalsRef.current = "";
      interimRef.current = "";
      setInterim("");
      const recognition = recognitionRef.current;
      recognitionRef.current = null;
      if (recognition !== null) {
        try {
          recognition.abort();
        } catch {
          // Already stopped.
        }
      }
      if (stopping || finishRef.current) {
        clearFallback();
        finishNow(false);
        return;
      }
      if (pauseStopRef.current) {
        clearFallback();
        pauseStopRef.current = false;
        finishRef.current = false;
        setStopping(false);
        setVoiceState("paused");
        setVoiceMessage(null);
        return;
      }
      beginSession(next);
    } else if (voiceState === "paused") {
      baseRef.current = next;
      finalsRef.current = "";
      interimRef.current = "";
      setInterim("");
    } else {
      baseRef.current = next;
    }
  };

  const trimmedLength = Array.from(value.trim()).length;
  const tooLong = trimmedLength > MAX_TRANSCRIPT_CHARS;
  const label =
    subject === "dashboard"
      ? "What should this dashboard answer?"
      : "What should this report answer?";
  const hint =
    subject === "dashboard"
      ? "Write it as you would say it — the cards it should show, what each one answers, and how they should sit together. Type it, or use on-device speech."
      : "Write it as you would say it — the data it reads, what it groups by, what it counts, and how far back it looks. Type it, or use on-device speech.";
  const placeholder =
    subject === "dashboard"
      ? "Open tickets by priority, hours this month, and SLA breaches, with open tickets first."
      : "Tickets opened this month by priority, as a bar chart.";
  const supported = speakable !== null;
  const active = voiceState === "listening" || voiceState === "paused";
  const stateForDisplay: VoiceState = supported ? voiceState : "unsupported";
  const statusId = `${voiceHintId}-status`;
  const messageId = `${voiceHintId}-message`;

  return (
    <section
      aria-label={subject === "dashboard" ? "Describe the dashboard" : "Describe the report"}
      className="grid gap-3"
    >
      <Field label={label} hint={hint}>
        <Textarea
          ref={textareaRef}
          value={value}
          onChange={(event) => handleType(event.target.value)}
          placeholder={placeholder}
          rows={4}
          className="h-auto min-h-[92px]"
          disabled={busy}
        />
      </Field>

      <div className="flex flex-wrap items-center gap-3">
        <Button
          variant="primary"
          onClick={onGenerate}
          disabled={
            disabled ||
            busy ||
            tooLong ||
            starting ||
            stopping ||
            voiceState === "listening"
          }
        >
          {busy ? <Spinner /> : null} Generate a draft
        </Button>

        {supported ? (
          <>
            {voiceState === "listening" ? (
              <Button
                variant="ghost"
                size="sm"
                onClick={pause}
                disabled={busy || stopping}
                data-testid="transcript-voice-pause"
              >
                <Icon name="pause" size={14} />
                <span className="ml-1.5">Pause</span>
              </Button>
            ) : null}
            {voiceState === "paused" ? (
              <Button
                variant="secondary"
                size="sm"
                onClick={resume}
                disabled={busy}
                data-testid="transcript-voice-resume"
              >
                <Icon name="play" size={14} />
                <span className="ml-1.5">Resume</span>
              </Button>
            ) : null}
            {active ? (
              <>
                <Button
                  variant="secondary"
                  size="sm"
                  onClick={stop}
                  disabled={busy || stopping}
                  data-testid="transcript-voice-stop"
                >
                  <Icon name="stop" size={14} />
                  <span className="ml-1.5">{stopping ? "Stopping…" : "Stop"}</span>
                </Button>
                {voiceState === "listening" ? (
                  <Button
                    variant="ghost"
                    size="sm"
                    onClick={cancel}
                    disabled={busy || stopping}
                    data-testid="transcript-voice-cancel"
                  >
                    Cancel
                  </Button>
                ) : null}
              </>
            ) : (
              <Button
                variant="secondary"
                size="sm"
                onClick={() => void start()}
                disabled={busy || starting}
                data-testid="transcript-voice"
                data-state={stateForDisplay}
                aria-describedby={voiceHintId}
              >
                <Icon name="mic" size={14} />
                <span className="ml-1.5">Talk</span>
              </Button>
            )}
            {active ? (
              <span
                className="inline-flex items-end gap-[2px] text-muted-foreground transition-opacity duration-100 motion-reduce:transition-none"
                aria-hidden="true"
                data-testid="transcript-voice-wave"
              >
                {[6, 10, 14, 9, 5].map((height, index) => (
                  <i
                    key={index}
                    className="block w-[3px] rounded-full bg-current transition-transform duration-100 motion-reduce:transition-none"
                    style={{
                      height: `${height}px`,
                      transform:
                        voiceState === "listening" ? `scaleY(${1 - index * 0.08})` : "scaleY(0.5)",
                    }}
                  />
                ))}
              </span>
            ) : null}
          </>
        ) : (
          <Button
            variant="ghost"
            size="sm"
            aria-disabled="true"
            aria-describedby={voiceHintId}
            data-testid="transcript-voice"
            data-state="unsupported"
            title="This browser has no on-device speech recognition. Type the description instead."
            onClick={(event) => event.preventDefault()}
          >
            <Icon name="mic" size={14} />
            <span className="ml-1.5">Talk unavailable</span>
          </Button>
        )}

        <span className="text-[12px] tabular-nums text-muted-foreground">
          {trimmedLength} characters
        </span>
        <span className="text-[12px] text-muted-foreground">
          A draft is validated against the same registry the builder saves through.
          Nothing is stored until you accept it.
        </span>
      </div>

      {supported ? (
        <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
          <span
            className="text-[12px] font-medium text-muted-foreground"
            role="status"
            aria-live="polite"
            id={statusId}
            data-testid="transcript-voice-status"
            data-state={stateForDisplay}
          >
            {starting
              ? "Starting…"
              : voiceStatusWord(stateForDisplay, stopping)}
            {interim !== "" ? ` — ${interim}` : ""}
          </span>
          <span className="text-[12px] text-muted-foreground">
            Audio is turned into text on this device, then discarded.
          </span>
        </div>
      ) : null}

      <p id={voiceHintId} className="text-[12px] leading-[1.5] text-muted-foreground">
        {supported
          ? "Speech runs on this device only and is never uploaded. You can still type or edit the text."
          : "This browser has no on-device speech recognition. Type the description instead."}
      </p>

      {voiceMessage !== null ? (
        <p
          id={messageId}
          role="alert"
          data-testid="transcript-voice-message"
          data-state={stateForDisplay}
          className="text-[12px] leading-[1.5] text-mc-attn-fg"
        >
          {voiceMessage}
        </p>
      ) : null}

      {tooLong ? (
        <p
          role="alert"
          data-testid="transcript-length-warning"
          className="text-[12px] leading-[1.5] text-mc-attn-fg"
        >
          This description is {trimmedLength} characters. Drafts accept at most{" "}
          {MAX_TRANSCRIPT_CHARS} characters; shorten it before generating.
        </p>
      ) : null}
    </section>
  );
}
