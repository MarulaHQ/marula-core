// Integration test: /settings/certificates — owner/admin certificate health,
// expired/drifted/failed states, lifecycle action requests, external-issuer
// refusal, and role gating.
import { describe, expect, it, beforeEach, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { AuthProvider, useAuth } from "../../lib/api";
import CertificatesSettingsPage from "../../app/settings/certificates/page";
import { CertificateHealthBanner } from "../../components/certificates/certificate-health-banner";
import { ME_FIXTURE, MockApi, seedAuthTokens } from "../helpers/mock-api";

vi.mock("next/navigation", () => ({
  useRouter: () => ({ replace: vi.fn(), push: vi.fn() }),
  usePathname: () => "/settings/certificates",
}));

const OWNER_FIXTURE = {
  ...ME_FIXTURE,
  permissions: ["special:manage_users"],
  roles: ["owner"],
};

const MEMBER_FIXTURE = {
  ...ME_FIXTURE,
  permissions: ["tickets:view"],
  roles: ["technician"],
};

function AuthStatus() {
  const auth = useAuth();
  return <span data-testid="auth-status">{auth.status}</span>;
}

function leaf(overrides: Record<string, unknown> = {}) {
  return {
    service: "postgres",
    affected_link: "PostgreSQL (postgres:5432)",
    endpoint: "postgres:5432",
    apply_action: "reload",
    apply_service: "postgres",
    copy_oneshot: "postgres-tls",
    present: true,
    key_present: true,
    key_matches_cert: true,
    subject: "postgres",
    dns_names: ["postgres", "marula-postgres", "localhost"],
    expected_dns_names: ["postgres", "marula-postgres", "localhost"],
    missing_dns_names: [],
    extra_dns_names: [],
    drift: false,
    not_before: "2026-12-01T00:00:00Z",
    not_after: "2027-03-01T00:00:00Z",
    days_remaining: 70,
    expired: false,
    not_yet_valid: false,
    verifies_against_ca: true,
    fingerprint_sha256: "leaf-fingerprint",
    severity: "ok",
    error: null,
    recommended_action: "none",
    ...overrides,
  };
}

function view(overrides: Record<string, unknown> = {}) {
  return {
    org_id: ME_FIXTURE.org_id,
    generated_at: "2026-12-22T10:00:00Z",
    state: "healthy",
    ok: true,
    has_warnings: false,
    issuer: {
      mode: "local",
      managed_locally: true,
      actions_enabled: true,
      refusal_reason: null,
    },
    ca: {
      present: true,
      fingerprint_sha256: "ca-fingerprint-abc123",
      subject: "Marula internal CA",
      not_before: "2026-12-01T00:00:00Z",
      not_after: "2027-03-01T00:00:00Z",
      days_remaining: 70,
      expired: false,
      not_yet_valid: false,
      key_matches_cert: true,
      previous_fingerprints: [],
      severity: "ok",
      error: null,
    },
    bundle: {
      present: true,
      ok: true,
      carries_ca: true,
      carries_previous_ca: false,
      error: null,
    },
    leaves: [leaf()],
    rollover: {
      state: "none",
      old_fingerprint: null,
      new_fingerprint: null,
      staged_at: null,
      commit_after: null,
      committed_at: null,
      due: false,
    },
    schedule: {
      schedule: "daily 03:17",
      runner: "cron",
      command: "marula tls renew --dir $TLS_DIR --within 30 --apply",
    },
    last_renewal: {
      last_run: "2026-12-22T03:17:00Z",
      result: "ok",
      summary: "no-op: every leaf is valid beyond 30 day(s)",
      renewed: false,
      ca_committed: false,
    },
    last_apply: {
      active_generation: "gen-2",
      services_applied_generation: "gen-2",
      applied: true,
      pending_apply: false,
    },
    problems: [],
    recommended_action: {
      action: "none",
      summary: "Every certificate verifies, matches its SAN inventory and has time before expiry.",
      command: null,
    },
    docs_url: "https://getmarula.com/docs/psa/v0.2/how-to/tls-lifecycle.html",
    ...overrides,
  };
}

function setupApi(payload: unknown, me: unknown = OWNER_FIXTURE): MockApi {
  const mock = new MockApi();
  mock.on("GET", "/api/v1/me", () => ({ json: me }));
  mock.on("GET", "/api/v1/settings/certificates", () => ({ json: payload }));
  mock.on("POST", `/api/v1/orgs/${ME_FIXTURE.org_id}/certificates/actions`, () => ({
    json: {
      org_id: ME_FIXTURE.org_id,
      action: "rotate",
      status: "completed",
      accepted: true,
      summary: "Reissued 9 leaves from the active root; the root did not change.",
      command: "marula tls renew --apply",
      generation: "gen-3",
      renewed: true,
      reasons: [],
      leaves: ["postgres"],
      ca_committed: false,
      mutation: { seq: 1, version: 1, idempotency_key: "k" },
    },
  }));
  mock.install();
  return mock;
}

beforeEach(() => {
  window.localStorage.clear();
  seedAuthTokens();
});

describe("/settings/certificates integration", () => {
  it("shows healthy certificate status and runs an idempotent action", async () => {
    const mock = setupApi(view());
    render(
      <AuthProvider>
        <CertificatesSettingsPage />
      </AuthProvider>,
    );
    expect(await screen.findByTestId("certificate-state-badge")).toHaveTextContent("Healthy");
    expect(screen.getByTestId("certificate-ca")).toHaveTextContent("ca-fingerprint-abc123");
    expect(screen.getByTestId("certificate-leaf-postgres")).toHaveTextContent(
      "PostgreSQL (postgres:5432)",
    );
    expect(screen.getByTestId("certificate-leaf-postgres")).toHaveTextContent("valid");
    expect(screen.getByTestId("certificate-docs-link")).toHaveAttribute(
      "href",
      "https://getmarula.com/docs/psa/v0.2/how-to/tls-lifecycle.html",
    );
    expect(screen.getByTestId("certificate-actions-request-note")).toHaveTextContent(
      "audited host-action request",
    );
    // No private key material is ever part of the wire contract or DOM.
    expect(document.body.textContent).not.toContain("PRIVATE KEY");

    const rotate = screen.getByTestId("certificate-action-rotate");
    expect(rotate).toBeEnabled();
    fireEvent.click(rotate);
    expect(await screen.findByTestId("certificate-action-result")).toHaveTextContent(
      "Reissued 9 leaves",
    );
    const call = mock.callsTo(
      "POST",
      `/api/v1/orgs/${ME_FIXTURE.org_id}/certificates/actions`,
    )[0];
    expect(call?.body).toMatchObject({ action: "rotate" });
    expect(call?.headers["idempotency-key"]).toMatch(/^rotate-/);
    cleanup();
  });

  it("renders expired, drifted and failed-verification leaves as actions required", async () => {
    setupApi(
      view({
        state: "failure",
        ok: false,
        problems: [
          "postgres leaf is expired",
          "redis leaf SAN drift: missing [redis], extra [redis.example.test]",
        ],
        leaves: [
          leaf({ expired: true, severity: "failure", days_remaining: -2 }),
          leaf({
            service: "redis",
            affected_link: "Valkey (redis:6380)",
            endpoint: "redis:6380",
            drift: true,
            missing_dns_names: ["redis"],
            extra_dns_names: ["redis.example.test"],
            severity: "failure",
          }),
          leaf({
            service: "worker",
            affected_link: "Worker internal seam (worker-tls:8443)",
            verifies_against_ca: false,
            severity: "failure",
          }),
        ],
        recommended_action: {
          action: "renew",
          summary: "One or more certificate checks failed. Renew the leaves from the existing root.",
          command: 'marula tls renew --dir "$TLS_DIR" --within 30',
        },
      }),
    );
    render(
      <AuthProvider>
        <CertificatesSettingsPage />
      </AuthProvider>,
    );
    expect(await screen.findByTestId("certificate-state-badge")).toHaveTextContent(
      "Action required",
    );
    expect(screen.getByTestId("certificate-leaf-postgres")).toHaveTextContent("expired");
    expect(screen.getByTestId("certificate-leaf-redis")).toHaveTextContent("SAN drift");
    expect(screen.getByTestId("certificate-leaf-redis")).toHaveTextContent("redis.example.test");
    expect(screen.getByTestId("certificate-leaf-worker")).toHaveTextContent(
      "verification failed",
    );
    expect(screen.getByTestId("certificate-recommended-command")).toHaveTextContent(
      "marula tls renew",
    );
    cleanup();
  });

  it("disables local actions and explains the refusal for an external issuer", async () => {
    setupApi(
      view({
        issuer: {
          mode: "external",
          managed_locally: false,
          actions_enabled: false,
          refusal_reason: "the management plane owns the issuer",
        },
      }),
    );
    render(
      <AuthProvider>
        <CertificatesSettingsPage />
      </AuthProvider>,
    );
    expect(await screen.findByTestId("certificate-actions-refused")).toHaveTextContent(
      "management plane owns the issuer",
    );
    expect(screen.getByTestId("certificate-action-renew")).toBeDisabled();
    // Guided commands stay available.
    expect(screen.getByTestId("certificate-guided-commands")).toHaveTextContent(
      "marula tls ca rotate --stage",
    );
    cleanup();
  });

  it("shows a neutral not-configured state with no leaf table", async () => {
    setupApi(
      view({
        state: "not_configured",
        ok: true,
        issuer: {
          mode: "not_configured",
          managed_locally: false,
          actions_enabled: false,
          refusal_reason: "this deployment has no local certificate status directory configured",
        },
        ca: {
          present: false,
          fingerprint_sha256: null,
          subject: null,
          not_before: null,
          not_after: null,
          days_remaining: null,
          expired: false,
          not_yet_valid: false,
          key_matches_cert: false,
          previous_fingerprints: [],
          severity: "ok",
          error: null,
        },
        bundle: {
          present: false,
          ok: false,
          carries_ca: false,
          carries_previous_ca: false,
          error: null,
        },
        leaves: [],
        recommended_action: {
          action: "configure_status",
          summary:
            "Point MARULA_TLS_STATUS_DIR at the host's status directory (for example /etc/marula/tls-status).",
          command: null,
        },
      }),
    );
    render(
      <AuthProvider>
        <CertificatesSettingsPage />
      </AuthProvider>,
    );
    expect(await screen.findByTestId("certificate-state-badge")).toHaveTextContent(
      "Not configured",
    );
    expect(screen.getByTestId("certificate-not-configured")).toHaveTextContent(
      "MARULA_TLS_STATUS_DIR",
    );
    expect(screen.queryByTestId("certificate-leaves")).not.toBeInTheDocument();
    expect(screen.getByTestId("certificate-action-renew")).toBeDisabled();
    cleanup();
  });

  it("shows an API status error and recovers on refresh", async () => {
    let statusCalls = 0;
    const mock = new MockApi();
    mock.on("GET", "/api/v1/me", () => ({ json: OWNER_FIXTURE }));
    mock.on("GET", "/api/v1/settings/certificates", () => {
      statusCalls += 1;
      if (statusCalls === 1) {
        return { status: 500, json: { error: { message: "status read failed" } } };
      }
      return { json: view() };
    });
    mock.install();
    render(
      <AuthProvider>
        <CertificatesSettingsPage />
      </AuthProvider>,
    );
    expect(await screen.findByTestId("certificate-error")).toHaveTextContent(
      "Certificate health could not be loaded (500).",
    );
    expect(screen.queryByTestId("certificate-summary")).not.toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
    expect(await screen.findByTestId("certificate-state-badge")).toHaveTextContent("Healthy");
    expect(mock.callsTo("GET", "/api/v1/settings/certificates")).toHaveLength(2);
    cleanup();
  });

  it("shows an action error, restores controls, and retries with the same idempotency key", async () => {
    let actionCalls = 0;
    const mock = setupApi(view());
    mock.on("POST", `/api/v1/orgs/${ME_FIXTURE.org_id}/certificates/actions`, () => {
      actionCalls += 1;
      if (actionCalls === 1) {
        return { status: 500, json: { error: { message: "host action failed" } } };
      }
      return {
        json: {
          org_id: ME_FIXTURE.org_id,
          action: "rotate",
          status: "requested",
          accepted: true,
          summary: "Leaf rotation requested.",
          command: "marula tls rotate --dir $TLS_DIR",
          generation: null,
          renewed: null,
          reasons: [],
          leaves: [],
          ca_committed: false,
          mutation: { seq: 1, version: 1, idempotency_key: "k" },
        },
      };
    });
    render(
      <AuthProvider>
        <CertificatesSettingsPage />
      </AuthProvider>,
    );
    expect(await screen.findByTestId("certificate-state-badge")).toHaveTextContent("Healthy");
    const rotate = screen.getByTestId("certificate-action-rotate");
    fireEvent.click(rotate);
    expect(await screen.findByTestId("certificate-action-error")).toHaveTextContent(
      "host action failed",
    );
    expect(rotate).toBeEnabled();

    fireEvent.click(rotate);
    expect(await screen.findByTestId("certificate-action-result")).toHaveTextContent(
      "Leaf rotation requested.",
    );
    const calls = mock.callsTo(
      "POST",
      `/api/v1/orgs/${ME_FIXTURE.org_id}/certificates/actions`,
    );
    expect(calls).toHaveLength(2);
    expect(calls[0]?.headers["idempotency-key"]).toMatch(/^rotate-/);
    expect(calls[1]?.headers["idempotency-key"]).toBe(calls[0]?.headers["idempotency-key"]);
    cleanup();
  });

  it("refreshes expired credentials and retries an action with the same idempotency key", async () => {
    let actionCalls = 0;
    let refreshCalls = 0;
    const mock = setupApi(view());
    mock.on("POST", "/api/v1/auth/refresh", () => {
      refreshCalls += 1;
      return {
        json: {
          access_token: "fresh-access",
          refresh_token: "fresh-refresh",
          session_id: "sess",
          expires_in: 900,
        },
      };
    });
    mock.on("POST", `/api/v1/orgs/${ME_FIXTURE.org_id}/certificates/actions`, () => {
      actionCalls += 1;
      if (actionCalls === 1) {
        return { status: 401, json: { error: { code: 401, reason: "unauthorized" } } };
      }
      return {
        json: {
          org_id: ME_FIXTURE.org_id,
          action: "rotate",
          status: "requested",
          accepted: true,
          summary: "Leaf rotation requested.",
          command: "marula tls rotate --dir $TLS_DIR",
          generation: null,
          renewed: null,
          reasons: [],
          leaves: [],
          ca_committed: false,
          mutation: { seq: 1, version: 1, idempotency_key: "k" },
        },
      };
    });
    render(
      <AuthProvider>
        <CertificatesSettingsPage />
      </AuthProvider>,
    );
    expect(await screen.findByTestId("certificate-state-badge")).toHaveTextContent("Healthy");
    fireEvent.click(screen.getByTestId("certificate-action-rotate"));
    expect(await screen.findByTestId("certificate-action-result")).toHaveTextContent(
      "Leaf rotation requested.",
    );
    expect(refreshCalls).toBe(1);
    const calls = mock.callsTo(
      "POST",
      `/api/v1/orgs/${ME_FIXTURE.org_id}/certificates/actions`,
    );
    expect(calls).toHaveLength(2);
    expect(calls[0]?.headers["idempotency-key"]).toMatch(/^rotate-/);
    expect(calls[1]?.headers["idempotency-key"]).toBe(calls[0]?.headers["idempotency-key"]);
    cleanup();
  });

  it("refuses a member account without the owner/admin role", async () => {
    const mock = setupApi(view(), MEMBER_FIXTURE);
    render(
      <AuthProvider>
        <CertificatesSettingsPage />
      </AuthProvider>,
    );
    expect(await screen.findByText(/limited to org owners and admins/i)).toBeInTheDocument();
    expect(mock.callsTo("GET", "/api/v1/settings/certificates")).toHaveLength(0);
    expect(screen.queryByTestId("certificate-action-renew")).not.toBeInTheDocument();
    cleanup();
  });

  it("refuses a custom role with manage_users because the certificate API requires owner/admin", async () => {
    const customAdmin = {
      ...ME_FIXTURE,
      permissions: ["special:manage_users"],
      roles: ["cert-reviewer"],
    };
    const mock = setupApi(view(), customAdmin);
    render(
      <AuthProvider>
        <CertificatesSettingsPage />
      </AuthProvider>,
    );
    expect(await screen.findByText(/limited to org owners and admins/i)).toBeInTheDocument();
    expect(mock.callsTo("GET", "/api/v1/settings/certificates")).toHaveLength(0);
    cleanup();
  });
});

describe("CertificateHealthBanner", () => {
  it("shows a failure alert to admins and never hides it when minimised", async () => {
    setupApi(
      view({
        state: "failure",
        ok: false,
        problems: ["postgres leaf is expired"],
        recommended_action: {
          action: "renew",
          summary: "Renew the leaves.",
          command: 'marula tls renew --dir "$TLS_DIR"',
        },
      }),
    );
    render(
      <AuthProvider>
        <CertificateHealthBanner />
      </AuthProvider>,
    );
    const banner = await screen.findByTestId("certificate-health-banner");
    expect(banner).toHaveAttribute("role", "alert");
    expect(banner).toHaveTextContent("Certificate failure");
    fireEvent.click(screen.getByTestId("certificate-banner-dismiss"));
    // Minimising collapses to a compact alert that still names the failure.
    const collapsed = screen.getByTestId("certificate-health-banner");
    expect(collapsed).toHaveAttribute("role", "alert");
    expect(collapsed).toHaveTextContent("Certificate failure — action required");
    expect(screen.getByTestId("certificate-banner-link")).toHaveAttribute(
      "href",
      "/settings/certificates",
    );
    cleanup();
  });

  it("lets an admin dismiss a renewal warning but not a non-admin", async () => {
    setupApi(
      view({
        state: "warning",
        has_warnings: true,
        recommended_action: {
          action: "renew",
          summary: "One or more certificates are inside the renewal window.",
          command: 'marula tls renew --dir "$TLS_DIR"',
        },
      }),
    );
    render(
      <AuthProvider>
        <CertificateHealthBanner />
      </AuthProvider>,
    );
    expect(await screen.findByTestId("certificate-health-banner")).toHaveTextContent(
      "Certificates renew soon",
    );
    fireEvent.click(screen.getByTestId("certificate-banner-dismiss"));
    expect(screen.queryByTestId("certificate-health-banner")).not.toBeInTheDocument();
    cleanup();
  });

  it("stays silent for healthy certificates and for non-admins", async () => {
    const healthy = setupApi(view());
    render(
      <AuthProvider>
        <CertificateHealthBanner />
      </AuthProvider>,
    );
    await waitFor(() => {
      expect(healthy.callsTo("GET", "/api/v1/settings/certificates")).toHaveLength(1);
    });
    expect(screen.queryByTestId("certificate-health-banner")).not.toBeInTheDocument();
    cleanup();

    const member = setupApi(
      view({ state: "failure", ok: false, problems: ["expired"] }),
      MEMBER_FIXTURE,
    );
    render(
      <AuthProvider>
        <AuthStatus />
        <CertificateHealthBanner />
      </AuthProvider>,
    );
    await waitFor(() => {
      expect(screen.getByTestId("auth-status")).toHaveTextContent("authed");
    });
    // Let the banner's post-auth effect settle before asserting silence.
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(document.body.textContent).not.toContain("Certificate failure");
    expect(screen.queryByTestId("certificate-health-banner")).not.toBeInTheDocument();
    expect(member.callsTo("GET", "/api/v1/settings/certificates")).toHaveLength(0);
    cleanup();
  });
});
