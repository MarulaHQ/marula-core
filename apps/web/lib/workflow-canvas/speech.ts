// On-device speech recognition for the workflow AI composer (issue 539).
//
// Mirrors the money authoring contract: the browser runs the recogniser on the
// device (`processLocally`), returns text and discards the audio, so the UI can
// promise "Audio is turned into text, then discarded". A browser without that
// capability is reported as unsupported instead of silently opening a remote
// microphone path.

export type SpeechRecognitionResultEventLike = {
  resultIndex: number;
  results: ArrayLike<ArrayLike<{ transcript: string }> & { isFinal: boolean }>;
};

export type SpeechRecognitionLike = {
  lang: string;
  continuous: boolean;
  interimResults: boolean;
  processLocally: boolean;
  start: () => void;
  stop: () => void;
  abort: () => void;
  onresult: ((event: SpeechRecognitionResultEventLike) => void) | null;
  onerror: ((event: { error?: string }) => void) | null;
  onend: (() => void) | null;
};

export type SpeechRecognitionCtor = new () => SpeechRecognitionLike;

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
