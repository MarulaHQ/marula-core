// Major-incident comms panel (issue 418): shows the audience-tagged timeline
// and outbound delivery state on an incident ticket with major-incident links.
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { cleanup, render, screen } from "@testing-library/react";
import { AuthProvider } from "../../lib/api";
import { IncidentCommsPanel } from "../../components/workflow-studio/incident-comms-panel";
import { MockApi, seedAuthTokens } from "../helpers/mock-api";

const INCIDENT_ID = "incident-1";

function linksWithMajorIncident() {
  return {
    from: [],
    to: [
      {
        id: "link-1",
        org_id: "org-1",
        from_ticket_id: "member-1",
        to_ticket_id: INCIDENT_ID,
        link_type: "major_incident",
        created_by: "user-1",
        created_at: "2027-01-02T09:00:00Z",
      },
    ],
    rollup: { ticket_id: INCIDENT_ID, child_count: 0, child_open_count: 0, major_incident_member_count: 1, time_minutes: 0, billable_cost_minor: 0 },
  };
}

beforeEach(() => {
  window.localStorage.clear();
  seedAuthTokens();
});

afterEach(() => {
  cleanup();
});

describe("IncidentCommsPanel", () => {
  it("shows audience-tagged updates, delivery state and the resolved marker", async () => {
    const mock = new MockApi();
    mock.on("GET", "/api/v1/me", () => ({ json: { user_id: "user-1", org_id: "org-1", permissions: [] } }));
    mock.on("GET", `/api/v1/tickets/${INCIDENT_ID}/links`, () => ({ json: linksWithMajorIncident() }));
    mock.on("GET", `/api/v1/tickets/${INCIDENT_ID}/comments`, () => ({
      json: [
        {
          id: "c-internal",
          ticket_id: INCIDENT_ID,
          kind: "internal",
          body: "Staff-only handoff note",
          author_id: "user-1",
          created_at: "2027-01-02T10:00:00Z",
          workflow_meta: { kind: "incident_comms", phase: "handoff", audience: "internal", delivery_state: "not_requested" },
        },
        {
          id: "c-inhouse",
          ticket_id: INCIDENT_ID,
          kind: "in_house_update",
          body: "Technical interim update",
          author_id: "user-1",
          created_at: "2027-01-02T10:05:00Z",
          workflow_meta: { kind: "incident_comms", phase: "status", audience: "in_house_update", delivery_state: "not_requested" },
        },
        {
          id: "c-client",
          ticket_id: INCIDENT_ID,
          kind: "client_visible",
          body: "The incident is resolved.",
          author_id: "user-1",
          created_at: "2027-01-02T11:00:00Z",
          workflow_meta: { kind: "incident_comms", phase: "resolution", audience: "client_visible", delivery_state: "queued" },
        },
      ],
    }));
    mock.on("GET", `/api/v1/tickets/${INCIDENT_ID}/emails`, () => ({
      json: {
        messages: [
          {
            id: "email-1",
            direction: "outbound",
            subject: "[MAR-1] Incident resolved",
            to_addresses: ["ops@client.test"],
            body_text: "Resolved",
            created_at: "2027-01-02T11:00:00Z",
            delivery: { status: "queued", attempts: 0, max_attempts: 5, last_error: null },
          },
        ],
      },
    }));
    mock.install();

    render(
      <AuthProvider>
        <IncidentCommsPanel ticketId={INCIDENT_ID} />
      </AuthProvider>,
    );

    const panel = await screen.findByTestId("incident-comms-panel");
    expect(panel).toHaveTextContent("Incident communications");
    expect(panel).toHaveTextContent("Resolved");
    expect(panel).toHaveTextContent("1 linked member ticket");
    expect(screen.getByTestId("incident-comms-entry-internal")).toHaveTextContent("Internal");
    expect(screen.getByTestId("incident-comms-entry-in_house_update")).toHaveTextContent("In-house update");
    const clientEntries = screen.getAllByTestId("incident-comms-entry-client_visible");
    expect(clientEntries.length).toBe(2);
    expect(panel).toHaveTextContent("Client-visible email");
    expect(screen.getAllByTestId("incident-comms-delivery").length).toBe(2);
    expect(panel).toHaveTextContent("Delivery: queued");
  });

  it("stays hidden when the ticket has no major-incident member links", async () => {
    const mock = new MockApi();
    mock.on("GET", "/api/v1/me", () => ({ json: { user_id: "user-1", org_id: "org-1", permissions: [] } }));
    mock.on("GET", `/api/v1/tickets/${INCIDENT_ID}/links`, () => ({
      json: { ...linksWithMajorIncident(), to: [] },
    }));
    mock.install();

    render(
      <AuthProvider>
        <IncidentCommsPanel ticketId={INCIDENT_ID} />
      </AuthProvider>,
    );
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(screen.queryByTestId("incident-comms-panel")).toBeNull();
  });
});
