"use client";

// Reverse-use dialog — the one confirmation for undoing a recorded stock use.
//
// Purpose: reversing puts the shelf quantity back and offsets the cost line
// (and project rollup) exactly once. The reason is required here and stored on
// the reversal movement and its audit row. An invoiced use is refused by the
// API and explained by the surface that reads it; this dialog also renders the
// server's refusal in place instead of closing on failure.
//
// Non-purpose: no editing of the original movement (the ledger is append-only).

import {
  Button,
  Dialog,
  DialogActions,
  DialogContent,
  FieldError,
  FieldHint,
  Label,
  Spinner,
  Textarea,
} from "@marula-core/ui";
import type { components } from "@marula-core/sdk";
import { useEffect, useState, type ReactNode } from "react";

import { isUnsupportedEndpoint, runEnvelopeMutation } from "../../lib/envelope-write";
import { reasonCopy, rejectionText } from "../../lib/error-copy";

type ReverseConsumeBody = components["schemas"]["ReverseConsumeRequest"] & {
  reason?: string | null;
};

export interface ReverseUseDialogProps {
  open: boolean;
  onOpenChange(open: boolean): void;
  /** The consumption movement id; null while closed. */
  movementId: string | null;
  /** Human label for the quantity, e.g. "2 each". */
  qtyLabel?: string;
  /** Human label for the stock item. */
  itemName?: string;
  /** Runs after the API accepted the reversal. */
  onReversed(): void;
}

export function ReverseUseDialog({
  open,
  onOpenChange,
  movementId,
  qtyLabel,
  itemName,
  onReversed,
}: ReverseUseDialogProps): ReactNode {
  const [reason, setReason] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    if (!open) {
      setReason("");
      setError(null);
      setBusy(false);
    }
  }, [open]);

  async function submit(): Promise<void> {
    if (movementId === null) return;
    const trimmed = reason.trim();
    if (trimmed === "") {
      setError("Give a short reason for reversing this use.");
      return;
    }
    if (trimmed.length > 400) {
      setError("Keep the reason to 400 characters or fewer.");
      return;
    }
    setBusy(true);
    setError(null);
    const result = await runEnvelopeMutation<ReverseConsumeBody, components["schemas"]["MovementMutationResponse"]>({
      describe: "Reverse stock use",
      buildBody: (base) => ({ ...base, reason: trimmed }),
      optimistic: () => {},
      revert: () => {},
      request: (client, body) =>
        client.POST("/api/v1/stock/consume/{id}/reverse-recorded", {
          params: { path: { id: movementId } },
          body,
        }),
    });
    setBusy(false);
    if (!result.ok) {
      const message = isUnsupportedEndpoint(result)
        ? "This server cannot record a reversal reason yet. Nothing was changed — retry after the API has been updated."
        : result.friendly !== undefined && result.friendly !== reasonCopy("conflict")
          ? result.friendly
          : rejectionText(result, "The use could not be reversed.");
      setError(message);
      return;
    }
    onReversed();
    onOpenChange(false);
  }

  const target = [qtyLabel, itemName].filter((part) => part !== undefined && part !== "").join(" · ");

  return (
    <Dialog open={open} onOpenChange={(next) => (busy ? undefined : onOpenChange(next))}>
      <DialogContent
        title="Reverse use"
        description="This puts the quantity back on the shelf and takes the charge off the ticket or project. It can be done once."
      >
        <div className="grid gap-3 p-4" data-testid="reverse-use-dialog">
          {target !== "" ? (
            <p className="text-[13px]" style={{ color: "var(--m-text)" }}>
              {target}
            </p>
          ) : null}
          <div className="grid gap-1">
            <Label htmlFor="reverse-use-reason">Reason</Label>
            <Textarea
              id="reverse-use-reason"
              value={reason}
              maxLength={400}
              placeholder="Recorded against the wrong job, or the wrong quantity."
              onChange={(event) => {
                setReason(event.target.value);
                if (error !== null) setError(null);
              }}
              data-testid="reverse-use-reason"
              aria-required="true"
            />
            <FieldHint>Recorded on the reversal movement and in the audit trail.</FieldHint>
          </div>
          {error !== null ? <FieldError data-testid="reverse-use-error">{error}</FieldError> : null}
          <DialogActions>
            <Button
              size="sm"
              variant="secondary"
              autoFocus
              onClick={() => onOpenChange(false)}
              disabled={busy}
              data-testid="reverse-use-cancel"
            >
              Cancel
            </Button>
            <Button
              size="sm"
              variant="primary"
              onClick={() => void submit()}
              disabled={busy}
              data-testid="reverse-use-confirm"
            >
              {busy ? <Spinner /> : null} Reverse use
            </Button>
          </DialogActions>
        </div>
      </DialogContent>
    </Dialog>
  );
}
