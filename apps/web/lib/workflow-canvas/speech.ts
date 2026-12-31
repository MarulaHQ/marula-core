// On-device speech recognition for the workflow AI composer (issue 539).
//
// Mirrors the money and report authoring contract: the browser runs the
// recogniser on the device (`processLocally`), returns text and discards the
// audio, so the UI can promise "Audio is turned into text, then discarded". A
// browser without that capability is reported as unsupported instead of
// silently opening a remote microphone path.

export {
  localSpeechRecognitionCtor,
  type SpeechRecognitionCtor,
  type SpeechRecognitionLike,
  type SpeechRecognitionResultEventLike,
} from "../speech";
