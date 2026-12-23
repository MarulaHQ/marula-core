// CertificateHealthBanner — the in-product notification for admins when the
// transport certificates need attention.
//
// Purpose: one slim strip under the top bar, visible only to the privileged
// install-admin (org owner/admin), that says certificate health needs a look
// and links to /settings/certificates. A renewal-window warning is dismissible
// for the session; a FAILURE stays visible even after "Minimise" collapses it
// to a compact alert, so dismissing can never hide a failing certificate.
//
// Non-purpose: no lifecycle actions here (the settings page owns them), no
// status for non-admins, and no error banner when the status read fails — a
// background check must not nag every page.
"use client";

import { Button } from "@marula-core/ui";
import Link from "next/link";
import { useCallback, useEffect, useRef, useState } from "react";
import { useAuth } from "../../lib/api";
import {
  certificateConditionSignature,
  fetchCertificateStatus,
  isCertificateAdmin,
  type CertificateLifecycleView,
} from "../../lib/certificates";

const STORAGE_KEY = "marula-certificate-banner-dismissed";

interface Dismissal {
  signature: string;
  collapsed: boolean;
}

function readDismissal(): Dismissal | null {
  try {
    const raw = window.localStorage.getItem(STORAGE_KEY);
    if (raw === null) return null;
    const parsed = JSON.parse(raw) as Partial<Dismissal>;
    if (typeof parsed.signature !== "string") return null;
    return { signature: parsed.signature, collapsed: parsed.collapsed === true };
  } catch {
    return null;
  }
}

function writeDismissal(entry: Dismissal): void {
  try {
    window.localStorage.setItem(STORAGE_KEY, JSON.stringify(entry));
  } catch {
    // storage unavailable — the banner still works for this mount
  }
}

function clearDismissal(): void {
  try {
    window.localStorage.removeItem(STORAGE_KEY);
  } catch {
    // ignore
  }
}

export function CertificateHealthBanner(): React.JSX.Element | null {
  const auth = useAuth();
  const admin = auth.status === "authed" && isCertificateAdmin(auth.me);
  const [view, setView] = useState<CertificateLifecycleView | null>(null);
  const [collapsed, setCollapsed] = useState(false);
  const [dismissedSignature, setDismissedSignature] = useState<string | null>(null);
  const requestIdRef = useRef(0);

  const load = useCallback(async () => {
    const requestId = ++requestIdRef.current;
    const result = await fetchCertificateStatus();
    if (requestId !== requestIdRef.current) return;
    if (result.kind === "ok") {
      setView(result.view);
    }
    // forbidden/error: stay silent here; the settings page reports errors.
  }, []);

  useEffect(() => {
    if (!admin) {
      requestIdRef.current += 1;
      return;
    }
    void load();
    const onFocus = () => {
      if (document.visibilityState === "visible") void load();
    };
    window.addEventListener("focus", onFocus);
    const timer = window.setInterval(onFocus, 5 * 60_000);
    return () => {
      requestIdRef.current += 1;
      window.removeEventListener("focus", onFocus);
      window.clearInterval(timer);
    };
  }, [admin, load]);

  // A changed condition drops any earlier dismissal: a dismissed warning that
  // becomes a failure must show again. The signature stays in component state
  // so dismissal works even when localStorage is unavailable.
  useEffect(() => {
    if (view === null) return;
    if (view.state !== "failure" && view.state !== "warning") {
      clearDismissal();
      setCollapsed(false);
      setDismissedSignature(null);
      return;
    }
    const signature = certificateConditionSignature(view);
    const stored = readDismissal();
    if (stored !== null && stored.signature === signature) {
      setDismissedSignature(signature);
      setCollapsed(view.state === "failure" ? stored.collapsed : false);
    } else {
      clearDismissal();
      setCollapsed(false);
      setDismissedSignature(null);
    }
  }, [view]);

  if (view === null) return null;
  if (!admin) return null;
  if (view.state !== "failure" && view.state !== "warning") return null;

  const signature = certificateConditionSignature(view);
  const dismissedForCondition = dismissedSignature === signature;
  if (view.state === "warning" && dismissedForCondition) return null;

  const failure = view.state === "failure";
  if (failure && collapsed) {
    return (
      <div
        data-testid="certificate-health-banner"
        data-state="failure"
        role="alert"
        className="flex min-h-9 items-center gap-3 border-b px-4 py-1.5 text-xs"
        style={{
          borderColor: "var(--m-border)",
          background: "var(--m-status-danger-bg)",
          color: "var(--m-status-danger-fg)",
        }}
      >
        <span className="min-w-0 flex-1 truncate font-medium">
          Certificate failure — action required.
        </span>
        <Link
          href="/settings/certificates"
          data-testid="certificate-banner-link"
          className="shrink-0 underline underline-offset-2"
          style={{ color: "inherit" }}
        >
          View certificates
        </Link>
        <Button
          size="sm"
          variant="ghost"
          data-testid="certificate-banner-expand"
          onClick={() => {
            setCollapsed(false);
            writeDismissal({ signature, collapsed: false });
          }}
        >
          Show details
        </Button>
      </div>
    );
  }

  const attention = view.problems.length;
  const dismiss = () => {
    if (failure) {
      setCollapsed(true);
      writeDismissal({ signature, collapsed: true });
    } else {
      setCollapsed(true);
      setDismissedSignature(signature);
      writeDismissal({ signature, collapsed: true });
    }
  };

  return (
    <div
      data-testid="certificate-health-banner"
      data-state={view.state}
      role={failure ? "alert" : "status"}
      aria-live={failure ? "assertive" : "polite"}
      className="flex min-h-9 flex-wrap items-center gap-3 border-b px-4 py-1.5 text-xs"
      style={{
        borderColor: "var(--m-border)",
        background: failure ? "var(--m-status-danger-bg)" : "var(--m-status-warning-bg)",
        color: failure ? "var(--m-status-danger-fg)" : "var(--m-status-warning-fg)",
      }}
    >
      <span className="min-w-0 flex-1 truncate font-medium">
        {failure
          ? `Certificate failure — ${attention > 0 ? `${attention} ${attention === 1 ? "check needs" : "checks need"} attention` : "action required"}.`
          : `Certificates renew soon — ${view.recommended_action.summary}`}
      </span>
      <Link
        href="/settings/certificates"
        data-testid="certificate-banner-link"
        className="shrink-0 underline underline-offset-2"
        style={{ color: "inherit" }}
      >
        View certificates
      </Link>
      <Button
        size="sm"
        variant="ghost"
        data-testid="certificate-banner-dismiss"
        aria-label={failure ? "Minimise certificate failure" : "Dismiss certificate notice"}
        onClick={dismiss}
      >
        {failure ? "Minimise" : "Dismiss"}
      </Button>
    </div>
  );
}
