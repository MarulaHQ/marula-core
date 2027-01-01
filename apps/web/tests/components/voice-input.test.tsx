import { afterEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { useState } from "react";
import { VoiceInput } from "../../components/ai/voice-input";

type FakeRecognition = {
  onresult: ((event: unknown) => void) | null;
  onerror: ((event: { error?: string }) => void) | null;
  onend: (() => void) | null;
  started: boolean;
  stopped: boolean;
  aborted: boolean;
  start: () => void;
  stop: () => void;
  abort: () => void;
};

function installSpeech(): FakeRecognition[] {
  const instances: FakeRecognition[] = [];
  class Recognition {
    lang = "";
    continuous = false;
    interimResults = false;
    processLocally = true;
    onresult: ((event: unknown) => void) | null = null;
    onerror: ((event: { error?: string }) => void) | null = null;
    onend: (() => void) | null = null;
    started = false;
    stopped = false;
    aborted = false;
    constructor() {
      instances.push(this);
    }
    start(): void {
      this.started = true;
    }
    stop(): void {
      this.stopped = true;
    }
    abort(): void {
      this.aborted = true;
    }
  }
  Object.defineProperty(Recognition.prototype, "processLocally", {
    value: true,
    writable: true,
  });
  (window as unknown as Record<string, unknown>).SpeechRecognition = Recognition;
  return instances;
}

function emit(recognition: FakeRecognition, finalWords: string): void {
  const results = [Object.assign([{ transcript: finalWords }], { isFinal: true })];
  recognition.onresult?.({ resultIndex: 0, results });
}

function Harness({ initial = "" }: { initial?: string }): React.JSX.Element {
  const [value, setValue] = useState(initial);
  const [talking, setTalking] = useState(false);
  return (
    <div>
      <button type="button" onClick={() => setValue((current) => `${current}\n\nUploaded notes`)}>
        Upload notes
      </button>
      <VoiceInput
        surface="report"
        prefix="test"
        value={value}
        onChange={setValue}
        active={talking}
        onActiveChange={setTalking}
      />
      <output data-testid="value">{value}</output>
    </div>
  );
}

afterEach(() => {
  cleanup();
  delete (window as unknown as Record<string, unknown>).SpeechRecognition;
  vi.restoreAllMocks();
});

describe("shared voice input", () => {
  it("adds final speech to the latest externally updated value", async () => {
    const recognitions = installSpeech();
    render(<Harness initial="Original prompt" />);
    fireEvent.click(screen.getByTestId("test-talk"));
    await waitFor(() => expect(recognitions[0]?.started).toBe(true));
    fireEvent.click(screen.getByRole("button", { name: "Upload notes" }));
    expect(screen.getByTestId("value").textContent).toBe(
      "Original prompt\n\nUploaded notes",
    );
    act(() => emit(recognitions[0]!, "spoken words"));
    expect(screen.getByTestId("value").textContent).toBe(
      "Original prompt\n\nUploaded notes\n\nspoken words",
    );
  });

  it("keeps external updates when Cancel removes the voice pass", async () => {
    const recognitions = installSpeech();
    render(<Harness initial="Original prompt" />);
    fireEvent.click(screen.getByTestId("test-talk"));
    await waitFor(() => expect(recognitions[0]?.started).toBe(true));
    fireEvent.click(screen.getByRole("button", { name: "Upload notes" }));
    act(() => emit(recognitions[0]!, "spoken words"));
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(screen.getByTestId("value").textContent).toBe(
      "Original prompt\n\nUploaded notes",
    );
  });

  it("does not remove dictated words that already exist in the original prompt", async () => {
    const recognitions = installSpeech();
    render(<Harness initial="Show sales" />);
    fireEvent.click(screen.getByTestId("test-talk"));
    await waitFor(() => expect(recognitions[0]?.started).toBe(true));
    act(() => emit(recognitions[0]!, "sales"));
    expect(screen.getByTestId("value").textContent).toBe("Show sales\n\nsales");
    // The upload completes after the speech has been emitted, so the external
    // value contains both the prompt's "sales" and the appended speech.
    fireEvent.click(screen.getByRole("button", { name: "Upload notes" }));
    expect(screen.getByTestId("value").textContent).toBe(
      "Show sales\n\nsales\n\nUploaded notes",
    );
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(screen.getByTestId("value").textContent).toBe(
      "Show sales\n\nUploaded notes",
    );
  });

  it("completes Stop and review when a paused stop has a pending onend", async () => {
    const recognitions = installSpeech();
    render(<Harness />);
    fireEvent.click(screen.getByTestId("test-talk"));
    await waitFor(() => expect(recognitions[0]?.started).toBe(true));
    const recognition = recognitions[0]!;
    fireEvent.click(screen.getByRole("button", { name: /Pause/ }));
    expect(screen.getByTestId("test-talk-card")).toHaveAttribute("data-state", "paused");
    fireEvent.click(screen.getByTestId("test-stop"));
    act(() => recognition.onend?.());
    await waitFor(() =>
      expect(screen.getByTestId("test-stopped")).toHaveAttribute("data-state", "stopped"),
    );
    expect(screen.queryByTestId("test-talk-card")).not.toBeInTheDocument();
  });

  it("uses no repeating pulse animation for the report waveform", async () => {
    const recognitions = installSpeech();
    render(<Harness />);
    fireEvent.click(screen.getByTestId("test-talk"));
    await waitFor(() => expect(recognitions[0]?.started).toBe(true));
    expect(document.querySelector('[class*="animate-pulse"]')).toBeNull();
  });
});
