// TranscriptPanel on-device voice control.
//
// Purpose: pin the state machine — unsupported, permission denied, language
// pack unavailable, interim/final append into the editable textarea, editing
// while listening, pause/resume, stop waiting on `onend` with a bounded
// fallback, cancel/unmount abort, the 8000-character warning — and the
// privacy boundary: no MediaRecorder, no audio/file element and no network
// call while listening.
//
// Non-purpose: browser speech-recognition implementation details; the
// recogniser is mocked exactly at the Web Speech API seam.

import { useState } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { TranscriptPanel } from "../../components/reports/transcript-panel";

type ResultLike = Array<{ transcript: string }> & { isFinal: boolean };
type ResultEvent = { resultIndex: number; results: ArrayLike<ResultLike> };

interface MockRecognition {
  lang: string;
  continuous: boolean;
  interimResults: boolean;
  processLocally: boolean;
  onresult: ((event: ResultEvent) => void) | null;
  onerror: ((event: { error?: string }) => void) | null;
  onend: (() => void) | null;
  start: ReturnType<typeof vi.fn>;
  stop: ReturnType<typeof vi.fn>;
  abort: ReturnType<typeof vi.fn>;
}

const windowScope = window as unknown as Record<string, unknown>;
const originalSpeech = windowScope.SpeechRecognition;
const originalWebkit = windowScope.webkitSpeechRecognition;

function restoreSpeech() {
  if (originalSpeech === undefined) delete windowScope.SpeechRecognition;
  else windowScope.SpeechRecognition = originalSpeech;
  if (originalWebkit === undefined) delete windowScope.webkitSpeechRecognition;
  else windowScope.webkitSpeechRecognition = originalWebkit;
}

function installSpeech(options: {
  startThrows?: boolean;
  available?: () => Promise<string>;
} = {}): MockRecognition[] {
  const instances: MockRecognition[] = [];
  class MockRecognition implements MockRecognition {
    lang = "";
    continuous = false;
    interimResults = false;
    processLocally = true;
    onresult: ((event: ResultEvent) => void) | null = null;
    onerror: ((event: { error?: string }) => void) | null = null;
    onend: (() => void) | null = null;
    start = vi.fn(() => {
      if (options.startThrows === true) throw new Error("start failed");
    });
    stop = vi.fn(() => {});
    abort = vi.fn(() => {});
    constructor() {
      instances.push(this);
    }
  }
  Object.defineProperty(MockRecognition.prototype, "processLocally", {
    value: true,
    writable: true,
  });
  if (options.available !== undefined) {
    Object.defineProperty(MockRecognition, "available", { value: options.available });
  }
  windowScope.SpeechRecognition = MockRecognition;
  return instances;
}

function resultsEvent(items: Array<{ text: string; final: boolean }>): ResultEvent {
  const results = items.map((item) =>
    Object.assign([{ transcript: item.text }], { isFinal: item.final }),
  );
  return { resultIndex: 0, results };
}

function Harness({
  initial = "",
  onGenerate = vi.fn(),
  onChangeSpy,
  busy = false,
}: {
  initial?: string;
  onGenerate?: () => void;
  onChangeSpy?: (next: string) => void;
  busy?: boolean;
}) {
  const [value, setValue] = useState(initial);
  return (
    <TranscriptPanel
      value={value}
      onChange={(next) => {
        setValue(next);
        onChangeSpy?.(next);
      }}
      onGenerate={onGenerate}
      busy={busy}
      disabled={value.trim() === ""}
    />
  );
}

function textarea(): HTMLTextAreaElement {
  return screen.getByLabelText(
    "What should this report answer?",
  ) as HTMLTextAreaElement;
}

async function startTalk(instances: MockRecognition[]): Promise<MockRecognition> {
  fireEvent.click(screen.getByTestId("transcript-voice"));
  await waitFor(() => expect(instances.length).toBeGreaterThan(0));
  return instances[instances.length - 1]!;
}

beforeEach(() => {
  delete windowScope.SpeechRecognition;
  delete windowScope.webkitSpeechRecognition;
});

afterEach(() => {
  vi.useRealTimers();
  cleanup();
  restoreSpeech();
});

describe("TranscriptPanel on-device voice", () => {
  it("shows a typed unavailable state when the browser has no recognizer or no on-device capability", () => {
    const { container } = render(<Harness initial="Typed text" />);
    const voice = screen.getByTestId("transcript-voice");
    expect(voice).toHaveAttribute("data-state", "unsupported");
    expect(voice).toHaveAttribute("aria-disabled", "true");
    expect(voice).toHaveTextContent(/unavailable/i);
    expect(screen.getByText(/no on-device speech recognition/i)).toBeInTheDocument();
    expect(container.querySelector("audio")).toBeNull();
    expect(container.querySelector("input[type='file']")).toBeNull();
    cleanup();

    // A constructor without `processLocally` on its prototype is not offered:
    // no silent remote fallback.
    class RemoteOnly {
      lang = "";
      continuous = false;
      interimResults = false;
      processLocally = true;
      onresult = null;
      onerror = null;
      onend = null;
      start = vi.fn();
      stop = vi.fn();
      abort = vi.fn();
    }
    windowScope.SpeechRecognition = RemoteOnly;
    render(<Harness initial="Typed text" />);
    expect(screen.getByTestId("transcript-voice")).toHaveAttribute(
      "data-state",
      "unsupported",
    );
  });

  it("reports an unavailable language pack before starting the recognizer", async () => {
    const instances = installSpeech({
      available: () => Promise.resolve("unavailable"),
    });
    render(<Harness initial="Typed" />);
    fireEvent.click(screen.getByTestId("transcript-voice"));
    expect(await screen.findByTestId("transcript-voice-message")).toHaveTextContent(
      /no on-device speech pack for your language/i,
    );
    expect(screen.getByTestId("transcript-voice")).toHaveAttribute(
      "data-state",
      "language",
    );
    expect(instances).toHaveLength(0);
    expect(textarea().value).toBe("Typed");
  });

  it("reports a blocked microphone distinctly from a language failure", async () => {
    const instances = installSpeech();
    render(<Harness initial="Typed" />);
    const recognition = await startTalk(instances);
    act(() => recognition.onerror?.({ error: "not-allowed" }));
    expect(screen.getByTestId("transcript-voice-message")).toHaveTextContent(
      /Microphone access is blocked/i,
    );
    expect(screen.getByTestId("transcript-voice")).toHaveAttribute(
      "data-state",
      "permission",
    );
    expect(textarea().value).toBe("Typed");

    const second = await startTalk(instances);
    act(() => second.onerror?.({ error: "language-not-supported" }));
    expect(screen.getByTestId("transcript-voice-message")).toHaveTextContent(
      /on-device speech pack/i,
    );
    expect(screen.getByTestId("transcript-voice")).toHaveAttribute(
      "data-state",
      "language",
    );
  });

  it("does not turn no-speech into a fatal error and clears the interim words", async () => {
    const instances = installSpeech();
    render(<Harness initial="Typed" />);
    const recognition = await startTalk(instances);
    expect(recognition.lang).toBeTruthy();
    expect(recognition.continuous).toBe(true);
    expect(recognition.interimResults).toBe(true);
    expect(recognition.processLocally).toBe(true);
    act(() =>
      recognition.onresult?.(resultsEvent([{ text: "open tickets", final: false }])),
    );
    expect(textarea().value).toBe("Typed open tickets");
    act(() => recognition.onerror?.({ error: "no-speech" }));
    expect(textarea().value).toBe("Typed");
    expect(screen.getByTestId("transcript-voice-status")).toHaveTextContent("Listening");
    expect(screen.queryByTestId("transcript-voice-message")).not.toBeInTheDocument();
  });

  it("reports a failed start instead of leaving Listening on screen", async () => {
    installSpeech({ startThrows: true });
    render(<Harness initial="Typed" />);
    fireEvent.click(screen.getByTestId("transcript-voice"));
    expect(await screen.findByTestId("transcript-voice-message")).toHaveTextContent(
      /could not start/i,
    );
    expect(screen.getByTestId("transcript-voice")).toHaveAttribute("data-state", "error");
  });

  it("appends interim and final speech into the editable textarea without any network or audio capture", async () => {
    const instances = installSpeech();
    const fetchSpy = vi.fn();
    vi.stubGlobal("fetch", fetchSpy);
    const { container } = render(<Harness initial="Typed:" />);
    expect((globalThis as { MediaRecorder?: unknown }).MediaRecorder).toBeUndefined();
    const recognition = await startTalk(instances);

    act(() =>
      recognition.onresult?.(resultsEvent([{ text: "open tickets", final: false }])),
    );
    expect(textarea().value).toBe("Typed: open tickets");

    act(() =>
      recognition.onresult?.(resultsEvent([{ text: "open tickets", final: true }])),
    );
    expect(textarea().value).toBe("Typed: open tickets");

    act(() =>
      recognition.onresult?.(
        resultsEvent([
          { text: "open tickets", final: true },
          { text: "by priority", final: true },
        ]),
      ),
    );
    expect(textarea().value).toBe("Typed: open tickets by priority");

    // The text remains editable by hand.
    fireEvent.change(textarea(), { target: { value: "Edited after speaking" } });
    expect(textarea().value).toBe("Edited after speaking");
    expect(fetchSpy).not.toHaveBeenCalled();
    expect(container.querySelector("audio")).toBeNull();
    expect(container.querySelector("input[type='file']")).toBeNull();
    expect(screen.getByTestId("transcript-voice-status")).toHaveAttribute(
      "aria-live",
      "polite",
    );
    expect(screen.getByTestId("transcript-voice-wave").className).toMatch(
      /motion-reduce:transition-none/,
    );
    vi.unstubAllGlobals();
  });

  it("updates the base and clears the interim when edited while listening", async () => {
    const instances = installSpeech();
    render(<Harness initial="Typed" />);
    const first = await startTalk(instances);
    act(() =>
      first.onresult?.(resultsEvent([{ text: "old words", final: false }])),
    );
    expect(textarea().value).toBe("Typed old words");

    fireEvent.change(textarea(), { target: { value: "Edited base" } });
    expect(first.abort).toHaveBeenCalled();
    await waitFor(() => expect(instances).toHaveLength(2));
    const second = instances[1]!;
    expect(second.start).toHaveBeenCalled();
    act(() =>
      second.onresult?.(resultsEvent([{ text: "new words", final: true }])),
    );
    expect(textarea().value).toBe("Edited base new words");
    expect(textarea().value).not.toContain("old");
  });

  it("pauses, commits finalized words, and resumes from that text", async () => {
    const instances = installSpeech();
    render(<Harness initial="Typed" />);
    const first = await startTalk(instances);
    act(() =>
      first.onresult?.(resultsEvent([{ text: "hello", final: true }])),
    );
    expect(textarea().value).toBe("Typed hello");

    fireEvent.click(screen.getByTestId("transcript-voice-pause"));
    expect(first.stop).toHaveBeenCalledTimes(1);
    act(() => first.onend?.());
    expect(screen.getByTestId("transcript-voice-status")).toHaveTextContent("Paused");
    expect(screen.getByTestId("transcript-voice-resume")).toBeInTheDocument();
    expect(screen.queryByTestId("transcript-voice-cancel")).not.toBeInTheDocument();
    expect(textarea().value).toBe("Typed hello");

    fireEvent.click(screen.getByTestId("transcript-voice-resume"));
    await waitFor(() => expect(instances).toHaveLength(2));
    const second = instances[1]!;
    expect(second.start).toHaveBeenCalled();
    act(() =>
      second.onresult?.(resultsEvent([{ text: "world", final: true }])),
    );
    expect(textarea().value).toBe("Typed hello world");
  });

  it("settles an edit made while Stop or Pause is pending without restarting", async () => {
    const instances = installSpeech();
    render(<Harness initial="Typed" />);
    const first = await startTalk(instances);
    act(() =>
      first.onresult?.(resultsEvent([{ text: "spoken", final: true }])),
    );
    fireEvent.click(screen.getByTestId("transcript-voice-stop"));
    fireEvent.change(textarea(), {
      target: { value: "Edited while stopping" },
    });
    expect(first.abort).toHaveBeenCalled();
    expect(screen.getByTestId("transcript-voice-status")).toHaveTextContent("Stopped");
    expect(textarea().value).toBe("Edited while stopping");
    expect(instances).toHaveLength(1);
    act(() => first.onend?.());
    expect(textarea().value).toBe("Edited while stopping");

    const second = await startTalk(instances);
    fireEvent.click(screen.getByTestId("transcript-voice-pause"));
    fireEvent.change(textarea(), {
      target: { value: "Edited while pausing" },
    });
    expect(second.abort).toHaveBeenCalled();
    expect(screen.getByTestId("transcript-voice-status")).toHaveTextContent("Paused");
    expect(textarea().value).toBe("Edited while pausing");
    expect(instances).toHaveLength(2);
  });

  it("lets Stop win over a pending Pause", async () => {
    const instances = installSpeech();
    render(<Harness initial="Typed" />);
    const first = await startTalk(instances);
    fireEvent.click(screen.getByTestId("transcript-voice-pause"));
    fireEvent.click(screen.getByTestId("transcript-voice-stop"));
    act(() => first.onend?.());
    expect(screen.getByTestId("transcript-voice-status")).toHaveTextContent("Stopped");
    expect(screen.queryByTestId("transcript-voice-resume")).not.toBeInTheDocument();
    expect(screen.getByTestId("transcript-voice")).toHaveTextContent("Talk");
  });

  it("stops only after onend and falls back when onend never arrives", async () => {
    const instances = installSpeech();
    render(<Harness initial="Typed" />);
    const first = await startTalk(instances);
    act(() =>
      first.onresult?.(resultsEvent([{ text: "final words", final: true }])),
    );
    fireEvent.click(screen.getByTestId("transcript-voice-stop"));
    expect(first.stop).toHaveBeenCalledTimes(1);
    expect(screen.getByTestId("transcript-voice-stop")).toHaveTextContent("Stopping");
    expect(screen.getByTestId("transcript-voice-status")).toHaveTextContent(
      "Finishing the words",
    );
    act(() => first.onend?.());
    expect(screen.getByTestId("transcript-voice-status")).toHaveTextContent("Stopped");
    expect(textarea().value).toBe("Typed final words");
    expect(screen.queryByTestId("transcript-voice-stop")).not.toBeInTheDocument();

    // Fallback: a recognizer that never fires onend is aborted and finalized.
    const second = await startTalk(instances);
    act(() =>
      second.onresult?.(resultsEvent([{ text: "still here", final: true }])),
    );
    vi.useFakeTimers();
    fireEvent.click(screen.getByTestId("transcript-voice-stop"));
    expect(second.stop).toHaveBeenCalled();
    act(() => vi.advanceTimersByTime(1600));
    expect(second.abort).toHaveBeenCalled();
    expect(screen.getByTestId("transcript-voice-status")).toHaveTextContent("Stopped");
    expect(textarea().value).toBe("Typed final words still here");
    vi.useRealTimers();
  });

  it("cancels the utterance and aborts on unmount", async () => {
    const instances = installSpeech();
    const { unmount } = render(<Harness initial="Typed" />);
    const first = await startTalk(instances);
    act(() =>
      first.onresult?.(resultsEvent([{ text: "discard me", final: false }])),
    );
    expect(textarea().value).toBe("Typed discard me");
    fireEvent.click(screen.getByTestId("transcript-voice-cancel"));
    expect(first.abort).toHaveBeenCalledTimes(1);
    expect(textarea().value).toBe("Typed");
    expect(screen.getByTestId("transcript-voice")).toHaveAttribute("data-state", "idle");

    const second = await startTalk(instances);
    unmount();
    expect(second.abort).toHaveBeenCalledTimes(1);
  });

  it("keeps Generate off while listening and stops the microphone when busy starts", async () => {
    const instances = installSpeech();
    const { rerender } = render(<Harness initial="Typed" />);
    const recognition = await startTalk(instances);
    expect(screen.getByRole("button", { name: "Generate a draft" })).toBeDisabled();
    act(() =>
      recognition.onresult?.(resultsEvent([{ text: "kept", final: true }])),
    );
    rerender(<Harness initial="Typed" busy />);
    expect(recognition.abort).toHaveBeenCalledTimes(1);
    expect(screen.getByTestId("transcript-voice-status")).toHaveTextContent("Stopped");
    expect(textarea().value).toBe("Typed kept");
  });

  it("warns visibly at the 8000-character limit instead of truncating or generating", () => {
    const long = "a".repeat(8001);
    const onGenerate = vi.fn();
    render(<Harness initial={long} onGenerate={onGenerate} />);
    expect(screen.getByTestId("transcript-length-warning")).toHaveTextContent(
      /at most 8000 characters/,
    );
    const generate = screen.getByRole("button", { name: "Generate a draft" });
    expect(generate).toBeDisabled();
    fireEvent.click(generate);
    expect(onGenerate).not.toHaveBeenCalled();
    expect(textarea().value).toHaveLength(8001);
  });

  it("counts Unicode scalar values at the 8000-character boundary like the API", () => {
    const accepted = "a".repeat(7990) + "😀".repeat(10);
    expect(accepted.length).toBe(8010);
    render(<Harness initial={accepted} />);
    expect(screen.getByRole("button", { name: "Generate a draft" })).toBeEnabled();
    expect(screen.queryByTestId("transcript-length-warning")).not.toBeInTheDocument();
    cleanup();

    const over = "a".repeat(7991) + "😀".repeat(10);
    render(<Harness initial={over} />);
    expect(screen.getByTestId("transcript-length-warning")).toHaveTextContent(
      /8001 characters/,
    );
    expect(screen.getByRole("button", { name: "Generate a draft" })).toBeDisabled();
  });

  it("keeps keyboard-operable labelled controls", async () => {
    const instances = installSpeech();
    render(<Harness initial="Typed" />);
    const talk = screen.getByTestId("transcript-voice");
    expect(talk.tagName).toBe("BUTTON");
    expect(talk).toHaveAccessibleName(/Talk/i);
    const recognition = await startTalk(instances);
    expect(screen.getByTestId("transcript-voice-pause")).toHaveAccessibleName(/Pause/i);
    expect(screen.getByTestId("transcript-voice-stop")).toHaveAccessibleName(/Stop/i);
    expect(screen.getByTestId("transcript-voice-cancel")).toHaveAccessibleName(/Cancel/i);
    expect(recognition.processLocally).toBe(true);
  });
});
