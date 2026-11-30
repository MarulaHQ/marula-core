"use client";
/**
 * ColumnChooser — Wave 41 lane 2b, D12: the visible-column list.
 *
 * Purpose: let a user turn columns off and on without a round trip, in the
 * ORDER the table is actually showing them. That last part is the reason this
 * is a list and not a set of checkboxes: the list doubles as the reorder
 * surface, so a column the user has never seen is in the same list as the
 * ones they hide every day, and moving one is the same gesture as hiding one.
 *
 * The list is the visible order on entry and leaves in that order, so the
 * table never reorders behind a user's back.
 *
 * Non-purpose: this does not know the table's columns. The caller passes them
 * in render order; a column this does not receive cannot be shown, hidden or
 * moved, which is why a column the surface has since dropped simply stops
 * being offered instead of becoming an unremovable ghost.
 */
import { useCallback, useEffect, useRef, useState } from "react";
import { cn } from "../lib/cn";

export interface ChoosableColumn {
  key: string;
  label: string;
  visible: boolean;
  /** Drag-to-reorder start width, when the table has one. */
  width?: number;
  /** A column a user cannot turn off (the row's identity, say). */
  required?: boolean;
}

export interface ColumnChooserProps {
  columns: ChoosableColumn[];
  onChange: (next: ChoosableColumn[]) => void;
  label?: string;
  className?: string;
  /** Rendered as the trigger's own label. */
  triggerLabel?: string;
}

export function ColumnChooser({
  columns,
  onChange,
  label = "Columns",
  className,
  triggerLabel = "Columns",
}: ColumnChooserProps): React.JSX.Element {
  const [open, setOpen] = useState(false);
  const root = useRef<HTMLDivElement>(null);
  // The list is the table's order. `null` means "not editing": the panel is
  // closed, so the list it would show is simply the columns prop. Opening takes
  // a copy, which is why a refetch behind an open panel cannot move rows under
  // the pointer; closing drops the copy, which is why an abandoned chooser
  // leaves no trace. The previous version seeded this in an effect, which
  // painted the panel for one frame with the last session's list.
  const [draft, setDraft] = useState<ChoosableColumn[] | null>(null);
  const rows = draft ?? columns;
  const [dragging, setDragging] = useState<number | null>(null);
  const [dragOver, setDragOver] = useState<number | null>(null);

  const close = useCallback(() => {
    setOpen(false);
    setDraft(null);
    setDragging(null);
    setDragOver(null);
  }, []);

  useEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent): void => {
      if (e.key === "Escape") close();
    };
    const onPointer = (e: MouseEvent): void => {
      if (root.current && !root.current.contains(e.target as Node)) close();
    };
    document.addEventListener("keydown", onKey);
    document.addEventListener("mousedown", onPointer);
    return () => {
      document.removeEventListener("keydown", onKey);
      document.removeEventListener("mousedown", onPointer);
    };
  }, [close, open]);

  const toggle = useCallback(
    (key: string) => {
      setDraft((current) =>
        (current ?? columns).map((c) =>
          c.key === key && c.required ? c : { ...c, visible: !c.visible },
        ),
      );
    },
    [columns],
  );

  const move = useCallback(
    (from: number, to: number) => {
      setDraft((current) => {
        const list = current ?? columns;
        if (from === to || from < 0 || to < 0 || from >= list.length || to >= list.length)
          return list;
        const next = list.slice();
        const [moved] = next.splice(from, 1);
        if (moved === undefined) return list;
        next.splice(to, 0, moved);
        return next;
      });
    },
    [columns],
  );

  const visibleCount = columns.filter((c) => c.visible).length;
  // The pack's chooser sub says how many are on AND that the choice is kept
  // (`DESIGN-NOTES-tickets.md` §5: "the choice is saved for the user on every
  // device"). Counted from the draft so it moves with the checkboxes, the way
  // the pack's panel does before Done is pressed.
  const draftVisible = rows.filter((c) => c.visible).length;

  return (
    <div className={cn("m-column-chooser", className)} ref={root}>
      <button
        type="button"
        className="m-toolbar-button"
        aria-expanded={open}
        aria-haspopup="dialog"
        onClick={() => {
          if (open) {
            close();
            return;
          }
          setDraft(columns);
          setOpen(true);
        }}
      >
        {triggerLabel}
        <span className="m-toolbar-count" aria-hidden="true">
          {visibleCount}
        </span>
      </button>
      {open ? (
        <div className="m-column-chooser-panel" role="dialog" aria-label={label}>
          <p className="m-panel-title">{label}</p>
          <p className="m-panel-sub">{draftVisible} shown. Saved for you, on every device.</p>
          <ul className="m-column-list">
            {rows.map((column, index) => (
              <li
                key={column.key}
                className={cn(
                  "m-column-row",
                  dragOver === index && "is-drop-target",
                  dragging === index && "is-dragging",
                )}
                draggable
                onDragStart={(e) => {
                  setDragging(index);
                  e.dataTransfer.effectAllowed = "move";
                }}
                onDragOver={(e) => {
                  e.preventDefault();
                  e.dataTransfer.dropEffect = "move";
                  setDragOver(index);
                }}
                onDrop={(e) => {
                  e.preventDefault();
                  if (dragging !== null) move(dragging, index);
                  setDragging(null);
                  setDragOver(null);
                }}
                onDragEnd={() => {
                  setDragging(null);
                  setDragOver(null);
                }}
              >
                <span className="m-column-grip" aria-hidden="true">
                  ⠿
                </span>
                <label className="m-column-label">
                  <input
                    type="checkbox"
                    checked={column.visible}
                    disabled={column.required}
                    onChange={() => toggle(column.key)}
                  />
                  <span>{column.label}</span>
                </label>
              </li>
            ))}
          </ul>
          <div className="m-panel-actions">
            <button
              type="button"
              className="m-toolbar-button"
              onClick={close}
            >
              Cancel
            </button>
            <button
              type="button"
              className="m-btn m-btn-primary m-btn-sm"
              onClick={() => {
                onChange(rows);
                close();
              }}
            >
              Apply
            </button>
          </div>
        </div>
      ) : null}
    </div>
  );
}
