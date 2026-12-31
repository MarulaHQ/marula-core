// On-device browser speech support. The product only offers Talk when the
// recognizer runs locally (`processLocally`) and never falls back to a remote
// recognizer. Callers turn the returned text into an editable field; no audio
// is recorded, stored or uploaded here.

export type SpeechRecognitionCtor = new () => SpeechRecognitionLike;

export type SpeechRecognitionLike = {
  lang: string;
  continuous: boolean;
  interimResults: boolean;
  /** On-device recognition only; a recognizer without it is not offered. */
  processLocally: boolean;
  start: () => void;
  stop: () => void;
  abort: () => void;
  onresult: ((event: SpeechResultEventLike) => void) | null;
  onerror: ((event: { error?: string }) => void) | null;
  onend: (() => void) | null;
};

export type SpeechResultEventLike = {
  resultIndex: number;
  results: ArrayLike<
    ArrayLike<{ transcript: string }> & { isFinal: boolean }
  >;
};

export type SpeechRecognitionResultEventLike = SpeechResultEventLike;

type SpeechWindow = Window & {
  SpeechRecognition?: SpeechRecognitionCtor;
  webkitSpeechRecognition?: SpeechRecognitionCtor;
};

function speechRecognitionCtor(): SpeechRecognitionCtor | null {
  if (typeof window === "undefined") return null;
  const scope = window as SpeechWindow;
  return scope.SpeechRecognition ?? scope.webkitSpeechRecognition ?? null;
}

/** The recognizer only where it runs on the device. */
export function localSpeechRecognitionCtor(): SpeechRecognitionCtor | null {
  const ctor = speechRecognitionCtor();
  if (ctor === null) return null;
  return "processLocally" in ctor.prototype ? ctor : null;
}

export type LocalSpeechProbe = "available" | "unavailable" | "unknown";

/**
 * Asks the browser whether an on-device pack exists for this language when the
 * API can answer. A missing probe is `unknown`, not a failure; the start path
 * still reports a refused microphone.
 */
export async function probeLocalSpeech(
  ctor: SpeechRecognitionCtor,
  language: string,
): Promise<LocalSpeechProbe> {
  const probe = (
    ctor as unknown as {
      available?: (options: { langs: string[]; processLocally: boolean }) => Promise<string>;
    }
  ).available;
  if (typeof probe !== "function") return "unknown";
  try {
    const state = await probe.call(ctor, {
      langs: [language],
      processLocally: true,
    });
    return state === "unavailable" ? "unavailable" : "available";
  } catch {
    return "unknown";
  }
}

export type LocalSpeechFailure =
  | "permission"
  | "no-microphone"
  | "language"
  | "unavailable"
  | "recognizer";

/** Maps recognizer errors to a typed failure. Never suggests a remote retry. */
export function classifySpeechError(code: string | undefined): LocalSpeechFailure {
  if (code === "not-allowed" || code === "service-not-allowed") return "permission";
  if (code === "audio-capture") return "no-microphone";
  if (code === "language-not-supported" || code === "language-unavailable") return "language";
  if (code === "network") return "unavailable";
  return "recognizer";
}

export function speechFailureMessage(
  failure: LocalSpeechFailure,
  subject: string,
): string {
  switch (failure) {
    case "permission":
      return `Microphone permission was denied. Allow it for this site in browser settings, or type the ${subject} instead.`;
    case "no-microphone":
      return `No microphone was found. Type the ${subject} instead — nothing you said left this browser.`;
    case "language":
      return `This browser has no on-device speech pack for your language yet. Type the ${subject} instead.`;
    case "unavailable":
      return `This browser has no on-device speech recognition available. Type the ${subject} instead; nothing was sent to a remote service.`;
    default:
      return `The microphone stopped. Type the ${subject} instead — nothing you said left this browser.`;
  }
}

export const SPEECH_UNSUPPORTED_MESSAGE =
  "Voice input needs a browser with on-device speech recognition. Type instead — no audio leaves this device.";
