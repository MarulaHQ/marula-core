// Stock-specific refusal copy.
//
// The consume leg refuses a billable use when the item has no stocked cost
// (crates/core-api/src/routes/stock.rs). It answers with the generic
// `conflict` reason and writes the remedy into the message. The shared
// `rejectionText` maps a typed conflict to source-agnostic copy, so the
// remedy would be dropped on a surface that carries the reason. Rendering
// every conflict message instead is not an option: the same reason covers
// guard text from crates/core-db that names internal ids. This module
// recognizes the one refusal whose message is written as user guidance and
// restates the remedy, so the dialog can offer the non-billable path.

/** What the parts-used dialog says when the consume is refused for a missing
 * stocked cost. Names both remedies the API and the stock docs describe. */
export const NO_STOCKED_COST_COPY =
  "This item has no stocked cost, so a billable use would charge nothing to the ticket. Receive it with a unit cost, or record the use as not billable.";

const NO_STOCKED_COST_MARKER = "no stocked cost";

/**
 * True when a rejected consume is the missing-stocked-cost refusal.
 *
 * Accepts both shapes the web sees: `reason` present (a typed WriteResult)
 * and `reason` absent (an openapi-fetch envelope where only the message is
 * lifted). A different reason never matches, so the scoped copy cannot
 * swallow an unrelated conflict.
 */
export function isNoStockedCostRefusal(result: {
  reason?: string;
  message?: string;
}): boolean {
  if (result.reason !== undefined && result.reason !== "conflict") return false;
  return (
    typeof result.message === "string" &&
    result.message.includes(NO_STOCKED_COST_MARKER)
  );
}
