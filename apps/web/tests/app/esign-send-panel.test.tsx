// Integration tests: the status panel and Send-for-signature dialog — typed
// states (no connection, not ready, invalid recipient, scan rejection), stale
// guards, action visibility by status, and retry idempotency (one key per
// dialog open even after a failed attempt).
import { describe, expect, it, beforeEach, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { EsignStatusPanel } from "../../components/esign/status-panel";
import { AuthProvider, useAuth } from "../../lib/api";
import { ME_FIXTURE, MockApi, seedAuthTokens } from "../helpers/mock-api";

vi.mock("next/navigation", () => ({
  useRouter: () => ({ replace: vi.fn(), push: vi.fn() }),
  usePathname: () => "/documents/doc-1",
}));

const OWNER_ME = { ...ME_FIXTURE, permissions: ["esign:read", "esign:manage"] };
const READER_ME = { ...ME_FIXTURE, permissions: ["esign:read"] };
const REQUEST_ID = "99000000-0000-4000-8000-000000000001";
const CONN_ID = "99000000-0000-4000-8000-000000000002";

const PROVIDERS = {
  providers: [
    {
      key: "dropbox_sign",
      display_name: "Dropbox Sign",
      description: "Send a PDF snapshot for signature through Dropbox Sign.",
      setup_guidance: "Copy the keys from Dropbox Sign.",
      provider_boundary: "Dropbox Sign owns the envelope.",
      secret_fields: [
        {
          name: "api_key",
          label: "API key",
          required: true,
          profile: "dropbox_sign",
          injection: "basic",
          header_name: null,
        },
      ],
      supports_connection_test: true,
      supports_webhook: true,
      bundled: true,
    },
  ],
};

function connection(over: Record<string, unknown> = {}) {
  return {
    id: CONN_ID,
    provider_key: "dropbox_sign",
    provider_name: "Dropbox Sign",
    provider_entry_key: "plugin.dropbox-sign.dropbox_sign",
    label: "Dropbox Sign",
    base_url: null,
    settings: {},
    secrets_set: ["api_key"],
    secrets_configured: true,
    secrets_unreadable: false,
    status: "connected",
    status_detail: null,
    config_version: 1,
    tested_config_version: 1,
    retest_required: false,
    enabled: true,
    webhook_token_configured: true,
    webhook_token_rotated_at: "2026-12-29T10:00:00Z",
    last_tested_at: "2026-12-29T10:00:00Z",
    created_by: null,
    created_at: "2026-12-29T09:00:00Z",
    updated_at: "2026-12-29T10:00:00Z",
    ...over,
  };
}

function requestSummary(over: Record<string, unknown> = {}) {
  return {
    id: REQUEST_ID,
    connection_id: CONN_ID,
    provider_key: "dropbox_sign",
    status: "signed",
    subject: "Please sign the SOW",
    snapshot_filename: "sow.pdf",
    snapshot_sha256: "a".repeat(64),
    snapshot_size_bytes: 1024,
    source_kind: "document_attachment",
    source_document_id: "doc-1",
    source_document_attachment_id: "att-1",
    client_id: null,
    quote_id: null,
    contract_id: null,
    provider_envelope_id: "env-1",
    signed_copy_available: true,
    certificate_available: true,
    error_code: null,
    error_detail: null,
    void_reason: null,
    resend_count: 0,
    sent_at: "2026-12-29T10:05:00Z",
    viewed_at: "2026-12-29T10:10:00Z",
    signed_at: "2026-12-29T10:20:00Z",
    declined_at: null,
    voided_at: null,
    expired_at: null,
    error_at: null,
    submission_uncertain_at: null,
    created_by: null,
    created_at: "2026-12-29T10:00:00Z",
    updated_at: "2026-12-29T10:20:00Z",
    ...over,
  };
}

function requestDetail(over: Record<string, unknown> = {}) {
  return {
    ...requestSummary(over),
    message: "Please review and sign.",
    recipients: [
      {
        id: "r1",
        name: "Client Signer",
        email: "signer@example.test",
        role: "signer",
        routing_order: 1,
        status: "signed",
        sent_at: "2026-12-29T10:05:00Z",
        viewed_at: "2026-12-29T10:10:00Z",
        signed_at: "2026-12-29T10:20:00Z",
        declined_at: null,
      },
    ],
    files: [
      {
        id: "f1",
        kind: "snapshot",
        filename: "sow.pdf",
        content_type: "application/pdf",
        size_bytes: 1024,
        sha256: "a".repeat(64),
        created_at: "2026-12-29T10:00:00Z",
      },
      {
        id: "f2",
        kind: "signed_pdf",
        filename: "env-1-signed.pdf",
        content_type: "application/pdf",
        size_bytes: 2048,
        sha256: "b".repeat(64),
        created_at: "2026-12-29T10:21:00Z",
      },
      {
        id: "f3",
        kind: "certificate",
        filename: "env-1-certificate.pdf",
        content_type: "application/pdf",
        size_bytes: 1500,
        sha256: "c".repeat(64),
        created_at: "2026-12-29T10:21:00Z",
      },
    ],
    events: [
      {
        id: "e1",
        event_type: "created",
        source: "staff",
        status: "created",
        conflict: false,
        detail: {},
        actor_user_id: null,
        occurred_at: "2026-12-29T10:00:00Z",
      },
      {
        id: "e2",
        event_type: "status_signed",
        source: "webhook",
        status: "signed",
        conflict: false,
        detail: {},
        actor_user_id: null,
        occurred_at: "2026-12-29T10:20:00Z",
      },
    ],
  };
}

let mock: MockApi;

beforeEach(() => {
  cleanup();
  window.localStorage.clear();
  seedAuthTokens();
});

function renderPanel() {
  render(
    <AuthProvider>
      <EsignStatusPanel
        documentId="doc-1"
        documentAttachments={[
          { id: "att-1", filename: "sow.pdf", content_type: "application/pdf", size_bytes: 1024 },
          { id: "att-2", filename: "notes.txt", content_type: "text/plain", size_bytes: 12 },
        ]}
      />
    </AuthProvider>,
  );
}

describe("EsignStatusPanel + send dialog", () => {
  it("a reader without esign:read sees no panel and no requests are fetched", async () => {
    mock = new MockApi();
    mock
      .on("GET", "/api/v1/me", () => ({ json: { ...ME_FIXTURE, permissions: ["tickets:view"] } }))
      .install();
    function AuthProbe() {
      const auth = useAuth();
      return <span data-testid="auth-probe">{auth.status}</span>;
    }
    render(
      <AuthProvider>
        <AuthProbe />
        <EsignStatusPanel
          documentId="doc-1"
          documentAttachments={[
            { id: "att-1", filename: "sow.pdf", content_type: "application/pdf", size_bytes: 1024 },
          ]}
        />
      </AuthProvider>,
    );
    await waitFor(() => {
      expect(screen.getByTestId("auth-probe")).toHaveTextContent("authed");
    });
    expect(screen.queryByTestId("esign-status-panel")).toBeNull();
    expect(mock.callsTo("GET", "/api/v1/esign/requests")).toHaveLength(0);
  });

  it("signed request: download buttons enabled, void/resend absent, timeline rendered", async () => {
    const createObjectURL = vi.fn(() => "blob:esign-download");
    const revokeObjectURL = vi.fn();
    Object.defineProperty(URL, "createObjectURL", { value: createObjectURL, configurable: true });
    Object.defineProperty(URL, "revokeObjectURL", { value: revokeObjectURL, configurable: true });
    const click = vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(() => undefined);
    mock = new MockApi();
    mock
      .on("GET", "/api/v1/me", () => ({ json: OWNER_ME }))
      .on("GET", "/api/v1/esign/requests", () => ({ json: { requests: [requestSummary()] } }))
      .on("GET", `/api/v1/esign/requests/${REQUEST_ID}`, () => ({ json: requestDetail() }))
      .on("GET", `/api/v1/esign/requests/${REQUEST_ID}/files/certificate`, () => ({
        headers: { "content-disposition": 'attachment; filename="env-1-certificate.pdf"' },
        json: {},
      }))
      .install();
    renderPanel();
    expect(await screen.findByTestId("esign-detail-status")).toHaveTextContent("Signed");
    expect(screen.getByTestId("esign-download-signed")).toBeEnabled();
    const certificate = screen.getByRole("button", { name: "Download certificate" });
    expect(certificate).toBeEnabled();
    fireEvent.click(certificate);
    await waitFor(() =>
      expect(mock.callsTo("GET", `/api/v1/esign/requests/${REQUEST_ID}/files/certificate`)).toHaveLength(1),
    );
    await waitFor(() => expect(createObjectURL).toHaveBeenCalledTimes(1));
    expect(screen.queryByTestId("esign-action-void")).toBeNull();
    expect(screen.queryByTestId("esign-action-resend")).toBeNull();
    expect(screen.queryByTestId("esign-action-sync")).toBeNull();
    expect(screen.getByTestId("esign-timeline")).toHaveTextContent("status signed");
    click.mockRestore();
  });

  it("signed without stored copy shows the held/pending state honestly", async () => {
    mock = new MockApi();
    mock
      .on("GET", "/api/v1/me", () => ({ json: OWNER_ME }))
      .on("GET", "/api/v1/esign/requests", () => ({
        json: { requests: [requestSummary({ signed_copy_available: false })] },
      }))
      .on("GET", `/api/v1/esign/requests/${REQUEST_ID}`, () => ({
        json: {
          ...requestDetail({ signed_copy_available: false }),
          events: [
            {
              id: "e1",
              event_type: "signed_copy_held",
              source: "webhook",
              status: "signed",
              conflict: false,
              detail: {},
              actor_user_id: null,
              occurred_at: "2026-12-29T10:21:00Z",
            },
          ],
        },
      }))
      .install();
    renderPanel();
    expect(await screen.findByTestId("esign-copy-pending")).toHaveTextContent(/scan gate/);
    expect(screen.queryByTestId("esign-download-signed")).toBeNull();
  });

  it("no connection: send dialog explains why sending is off and disables submit", async () => {
    mock = new MockApi();
    mock
      .on("GET", "/api/v1/me", () => ({ json: OWNER_ME }))
      .on("GET", "/api/v1/esign/requests", () => ({ json: { requests: [] } }))
      .on("GET", "/api/v1/esign/providers", () => ({ json: PROVIDERS }))
      .on("GET", "/api/v1/esign/connections", () => ({ json: [] }))
      .install();
    renderPanel();
    fireEvent.click(await screen.findByTestId("esign-open-send"));
    expect(await screen.findByTestId("esign-send-no-connection")).toHaveTextContent(
      /No e-signature connection/,
    );
    expect(screen.queryByTestId("esign-send-submit")).toBeNull();
  });

  it("untested connection: submit is disabled and the dialog names the retest requirement", async () => {
    mock = new MockApi();
    mock
      .on("GET", "/api/v1/me", () => ({ json: OWNER_ME }))
      .on("GET", "/api/v1/esign/requests", () => ({ json: { requests: [] } }))
      .on("GET", "/api/v1/esign/providers", () => ({ json: PROVIDERS }))
      .on("GET", "/api/v1/esign/connections", () => ({
        json: [connection({ retest_required: true, tested_config_version: null })],
      }))
      .install();
    renderPanel();
    fireEvent.click(await screen.findByTestId("esign-open-send"));
    expect(await screen.findByTestId("esign-send-submit")).toBeDisabled();
    expect(screen.getByTestId("esign-send-dialog")).toHaveTextContent(
      /untested configuration/i,
    );
  });

  it("invalid recipient is rejected in words before any request is sent", async () => {
    mock = new MockApi();
    mock
      .on("GET", "/api/v1/me", () => ({ json: OWNER_ME }))
      .on("GET", "/api/v1/esign/requests", () => ({ json: { requests: [] } }))
      .on("GET", "/api/v1/esign/providers", () => ({ json: PROVIDERS }))
      .on("GET", "/api/v1/esign/connections", () => ({ json: [connection()] }))
      .install();
    renderPanel();
    fireEvent.click(await screen.findByTestId("esign-open-send"));
    await screen.findByTestId("esign-send-submit");
    fireEvent.change(screen.getByTestId("esign-send-subject"), {
      target: { value: "Please sign" },
    });
    const dialog = screen.getByTestId("esign-send-dialog");
    const nameInput = dialog.querySelector('input[id^="esign-recipient-name-"]') as HTMLInputElement;
    const emailInput = dialog.querySelector('input[id^="esign-recipient-email-"]') as HTMLInputElement;
    fireEvent.change(nameInput, { target: { value: "Client Signer" } });
    fireEvent.change(emailInput, { target: { value: "not-an-email" } });
    fireEvent.click(screen.getByTestId("esign-send-submit"));
    expect(await screen.findByTestId("esign-send-error")).toHaveTextContent(
      /must contain exactly one @/,
    );
    fireEvent.change(emailInput, { target: { value: "a..b@example.com" } });
    fireEvent.click(screen.getByTestId("esign-send-submit"));
    expect(await screen.findByTestId("esign-send-error")).toHaveTextContent(
      /not valid/,
    );
    fireEvent.change(emailInput, { target: { value: "ana@-example.com" } });
    fireEvent.click(screen.getByTestId("esign-send-submit"));
    expect(await screen.findByTestId("esign-send-error")).toHaveTextContent(
      /not valid/,
    );
    expect(mock.callsTo("POST", "/api/v1/esign/requests")).toHaveLength(0);
  });

  it("retry after a failed submit reuses the same idempotency key for this dialog open", async () => {
    let createCalls = 0;
    const created = requestDetail({ status: "created", provider_envelope_id: null });
    mock = new MockApi();
    mock
      .on("GET", "/api/v1/me", () => ({ json: OWNER_ME }))
      .on("GET", "/api/v1/esign/requests", () => ({ json: { requests: [created] } }))
      .on("GET", `/api/v1/esign/requests/${REQUEST_ID}`, () => ({ json: created }))
      .on("GET", "/api/v1/esign/providers", () => ({ json: PROVIDERS }))
      .on("GET", "/api/v1/esign/connections", () => ({ json: [connection()] }))
      .on("POST", "/api/v1/esign/requests", () => {
        createCalls += 1;
        if (createCalls === 1) {
          return {
            status: 422,
            json: { error: { reason: "validation_failed", message: "recipient rejected by provider" } },
          };
        }
        return { json: created };
      })
      .install();
    renderPanel();
    fireEvent.click(await screen.findByTestId("esign-open-send"));
    await screen.findByTestId("esign-send-submit");
    fireEvent.change(screen.getByTestId("esign-send-subject"), {
      target: { value: "Please sign the SOW" },
    });
    const dialog = screen.getByTestId("esign-send-dialog");
    fireEvent.change(
      dialog.querySelector('input[id^="esign-recipient-name-"]') as HTMLInputElement,
      { target: { value: "Client Signer" } },
    );
    fireEvent.change(
      dialog.querySelector('input[id^="esign-recipient-email-"]') as HTMLInputElement,
      { target: { value: "signer@example.test" } },
    );
    fireEvent.click(screen.getByTestId("esign-send-submit"));
    expect(await screen.findByTestId("esign-send-error")).toHaveTextContent(
      /recipient rejected by provider/,
    );
    fireEvent.click(screen.getByTestId("esign-send-submit"));
    await waitFor(() => {
      expect(mock.callsTo("POST", "/api/v1/esign/requests")).toHaveLength(2);
    });
    const calls = mock.callsTo("POST", "/api/v1/esign/requests");
    const first = calls[0]?.body as Record<string, unknown>;
    const second = calls[1]?.body as Record<string, unknown>;
    expect(first.idempotency_key).toBeTruthy();
    expect(second.idempotency_key).toBe(first.idempotency_key);
    expect(second.source).toEqual({
      kind: "document_attachment",
      document_id: "doc-1",
      attachment_id: "att-1",
    });
    expect(second.recipients).toEqual([
      { name: "Client Signer", email: "signer@example.test", role: "signer", routing_order: 1 },
    ]);
  });

  it("a temp upload started from a document record keeps its document association", async () => {
    mock = new MockApi();
    mock
      .on("GET", "/api/v1/me", () => ({ json: OWNER_ME }))
      .on("GET", "/api/v1/esign/requests", () => ({ json: { requests: [] } }))
      .on("GET", "/api/v1/esign/providers", () => ({ json: PROVIDERS }))
      .on("GET", "/api/v1/esign/connections", () => ({ json: [connection()] }))
      .on("POST", "/api/v1/esign/uploads", () => ({
        json: {
          id: "88000000-0000-4000-8000-000000000001",
          filename: "upload.pdf",
          size_bytes: 1024,
          sha256: "b".repeat(64),
          scan_status: "clean",
          expires_at: "2027-01-03T00:00:00Z",
        },
      }))
      .on("POST", "/api/v1/esign/requests", () => ({
        json: requestDetail({
          status: "created",
          provider_envelope_id: null,
          source_kind: "temp_upload",
          source_document_id: "doc-1",
          source_document_attachment_id: null,
        }),
      }))
      .install();
    renderPanel();
    fireEvent.click(await screen.findByTestId("esign-open-send"));
    await screen.findByTestId("esign-send-submit");
    fireEvent.click(screen.getByLabelText("Upload a PDF from this computer"));
    const fileInput = screen.getByLabelText("Choose a PDF to upload") as HTMLInputElement;
    const file = new File(["%PDF-1.7"], "upload.pdf", { type: "application/pdf" });
    fireEvent.change(fileInput, { target: { files: [file] } });
    expect(await screen.findByTestId("esign-temp-upload-ready")).toBeInTheDocument();
    fireEvent.change(screen.getByTestId("esign-send-subject"), {
      target: { value: "Please sign the upload" },
    });
    const dialog = screen.getByTestId("esign-send-dialog");
    fireEvent.change(
      dialog.querySelector('input[id^="esign-recipient-name-"]') as HTMLInputElement,
      { target: { value: "Client Signer" } },
    );
    fireEvent.change(
      dialog.querySelector('input[id^="esign-recipient-email-"]') as HTMLInputElement,
      { target: { value: "signer@example.test" } },
    );
    fireEvent.click(screen.getByTestId("esign-send-submit"));
    await waitFor(() => {
      expect(mock.callsTo("POST", "/api/v1/esign/requests")).toHaveLength(1);
    });
    const body = mock.callsTo("POST", "/api/v1/esign/requests")[0]?.body as Record<string, unknown>;
    expect(body.source).toEqual({
      kind: "temp_upload",
      document_id: "doc-1",
      temp_upload_id: "88000000-0000-4000-8000-000000000001",
    });
  });

  it("a read-only esign:read member sees the request list but no send or mutation controls", async () => {
    mock = new MockApi();
    mock
      .on("GET", "/api/v1/me", () => ({ json: READER_ME }))
      .on("GET", "/api/v1/esign/requests", () => ({
        json: { requests: [requestSummary({ status: "sent", signed_copy_available: false })] },
      }))
      .on("GET", `/api/v1/esign/requests/${REQUEST_ID}`, () => ({
        json: requestDetail({ status: "sent", signed_copy_available: false }),
      }))
      .install();
    renderPanel();
    expect(await screen.findByTestId("esign-detail-status")).toHaveTextContent("Sent for signature");
    expect(screen.queryByTestId("esign-open-send")).toBeNull();
    expect(screen.queryByTestId("esign-action-sync")).toBeNull();
    expect(screen.queryByTestId("esign-action-resend")).toBeNull();
    expect(screen.queryByTestId("esign-action-void")).toBeNull();
  });

  it("keeps the source selectable when attachments change while the dialog is open", async () => {
    mock = new MockApi();
    mock
      .on("GET", "/api/v1/me", () => ({ json: OWNER_ME }))
      .on("GET", "/api/v1/esign/requests", () => ({ json: { requests: [] } }))
      .on("GET", "/api/v1/esign/providers", () => ({ json: PROVIDERS }))
      .on("GET", "/api/v1/esign/connections", () => ({ json: [connection()] }))
      .install();
    const { rerender } = render(
      <AuthProvider>
        <EsignStatusPanel
          documentId="doc-1"
          documentAttachments={[
            { id: "att-1", filename: "sow.pdf", content_type: "application/pdf", size_bytes: 1024 },
          ]}
        />
      </AuthProvider>,
    );
    fireEvent.click(await screen.findByTestId("esign-open-send"));
    await screen.findByTestId("esign-send-submit");
    fireEvent.change(screen.getByTestId("esign-send-subject"), {
      target: { value: "Keep me" },
    });
    rerender(
      <AuthProvider>
        <EsignStatusPanel documentId="doc-1" documentAttachments={[]} />
      </AuthProvider>,
    );
    expect(await screen.findByLabelText("Choose a PDF to upload")).toBeInTheDocument();
    expect(screen.getByTestId("esign-send-subject")).toHaveValue("Keep me");
    fireEvent.click(screen.getByTestId("esign-send-submit"));
    expect(await screen.findByTestId("esign-send-error")).toHaveTextContent(
      /Upload a PDF to send for signature/,
    );
  });
});
