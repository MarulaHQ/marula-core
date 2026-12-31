// Human labels for the workflow catalogue's small vocabulary. Shared by the
// template gallery and the Build with AI panel so both explain the same fields
// instead of printing raw machine keys.

const CATEGORY_LABELS: Record<string, string> = {
  ai: "AI",
  operations: "Operations",
  people: "People",
  tickets: "Tickets",
};

const SUBJECT_LABELS: Record<string, string> = {
  board: "Boards (no ticket)",
  ticket: "Tickets",
  client: "Clients",
  asset: "Assets",
  user: "Users",
  invoice: "Invoices",
  contract: "Contracts",
  organization: "Organization",
};

const TRIGGER_LABELS: Record<string, string> = {
  "ticket.created": "Ticket created",
  "ticket.updated": "Ticket updated",
  "ticket.assigned": "Ticket assigned",
  "client.created": "Client created",
  "trigger.schedule": "On a schedule",
  "trigger.manual": "Run manually from a record",
};

function humanize(value: string): string {
  const spaced = value.replace(/[._-]+/g, " ").trim();
  return spaced === "" ? "" : spaced.charAt(0).toUpperCase() + spaced.slice(1);
}

export function categoryLabel(value: string): string {
  return CATEGORY_LABELS[value] ?? humanize(value);
}

export function subjectLabel(value: string): string {
  return SUBJECT_LABELS[value] ?? humanize(value);
}

export function triggerLabel(value: string | null | undefined, fallback = "Event"): string {
  if (!value) return fallback;
  return TRIGGER_LABELS[value] ?? humanize(value);
}
