// Web regression coverage for the new-device onboarding default workflow
// (issue 410): the template gallery presents it as a deterministic seeded
// default for assets, the client record panel starts it with a new device or
// links an existing asset and surfaces duplicate conflicts, and the asset
// panel shows the latest onboarding run status.
import { beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { AuthProvider } from "../../lib/api";
import WorkflowTemplatesPage from "../../app/automations/templates/page";
import { NewDeviceOnboardingPanel } from "../../components/workflow-studio/new-device-onboarding-panel";
import type { WorkflowDocumentDoc } from "../../lib/workflow-canvas/document";
import { ME_FIXTURE, MockApi, seedAuthTokens } from "../helpers/mock-api";

vi.mock("next/navigation", () => ({
  useRouter: () => ({ replace: vi.fn(), push: vi.fn() }),
  usePathname: () => "/automations/templates",
}));

const CLIENT_ID = "00000000-0000-4000-8000-0000000000c1";
const SITE_ID = "00000000-0000-4000-8000-0000000000d1";
const ASSET_ID = "00000000-0000-4000-8000-0000000000a1";
const EXISTING_ASSET_ID = "00000000-0000-4000-8000-0000000000a2";
const WORKFLOW_ID = "00000000-0000-4000-8000-0000000000f1";
const RUN_ID = "00000000-0000-4000-8000-0000000000b1";

const DOC: WorkflowDocumentDoc = {
  version: "1",
  execution_mode: "deterministic",
  nodes: [
    { id: "register_asset", node_type: "asset.create", params: {} },
    { id: "confirm_asset_task", node_type: "human.task", params: {} },
    { id: "stop", node_type: "flow.stop", params: {} },
  ],
  edges: [
    { from: "register_asset", to: "confirm_asset_task" },
    { from: "confirm_asset_task", to: "stop" },
  ],
  loop_max_depth: 1,
};

function templateView() {
  return {
    key: "new-device-onboarding",
    version: 1,
    name: "New-device onboarding",
    description:
      "Register a client device through the normal asset path or link an existing asset.",
    category: "onboarding",
    tags: ["default", "onboarding", "asset", "device"],
    subject_kind: "asset",
    trigger_kind: "manual",
    trigger_event: "trigger.manual",
    execution_mode: "deterministic",
    ai_requirements: [],
    deterministic_fallback: null,
    required_setup: [],
    inputs: [
      { key: "device_name", label: "Device name", type: "text", required: false },
      { key: "device_tag", label: "Asset tag", type: "text", required: false },
    ],
    steps: [
      "Register the device asset through the normal asset path",
      "Confirm the asset record, site, type, tag and serial with evidence",
    ],
    version_notes: "Initial deterministic new-device onboarding template.",
    install_by_default: true,
    external_side_effects: true,
    document: DOC,
    installed: [
      {
        workflow_id: WORKFLOW_ID,
        name: "New-device onboarding",
        enabled: false,
        lifecycle_state: "paused",
        installed_version: 1,
        latest_version: 1,
        update_available: false,
      },
    ],
  };
}

function workflowDocument(overrides: Record<string, unknown> = {}) {
  return {
    id: WORKFLOW_ID,
    name: "New-device onboarding",
    enabled: true,
    trigger_event: "trigger.manual",
    revision: 1,
    subject_kind: "asset",
    created_by: null,
    definition: DOC,
    template_key: "new-device-onboarding",
    lifecycle_state: "active",
    archived_at: null,
    ...overrides,
  };
}

beforeEach(() => {
  window.localStorage.clear();
  seedAuthTokens();
});

describe("new-device onboarding template", () => {
  it("renders as a seeded deterministic asset template with a readable preview", async () => {
    const mock = new MockApi();
    mock.on("GET", "/api/v1/me", () => ({ json: ME_FIXTURE }));
    mock.on("GET", "/api/v1/workflows/templates", () => ({
      json: {
        templates: [templateView()],
        catalogue_digest: "digest-device-1234",
        capabilities: {},
      },
    }));
    mock.install();
    render(
      <AuthProvider>
        <WorkflowTemplatesPage />
      </AuthProvider>,
    );
    await screen.findByText("New-device onboarding");
    const card = screen.getByTestId("template-card-new-device-onboarding");
    expect(card).toHaveTextContent("Deterministic");
    expect(card).toHaveTextContent("Default");
    expect(card).toHaveTextContent("Assets");
    expect(card).toHaveTextContent("Run manually from a record");

    fireEvent.click(screen.getByTestId("template-preview-new-device-onboarding"));
    const dialog = await screen.findByTestId("template-preview-dialog");
    expect(dialog).toHaveTextContent("Register the device asset through the normal asset path");
    expect(dialog).toHaveTextContent("Confirm the asset record, site, type, tag and serial");
    cleanup();
  });

  it("starts from a client record, creates the device asset and links to it", async () => {
    const mock = new MockApi();
    mock.on("GET", "/api/v1/me", () => ({ json: ME_FIXTURE }));
    mock.on("GET", "/api/v1/workflows/documents", () => ({
      json: { documents: [workflowDocument()] },
    }));
    mock.on("GET", `/api/v1/clients/${CLIENT_ID}/sites`, () => ({
      json: [{ id: SITE_ID, name: "HQ" }],
    }));
    mock.on("GET", "/api/v1/assets", () => ({ json: [] }));
    mock.on("GET", "/api/v1/workflows/runs", () => ({ json: { runs: [] } }));
    mock.on("POST", `/api/v1/workflows/documents/${WORKFLOW_ID}/run`, () => ({
      json: {
        workflow_id: WORKFLOW_ID,
        job_id: "job-1",
        status: "queued",
        subject_kind: "asset",
        subject_id: ASSET_ID,
      },
    }));
    mock.install();
    render(
      <AuthProvider>
        <NewDeviceOnboardingPanel clientId={CLIENT_ID} />
      </AuthProvider>,
    );
    await screen.findByTestId("device-onboarding-panel");
    fireEvent.change(screen.getByLabelText("Device name *"), {
      target: { value: "Reception laptop" },
    });
    fireEvent.change(screen.getByLabelText("Asset tag *"), {
      target: { value: "NB-0142" },
    });
    fireEvent.change(screen.getByLabelText("Device type"), {
      target: { value: "laptop" },
    });
    fireEvent.change(screen.getByLabelText("Serial number"), {
      target: { value: "SN-0142" },
    });
    await waitFor(() => expect(screen.getByLabelText("Site")).toHaveTextContent("HQ"));
    fireEvent.change(screen.getByLabelText("Site"), { target: { value: SITE_ID } });
    fireEvent.change(screen.getByLabelText("Monitoring or management tool"), {
      target: { value: "NinjaOne" },
    });
    fireEvent.click(screen.getByTestId("device-onboarding-start"));
    await waitFor(() => {
      expect(mock.callsTo("POST", `/api/v1/workflows/documents/${WORKFLOW_ID}/run`)).toHaveLength(1);
    });
    const body = mock.lastBody("POST", `/api/v1/workflows/documents/${WORKFLOW_ID}/run`) as Record<
      string,
      unknown
    >;
    expect(body).toMatchObject({
      subject_kind: "asset",
      inputs: {
        client_id: CLIENT_ID,
        device_name: "Reception laptop",
        device_type: "laptop",
        device_tag: "NB-0142",
        device_serial: "SN-0142",
        site_id: SITE_ID,
        monitoring_provider: "NinjaOne",
      },
    });
    expect(body.subject_id).toBeUndefined();
    expect(typeof body.idempotency_key).toBe("string");
    const link = await screen.findByRole("link", { name: "Open asset" });
    expect(link).toHaveAttribute("href", `/assets/${ASSET_ID}`);
    cleanup();
  });

  it("links an existing client asset and surfaces a duplicate conflict", async () => {
    const mock = new MockApi();
    mock.on("GET", "/api/v1/me", () => ({ json: ME_FIXTURE }));
    mock.on("GET", "/api/v1/workflows/documents", () => ({
      json: { documents: [workflowDocument()] },
    }));
    mock.on("GET", `/api/v1/clients/${CLIENT_ID}/sites`, () => ({ json: [] }));
    mock.on("GET", "/api/v1/assets", () => ({
      json: [{ id: EXISTING_ASSET_ID, tag: "NB-0142", name: "Reception laptop", client_id: CLIENT_ID }],
    }));
    mock.on("GET", "/api/v1/workflows/runs", () => ({ json: { runs: [] } }));
    mock.on("POST", `/api/v1/workflows/documents/${WORKFLOW_ID}/run`, () => ({
      status: 409,
      json: { error: { code: 409, reason: "conflict", message: "an asset with tag \"NB-0142\" already exists in this organisation" } },
    }));
    mock.install();
    render(
      <AuthProvider>
        <NewDeviceOnboardingPanel clientId={CLIENT_ID} />
      </AuthProvider>,
    );
    await screen.findByTestId("device-onboarding-panel");
    await waitFor(() =>
      expect(screen.getByLabelText(/Existing asset/)).toHaveTextContent("NB-0142"),
    );
    fireEvent.change(screen.getByLabelText(/Existing asset/), {
      target: { value: EXISTING_ASSET_ID },
    });
    expect(screen.queryByLabelText("Device name *")).toBeNull();
    fireEvent.click(screen.getByTestId("device-onboarding-start"));
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("already exists");
    const body = mock.lastBody("POST", `/api/v1/workflows/documents/${WORKFLOW_ID}/run`) as Record<
      string,
      unknown
    >;
    expect(body).toMatchObject({
      subject_kind: "asset",
      subject_id: EXISTING_ASSET_ID,
      inputs: { client_id: CLIENT_ID, existing_asset_id: EXISTING_ASSET_ID },
    });
    cleanup();
  });

  it("shows the onboarding status and run timeline on an asset record", async () => {
    const mock = new MockApi();
    mock.on("GET", "/api/v1/me", () => ({ json: ME_FIXTURE }));
    mock.on("GET", "/api/v1/workflows/documents", () => ({
      json: { documents: [workflowDocument()] },
    }));
    mock.on("GET", "/api/v1/workflows/runs", () => ({
      json: {
        runs: [
          {
            id: RUN_ID,
            rule_id: WORKFLOW_ID,
            status: "succeeded",
            subject_kind: "asset",
            subject_id: ASSET_ID,
            created_at: "2027-01-02T10:00:00Z",
          },
        ],
      },
    }));
    mock.install();
    render(
      <AuthProvider>
        <NewDeviceOnboardingPanel assetId={ASSET_ID} />
      </AuthProvider>,
    );
    const status = await screen.findByTestId("device-onboarding-status");
    expect(status).toHaveTextContent("Complete");
    const timeline = screen.getByRole("link", { name: "Open run timeline" });
    expect(timeline).toHaveAttribute("href", `/automations/runs/${RUN_ID}`);
    cleanup();
  });
});
