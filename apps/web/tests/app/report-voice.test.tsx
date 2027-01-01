// Voice states for the shared report/dashboard composer. A mocked on-device
// recognizer emits result events; no audio API or network request may be used.
import { afterEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { useState } from "react";
import { TranscriptPanel } from "../../components/reports/transcript-panel";

type FakeRecognition = {
  lang: string;
  continuous: boolean;
  interimResults: boolean;
  processLocally: boolean;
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

function installSpeech(options: { local?: boolean; unavailable?: boolean } = {}): FakeRecognition[] {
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
  if (options.local !== false) {
    Object.defineProperty(Recognition.prototype, "processLocally", {
      value: true,
      writable: true,
    });
  }
  if (options.unavailable === true) {
    Object.defineProperty(Recognition, "available", {
      value: () => Promise.resolve("unavailable"),
    });
  }
  (window as unknown as Record<string, unknown>).SpeechRecognition = Recognition;
  return instances;
}

function emit(
  recognition: FakeRecognition,
  finalWords: string,
  interimWords = "",
): void {
  const results: unknown[] = [];
  if (finalWords !== "") {
    results.push(Object.assign([{ transcript: finalWords }], { isFinal: true }));
  }
  if (interimWords !== "") {
    results.push(Object.assign([{ transcript: interimWords }], { isFinal: false }));
  }
  recognition.onresult?.({ resultIndex: 0, results });
}

function Harness(): React.JSX.Element {
  const [value, setValue] = useState("");
  return (
    <TranscriptPanel
      surface="dashboard"
      value={value}
      onChange={setValue}
      onGenerate={() => undefined}
      busy={false}
      disabled={value.trim() === ""}
    />
  );
}

afterEach(() => {
  cleanup();
  delete (window as unknown as Record<string, unknown>).SpeechRecognition;
  vi.restoreAllMocks();
});

describe("report/dashboard voice composer", () => {
  it("shows a truthful unsupported state when no on-device recognizer exists", () => {
    render(<Harness />);
    const note = screen.getByTestId("dashboard-voice-unsupported");
    expect(note).toHaveAttribute("data-state", "unsupported");
    expect(note).toHaveTextContent(/on-device speech recognition/i);
    expect(screen.queryByTestId("dashboard-voice-talk")).not.toBeInTheDocument();
    expect(document.querySelector("audio")).toBeNull();
  });

  it("refuses a recognizer without processLocally rather than opening a remote mic", () => {
    installSpeech({ local: false });
    render(<Harness />);
    expect(screen.getByTestId("dashboard-voice-unsupported")).toHaveTextContent(
      /on-device speech recognition/i,
    );
    expect(screen.queryByTestId("dashboard-voice-talk")).not.toBeInTheDocument();
  });

  it("listens, pauses, resumes, stops and leaves an editable transcript", async () => {
    const fetchSpy = vi.spyOn(globalThis, "fetch");
    const recognitions = installSpeech();
    render(<Harness />);
    fireEvent.click(screen.getByTestId("dashboard-voice-talk"));
    await waitFor(() => expect(recognitions[0]?.started).toBe(true));
    const card = await screen.findByTestId("dashboard-voice-talk-card");
    expect(card).toHaveAttribute("data-state", "listening");
    const recognition = recognitions[0]!;

    act(() => emit(recognition, "Open tickets by priority ", "this month"));
    const field = screen.getByLabelText("What should this dashboard show?") as HTMLTextAreaElement;
    expect(field.value).toBe("Open tickets by priority");
    expect(screen.getByTestId("dashboard-voice-transcript")).toHaveTextContent("this month");

    fireEvent.click(screen.getByRole("button", { name: /Pause/ }));
    expect(card).toHaveAttribute("data-state", "paused");
    expect(recognition.stopped).toBe(true);
    fireEvent.click(screen.getByRole("button", { name: /Resume/ }));
    expect(card).toHaveAttribute("data-state", "listening");

    fireEvent.click(screen.getByTestId("dashboard-voice-stop"));
    expect(card).toHaveAttribute("data-state", "stopping");
    act(() => recognition.onend?.());
    await waitFor(() =>
      expect(screen.getByTestId("dashboard-voice-stopped")).toHaveAttribute(
        "data-state",
        "stopped",
      ),
    );
    expect(field.readOnly).toBe(false);
    expect(field.value).toBe("Open tickets by priority");
    fireEvent.change(field, { target: { value: "Open tickets by priority this month" } });
    expect(field.value).toBe("Open tickets by priority this month");
    expect(fetchSpy).not.toHaveBeenCalled();
    expect(screen.queryByRole("button", { name: /Generate a draft/ })?.hasAttribute("disabled")).toBe(
      false,
    );
  });

  it("reports permission denial and keeps already-final words", async () => {
    const recognitions = installSpeech();
    render(<Harness />);
    fireEvent.click(screen.getByTestId("dashboard-voice-talk"));
    await waitFor(() => expect(recognitions[0]?.started).toBe(true));
    const recognition = recognitions[0]!;
    act(() => emit(recognition, "Tickets "));
    act(() => recognition.onerror?.({ error: "not-allowed" }));
    const failure = await screen.findByTestId("dashboard-voice-talk-failure");
    expect(failure).toHaveTextContent(/Microphone permission was denied/i);
    expect(failure).toHaveTextContent(/nothing you said left this browser|Type the dashboard/i);
    const field = screen.getByLabelText("What should this dashboard show?") as HTMLTextAreaElement;
    expect(field.value).toBe("Tickets");
    fireEvent.click(screen.getByRole("button", { name: "Back to typing" }));
    await waitFor(() =>
      expect(screen.queryByTestId("dashboard-voice-talk-card")).not.toBeInTheDocument(),
    );
    expect(field.value).toBe("Tickets");
  });

  it("reports a missing on-device language pack from the availability probe", async () => {
    installSpeech({ unavailable: true });
    render(<Harness />);
    fireEvent.click(screen.getByTestId("dashboard-voice-talk"));
    expect(await screen.findByTestId("dashboard-voice-talk-failure")).toHaveTextContent(
      /no on-device speech pack/i,
    );
  });

  it("aborts the recognizer on unmount instead of leaving a microphone open", async () => {
    const recognitions = installSpeech();
    const { unmount } = render(<Harness />);
    fireEvent.click(screen.getByTestId("dashboard-voice-talk"));
    await waitFor(() => expect(recognitions[0]?.started).toBe(true));
    unmount();
    expect(recognitions[0]?.aborted).toBe(true);
  });
});
