// Kept as a compatibility re-export. The shared on-device speech helper lives
// in `lib/on-device-speech.ts`; no second recognizer contract lives here.
export {
  localSpeechRecognitionCtor,
  type SpeechRecognitionCtor,
  type SpeechRecognitionLike,
  type SpeechRecognitionResultEventLike,
} from "../on-device-speech";
