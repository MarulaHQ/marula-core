// Auth restore against a reply with no body (lib/api.tsx).
//
// Purpose: openapi-fetch reports neither data nor error for an empty reply
// (content-length: 0). A 401/403 in that shape is still a sign-out and must
// clear the tokens and the session-user binding; a 2xx in that shape is a
// contract violation and must not sign the user out or drop the outbox.
import { beforeEach, describe, expect, it, vi } from "vitest";
import { render, screen, waitFor } from "@testing-library/react";

import {
  AuthProvider,
  loadTokens,
  sessionUserId,
  useAuth,
} from "../../lib/api";
import { MockApi, seedAuthTokens } from "../helpers/mock-api";

vi.mock("next/navigation", () => ({
  useRouter: () => ({ replace: vi.fn(), push: vi.fn() }),
  usePathname: () => "/",
}));

function StatusProbe() {
  const auth = useAuth();
  return <span data-testid="status">{auth.status}</span>;
}

beforeEach(() => {
  window.localStorage.clear();
  seedAuthTokens();
});

describe("AuthProvider restore with an empty reply", () => {
  it("settles anonymous and clears the session on a body-less 401", async () => {
    const mock = new MockApi();
    mock.on("GET", "/api/v1/workspace/bootstrap", () => ({ status: 401, bodyless: true }));
    mock.install();

    render(
      <AuthProvider>
        <StatusProbe />
      </AuthProvider>,
    );

    await waitFor(() => {
      expect(screen.getByTestId("status")).toHaveTextContent("anonymous");
    });
    expect(loadTokens()).toBeNull();
    expect(sessionUserId()).toBeNull();
    expect(mock.callsTo("GET", "/api/v1/workspace/bootstrap")).toHaveLength(1);
  });

  it("keeps the session and tokens on a body-less 2xx", async () => {
    const mock = new MockApi();
    mock.on("GET", "/api/v1/workspace/bootstrap", () => ({ status: 200, bodyless: true }));
    mock.install();

    render(
      <AuthProvider>
        <StatusProbe />
      </AuthProvider>,
    );

    await waitFor(() => {
      expect(mock.callsTo("GET", "/api/v1/workspace/bootstrap")).toHaveLength(1);
    });
    expect(loadTokens()).not.toBeNull();
    expect(screen.getByTestId("status")).not.toHaveTextContent("anonymous");
  });
});
