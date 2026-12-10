// The quarantine canary.
//
// It throws when it RUNS. The only reason the suite stays green is that
// e2e/quarantine.json carries a live entry for `canary`, so the hook in
// e2e/helpers/quarantine.ts turns the test into a visible skip that names the
// owner and the expiry. That makes the registry self-proving on every run: if
// the entry is dropped, the tag stops parsing, the hook stops installing, or
// the entry expires, this spec is red instead of a quiet gap. The nightly can
// record a known failure the same way: add an entry with an owner and a date.
// The quarantine tag is a whitespace-delimited token, so the @surface tag
// after it cannot extend the id.
import { test } from "../helpers/harness";

test("the quarantine registry skips this test with its owner and expiry @quarantine:canary @surface:sweep", () => {
  throw new Error("quarantine canary ran — e2e/quarantine.json did not skip it");
});
