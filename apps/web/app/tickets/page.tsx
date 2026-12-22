// /tickets — the ticket ledger, rebuilt as a Marula data surface.
//
// Purpose: the icon rail's Tickets target. A list a technician works FROM, not
// a dump of rows — so it carries the four data-surface controls (ViewSwitch,
// FilterBar, ColumnChooser, ExportControl) on one DataToolbar, bulk selection
// for the actions a person takes on twenty tickets at once, and the two facts a
// queue is judged on per row: who owns it and how long it has left.
//
// Three rules the surface obeys:
//  1. The view, the columns, the filters and the sort are the user's. They live
//     in `appearance.data_surfaces` under `tickets.list` through
//     `useDataSurfacePrefs`, so a column order survives a reload and a second
//     device.
//  2. A row is never a checkbox-only target. Selection is a leading column and
//     the row itself stays one link to the workbench.
//  3. Nothing invents a deadline. The countdown prefers the SLA clock the
//     server reports and falls back to the ticket's own due date, and a ticket
//     with neither reads "—" rather than claiming zero.
//
// Non-purpose: no editing of ticket content. The workbench owns every write
// path except the two bulk acts below, which are one PATCH each and report
// exactly how many rows took.
"use client";

import {
  Badge,
  Button,
  Card,
  ColumnChooser,
  DataToolbar,
  DensitySwitch,
  Dialog,
  DialogActions,
  DialogContent,
  EmptyState,
  ExportControl,
  FilterChips,
  FilterTrigger,
  Spinner,
  SurfaceFooter,
  SurfaceHeader,
  type ChoosableColumn,
  type ExportRequest,
  type FilterClause,
  type ViewOption,
} from "@marula-core/ui";
import {
  Segmented,
  SegmentedCount,
  SegmentedItem,
} from "@marula-core/ui/kit";
import type { components } from "@marula-core/sdk";
import Link from "next/link";
import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { api, useRequireAuth } from "../../lib/api";
import { filterUrl, parseFilterUrl } from "../../lib/filter-url";
import {
  useDataSurfacePrefs,
  useSavedChoice,
  type SavedSurfaceView,
} from "../../lib/data-surface-prefs";
import {
  TicketTable,
  type LedgerColumnDef,
  type LedgerNameMaps,
} from "../../components/tickets/ledger-table";
import { useTicketSlaMap } from "../../lib/ticket-sla";
import {
  CATEGORY_LABEL,
  TICKET_FILTER_FIELDS,
  matchesAnyClause,
  matchesClauses,
  priorityBadge,
  relativeTime,
  slaReading,
  sortTickets,
  statusTone,
  type TicketRow,
} from "../../lib/ticket-ops";
import {
  getBoardsNav,
  getOrgUsers,
  useDirectoryInvalidation,
} from "../../lib/directory-cache";

/** The D12 key this surface's display state is saved under. */
const SURFACE = "tickets.list";
/** The prior visit this browser last opened the list at. The pack's third
 *  attention shortcut counts what changed since then. A separate key from
 *  Today's, because the two surfaces are not always visited together. */
const LAST_VISIT_KEY = "tickets:last-visit-at";
const TICKET_VIEW_IDS = ["mine", "unassigned", "all", "archived"] as const;
type TicketView = (typeof TICKET_VIEW_IDS)[number];
/** One page. Deep pages go through the keyset cursor, which a bulk-selection
 *  surface cannot act on without walking every id first. */
const PAGE_LIMIT = 50;
/** One identity for "no rows yet", so effects keyed on the shown list do not
 *  see a fresh empty array on every render while a load is in flight. Never
 *  mutated — it is shared, not copied. */
const EMPTY_ROWS: TicketRow[] = [];
/** One identity for "no board statuses to offer". The bulk-status effect below
 *  sets this on the paths where no single board is selected, and that effect
 *  depends on the shown rows; a fresh `[]` per run would turn any upstream
 *  identity churn into an unbounded render loop instead of a no-op. */
const EMPTY_BOARD_STATUSES: { id: string; name: string }[] = [];
/** The pack's default queue order: soonest SLA first. One identity, because a
 *  user who has never saved a sort must not hand the memos below a fresh object
 *  on every render — that churn is what starves the App Router's transitions
 *  (see the "settles" test in tests/app/tickets-page.test.tsx). */
const DEFAULT_SORT: { field: string; dir: "asc" | "desc" } = { field: "sla", dir: "asc" };

/** The mockup's views are by ownership, not by category: the queue a person
 *  works from is "mine", then "unassigned" for the dispatcher, then everything. */
const VIEWS: ViewOption[] = [
  { id: "mine", label: "My queue" },
  { id: "unassigned", label: "Unassigned" },
  { id: "all", label: "All tickets" },
  { id: "archived", label: "Archived" },
];

type ColumnDef = ChoosableColumn & { sortable: boolean };

/* Widths are WEIGHTS, not floors: a fixed-layout table turns them into
   percentages of whatever width it gets, so one number cannot be "the width"
   of a column. They were tuned against the narrow case that actually broke —
   with the client column dropped below `xl`, this set leaves STATUS about
   120px, which is the 99px pill plus its cell padding. The two columns people
   scan (STATUS, SLA) are the ones that grew; the title gave up the room because
   it truncates on purpose. */
const COLUMN_DEFS: ColumnDef[] = [
  { key: "priority", label: "P", visible: true, width: 56, sortable: true },
  { key: "number", label: "ID", visible: true, required: true, width: 96, sortable: true },
  { key: "title", label: "Ticket", visible: true, required: true, width: 280, sortable: true },
  { key: "client", label: "Client", visible: true, width: 168, sortable: false },
  { key: "category", label: "Status", visible: true, width: 124, sortable: true },
  { key: "sla", label: "SLA", visible: true, width: 124, sortable: true },
  { key: "assignee", label: "Assignee", visible: true, width: 130, sortable: false },
  /* 170, not 104: the header carries a reorder grip, the label and the sort
     mark in one nowrap line. At 104 the label and mark were clipped once the
     ledger was scaled to its container. The proportions keep the whole table
     inside the card. */
  { key: "updated_at", label: "Last activity", visible: true, width: 170, sortable: true },
  // The pack's "available but hidden" six: Contact, Board, Type and Created
  // are derivable from the row payload, so they ship as choosable columns
  // that cost their name read only while shown. Time logged and Source are
  // NOT offered — the payload carries no source field and a time-logged
  // column would mean a per-row fan-out the list never promised.
  { key: "contact", label: "Contact", visible: false, width: 150, sortable: false },
  { key: "board", label: "Board", visible: false, width: 140, sortable: true },
  { key: "type", label: "Type", visible: false, width: 140, sortable: false },
  { key: "created_at", label: "Created", visible: false, width: 110, sortable: true },
];

const DEFAULT_COLUMNS: ChoosableColumn[] = COLUMN_DEFS.map((c) => ({
  key: c.key,
  label: c.label,
  visible: c.visible,
  width: c.width,
  required: c.required,
}));

/** Merge the surface's own defaults with whatever the user saved. A column the
 *  surface has since dropped stops being offered instead of becoming an
 *  unremovable ghost, and a column added since they last saved appears. */
function reconcileColumns(saved: SavedSurfaceView["columns"]): ChoosableColumn[] {
  if (saved.length === 0) return DEFAULT_COLUMNS;
  const byKey = new Map(saved.map((c) => [c.key, c]));
  const known = COLUMN_DEFS.map((def) => {
    const prior = byKey.get(def.key);
    return {
      key: def.key,
      label: def.label,
      visible: prior?.visible ?? def.visible,
      width: prior?.width ?? def.width,
      required: def.required,
    };
  });
  return known;
}

function clausesFromSaved(saved: { field: string; op: string; value?: string }[]): FilterClause[] {
  const allowed = new Set(TICKET_FILTER_FIELDS.map((f) => f.key));
  return saved
    .filter((f) => allowed.has(f.field))
    .map((f) => ({
      id: `${f.field}:${f.op}:${f.value ?? ""}`,
      field: f.field,
      op: f.op as FilterClause["op"],
      value: f.value,
    }));
}

function toSavedFilters(clauses: FilterClause[]): { field: string; op: string; value?: string }[] {
  return clauses.map((c) => ({ field: c.field, op: c.op, value: c.value }));
}

function csvCell(value: string): string {
  return /[",\n]/.test(value) ? `"${value.replace(/"/g, '""')}"` : value;
}

export default function TicketsListPage() {
  const auth = useRequireAuth();
  const prefs = useDataSurfacePrefs();
  const saved = prefs.view(SURFACE);

  /* The document resolves after the first paint; the hook applies the saved
     view once it does. A bare initialiser read the empty view and kept "mine"
     for every returning user. */
  const [view, setView] = useSavedChoice(prefs.ready, saved.view, TICKET_VIEW_IDS, "mine");
  const [rows, setRows] = useState<TicketRow[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const bootstrap = auth.bootstrap;
  const viewerId = auth.status === "authed" ? auth.me?.user_id ?? null : null;
  // The staff directory is read only when a selection opens the bulk assign
  // picker; row names ride the summary payload itself. A shell snapshot
  // carries the bounded staff names, and a truncated snapshot falls back to
  // the directory read so the picker keeps the previous staff window.
  const [directoryPeople, setDirectoryPeople] = useState<Record<string, string>>({});
  const directoryLoaded = useRef(false);
  const directoryInFlight = useRef(false);
  const directoryRequestSeq = useRef(0);
  // The optional columns' name maps. Each loads only while its column is
  // shown, so a column nobody turned on costs nothing.
  const [contacts, setContacts] = useState<Record<string, string>>({});
  const [fetchedBoardNames, setBoardNames] = useState<Record<string, string>>({});
  const [typeNames, setTypeNames] = useState<Record<string, string>>({});
  const [selected, setSelected] = useState<ReadonlySet<string>>(new Set());
  const [bulkBusy, setBulkBusy] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  const [bulkPriority, setBulkPriority] = useState<components["schemas"]["Priority"]>("p2");
  const [bulkAssignee, setBulkAssignee] = useState("");
  const [bulkStatus, setBulkStatus] = useState("");
  const [bulkBoard, setBulkBoard] = useState("");
  /** The statuses of the single board a multi-board selection shares, if
   *  any: the bulk Set status only means something when the selected rows
   *  all live on one board (a status id is board-scoped). */
  const [bulkBoardStatuses, setBulkBoardStatuses] = useState<{ id: string; name: string }[]>([]);
  const [reloadKey, setReloadKey] = useState(0);
  /** The merge dialog's survivor: the selected ticket the others fold into. */
  const [mergeOpen, setMergeOpen] = useState(false);
  const [mergeSurvivor, setMergeSurvivor] = useState("");
  /** Whether another page exists. A full page means there may be more — the
   *  same rule the server uses for its own `x-next-cursor` header, but decided
   *  from the row count, because a cross-origin response's custom headers are
   *  not readable by the page unless the API exposes them. */
  const [hasMore, setHasMore] = useState(false);
  /** The endpoint's total for this filter, from `x-total-count`. Null while
   *  unknown (an older API, or a header a proxy stripped) — the footer then
   *  prints "N tickets" rather than a guessed denominator. */
  const [serverTotal, setServerTotal] = useState<number | null>(null);
  /** True when `x-total-count` stopped at the endpoint's cap, so the footer
   *  prints "1,000+" rather than an exact count it does not have. */
  const [serverTotalCapped, setServerTotalCapped] = useState(false);
  const [loadingMore, setLoadingMore] = useState(false);
  /** Bumped on every refresh so a response from a previous view or filter is
   *  dropped instead of painting into the new one. A server filter means the
   *  rows in flight belong to a query the reader has already left. */
  const fetchEpoch = useRef(0);
  /** The builder's popover, shared by the chips' `+ Add filter` chip and the
   *  toolbar's Filter button — the template draws both, and both open this. */
  const [filterOpen, setFilterOpen] = useState(false);
  /** The attention shortcut the mockup puts in the title row: null, "risk",
   *  "breach" or "changed". */
  const [attention, setAttention] = useState<null | "risk" | "breach" | "changed">(null);
  /** The prior visit, read and then replaced once the rows land. Null on a
   *  first visit, which reads as zero changed rather than "all of them". */
  const [lastVisit, setLastVisit] = useState<number | null>(null);
  const [visitKnown, setVisitKnown] = useState(false);

  const columns = useMemo(() => reconcileColumns(saved.columns), [saved.columns]);
  /** A shared link's state, read once. Applied to the saved document below, so
   *  the link reproduces its rows for whoever opens it. */
  const shared = useMemo(
    () => (typeof window === "undefined" ? {} : parseFilterUrl(window.location.search)),
    [],
  );
  const clauses = useMemo(
    () => clausesFromSaved(shared.filters ?? saved.filters),
    [shared.filters, saved.filters],
  );
  const match = saved.match ?? "all";
  const urlApplied = useRef(false);
  useEffect(() => {
    if (!prefs.ready || urlApplied.current) return;
    urlApplied.current = true;
    if (shared.view === undefined && shared.match === undefined && shared.filters === undefined) {
      return;
    }
    void prefs.save(SURFACE, {
      ...saved,
      view: shared.view ?? saved.view,
      match: shared.match ?? saved.match,
      filters: shared.filters ?? saved.filters,
    });
  }, [prefs, prefs.ready, saved, shared]);
  // A user who never saved a view still gets the pack's default: the queue reads
  // in SLA order, breach first.
  const sort = saved.sort ?? DEFAULT_SORT;
  /** The link that reproduces these rows, in the builder's own vocabulary. */
  const shareUrl = useMemo(
    () =>
      typeof window === "undefined"
        ? undefined
        : filterUrl(`${window.location.origin}/tickets`, {
            view,
            match,
            filters: saved.filters,
            sort: saved.sort,
          }),
    [view, match, saved.filters, saved.sort],
  );
  const visible = useMemo(() => columns.filter((c) => c.visible), [columns]);
  const visibleDefs = useMemo<LedgerColumnDef[]>(
    () =>
      visible.map((c) => ({
        ...c,
        sortable: COLUMN_DEFS.find((d) => d.key === c.key)?.sortable === true,
      })),
    [visible],
  );

  const myId = auth.status === "authed" ? auth.me?.user_id ?? null : null;

  // --- data ---------------------------------------------------------------
  // One fetch per page, and the VIEW IS A SERVER FILTER: "mine" asks for the
  // caller's rows, "unassigned" for the queue's, "archived" for the archived
  // half. Filtering a page of everybody's rows in the browser made the view a
  // guess about the first page rather than the organisation, so a busy org's
  // "My queue" could read empty while its owner had fifty open tickets. The
  // render pass below still drops a row that contradicts the view — it is a
  // guard against a stale response, not the source of the view.
  //
  // The page is asked for by `offset`, not by the keyset cursor the endpoint also
  // offers: the cursor arrives in an `x-next-cursor` response header, and a page
  // on another origin cannot read a custom response header the API does not
  // expose. `offset` is a supported query parameter
  // (crates/core-api/src/routes/tickets.rs:427) and the app's other ledgers page
  // the same way.
  const fetchPage = useCallback(
    async (
      offset: number,
    ): Promise<{ rows: TicketRow[]; full: boolean; total: number | null; totalCapped: boolean } | null> => {
      const query: {
        limit: number;
        offset: number;
        fields: "summary";
        assignee_id?: string;
        unassigned?: boolean;
        archived_only?: boolean;
      } = { limit: PAGE_LIMIT, offset, fields: "summary" };
      if (view === "mine") {
        // The server rejects `assignee_id` and `unassigned` together, so the
        // view picks exactly one end of that axis.
        if (myId === null) return null;
        query.assignee_id = myId;
      } else if (view === "unassigned") {
        query.unassigned = true;
      } else if (view === "archived") {
        query.archived_only = true;
      }
      try {
        const result = await api.api.GET("/api/v1/tickets", {
          params: { query },
        });
        if (result.error !== undefined || result.data === undefined) return null;
        const rows = result.data as TicketRow[];
        // The endpoint's denominator lives in its header (exposed over CORS
        // with the cursor), so the footer prints shown N of M instead of
        // inventing a denominator out of the loaded page count. Optional
        // chaining keeps a client side without the Response object (an older
        // SDK node, the suites' mock api) reading as "unknown".
        const header = result.response?.headers?.get?.("x-total-count") ?? null;
        const total = header === null ? null : Number(header);
        const totalCapped =
          result.response?.headers?.get?.("x-total-capped")?.toLowerCase() === "true";
        return {
          rows,
          full: rows.length === PAGE_LIMIT,
          total: total !== null && Number.isFinite(total) ? total : null,
          totalCapped,
        };
      } catch {
        // A transport failure (an aborted request, a dropped connection) rejects
        // rather than returning an error field. Without this the surface stayed
        // on its loading splash forever instead of showing the error state.
        return null;
      }
    },
    [myId, view],
  );

  /** Append the next page. Selection survives, because a bulk act has to be
   *  able to reach a row that arrived on page two, and the append de-duplicates
   *  by id so an offset page that overlaps cannot double a row. */
  const loadMore = useCallback(async () => {
    if (!hasMore) return;
    const epoch = fetchEpoch.current;
    const offset = rows?.length ?? 0;
    setLoadingMore(true);
    const page = await fetchPage(offset);
    setLoadingMore(false);
    if (epoch !== fetchEpoch.current) return;
    if (page === null) {
      setNotice("The next page of tickets did not load. Try again.");
      return;
    }
    setRows((prev) => {
      const seen = new Set((prev ?? []).map((r) => r.id));
      return [...(prev ?? []), ...page.rows.filter((r) => !seen.has(r.id))];
    });
    setHasMore(page.full);
    if (page.total !== null) setServerTotal(page.total);
    setServerTotalCapped(page.totalCapped);
  }, [fetchPage, hasMore, rows]);

  const refresh = useCallback(
    async () => {
      const epoch = ++fetchEpoch.current;
      setRows(null);
      setServerTotal(null);
      setServerTotalCapped(false);
      setError(null);
      const page = await fetchPage(0);
      if (epoch !== fetchEpoch.current) return;
      if (page === null) {
        setError("The ticket list did not load. Check your connection and retry.");
        setRows([]);
        setHasMore(false);
        return;
      }
      const next = [...page.rows].sort((a, b) => b.updated_at.localeCompare(a.updated_at));
      setRows(next);
      setHasMore(page.full);
      setServerTotal(page.total);
      setServerTotalCapped(page.totalCapped);
    },
    [fetchPage],
  );

  useEffect(() => {
    // The "mine" view is the caller's own rows, so it waits for the principal:
    // firing before `auth.me` lands would send a page without `assignee_id`
    // and paint everyone's queue under the caller's name.
    if (auth.status === "authed" && (view !== "mine" || myId !== null)) void refresh();
  }, [auth.status, myId, refresh, reloadKey, view]);

  // The SLA clock the customer is promised, per row. The read itself is shared
  // and cached by ticket id (lib/ticket-sla), so this page pays one capped
  // fan-out per ticket per SESSION rather than fifty calls every time the
  // ledger is opened, and the workbench pays none for a ticket already seen.
  const slaIds = useMemo(() => (rows ?? []).map((r) => r.id), [rows]);
  // A merged row links to its survivor, which is usually a row already on
  // this page — so the banner can name it instead of claiming it is out of
  // scope.
  const numbersById = useMemo(() => {
    const map: Record<string, string> = {};
    for (const row of rows ?? []) map[row.id] = row.number;
    return map;
  }, [rows]);
  const { clocks: sla } = useTicketSlaMap(slaIds);

  const bootstrapStaff = useMemo(() => {
    if (bootstrap === null) return null;
    const map: Record<string, string> = {};
    for (const user of bootstrap.staff.items) map[user.id] = user.display_name;
    return map;
  }, [bootstrap]);
  const boardNames = useMemo(() => {
    if (bootstrap === null) return fetchedBoardNames;
    const map: Record<string, string> = {};
    for (const board of bootstrap.boards) map[board.id] = board.name;
    return map;
  }, [bootstrap, fetchedBoardNames]);

  // Assignee and client names ride the summary rows themselves; the derived
  // maps only fill gaps (a page that arrived before a name, the filter guard)
  // and never need the whole client directory. The staff directory comes from
  // the shell snapshot, or is read lazily when the bulk bar opens on a server
  // with no snapshot, because only its picker lists everyone.
  const people = useMemo(() => {
    const map: Record<string, string> = {};
    for (const row of rows ?? []) {
      if (row.assignee_id && row.assignee_name) map[row.assignee_id] = row.assignee_name;
    }
    if (bootstrapStaff !== null) {
      Object.assign(map, bootstrapStaff);
      if (bootstrap?.staff.truncated) Object.assign(map, directoryPeople);
    } else {
      Object.assign(map, directoryPeople);
    }
    return map;
  }, [rows, bootstrap, bootstrapStaff, directoryPeople]);
  const clients = useMemo(() => {
    const map: Record<string, string> = {};
    for (const row of rows ?? []) {
      if (row.client_id && row.client_name) map[row.client_id] = row.client_name;
    }
    return map;
  }, [rows]);

  useEffect(() => {
    directoryLoaded.current = false;
    directoryInFlight.current = false;
    setDirectoryPeople((prev) => (Object.keys(prev).length === 0 ? prev : {}));
  }, [viewerId]);

  const hasSelection = selected.size > 0;
  const loadDirectoryPeople = useCallback(async (force = false) => {
    if (directoryInFlight.current && !force) return;
    const seq = ++directoryRequestSeq.current;
    directoryInFlight.current = true;
    try {
      const res = await getOrgUsers({ limit: 200 });
      if (seq !== directoryRequestSeq.current || res.data === undefined) return;
      directoryLoaded.current = true;
      const map: Record<string, string> = {};
      for (const user of res.data.users) map[user.id] = user.display_name;
      setDirectoryPeople((prev) => ({ ...map, ...prev }));
    } catch {
      // The picker still lists names embedded on the rows; rows without a
      // name degrade to "You"/"Assigned" rather than breaking the surface.
    } finally {
      if (seq === directoryRequestSeq.current) directoryInFlight.current = false;
    }
  }, []);

  useEffect(() => {
    if (
      auth.status !== "authed" ||
      !hasSelection ||
      directoryLoaded.current ||
      directoryInFlight.current ||
      (bootstrap !== null && !bootstrap.staff.truncated)
    ) {
      return;
    }
    void loadDirectoryPeople();
  }, [auth.status, hasSelection, bootstrap, viewerId, loadDirectoryPeople]);

  useDirectoryInvalidation(
    "orgUsers",
    () => {
      if (directoryLoaded.current) void loadDirectoryPeople(true);
    },
    auth.status === "authed",
  );

  // --- derived rows -------------------------------------------------------

  // The optional columns, read only while shown. Board and Type names are
  // one org-scoped read each; a Contact needs its client's directory, which
  // is bounded by the distinct clients on this page and cached in state.
  const showsOptional = useMemo(
    () => ({
      contact: visible.some((c) => c.key === "contact"),
      board: visible.some((c) => c.key === "board"),
      type: visible.some((c) => c.key === "type"),
    }),
    [visible],
  );

  /** The maps as the table and the export take them, gated per column. */
  const optionalNames = useCallback(
    (): LedgerNameMaps => ({
      contacts: showsOptional.contact ? contacts : undefined,
      boards: showsOptional.board ? boardNames : undefined,
      types: showsOptional.type ? typeNames : undefined,
    }),
    [showsOptional, contacts, boardNames, typeNames],
  );

  useEffect(() => {
    if (auth.status !== "authed" || bootstrap !== null) return;
    let cancelled = false;
    void (async () => {
      const res = await getBoardsNav();
      if (cancelled || res.data === undefined) return;
      const map: Record<string, string> = {};
      for (const board of res.data) map[board.id] = board.name;
      setBoardNames(map);
    })().catch(() => undefined);
    return () => {
      cancelled = true;
    };
  }, [auth.status, bootstrap]);

  useEffect(() => {
    if (auth.status !== "authed" || !showsOptional.type) return;
    let cancelled = false;
    void (async () => {
      const res = await api.api.GET("/api/v1/taxonomy/types", { params: { query: {} } });
      if (cancelled || res.data === undefined) return;
      const map: Record<string, string> = {};
      for (const node of res.data) map[node.id] = node.name;
      setTypeNames(map);
    })().catch(() => undefined);
    return () => {
      cancelled = true;
    };
  }, [auth.status, showsOptional.type]);

  useEffect(() => {
    if (auth.status !== "authed" || !showsOptional.contact) return;
    const clientIds = [...new Set((rows ?? []).map((r) => r.client_id).filter((id): id is string => id !== null && id !== undefined))];
    if (clientIds.length === 0) return;
    let cancelled = false;
    void (async () => {
      const map: Record<string, string> = {};
      await Promise.all(
        clientIds.map(async (clientId) => {
          const res = await api.api.GET("/api/v1/clients/{id}/contacts", {
            params: { path: { id: clientId } },
          });
          for (const contact of res.data ?? []) map[contact.id] = contact.name;
        }),
      );
      if (!cancelled) setContacts(map);
    })().catch(() => undefined);
    return () => {
      cancelled = true;
    };
  }, [auth.status, showsOptional.contact, rows]);

  // The active view's denominator, from the endpoint's `x-total-count`. The
  // inactive tabs print no number: since the view is a server filter, one
  // loaded page cannot speak for the other views, and a count of the rows on
  // screen would read as an organisation total.
  const viewTotal = serverTotal;


  // The three attention shortcuts the mockup puts in the title row. The
  // third reads the same per-browser prior visit Today uses: a ticket touched
  // after the last time this list was opened counts as changed.
  const attentionCounts = useMemo(() => {
    let risk = 0;
    let breach = 0;
    let changed = 0;
    for (const r of rows ?? []) {
      const tone = slaReading(r, sla[r.id] ?? null)?.tone;
      if (tone === "danger") breach += 1;
      else if (tone === "warning") risk += 1;
      if (lastVisit !== null && r.updated_at !== undefined && Date.parse(r.updated_at) > lastVisit) {
        changed += 1;
      }
    }
    return { risk, breach, changed };
  }, [rows, sla, lastVisit]);

  // Stamp the visit once the first page is on screen, so the count is against
  // the previous visit rather than the render that is happening now. A failed
  // load leaves the stamp alone: otherwise tomorrow's "changed since you
  // looked" would hide everything that changed after a broken visit.
  useEffect(() => {
    if (rows === null || visitKnown || error !== null) return;
    try {
      const prior = Number(window.localStorage.getItem(LAST_VISIT_KEY) ?? "0");
      setLastVisit(Number.isFinite(prior) && prior > 0 ? prior : null);
      window.localStorage.setItem(LAST_VISIT_KEY, String(Date.now()));
    } catch {
      setLastVisit(null);
    }
    setVisitKnown(true);
  }, [rows, visitKnown, error]);

  // A render guard, not the source of the view: the request already carried
  // the view's filter, so a row that contradicts it means the response belongs
  // to an earlier view. Dropping it keeps a stale page from painting under the
  // new tab while the refetch is in flight.
  const filtered = useMemo(() => {
    if (rows === null) return null;
    let base =
      view === "archived"
        ? rows.filter((r) => r.archived_at != null)
        : rows.filter((r) => r.archived_at == null);
    if (view === "mine") base = base.filter((r) => r.assignee_id === myId);
    else if (view === "unassigned") base = base.filter((r) => !r.assignee_id);
    if (attention !== null) {
      base = base.filter((r) => {
        if (attention === "changed") {
          return lastVisit !== null && r.updated_at !== undefined && Date.parse(r.updated_at) > lastVisit;
        }
        const tone = slaReading(r, sla[r.id] ?? null)?.tone;
        return attention === "breach" ? tone === "danger" : tone === "warning";
      });
    }
    // Two filter fields take a human word where the row carries an id or an
    // enum, so they are translated before matching: a Client clause names the
    // client and a Status clause names the status label. That is what keeps
    // the chip reading "Client is Acme Corporation" / "Status is not Closed"
    // — the pack's chip wording — instead of a UUID or an enum slug.
    const resolved = clauses.map((c) => {
      if (c.field === "client_id") {
        const id = Object.entries(clients).find(
          ([, name]) => name.toLowerCase() === (c.value ?? "").trim().toLowerCase(),
        );
        return { ...c, value: id?.[0] ?? "\u0000no-such-client" };
      }
      if (c.field === "category") {
        const hit = (Object.entries(CATEGORY_LABEL) as [string, string][]).find(
          ([, label]) => label.toLowerCase() === (c.value ?? "").trim().toLowerCase(),
        );
        return { ...c, value: hit?.[0] ?? "\u0000no-such-status" };
      }
      return c;
    });
    const passes =
      clauses.length === 0
        ? () => true
        : match === "any"
          ? (r: TicketRow) => matchesAnyClause(r, resolved)
          : (r: TicketRow) => matchesClauses(r, resolved);
    const ordered = sortTickets(base.filter(passes), sort);
    // SLA is not a row field: it comes from the SLA map, so it sorts here.
    // Soonest first by default, which is the mockup's order; a ticket with no
    // policy sorts last rather than claiming first place. The sentinel is a
    // finite number and ties compare 0: Infinity - Infinity is NaN, and a
    // NaN comparator scrambles V8's order (the captured ledger read neither
    // soonest-first nor number order until this was fixed).
    if (sort?.field === "sla") {
      const NO_SLA = Number.MAX_SAFE_INTEGER;
      const rank = (id: string) => sla[id]?.minutes_remaining ?? NO_SLA;
      const dir = sort.dir === "asc" ? 1 : -1;
      return [...ordered].sort((a, b) => {
        const diff = (rank(a.id) - rank(b.id)) * dir;
        return diff === 0 ? a.number.localeCompare(b.number) : diff;
      });
    }
    return ordered;
  }, [rows, clauses, match, sort, view, myId, attention, sla, clients, lastVisit]);

  // A stable identity matters: an effect keyed on `shown` (the bulk status
  // read below) would otherwise see a fresh `[]` on every render while the
  // rows are still loading and loop.
  const shown = useMemo(() => filtered ?? EMPTY_ROWS, [filtered]);

  // A selection that outlives its row would let a bulk act on a ticket that is
  // no longer on screen, so it is pruned against what is actually rendered.
  const liveIds = useMemo(() => new Set(shown.map((r) => r.id)), [shown]);
  useEffect(() => {
    setSelected((prev) => {
      const next = new Set([...prev].filter((id) => liveIds.has(id)));
      return next.size === prev.size ? prev : next;
    });
  }, [liveIds]);

  const allSelected = shown.length > 0 && shown.every((r) => selected.has(r.id));

  const toggleAll = useCallback(() => {
    setSelected(allSelected ? new Set() : new Set(shown.map((r) => r.id)));
  }, [allSelected, shown]);

  const toggleOne = useCallback((id: string, on: boolean) => {
    setSelected((prev) => {
      const next = new Set(prev);
      if (on) next.add(id);
      else next.delete(id);
      return next;
    });
  }, []);

  /** The row's one-click Take it: one PATCH against the caller's own id,
   *  reported in the surface's notice exactly like a bulk act. */
  const takeRow = useCallback(
    async (row: TicketRow) => {
      if (auth.me === null) return;
      setNotice(null);
      try {
        const res = await api.api.PATCH("/api/v1/tickets/{id}", {
          params: { path: { id: row.id } },
          body: { assignee_id: auth.me.user_id },
        });
        if (res.error !== undefined) {
          setNotice(`${row.number} was not taken — try again.`);
          return;
        }
        setNotice(`Took ${row.number}. It is in My queue now.`);
        setReloadKey((k) => k + 1);
      } catch {
        setNotice(`${row.number} was not taken — try again.`);
      }
    },
    [auth.me],
  );

  // --- persistence --------------------------------------------------------
  const persist = useCallback(
    (patch: {
      view?: string;
      match?: "all" | "any";
      columns?: SavedSurfaceView["columns"];
      filters?: SavedSurfaceView["filters"];
      sort?: SavedSurfaceView["sort"];
    }) => {
      void prefs.save(SURFACE, {
        view: patch.view ?? view,
        match: patch.match ?? saved.match,
        columns: patch.columns ?? columns.map((c) => ({ key: c.key, visible: c.visible, width: c.width })),
        filters: patch.filters ?? saved.filters,
        sort: patch.sort ?? saved.sort,
      });
    },
    [prefs, view, columns, saved.filters, saved.match, saved.sort],
  );

  const onView = useCallback(
    (id: TicketView) => {
      setView(id);
      setSelected(new Set());
      persist({ view: id });
    },
    [persist],
  );

  const onColumns = useCallback(
    (next: ChoosableColumn[]) => {
      persist({ columns: next.map((c) => ({ key: c.key, visible: c.visible, width: c.width })) });
    },
    [persist],
  );

  const onClauses = useCallback(
    (next: FilterClause[]) => {
      persist({ filters: toSavedFilters(next) });
    },
    [persist],
  );

  // The board selector is a view control, not a hidden column: one board at a
  // time, "All boards" clears it. It writes the same board_id clause the
  // filter builder uses, so the chip above the table and the selector can
  // never disagree.
  const boardId =
    clauses.find((c) => c.field === "board_id" && c.op === "eq")?.value ?? "";
  const onBoard = (id: string) => {
    const rest = clauses.filter((c) => c.field !== "board_id");
    onClauses(
      id === ""
        ? rest
        : [...rest, { id: `board_id:eq:${id}`, field: "board_id", op: "eq", value: id }],
    );
    setSelected(new Set());
  };

  const onSort = useCallback(
    (field: string) => {
      const dir = sort?.field === field && sort.dir === "asc" ? "desc" : "asc";
      persist({ sort: { field, dir } });
    },
    [persist, sort],
  );

  // --- bulk ---------------------------------------------------------------
  const runBulk = useCallback(
    async (
      patch: {
        priority?: components["schemas"]["Priority"];
        assignee_id?: string | null;
        category_id?: string | null;
      },
      verb: string,
    ) => {
      const ids = [...selected];
      if (ids.length === 0) return;
      setBulkBusy(true);
      setNotice(null);
      let ok = 0;
      const failures: string[] = [];
      await Promise.all(
        ids.map(async (id) => {
          try {
            const res = await api.api.PATCH("/api/v1/tickets/{id}", {
              params: { path: { id } },
              body: patch,
            });
            if (res.error === undefined) ok += 1;
            else failures.push(id);
          } catch {
            failures.push(id);
          }
        }),
      );
      setBulkBusy(false);
      setNotice(
        failures.length === 0
          ? `${verb} on ${ok} ${ok === 1 ? "ticket" : "tickets"}.`
          : `${verb} on ${ok} of ${ids.length}. ${failures.length} could not be saved — retry those rows.`,
      );
      setSelected(new Set());
      setReloadKey((k) => k + 1);
    },
    [selected],
  );

  /** Move a selection to another board. Each ticket remaps its own status
   *  through the semantic categories (the server's rule); the ones it cannot
   *  place without a human choice are named in the notice rather than moved
   *  on a guess, and a rejected row keeps its board. */
  const runBulkMove = useCallback(
    async (targetBoardId: string) => {
      const ids = [...selected];
      if (ids.length === 0) return;
      setBulkBusy(true);
      setNotice(null);
      let ok = 0;
      let conflicts = 0;
      let rejected = 0;
      await Promise.all(
        ids.map(async (id) => {
          try {
            const res = await api.api.POST("/api/v1/tickets/{id}/move-board", {
              params: { path: { id } },
              body: { target_board_id: targetBoardId },
            });
            if (res.error === undefined) ok += 1;
            else if (res.response.status === 409) conflicts += 1;
            else rejected += 1;
          } catch {
            rejected += 1;
          }
        }),
      );
      setBulkBusy(false);
      const parts = [`Moved ${ok} of ${ids.length}.`];
      if (conflicts > 0) {
        parts.push(
          `${conflicts} ${conflicts === 1 ? "needs" : "need"} a status choice — open ${conflicts === 1 ? "it" : "them"} to pick one.`,
        );
      }
      if (rejected > 0) {
        parts.push(`${rejected} could not move — nothing changed on those rows.`);
      }
      setNotice(parts.join(" "));
      setSelected(new Set());
      setBulkBoard("");
      setReloadKey((k) => k + 1);
    },
    [selected],
  );

  /** The selected rows themselves, in table order. The merge dialog needs the
   *  number and title of each, not only the id. */
  const selectedRows = useMemo(
    () => shown.filter((r) => selected.has(r.id)),
    [shown, selected],
  );
  /** The selection's rows that can still take a bulk act. A merged row's work
   *  already folded into a survivor, so the dialog leaves it out. */
  const mergeableRows = useMemo(
    () => selectedRows.filter((r) => r.merged_into_ticket_id == null),
    [selectedRows],
  );

  /** Fold every other selected ticket into the chosen survivor. The endpoint
   *  refuses a board mismatch, a closed survivor or a second merge, so each
   *  source is sent on its own and a refusal is named rather than swallowed.
   *  The notice reads the response's fold summary, so it says what actually
   *  moved (the pack's §7: state the consequence, before and after). */
  const runMerge = useCallback(async () => {
    const survivorId = mergeSurvivor;
    const sources = mergeableRows.filter((r) => r.id !== survivorId).map((r) => r.id);
    if (survivorId === "" || sources.length === 0) return;
    setBulkBusy(true);
    setNotice(null);
    let ok = 0;
    let commentsFolded = 0;
    let timeFoldedMinutes = 0;
    let expensesFolded = 0;
    const failed: string[] = [];
    for (const id of sources) {
      try {
        const res = await api.api.POST("/api/v1/tickets/{id}/merge", {
          params: { path: { id } },
          body: { survivor_id: survivorId, resolve: {} },
        });
        if (res.data !== undefined) {
          ok += 1;
          commentsFolded += res.data.fold.comments_folded;
          timeFoldedMinutes += res.data.fold.time_minutes_folded;
          expensesFolded += res.data.fold.expenses_folded;
        } else {
          failed.push(mergeRefusalText(id, numbersById, res.error));
        }
      } catch {
        failed.push(numbersById[id] ?? id.slice(0, 8));
      }
    }
    setBulkBusy(false);
    setMergeOpen(false);
    setSelected(new Set());
    const survivor = numbersById[survivorId] ?? "the survivor";
    if (failed.length !== 0) {
      setNotice(
        `Merged ${ok} of ${sources.length} into ${survivor}. ${failed.join(", ")}`,
      );
    } else {
      const parts = [`Merged ${ok} ${ok === 1 ? "ticket" : "tickets"} into ${survivor}`];
      const folded: string[] = [];
      if (commentsFolded > 0) folded.push(`${commentsFolded} comment${commentsFolded === 1 ? "" : "s"}`);
      if (timeFoldedMinutes > 0) folded.push(`${formatFoldedMinutes(timeFoldedMinutes)} of time`);
      if (expensesFolded > 0) folded.push(`${expensesFolded} expense${expensesFolded === 1 ? "" : "s"}`);
      if (folded.length > 0) parts.push(` — ${folded.join(" and ")} moved over`);
      else parts.push(". Nothing moved with them.");
      setNotice(parts.join(""));
    }
    setReloadKey((k) => k + 1);
  }, [mergeableRows, mergeSurvivor, numbersById]);

  // The target board list for the bulk move. A shell snapshot already carries
  // the visible boards; an older server reads them once while a selection
  // exists (one org-scoped read, then the bar owns the pick).
  const [fetchedBoards, setBoards] = useState<{ id: string; name: string }[]>([]);
  const boards = useMemo(() => {
    if (bootstrap === null) return fetchedBoards;
    return bootstrap.boards.map((b) => ({ id: b.id, name: b.name }));
  }, [bootstrap, fetchedBoards]);
  useEffect(() => {
    if (auth.status !== "authed" || selected.size === 0 || bootstrap !== null) return;
    let cancelled = false;
    void (async () => {
      const res = await getBoardsNav();
      if (cancelled || res.data === undefined) return;
      setBoards(res.data.map((b) => ({ id: b.id, name: b.name })));
    })().catch(() => undefined);
    return () => {
      cancelled = true;
    };
  }, [auth.status, selected.size, bootstrap]);

  // While a selection exists on ONE board, that board's statuses can be
  // offered to the Set status picker (a status id is board-scoped, so a
  // mixed-board selection has no meaningful status to set).
  useEffect(() => {
    if (selected.size === 0) {
      setBulkBoardStatuses((prev) => (prev.length === 0 ? prev : EMPTY_BOARD_STATUSES));
      setBulkStatus("");
      return;
    }
    const boardIds = new Set(shown.filter((r) => selected.has(r.id)).map((r) => r.board_id));
    if (boardIds.size !== 1) {
      setBulkBoardStatuses((prev) => (prev.length === 0 ? prev : EMPTY_BOARD_STATUSES));
      setBulkStatus("");
      return;
    }
    const boardId = [...boardIds][0];
    let cancelled = false;
    void (async () => {
      const res = await api.api.GET("/api/v1/boards/{id}/statuses", { params: { path: { id: boardId ?? "" } } });
      if (cancelled || res.data === undefined) return;
      setBulkBoardStatuses(res.data.map((s) => ({ id: s.id, name: s.name })));
    })().catch(() => undefined);
    return () => {
      cancelled = true;
    };
  }, [selected, shown]);

  // --- export -------------------------------------------------------------
  const onExport = useCallback(
    (request: ExportRequest) => {
      const header = request.columns;
      const lines = [header.map(csvCell).join(",")];
      // The optional columns' name maps, so an exported Contact/Board/Type
      // reads as a name rather than the id the row carries.
      const names = optionalNames();
      for (const row of shown) {
        lines.push(header.map((key) => csvCell(exportValue(row, key, sla, people, auth.me?.user_id ?? null, names))).join(","));
      }
      const blob = new Blob([lines.join("\n")], { type: "text/csv;charset=utf-8" });
      const url = URL.createObjectURL(blob);
      const anchor = document.createElement("a");
      anchor.href = url;
      anchor.download = `tickets-${view}-${new Date().toISOString().slice(0, 10)}.csv`;
      document.body.appendChild(anchor);
      anchor.click();
      anchor.remove();
      URL.revokeObjectURL(url);
      setNotice(`Exported ${shown.length} ${shown.length === 1 ? "row" : "rows"} as CSV.`);
    },
    [shown, view, sla, people, auth.me, contacts, boardNames, typeNames, showsOptional],
  );

  /** The bulk bar's "Export N": the selection only, never the whole view. */
  const onExportSelected = useCallback(() => {
    const rows = shown.filter((r) => selected.has(r.id));
    const names = optionalNames();
    const keys = visible.map((c) => c.key);
    const lines = [keys.map(csvCell).join(",")];
    for (const row of rows) {
      lines.push(keys.map((key) => csvCell(exportValue(row, key, sla, people, auth.me?.user_id ?? null, names))).join(","));
    }
    const blob = new Blob([lines.join("\n")], { type: "text/csv;charset=utf-8" });
    const url = URL.createObjectURL(blob);
    const anchor = document.createElement("a");
    anchor.href = url;
    anchor.download = `tickets-${view}-selection-${new Date().toISOString().slice(0, 10)}.csv`;
    document.body.appendChild(anchor);
    anchor.click();
    anchor.remove();
    URL.revokeObjectURL(url);
    setNotice(`Exported ${rows.length} selected ${rows.length === 1 ? "row" : "rows"} as CSV.`);
  }, [shown, selected, visible, sla, people, auth.me?.user_id, view, optionalNames]);

  if (auth.status !== "authed") return null;

  const mergedCount = shown.filter((r) => r.merged_into_ticket_id !== null && r.merged_into_ticket_id !== undefined).length;

  /* The pack keeps the footer in every state, because that is where the density
     control lives: a reader who cannot see the table is exactly the one trying
     to widen it. One element, rendered under whichever body is showing, rather
     than a footer that exists only once there are rows. */
  const surfaceFooter = (
    <SurfaceFooter
      shown={shown.length}
      /* The endpoint's denominator from `x-total-count`: the set THIS view's
         query answers, before pagination. Since the view is a server filter,
         the number is the view's own total — "3 of 47 tickets" under "My
         queue" is the caller's queue, not the organisation's. When the header
         is absent (an older server build), the footer prints N tickets rather
         than a guess. */
      total={serverTotal ?? undefined}
      totalCapped={serverTotalCapped}
      noun="ticket"
      onLoadMore={hasMore ? () => void loadMore() : undefined}
      loadMoreCount={PAGE_LIMIT}
      loadingMore={loadingMore}
      density={
        <DensitySwitch
          value={prefs.density}
          onChange={prefs.setDensity}
          variant="icons"
          label="Row density"
        />
      }
      trailing={
        mergedCount === 0 ? undefined : (
          <span className="tabular-nums">{mergedCount} merged</span>
        )
      }
      /* The pack prints J/K, X, enter and F on this strip. This surface has no
         keyboard model yet, so the strip stays quiet: keycaps that nothing
         listens for are worse than a missing hint. Add them with the keys. */
    />
  );

  return (
    <div className="mx-auto flex w-full flex-col gap-4 p-4 md:px-6 md:py-5">
      <SurfaceHeader
        title="Tickets"
        meta={
          /* The mockup's attention shortcuts ride the title row, doubling as
             filters. Blush for "at risk", red for "breached"; the count is the
             number of rows that match. "Changed since you looked" counts rows
             touched after this browser last opened the list.
             The title row's "New ticket" primary is likewise unbuilt:
             the only create flow in the product is the board's dialog, so the
             slot stays empty rather than shipping a dead button. */
          <div className="flex flex-wrap items-center gap-2" role="group" aria-label="Attention shortcuts">
            {([
              { id: "changed", label: "Changed since you looked", colour: "var(--m-accent)", count: attentionCounts.changed },
              { id: "risk", label: "At risk", colour: "var(--m-blush)", count: attentionCounts.risk },
              { id: "breach", label: "Breached", colour: "var(--m-status-danger-fg)", count: attentionCounts.breach },
            ] as const).map((s) => {
              const active = attention === s.id;
              return (
                <button
                  key={s.id}
                  type="button"
                  aria-pressed={active}
                  onClick={() => setAttention((a) => (a === s.id ? null : s.id))}
                  className="inline-flex items-center gap-1.5 rounded-full border px-2.5 py-1 text-xs"
                  style={{
                    borderColor: active ? s.colour : "var(--m-border)",
                    color: "var(--m-text-secondary)",
                    background: active ? "var(--m-surface-2)" : "var(--m-surface)",
                  }}
                >
                  <span className="inline-block h-2 w-2 rounded-full" style={{ background: s.colour }} aria-hidden="true" />
                  {s.label}
                  <span className="tabular-nums font-medium" style={{ color: "var(--m-text)" }}>{s.count}</span>
                </button>
              );
            })}
          </div>
        }
      />

      {/* Boards are a view of the queue, so they get their own horizontal
          strip here instead of a second rail on Today. One board at a time;
          "All boards" clears the same board_id clause the filter builder
          writes, so a chip and a filter can never disagree. */}
      {Object.keys(boardNames).length > 0 ? (
        <div className="flex min-w-0 items-center gap-2.5">
          <span
            className="shrink-0 text-[12px] font-semibold uppercase tracking-[0.08em]"
            style={{ color: "var(--m-text-muted)" }}
          >
            Boards
          </span>
          <div className="min-w-0 overflow-x-auto">
            <Segmented
              type="single"
              value={boardId === "" ? "__all" : boardId}
              onValueChange={(v) => onBoard(v === "__all" ? "" : v)}
              aria-label="Filter by board"
              className="flex-nowrap"
            >
              <SegmentedItem value="__all">All boards</SegmentedItem>
              {Object.entries(boardNames)
                .sort((a, b) => a[1].localeCompare(b[1]))
                .map(([id, name]) => (
                  <SegmentedItem key={id} value={id}>
                    {name}
                  </SegmentedItem>
                ))}
            </Segmented>
          </div>
        </div>
      ) : null}

      <DataToolbar
        label="Ticket list controls"
        views={
          <Segmented type="single" value={view} onValueChange={(v) => v && onView(v as TicketView)} aria-label="Ticket views" className="flex-nowrap">
            {VIEWS.map((v) => (
              <SegmentedItem key={v.id} value={v.id}>
                {v.label}
                {v.id === view && viewTotal !== null ? (
                  <SegmentedCount>
                    {viewTotal}
                    {serverTotalCapped ? "+" : ""}
                  </SegmentedCount>
                ) : null}
              </SegmentedItem>
            ))}
          </Segmented>
        }
        chips={
          <FilterChips
            fields={TICKET_FILTER_FIELDS}
            clauses={clauses}
            onChange={onClauses}
            label="Ticket filters"
            emptyHint="No filters"
            onAdd={() => setFilterOpen(true)}
          />
        }
        filter={
          <FilterTrigger
            fields={TICKET_FILTER_FIELDS}
            clauses={clauses}
            onChange={onClauses}
            open={filterOpen}
            onOpenChange={setFilterOpen}
            label="Ticket filters"
            match={match}
            onMatchChange={(next) => persist({ match: next })}
            matchCount={shown.length}
            matchNoun="tickets"
            shareUrl={shareUrl}
            onSaveView={() => persist({})}
          />
        }
        columns={<ColumnChooser columns={columns} onChange={onColumns} label="Ticket columns" />}
        export={
          <ExportControl
            columns={visible.map((c) => c.key)}
            rowCount={shown.length}
            sort={sort}
            sortLabel={visibleDefs.find((c) => c.key === sort.field)?.label}
            filters={clauses}
            onExport={onExport}
          />
        }
      />

      {notice !== null ? (
        <p className="text-[13px]" role="status" style={{ color: "var(--m-text-secondary)" }}>
          {notice}
        </p>
      ) : null}
      {prefs.error !== null ? (
        <p className="text-[13px]" role="alert" style={{ color: "var(--m-status-danger-fg)" }}>
          {prefs.error}
        </p>
      ) : null}

      {rows === null ? (
        <Card>
          <div className="p-4">
            <Spinner label="Loading tickets" />
          </div>
          {surfaceFooter}
        </Card>
      ) : error !== null ? (
        <Card>
          <div className="p-6">
            <EmptyState
              message={
                "Couldn't load tickets. Filters and columns are saved, so nothing is lost."
              }
              illustration={<ErrorMark />}
              action={
                // The pack's error state carries a second action, "Check
                // status". This product has no status page to point it at, so
                // the slot stays empty rather than shipping a dead button.
                <Button size="sm" variant="primary" onClick={() => void refresh()}>
                  Retry
                </Button>
              }
            />
          </div>
          {surfaceFooter}
        </Card>
      ) : shown.length === 0 ? (
        <Card>
          <div className="p-6">
            {clauses.length > 0 ? (
              <EmptyState
                message="No tickets match these filters. Remove one to widen the search."
                illustration={<MagnifierMark />}
                action={
                  <Button size="sm" variant="secondary" onClick={() => onClauses([])}>
                    Clear filters
                  </Button>
                }
              />
            ) : (
              <EmptyState
                message={
                  attention === "breach"
                    ? "Nothing is breaching its SLA. Good."
                    : attention === "risk"
                      ? "Nothing is at risk right now."
                      : view === "mine"
                        ? "Nothing is assigned to you right now."
                        : view === "unassigned"
                          ? "Everything open has an owner."
                          : "There are no tickets yet."
                }
                illustration={<SparklesMark />}
                action={
                  view === "mine" ? (
                    <Button
                      size="sm"
                      variant="secondary"
                      onClick={() => onView("unassigned")}
                    >
                      See unassigned
                    </Button>
                  ) : undefined
                }
              />
            )}
          </div>
          {surfaceFooter}
        </Card>
      ) : (
        <Card className="overflow-hidden">
          <TicketTable
            columns={visibleDefs}
            rows={shown}
            sort={sort}
            sla={sla}
            people={people}
            clients={clients}
            names={optionalNames()}
            numbersById={numbersById}
            myId={auth.me?.user_id ?? null}
            selected={selected}
            onSort={onSort}
            onReorderColumns={(from, to) => {
              const next = columns.slice();
              const [moved] = next.splice(from, 1);
              if (moved !== undefined) next.splice(to, 0, moved);
              onColumns(next);
            }}
            onResizeColumn={(key, width) =>
              onColumns(columns.map((c) => (c.key === key ? { ...c, width } : c)))
            }
            onToggleRow={toggleOne}
            onTake={(row) => void takeRow(row)}
            bulk={
              selected.size > 0
                ? {
                    count: selected.size,
                    onClear: () => setSelected(new Set()),
                    onMerge: () => {
                      setMergeSurvivor(mergeableRows[0]?.id ?? "");
                      setMergeOpen(true);
                    },
                    children: (
                      <>
                        {/* The pickers each set a value and the button the
                            picker feeds carries the primary treatment: the two
                            are a pair, so the control the picker feeds is the
                            one that reads as "this is why you are here". */}
                        <select
                          className="m-input"
                          aria-label="User to assign the selected tickets to"
                          value={bulkAssignee}
                          onChange={(e) => setBulkAssignee(e.target.value)}
                        >
                          <option value="">Assign to…</option>
                          {Object.entries(people).map(([id, name]) => (
                            <option key={id} value={id}>
                              {name}
                            </option>
                          ))}
                        </select>
                        <Button
                          size="sm"
                          variant="primary"
                          disabled={bulkBusy || bulkAssignee === ""}
                          onClick={() => void runBulk({ assignee_id: bulkAssignee }, "Assigned")}
                        >
                          Assign
                        </Button>
                        {bulkBoardStatuses.length > 0 ? (
                          <>
                            <select
                              className="m-input"
                              aria-label="Status to set on the selected tickets"
                              value={bulkStatus}
                              onChange={(e) => setBulkStatus(e.target.value)}
                            >
                              <option value="">Set status…</option>
                              {bulkBoardStatuses.map((s) => (
                                <option key={s.id} value={s.id}>
                                  {s.name}
                                </option>
                              ))}
                            </select>
                            <Button
                              size="sm"
                              variant="primary"
                              disabled={bulkBusy || bulkStatus === ""}
                              onClick={() => void runBulk({ category_id: bulkStatus }, "Status set")}
                            >
                              Set status
                            </Button>
                          </>
                        ) : null}
                        <select
                          className="m-input"
                          aria-label="Priority to set on the selected tickets"
                          value={bulkPriority}
                          onChange={(e) => setBulkPriority(e.target.value as components["schemas"]["Priority"])}
                        >
                          <option value="p1">P1</option>
                          <option value="p2">P2</option>
                          <option value="p3">P3</option>
                          <option value="p4">P4</option>
                        </select>
                        <Button
                          size="sm"
                          variant="primary"
                          disabled={bulkBusy}
                          onClick={() => void runBulk({ priority: bulkPriority }, `Set ${bulkPriority.toUpperCase()}`)}
                        >
                          Set priority
                        </Button>
                        <select
                          className="m-input"
                          aria-label="Board to move the selected tickets to"
                          value={bulkBoard}
                          onChange={(e) => setBulkBoard(e.target.value)}
                        >
                          <option value="">Move to board…</option>
                          {boards.map((b) => (
                            <option key={b.id} value={b.id}>
                              {b.name}
                            </option>
                          ))}
                        </select>
                        <Button
                          size="sm"
                          variant="primary"
                          disabled={bulkBusy || bulkBoard === ""}
                          onClick={() => void runBulkMove(bulkBoard)}
                        >
                          Move
                        </Button>
                        <Button
                          size="sm"
                          variant="secondary"
                          disabled={bulkBusy}
                          onClick={onExportSelected}
                        >
                          Export {selected.size}
                        </Button>
                      </>
                    ),
                  }
                : undefined
            }
          />
          {surfaceFooter}
        </Card>
      )}

      <Dialog open={mergeOpen} onOpenChange={setMergeOpen}>
        <DialogContent
          title="Merge selected tickets"
          description="The other rows close and their comments, time and expenses move to the survivor. Pick the row that should survive."
        >
          <div className="flex flex-col gap-2" role="radiogroup" aria-label="Surviving ticket">
            {mergeableRows.map((row) => {
              const id = row.id;
              const label = numbersById[id] ?? id.slice(0, 8);
              return (
                <label
                  key={id}
                  className="flex cursor-pointer items-start gap-2 rounded-md border p-2 text-[13px]"
                  style={{ borderColor: "var(--m-border)" }}
                >
                  <input
                    type="radio"
                    name="merge-survivor"
                    value={id}
                    checked={mergeSurvivor === id}
                    onChange={() => setMergeSurvivor(id)}
                    className="mt-0.5"
                  />
                  <span className="min-w-0">
                    <span className="font-medium tabular-nums">{label}</span>{" "}
                    <span style={{ color: "var(--m-text-secondary)" }}>{row.title}</span>
                  </span>
                </label>
              );
            })}
          </div>
          <DialogActions>
            <Button variant="secondary" onClick={() => setMergeOpen(false)} disabled={bulkBusy}>
              Cancel
            </Button>
            <Button
              variant="primary"
              onClick={() => void runMerge()}
              disabled={bulkBusy || mergeSurvivor === "" || mergeableRows.length < 2}
              data-testid="merge-confirm"
            >
              {bulkBusy ? "Merging…" : `Merge ${mergeableRows.length - 1} into this one`}
            </Button>
          </DialogActions>
        </DialogContent>
      </Dialog>
    </div>
  );
}

// --- one row ---------------------------------------------------------------

/** The merge endpoint's typed 409s (operation `tickets_merge`): each string
 *  opens with one of these tokens, so a refusal names exactly why. */
const MERGE_CONFLICT_TOKENS = ["self_merge", "already_merged", "closed_survivor", "board_mismatch"] as const;
type MergeConflictToken = (typeof MERGE_CONFLICT_TOKENS)[number];

const MERGE_CONFLICT_REASON: Record<MergeConflictToken, string> = {
  self_merge: "a ticket cannot merge into itself",
  already_merged: "already merged into another ticket",
  closed_survivor: "the ticket it should merge into is closed",
  board_mismatch: "lives on a different board than the survivor",
};

/** One refusal line: the ticket's human number and the conflict's own kind
 *  (the typed merge-conflict enum), never a generic "could not merge". */
function mergeRefusalText(
  id: string,
  numbers: Record<string, string>,
  error: unknown,
): string {
  const label = numbers[id] ?? id.slice(0, 8);
  const message =
    typeof error === "object" && error !== null && "message" in error
      ? String((error as { message?: unknown }).message ?? "")
      : "";
  const token = MERGE_CONFLICT_TOKENS.find((t) => message.startsWith(t));
  return token === undefined ? `${label}: the merge did not go through` : `${label}: ${MERGE_CONFLICT_REASON[token]}`;
}

/** Human minutes for a fold note: whole hours when they are, minutes else. */
function formatFoldedMinutes(minutes: number): string {
  if (minutes >= 60 && minutes % 60 === 0) return `${minutes / 60}h`;
  return `${minutes}m`;
}

function exportValue(
  row: TicketRow,
  key: string,
  sla: Record<string, components["schemas"]["TicketSlaStatus"] | null>,
  people: Record<string, string>,
  myId: string | null,
  names?: LedgerNameMaps,
): string {
  switch (key) {
    case "category":
      return CATEGORY_LABEL[row.category] ?? row.category;
    case "priority":
      return row.priority.toUpperCase();
    case "assignee":
      if (!row.assignee_id) return "Unassigned";
      return (
        row.assignee_name ?? people[row.assignee_id] ?? (row.assignee_id === myId ? "You" : "Assigned")
      );
    case "client":
      return row.client_name ?? "";
    case "sla":
      return slaReading(row, sla[row.id] ?? null)?.label ?? "";
    case "contact":
      return row.contact_id ? names?.contacts?.[row.contact_id] ?? "" : "";
    case "board":
      return names?.boards?.[row.board_id] ?? "";
    case "type":
      return row.type_id ? names?.types?.[row.type_id] ?? "" : "";
    case "updated_at":
      return row.updated_at;
    default: {
      const raw = (row as unknown as Record<string, unknown>)[key];
      return raw === null || raw === undefined ? "" : String(raw);
    }
  }
}

// --- the empty states' marks ------------------------------------------------
//
// The pack's three empty shapes each carry their own small line drawing, so a
// reader tells the cause apart before reading a word: a magnifier for "your
// filters matched nothing", sparkles for "this queue is quiet", and a cross for
// "we could not load it" — that cross wears the status danger pair, because a
// failed read is an error message (docs/theme.md §3.4), not the destructive red
// and not the due pair. The other two are stroked in text-secondary on the same
// 48px grid the kit's default mark uses.

function EmptyMarkBase({ children }: { children: ReactNode }): React.JSX.Element {
  return (
    <svg
      width="48"
      height="48"
      viewBox="0 0 48 48"
      fill="none"
      stroke="var(--m-text-secondary)"
      strokeWidth="2"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      {children}
    </svg>
  );
}

function MagnifierMark(): React.JSX.Element {
  return (
    <EmptyMarkBase>
      <circle cx="21" cy="21" r="12" />
      <path d="m30 30 9 9" />
      <path d="M16 21h10" />
    </EmptyMarkBase>
  );
}

function SparklesMark(): React.JSX.Element {
  return (
    <EmptyMarkBase>
      <path d="M24 12v0M24 12c.8 4.5 3.5 7.2 8 8-4.5.8-7.2 3.5-8 8-.8-4.5-3.5-7.2-8-8 4.5-.8 7.2-3.5 8-8Z" />
      <path d="M35 32c.5 2.6 2 4.1 4.6 4.6-2.6.5-4.1 2-4.6 4.6-.5-2.6-2-4.1-4.6-4.6 2.6-.5 4.1-2 4.6-4.6Z" />
    </EmptyMarkBase>
  );
}

function ErrorMark(): React.JSX.Element {
  return (
    <svg
      width="48"
      height="48"
      viewBox="0 0 48 48"
      fill="none"
      stroke="var(--m-status-danger-fg)"
      strokeWidth="2"
      strokeLinecap="round"
      aria-hidden="true"
    >
      <circle cx="24" cy="24" r="13" />
      <path d="M24 16v9" />
      <path d="M24 29v.4" />
    </svg>
  );
}
