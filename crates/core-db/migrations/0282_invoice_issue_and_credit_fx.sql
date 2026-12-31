-- Migration 0282: issue a draft invoice with one locked FX snapshot, and
-- give credit notes their own immutable FX snapshot group.
--
-- Issue #425. ADR 0002 makes the invoice issue moment one of the lock
-- moments. Until now invoices were born issued (invoice runs) and the
-- manual draft path (quote conversion) had no issue leg, so the 0065
-- immutability guards rejected the one legitimate NULL -> snapshot
-- transition that issuing a draft performs. This migration:
--
--   * lets `fx_guard_invoices` admit exactly one all-NULL -> all-set
--     snapshot transition on `draft -> issued`, and every other rewrite
--     still fails;
--   * lets `fx_guard_invoice_lines` admit the same all-NULL -> all-set
--     transition only while its parent invoice is still a draft (the
--     issue write updates lines first, then flips the header);
--   * adds the uniform snapshot group to `credit_notes` (header) and
--     `credit_note_lines` (line base amount) with the same atomic and
--     immutability rules. Credit notes correcting a foreign invoice
--     inherit that invoice's snapshot; free-standing foreign credits
--     carry an explicit source rate. Never a fresh rate at apply time.
--
-- Additive only: new nullable columns, named CHECK constraints, replaced
-- trigger functions. No existing row is rewritten.

-- --- credit notes: header snapshot group ------------------------------------

ALTER TABLE credit_notes
  ADD COLUMN fx_rate_used numeric(24,12)
    CHECK (fx_rate_used IS NULL OR fx_rate_used > 0),
  ADD COLUMN fx_rate_date date,
  ADD COLUMN fx_source text,
  ADD COLUMN base_total_minor bigint
    CHECK (base_total_minor IS NULL OR base_total_minor >= 0);

ALTER TABLE credit_notes
  ADD CONSTRAINT credit_notes_fx_snapshot_atomic
    CHECK ((fx_rate_used IS NULL AND fx_rate_date IS NULL
            AND fx_source IS NULL AND base_total_minor IS NULL)
        OR (fx_rate_used IS NOT NULL AND fx_rate_date IS NOT NULL
            AND fx_source IS NOT NULL AND base_total_minor IS NOT NULL))
    NOT VALID;
ALTER TABLE credit_notes VALIDATE CONSTRAINT credit_notes_fx_snapshot_atomic;

-- --- credit note lines: line snapshot group ---------------------------------
-- `base_amount_minor` already existed (0260) as a nullable, client-supplied
-- amount. Existing rows may carry it without an FX provenance, so the
-- atomic CHECK below is added NOT VALID: it enforces every new write
-- without rewriting or rejecting historical rows. New writes always fill
-- all four columns (or all four stay NULL for a base-currency credit).

ALTER TABLE credit_note_lines
  ADD COLUMN fx_rate_used numeric(24,12)
    CHECK (fx_rate_used IS NULL OR fx_rate_used > 0),
  ADD COLUMN fx_rate_date date,
  ADD COLUMN fx_source text;

ALTER TABLE credit_note_lines
  ADD CONSTRAINT credit_note_lines_fx_snapshot_atomic
    CHECK ((fx_rate_used IS NULL AND fx_rate_date IS NULL
            AND fx_source IS NULL AND base_amount_minor IS NULL)
        OR (fx_rate_used IS NOT NULL AND fx_rate_date IS NOT NULL
            AND fx_source IS NOT NULL AND base_amount_minor IS NOT NULL))
    NOT VALID;

-- --- trigger functions ------------------------------------------------------

-- Invoices: the only snapshot change allowed is the issue transition
-- (draft -> issued) from no snapshot to a complete snapshot. Base-currency
-- invoices keep all-NULL snapshots and simply do not enter this branch.
CREATE OR REPLACE FUNCTION fx_guard_invoices() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  IF OLD.fx_rate_used IS DISTINCT FROM NEW.fx_rate_used
     OR OLD.fx_rate_date IS DISTINCT FROM NEW.fx_rate_date
     OR OLD.fx_source IS DISTINCT FROM NEW.fx_source
     OR OLD.base_total_minor IS DISTINCT FROM NEW.base_total_minor THEN
    IF OLD.status = 'draft'
       AND NEW.status = 'issued'
       AND OLD.fx_rate_used IS NULL
       AND OLD.fx_rate_date IS NULL
       AND OLD.fx_source IS NULL
       AND OLD.base_total_minor IS NULL
       AND NEW.fx_rate_used IS NOT NULL
       AND NEW.fx_rate_date IS NOT NULL
       AND NEW.fx_source IS NOT NULL
       AND NEW.base_total_minor IS NOT NULL THEN
      RETURN NEW;
    END IF;
    PERFORM fx_reject_snapshot_rewrite();
  END IF;
  RETURN NEW;
END;
$$;

-- Invoice lines: the same one-time transition is legal only while the
-- parent invoice is still a draft. Once issued, line snapshots are
-- immutable (and lines remain insert-only in practice).
CREATE OR REPLACE FUNCTION fx_guard_invoice_lines() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  IF OLD.fx_rate_used IS DISTINCT FROM NEW.fx_rate_used
     OR OLD.fx_rate_date IS DISTINCT FROM NEW.fx_rate_date
     OR OLD.fx_source IS DISTINCT FROM NEW.fx_source
     OR OLD.base_amount_minor IS DISTINCT FROM NEW.base_amount_minor THEN
    IF OLD.fx_rate_used IS NULL
       AND OLD.fx_rate_date IS NULL
       AND OLD.fx_source IS NULL
       AND OLD.base_amount_minor IS NULL
       AND NEW.fx_rate_used IS NOT NULL
       AND NEW.fx_rate_date IS NOT NULL
       AND NEW.fx_source IS NOT NULL
       AND NEW.base_amount_minor IS NOT NULL
       AND EXISTS (
         SELECT 1 FROM invoices
         WHERE id = NEW.invoice_id AND status = 'draft'
       ) THEN
      RETURN NEW;
    END IF;
    PERFORM fx_reject_snapshot_rewrite();
  END IF;
  RETURN NEW;
END;
$$;

-- Credit notes: snapshot immutable once written (counters and status stay
-- mutable until the document is voided). `credit_note_lines` already refuses
-- every UPDATE via 0260's append-only trigger. Legacy foreign credits with
-- NULL snapshots stay NULL and are refused at apply rather than assigned a
-- current rate; no historical provenance is invented here.
CREATE OR REPLACE FUNCTION fx_guard_credit_notes() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  IF OLD.fx_rate_used IS DISTINCT FROM NEW.fx_rate_used
     OR OLD.fx_rate_date IS DISTINCT FROM NEW.fx_rate_date
     OR OLD.fx_source IS DISTINCT FROM NEW.fx_source
     OR OLD.base_total_minor IS DISTINCT FROM NEW.base_total_minor THEN
    PERFORM fx_reject_snapshot_rewrite();
  END IF;
  RETURN NEW;
END;
$$;

CREATE TRIGGER credit_notes_fx_immutable
  BEFORE UPDATE ON credit_notes
  FOR EACH ROW EXECUTE FUNCTION fx_guard_credit_notes();

-- Partial indexes serve the reconciliation/read paths filtered to
-- snapshot-bearing credit facts, mirroring 0067's pattern.
CREATE INDEX IF NOT EXISTS credit_notes_fx_reconciliation_idx
  ON credit_notes (org_id, created_at DESC) WHERE fx_rate_used IS NOT NULL;
CREATE INDEX IF NOT EXISTS credit_note_lines_fx_reconciliation_idx
  ON credit_note_lines (org_id, credit_note_id) WHERE fx_rate_used IS NOT NULL;
