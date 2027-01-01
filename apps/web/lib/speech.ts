// Shared on-device speech recognition contract.
//
// One place decides whether the browser can turn speech into text on the
// device (`processLocally`). A constructor without that capability is not
// offered at all, so no surface can silently open a remote microphone path.
// The workflows, money and report/dashboard composers all read this module.

export type SpeechRecognitionResultEventLike = {
  resultIndex: number;
  results: ArrayLike<ArrayLike<{ transcript: string }> & { isFinal: boolean }>;
};

export type SpeechRecognitionLike = {
  lang: string;
  continuous: boolean;
  interimResults: boolean;
  /** On-device recognition only; a recogniser without it is not offered. */
  processLocally: boolean;
  start: () => void;
  stop: () => void;
  abort: () => void;
  onresult: ((event: SpeechRecognitionResultEventLike) => void) | null;
  onerror: ((event: { error?: string }) => void) | null;
  onend: (() => void) | null;
};

export type SpeechRecognitionCtor = (new () => SpeechRecognitionLike) & {
  /** Optional carriage probe for an installed on-device language pack. */
  available?: (options: { langs: string[]; processLocally: boolean }) => Promise<string>;
};

type SpeechWindow = Window & {
  SpeechRecognition?: SpeechRecognitionCtor;
  webkitSpeechRecognition?: SpeechRecognitionCtor;
};

function speechRecognitionCtor(): SpeechRecognitionCtor | null {
  if (typeof window === "undefined") return null;
  const scope = window as SpeechWindow;
  return scope.SpeechRecognition ?? scope.webkitSpeechRecognition ?? null;
}

/** The recogniser only where it runs on the device. */
export function localSpeechRecognitionCtor(): SpeechRecognitionCtor | null {
  const ctor = speechRecognitionCtor();
  if (ctor === null) return null;
  return "processLocally" in ctor.prototype ? ctor : null;
}

/** The browser language for a speech session, with a safe fallback. */
export function speechLanguage(): string {
  return typeof navigator === "undefined" || navigator.language === ""
    ? "en-US"
    : navigator.language;
}
