// /settings/tax — tax foundation admin surface (issue 426).
//
// Operator admin for org legal profile, registrations/nexus, tax codes and
// mappings, versioned releases/rates/rules, client/vendor profiles, exemption
// certificates and a preview calculator. Tax IDs are masked for read-only
// callers; `tax:manage` unlocks writes. The foundation does not yet stamp tax
// on quotes/invoices — that document integration is separate.
"use client";

import {
  Badge,
  Button,
  Card,
  EmptyState,
  FieldHint,
  Input,
  Label,
  Spinner,
} from "@marula-core/ui";
import {
  cloneElement,
  isValidElement,
  useCallback,
  useEffect,
  useId,
  useRef,
  useState,
  type ReactNode,
} from "react";
import {
  NotAvailable,
  SettingsHeader,
} from "../../../components/settings/settings-shell";
import { useRequireAuth } from "../../../lib/api";
import { newTaxKey, taxApi } from "../../../lib/tax";

type Tab = "profile" | "registrations" | "codes" | "releases" | "parties" | "preview";

const READ = "tax:read";
const MANAGE = "tax:manage";

function asRecordArray(value: unknown): Record<string, unknown>[] {
  return Array.isArray(value) ? (value as Record<string, unknown>[]) : [];
}

function str(value: unknown): string {
  return typeof value === "string" ? value : value == null ? "" : String(value);
}

function errorText(message: string): string {
  return message || "The request failed — try again.";
}

function Field({ label, children }: { label: string; children: ReactNode }): ReactNode {
  const id = useId();
  const control = isValidElement<{ id?: string }>(children)
    ? cloneElement(children, { id: children.props.id ?? id })
    : children;
  return (
    <div className="grid gap-1">
      <Label htmlFor={id}>{label}</Label>
      {control}
    </div>
  );
}

type ReadSection =
  | "orgProfile"
  | "registrations"
  | "nexus"
  | "codes"
  | "starterCodes"
  | "releases"
  | "starterReleases";

export default function TaxSettingsPage(): ReactNode {
  const auth = useRequireAuth();
  const permissions = auth.me?.permissions ?? [];
  const canRead = permissions.includes(READ) || permissions.includes(MANAGE);
  const canManage = permissions.includes(MANAGE);
  const [tab, setTab] = useState<Tab>("profile");
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [readFailures, setReadFailures] = useState<Partial<Record<ReadSection, string>>>({});
  const [notice, setNotice] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const [profile, setProfile] = useState<Record<string, unknown>>({});
  const [registrations, setRegistrations] = useState<Record<string, unknown>[]>([]);
  const [nexus, setNexus] = useState<Record<string, unknown>[]>([]);
  const [codes, setCodes] = useState<Record<string, unknown>[]>([]);
  const [starterCodes, setStarterCodes] = useState<Record<string, unknown>[]>([]);
  const [releases, setReleases] = useState<Record<string, unknown>[]>([]);
  const [selectedReleaseId, setSelectedReleaseId] = useState<string | null>(null);
  const [starterReleases, setStarterReleases] = useState<Record<string, unknown>[]>([]);
  const [releaseDetail, setReleaseDetail] = useState<Record<string, unknown> | null>(null);
  const [rulesJson, setRulesJson] = useState("[]");

  const [clientId, setClientId] = useState("");
  const clientIdRef = useRef("");
  const [clientProfile, setClientProfile] = useState<Record<string, unknown> | null>(null);
  const [clientLoadedId, setClientLoadedId] = useState<string | null>(null);
  const [vendorId, setVendorId] = useState("");
  const vendorIdRef = useRef("");
  const [vendorProfile, setVendorProfile] = useState<Record<string, unknown> | null>(null);
  const [vendorLoadedId, setVendorLoadedId] = useState<string | null>(null);
  const [exemptions, setExemptions] = useState<Record<string, unknown>[]>([]);

  const [regKind, setRegKind] = useState("vat");
  const [regCountry, setRegCountry] = useState("");
  const [regNumber, setRegNumber] = useState("");
  const [nexusKind, setNexusKind] = useState("physical");
  const [nexusCountry, setNexusCountry] = useState("");
  const [codeValue, setCodeValue] = useState("");
  const [codeLabel, setCodeLabel] = useState("");
  const [newLabel, setNewLabel] = useState("");

  const [exClientId, setExClientId] = useState("");
  const [exCountry, setExCountry] = useState("");
  const [exType, setExType] = useState("resale");
  const [exNumber, setExNumber] = useState("");
  const [voidReason, setVoidReason] = useState("superseded");

  const [calcClientId, setCalcClientId] = useState("");
  const [calcCurrency, setCalcCurrency] = useState("USD");
  const [calcTaxPoint, setCalcTaxPoint] = useState(new Date().toISOString().slice(0, 10));
  const [calcCodeId, setCalcCodeId] = useState("");
  const [calcAmount, setCalcAmount] = useState("10000");
  const [calcResult, setCalcResult] = useState<Record<string, unknown> | null>(null);

  const loadAll = useCallback(async () => {
    setLoading(true);
    setLoadError(null);
    setReadFailures({});
    const [org, regs, nx, cds, starters, rels, startersRel] = await Promise.all([
      taxApi.orgProfile(),
      taxApi.registrations(),
      taxApi.nexus(),
      taxApi.codes(),
      taxApi.starterCodes(),
      taxApi.releases(),
      taxApi.starterReleases(),
    ]);
    const failures: Partial<Record<ReadSection, string>> = {};
    if (!org.ok) failures.orgProfile = errorText(org.message);
    if (!regs.ok) failures.registrations = errorText(regs.message);
    if (!nx.ok) failures.nexus = errorText(nx.message);
    if (!cds.ok) failures.codes = errorText(cds.message);
    if (!starters.ok) failures.starterCodes = errorText(starters.message);
    if (!rels.ok) failures.releases = errorText(rels.message);
    if (!startersRel.ok) failures.starterReleases = errorText(startersRel.message);
    setReadFailures(failures);
    if (org.ok) setProfile(org.data ?? {});
    else setLoadError(failures.orgProfile ?? null);
    if (regs.ok) setRegistrations(asRecordArray(regs.data?.items));
    if (nx.ok) setNexus(asRecordArray(nx.data?.items));
    if (cds.ok) {
      const codeItems = asRecordArray(cds.data?.items);
      setCodes(codeItems);
      if (codeItems.length > 0) setCalcCodeId(str(codeItems[0]?.id));
    }
    if (starters.ok) setStarterCodes(asRecordArray(starters.data?.items));
    if (rels.ok) {
      setReleases(asRecordArray(rels.data?.items));
      setSelectedReleaseId(rels.data?.selected_release_id ?? null);
    }
    if (startersRel.ok) setStarterReleases(asRecordArray(startersRel.data?.items));
    setLoading(false);
  }, []);

  useEffect(() => {
    if (auth.status !== "authed" || !canRead) return;
    void loadAll();
  }, [auth.status, canRead, loadAll]);

  async function run(action: () => Promise<{ ok: boolean; message: string }>, done: string): Promise<boolean> {
    setBusy(true);
    setActionError(null);
    setNotice(null);
    const result = await action();
    setBusy(false);
    if (!result.ok) {
      setActionError(errorText(result.message));
      return false;
    }
    setNotice(done);
    return true;
  }

  if (auth.status === "authed" && !canRead) {
    return (
      <NotAvailable
        what="Tax settings"
        hint="ask an owner to grant tax:read"
      />
    );
  }
  if (loading) return <Spinner />;
  if (loadError !== null) {
    return (
      <div className="grid gap-3">
        <EmptyState message={loadError} />
        <div>
          <Button size="sm" variant="secondary" data-testid="tax-retry" disabled={busy} onClick={() => void loadAll()}>
            Retry
          </Button>
        </div>
      </div>
    );
  }
  const readFailure = (section: ReadSection): string | null => readFailures[section] ?? null;
  const anyReadFailure = Object.keys(readFailures).length > 0;
  const clearReadFailure = (section: ReadSection) => {
    setReadFailures((previous) => {
      if (!(section in previous)) return previous;
      const next = { ...previous };
      delete next[section];
      return next;
    });
  };
  const syncCalcCode = (items: Record<string, unknown>[]) => {
    setCalcCodeId((current) => {
      const active = items.filter((code) => code.active !== false);
      if (current && active.some((code) => str(code.id) === current)) return current;
      return str((active[0] ?? items[0])?.id ?? "");
    });
  };

  const tabs: { id: Tab; label: string }[] = [
    { id: "profile", label: "Organisation" },
    { id: "registrations", label: "Registrations & nexus" },
    { id: "codes", label: "Tax codes" },
    { id: "releases", label: "Releases & rates" },
    { id: "parties", label: "Clients, vendors & exemptions" },
    { id: "preview", label: "Preview calculation" },
  ];

  return (
    <div data-testid="tax-settings-page">
      <SettingsHeader
        title="Tax"
        description="Tax profiles, registrations, codes and versioned rule releases. Rates are operator-verified data; this admin surface does not give tax advice."
      />
      <p data-testid="tax-boundary-note" className="mb-4 text-xs" style={{ color: "var(--m-text-muted)" }}>
        Tax configuration and preview calculations are foundational. Quotes, invoices and credit notes do not yet stamp tax snapshots.
      </p>
      <div role="tablist" aria-label="Tax settings sections" className="mb-4 flex flex-wrap gap-2">
        {tabs.map((t) => (
          <Button
            key={t.id}
            role="tab"
            aria-selected={tab === t.id}
            variant={tab === t.id ? "primary" : "secondary"}
            size="sm"
            onClick={() => setTab(t.id)}
            data-testid={`tax-tab-${t.id}`}
          >
            {t.label}
          </Button>
        ))}
      </div>
      {!canManage && (
        <p className="mb-3 text-xs" data-testid="tax-readonly-note" style={{ color: "var(--m-text-muted)" }}>
          Read-only view. A role with tax:manage can change these settings.
        </p>
      )}
      {anyReadFailure && (
        <div role="alert" data-testid="tax-read-error" className="mb-3 flex flex-wrap items-center gap-2 text-xs" style={{ color: "var(--m-status-danger-fg)" }}>
          <span>Some tax configuration could not be loaded. Retry before editing.</span>
          <Button size="sm" variant="secondary" data-testid="tax-retry" disabled={busy} onClick={() => void loadAll()}>
            Retry
          </Button>
        </div>
      )}
      {actionError && (
        <p role="alert" data-testid="tax-action-error" className="mb-3 text-xs" style={{ color: "var(--m-status-danger-fg)" }}>
          {actionError}
        </p>
      )}
      {notice && (
        <p role="status" data-testid="tax-action-notice" className="mb-3 text-xs" style={{ color: "var(--m-status-success-fg)" }}>
          {notice}
        </p>
      )}

      {tab === "profile" && (
        <Card className="grid gap-3 p-4" data-testid="tax-profile-panel">
          <h2 className="text-base font-semibold">Legal profile</h2>
          <div className="grid gap-3 sm:grid-cols-2">
            <Field label="Legal name">
              <Input value={str(profile.legal_name)} onChange={(e) => setProfile({ ...profile, legal_name: e.target.value })} data-testid="tax-legal-name" />
            </Field>
            <Field label="Tax contact email">
              <Input value={str(profile.tax_contact_email)} onChange={(e) => setProfile({ ...profile, tax_contact_email: e.target.value })} data-testid="tax-contact-email" />
            </Field>
            <Field label="Address line 1">
              <Input value={str(profile.legal_address_line1)} onChange={(e) => setProfile({ ...profile, legal_address_line1: e.target.value })} />
            </Field>
            <Field label="Address line 2">
              <Input value={str(profile.legal_address_line2)} onChange={(e) => setProfile({ ...profile, legal_address_line2: e.target.value })} />
            </Field>
            <Field label="City">
              <Input value={str(profile.legal_city)} onChange={(e) => setProfile({ ...profile, legal_city: e.target.value })} />
            </Field>
            <Field label="Region / state">
              <Input value={str(profile.legal_region)} onChange={(e) => setProfile({ ...profile, legal_region: e.target.value })} />
            </Field>
            <Field label="Postal code">
              <Input value={str(profile.legal_postal_code)} onChange={(e) => setProfile({ ...profile, legal_postal_code: e.target.value })} />
            </Field>
            <Field label="Country (ISO 2)">
              <Input value={str(profile.legal_country)} maxLength={2} onChange={(e) => setProfile({ ...profile, legal_country: e.target.value.toUpperCase() })} data-testid="tax-legal-country" />
            </Field>
          </div>
          <div>
            <Button
              disabled={!canManage || busy}
              data-testid="tax-profile-save"
              onClick={() => void run(async () => {
                const res = await taxApi.updateOrgProfile({
                  legal_name: str(profile.legal_name) || null,
                  legal_address_line1: str(profile.legal_address_line1) || null,
                  legal_address_line2: str(profile.legal_address_line2) || null,
                  legal_city: str(profile.legal_city) || null,
                  legal_region: str(profile.legal_region) || null,
                  legal_postal_code: str(profile.legal_postal_code) || null,
                  legal_country: str(profile.legal_country) || null,
                  tax_contact_email: str(profile.tax_contact_email) || null,
                  idempotency_key: newTaxKey(),
                });
                if (!res.ok) return { ok: false, message: res.message };
                const next = (res.data?.profile as Record<string, unknown> | undefined) ?? profile;
                setProfile(next);
                return { ok: true, message: "" };
              }, "Legal profile saved.")}
            >
              Save profile
            </Button>
          </div>
        </Card>
      )}

      {tab === "registrations" && (
        <div className="grid gap-4" data-testid="tax-registrations-panel">
          <Card className="grid gap-3 p-4">
            <h2 className="text-base font-semibold">Tax registrations</h2>
            <div className="grid gap-2 sm:grid-cols-3">
              <Field label="Kind">
                <select value={regKind} onChange={(e) => setRegKind(e.target.value)} aria-label="Registration kind">
                  <option value="vat">VAT</option><option value="gst">GST</option><option value="sales_tax">Sales tax</option><option value="oss">OSS</option><option value="ioss">IOSS</option><option value="other">Other</option>
                </select>
              </Field>
              <Field label="Country (ISO 2)">
                <Input value={regCountry} maxLength={2} onChange={(e) => setRegCountry(e.target.value.toUpperCase())} data-testid="tax-reg-country" />
              </Field>
              <Field label="Registration number">
                <Input value={regNumber} onChange={(e) => setRegNumber(e.target.value)} data-testid="tax-reg-number" />
              </Field>
            </div>
            <div>
              <Button disabled={!canManage || busy || !regCountry || !regNumber} data-testid="tax-reg-add" onClick={() => void run(async () => {
                const res = await taxApi.upsertRegistration({ kind: regKind, country: regCountry, registration_number: regNumber, status: "active", idempotency_key: newTaxKey() });
                if (!res.ok) return { ok: false, message: res.message };
                setRegNumber("");
                const fresh = await taxApi.registrations();
                if (fresh.ok) {
                  setRegistrations(asRecordArray(fresh.data?.items));
                  clearReadFailure("registrations");
                } else {
                  setActionError(errorText(fresh.message));
                }
                return { ok: true, message: "" };
              }, "Registration recorded.")}>Add registration</Button>
            </div>
            {readFailure("registrations") ? (
              <p role="alert" data-testid="tax-read-error-registrations" className="text-xs" style={{ color: "var(--m-status-danger-fg)" }}>{readFailure("registrations")}</p>
            ) : registrations.length === 0 ? <EmptyState message="No registrations recorded." /> : (
              <ul className="grid gap-1 text-sm">{registrations.map((r) => (
                <li key={str(r.id)} data-testid={`tax-reg-${str(r.id)}`}>{str(r.kind)} · {str(r.country)} · {str(r.registration_number)} · {str(r.status)}</li>
              ))}</ul>
            )}
          </Card>
          <Card className="grid gap-3 p-4">
            <h2 className="text-base font-semibold">Nexus</h2>
            <div className="grid gap-2 sm:grid-cols-3">
              <Field label="Kind">
                <select value={nexusKind} onChange={(e) => setNexusKind(e.target.value)} aria-label="Nexus kind">
                  <option value="physical">Physical</option><option value="economic_threshold">Economic threshold</option><option value="voluntary">Voluntary</option>
                </select>
              </Field>
              <Field label="Country (ISO 2)"><Input value={nexusCountry} maxLength={2} onChange={(e) => setNexusCountry(e.target.value.toUpperCase())} /></Field>
            </div>
            <div>
              <Button disabled={!canManage || busy || !nexusCountry} data-testid="tax-nexus-add" onClick={() => void run(async () => {
                const res = await taxApi.upsertNexus({ kind: nexusKind, country: nexusCountry, idempotency_key: newTaxKey() });
                if (!res.ok) return { ok: false, message: res.message };
                const fresh = await taxApi.nexus();
                if (fresh.ok) {
                  setNexus(asRecordArray(fresh.data?.items));
                  clearReadFailure("nexus");
                } else {
                  setActionError(errorText(fresh.message));
                }
                return { ok: true, message: "" };
              }, "Nexus recorded.")}>Add nexus</Button>
            </div>
            {readFailure("nexus") ? (
              <p role="alert" data-testid="tax-read-error-nexus" className="text-xs" style={{ color: "var(--m-status-danger-fg)" }}>{readFailure("nexus")}</p>
            ) : nexus.length === 0 ? <EmptyState message="No nexus records." /> : (
              <ul className="grid gap-1 text-sm">{nexus.map((n) => <li key={str(n.id)}>{str(n.kind)} · {str(n.country)}</li>)}</ul>
            )}
          </Card>
        </div>
      )}

      {tab === "codes" && (
        <div className="grid gap-4" data-testid="tax-codes-panel">
          <Card className="grid gap-3 p-4">
            <h2 className="text-base font-semibold">Tax codes</h2>
            <div className="grid gap-2 sm:grid-cols-2">
              <Field label="Code"><Input value={codeValue} onChange={(e) => setCodeValue(e.target.value)} data-testid="tax-code-value" /></Field>
              <Field label="Label"><Input value={codeLabel} onChange={(e) => setCodeLabel(e.target.value)} data-testid="tax-code-label" /></Field>
            </div>
            <div>
              <Button disabled={!canManage || busy || !codeValue || !codeLabel} data-testid="tax-code-add" onClick={() => void run(async () => {
                const res = await taxApi.upsertCode({ code: codeValue, label: codeLabel, category: "services", default_treatment: "standard", default_pricing_behavior: "exclusive", idempotency_key: newTaxKey() });
                if (!res.ok) return { ok: false, message: res.message };
                setCodeValue(""); setCodeLabel("");
                const fresh = await taxApi.codes();
                if (fresh.ok) {
                  const items = asRecordArray(fresh.data?.items);
                  setCodes(items);
                  syncCalcCode(items);
                  clearReadFailure("codes");
                } else {
                  setActionError(errorText(fresh.message));
                }
                return { ok: true, message: "" };
              }, "Tax code saved.")}>Add tax code</Button>
            </div>
            {readFailure("codes") ? (
              <p role="alert" data-testid="tax-read-error-codes" className="text-xs" style={{ color: "var(--m-status-danger-fg)" }}>{readFailure("codes")}</p>
            ) : codes.length === 0 ? <EmptyState message="No tax codes." /> : (
              <ul className="grid gap-1 text-sm">{codes.map((c) => (
                <li key={str(c.id)} data-testid={`tax-code-${str(c.id)}`} className="flex flex-wrap items-center gap-2">
                  <Badge>{str(c.code)}</Badge><span>{str(c.label)}</span><span>{str(c.default_treatment)} · {str(c.default_pricing_behavior)}</span>
                  {c.active === true ? <Button size="sm" variant="ghost" disabled={!canManage || busy} onClick={() => void run(async () => {
                    const res = await taxApi.retireCode(str(c.id), newTaxKey());
                    if (!res.ok) return { ok: false, message: res.message };
                    const fresh = await taxApi.codes();
                    if (fresh.ok) {
                      const items = asRecordArray(fresh.data?.items);
                      setCodes(items);
                      syncCalcCode(items);
                      clearReadFailure("codes");
                    } else {
                      setActionError(errorText(fresh.message));
                    }
                    return { ok: true, message: "" };
                  }, "Tax code retired.")}>Retire</Button> : <Badge>retired</Badge>}
                </li>
              ))}</ul>
            )}
          </Card>
          <Card className="grid gap-2 p-4">
            <h2 className="text-base font-semibold">Starter codes</h2>
            {readFailure("starterCodes") && (
              <p role="alert" data-testid="tax-read-error-starter-codes" className="text-xs" style={{ color: "var(--m-status-danger-fg)" }}>{readFailure("starterCodes")}</p>
            )}
            <ul className="grid gap-1 text-sm">{starterCodes.map((c) => (
              <li key={str(c.code)} className="flex flex-wrap items-center gap-2">
                <span>{str(c.code)} — {str(c.label)}</span>
                <Button size="sm" variant="secondary" disabled={!canManage || busy} data-testid={`tax-starter-code-${str(c.code)}`} onClick={() => void run(async () => {
                  const res = await taxApi.copyStarterCode(str(c.code), newTaxKey());
                  if (!res.ok) return { ok: false, message: res.message };
                  const fresh = await taxApi.codes();
                  if (fresh.ok) {
                    const items = asRecordArray(fresh.data?.items);
                    setCodes(items);
                    syncCalcCode(items);
                    clearReadFailure("codes");
                  } else {
                    setActionError(errorText(fresh.message));
                  }
                  return { ok: true, message: "" };
                }, `Copied ${str(c.code)}.`)}>Copy</Button>
              </li>
            ))}</ul>
          </Card>
        </div>
      )}

      {tab === "releases" && (
        <div className="grid gap-4" data-testid="tax-releases-panel">
          <Card className="grid gap-2 p-4">
            <h2 className="text-base font-semibold">Starter releases</h2>
            {readFailure("starterReleases") && (
              <p role="alert" data-testid="tax-read-error-starter-releases" className="text-xs" style={{ color: "var(--m-status-danger-fg)" }}>{readFailure("starterReleases")}</p>
            )}
            <div className="grid gap-2 sm:grid-cols-2">
              <Field label="Copy label (optional)"><Input value={newLabel} onChange={(e) => setNewLabel(e.target.value)} data-testid="tax-release-label" /></Field>
              <div className="flex items-end gap-2">
                {starterReleases.map((s) => (
                  <Button key={str(s.key)} size="sm" variant="secondary" disabled={!canManage || busy} data-testid={`tax-copy-starter-${str(s.key)}`} onClick={() => void run(async () => {
                    const res = await taxApi.copyStarterRelease(str(s.key), newLabel || null, newTaxKey());
                    if (!res.ok) return { ok: false, message: res.message };
                    const fresh = await taxApi.releases();
                    if (fresh.ok) {
                      setReleases(asRecordArray(fresh.data?.items));
                      clearReadFailure("releases");
                    } else {
                      setActionError(errorText(fresh.message));
                    }
                    setNewLabel("");
                    return { ok: true, message: "" };
                  }, "Starter release copied to draft.")}>Copy {str(s.key)}</Button>
                ))}
              </div>
            </div>
          </Card>
          <Card className="grid gap-2 p-4">
            <h2 className="text-base font-semibold">Releases</h2>
            {readFailure("releases") ? (
              <p role="alert" data-testid="tax-read-error-releases" className="text-xs" style={{ color: "var(--m-status-danger-fg)" }}>{readFailure("releases")}</p>
            ) : releases.length === 0 ? <EmptyState message="No tax releases yet. Copy a starter release to begin." /> : (
              <ul className="grid gap-2 text-sm">{releases.map((r) => {
                const id = str(r.id);
                return (
                  <li key={id} className="flex flex-wrap items-center gap-2" data-testid={`tax-release-${id}`}>
                    <Badge>{str(r.status)}</Badge><span>{str(r.label)}</span>
                    {selectedReleaseId === id && <Badge>selected</Badge>}
                    <Button size="sm" variant="ghost" disabled={busy} onClick={() => void (async () => {
                      const detail = await taxApi.release(id);
                      if (detail.ok && detail.data) {
                        setReleaseDetail(detail.data as unknown as Record<string, unknown>);
                        const rates = asRecordArray(detail.data.rates);
                        const editableRules = asRecordArray(detail.data.rules).map((rule) => ({
                          id: rule.id,
                          jurisdiction: {
                            country: str(rule.country),
                            region: rule.region ?? null,
                            county: rule.county ?? null,
                            city: rule.city ?? null,
                            district: rule.district ?? null,
                          },
                          customer_type: rule.customer_type,
                          requested_treatment: rule.requested_treatment ?? null,
                          treatment: rule.treatment,
                          priority: rule.priority,
                          effective_from: rule.effective_from ?? null,
                          effective_to: rule.effective_to ?? null,
                          requires_cross_border: rule.requires_cross_border === true,
                          code_category: rule.code_category ?? null,
                          legal_mention: rule.legal_mention ?? null,
                          rates: rates
                            .filter((rate) => str(rate.rule_id) === str(rule.id))
                            .map((rate) => ({
                              authority: str(rate.authority),
                              level: rate.level,
                              component_order: rate.component_order,
                              base_kind: rate.base_kind,
                              rate_e8: rate.rate_e8,
                              effective_from: rate.effective_from ?? null,
                              effective_to: rate.effective_to ?? null,
                              rounding_policy: rate.rounding_policy,
                            })),
                        }));
                        setRulesJson(JSON.stringify(editableRules, null, 2));
                      }
                    })()}>Open</Button>
                    {r.status === "draft" && <Button size="sm" variant="secondary" disabled={!canManage || busy} data-testid={`tax-publish-${id}`} onClick={() => void run(async () => {
                      const res = await taxApi.publishRelease(id, newTaxKey());
                      if (!res.ok) return { ok: false, message: res.message };
                      const fresh = await taxApi.releases();
                      if (fresh.ok) {
                        setReleases(asRecordArray(fresh.data?.items));
                        clearReadFailure("releases");
                      } else {
                        setActionError(errorText(fresh.message));
                      }
                      return { ok: true, message: "" };
                    }, "Release published.")}>Publish</Button>}
                    {r.status === "published" && <Button size="sm" variant="secondary" disabled={!canManage || busy} data-testid={`tax-activate-${id}`} onClick={() => void run(async () => {
                      const res = await taxApi.activateRelease(id, newTaxKey());
                      if (!res.ok) return { ok: false, message: res.message };
                      const fresh = await taxApi.releases();
                      if (fresh.ok) {
                        setReleases(asRecordArray(fresh.data?.items));
                        clearReadFailure("releases");
                      } else {
                        setActionError(errorText(fresh.message));
                      }
                      setSelectedReleaseId(id);
                      return { ok: true, message: "" };
                    }, "Release activated.")}>Activate</Button>}
                    {r.status === "published" && selectedReleaseId !== id && <Button size="sm" variant="ghost" disabled={!canManage || busy} data-testid={`tax-retire-${id}`} onClick={() => void run(async () => {
                      const res = await taxApi.retireRelease(id, newTaxKey());
                      if (!res.ok) return { ok: false, message: res.message };
                      const fresh = await taxApi.releases();
                      if (fresh.ok) {
                        setReleases(asRecordArray(fresh.data?.items));
                        clearReadFailure("releases");
                      } else {
                        setActionError(errorText(fresh.message));
                      }
                      return { ok: true, message: "" };
                    }, "Release retired.")}>Retire</Button>}
                  </li>
                );
              })}</ul>
            )}
            {releaseDetail && (
              <div className="mt-2 grid gap-2" data-testid="tax-release-detail">
                <h3 className="text-sm font-semibold">{str((releaseDetail.release as Record<string, unknown> | undefined)?.label)}</h3>
                <p className="text-xs">Hash: {str((releaseDetail.release as Record<string, unknown> | undefined)?.content_hash) || "not published"}</p>
                <p className="text-xs">Rules: {asRecordArray(releaseDetail.rules).length} · Rates: {asRecordArray(releaseDetail.rates).length}</p>
                <Field label="Draft rules JSON">
                  <textarea aria-label="Draft rules JSON" className="min-h-[160px] rounded border p-2 text-xs" value={rulesJson} onChange={(e) => setRulesJson(e.target.value)} data-testid="tax-rules-json" />
                </Field>
                <FieldHint>Draft editing is available only while the release is a draft; published releases are immutable.</FieldHint>
                {str((releaseDetail.release as Record<string, unknown> | undefined)?.status) === "draft" && (
                  <Button size="sm" variant="secondary" disabled={!canManage || busy} data-testid="tax-save-draft" onClick={() => void run(async () => {
                    const release = releaseDetail.release as Record<string, unknown>;
                    let parsed: unknown;
                    try { parsed = JSON.parse(rulesJson); } catch { return { ok: false, message: "Rules must be valid JSON." }; }
                    if (!Array.isArray(parsed)) return { ok: false, message: "Rules JSON must be an array." };
                    const res = await taxApi.updateRelease(str(release.id), {
                      label: str(release.label),
                      source_notes: release.source_notes ?? null,
                      operator_verify_required: release.operator_verify_required !== false,
                      rules: parsed,
                      idempotency_key: newTaxKey(),
                    });
                    if (!res.ok) return { ok: false, message: res.message };
                    const fresh = await taxApi.releases();
                    if (fresh.ok) {
                      setReleases(asRecordArray(fresh.data?.items));
                      clearReadFailure("releases");
                    } else {
                      setActionError(errorText(fresh.message));
                    }
                    return { ok: true, message: "" };
                  }, "Draft release saved.")}>Save draft</Button>
                )}
              </div>
            )}
          </Card>
        </div>
      )}

      {tab === "parties" && (
        <div className="grid gap-4" data-testid="tax-parties-panel">
          <Card className="grid gap-3 p-4">
            <h2 className="text-base font-semibold">Client tax profile</h2>
            <div className="grid gap-2 sm:grid-cols-3">
              <Field label="Client ID">
                <Input
                  value={clientId}
                  onChange={(e) => {
                    const next = e.target.value;
                    setClientId(next);
                    clientIdRef.current = next;
                    setClientProfile(null);
                    setClientLoadedId(null);
                  }}
                  data-testid="tax-client-id"
                />
              </Field>
              <div className="flex items-end"><Button size="sm" variant="secondary" disabled={!clientId} data-testid="tax-client-load" onClick={() => void (async () => {
                const requestedId = clientId;
                const res = await taxApi.clientProfile(requestedId);
                if (clientIdRef.current !== requestedId) return;
                if (res.ok) {
                  setClientProfile(res.data?.profile ?? {});
                  setClientLoadedId(requestedId);
                } else if (res.status === 404) {
                  setClientProfile({});
                  setClientLoadedId(requestedId);
                } else setActionError(res.message);
              })()}>Load</Button></div>
              <div className="flex items-end"><Button size="sm" disabled={!canManage || busy || !clientId || clientLoadedId !== clientId || clientProfile === null} data-testid="tax-client-save" onClick={() => void run(async () => {
                const savedId = clientId;
                const res = await taxApi.saveClientProfile(savedId, {
                  legal_name: str(clientProfile?.legal_name) || null,
                  address_line1: str(clientProfile?.address_line1) || null,
                  address_line2: str(clientProfile?.address_line2) || null,
                  city: str(clientProfile?.city) || null,
                  region: str(clientProfile?.region) || null,
                  postal_code: str(clientProfile?.postal_code) || null,
                  country: str(clientProfile?.country) || null,
                  tax_id_type: str(clientProfile?.tax_id_type) || null,
                  tax_id_value: str(clientProfile?.tax_id_value) || null,
                  default_tax_code_id: str(clientProfile?.default_tax_code_id) || null,
                  notes: str(clientProfile?.notes) || null,
                  idempotency_key: newTaxKey(),
                });
                if (!res.ok) return { ok: false, message: res.message };
                if (clientIdRef.current === savedId) {
                  setClientProfile((res.data?.profile as Record<string, unknown>) ?? null);
                }
                return { ok: true, message: "" };
              }, "Client tax profile saved.")}>Save client profile</Button></div>
            </div>
            {clientProfile && (
              <div className="grid gap-2 sm:grid-cols-2">
                <Field label="Legal name"><Input value={str(clientProfile.legal_name)} onChange={(e) => setClientProfile({ ...clientProfile, legal_name: e.target.value })} /></Field>
                <Field label="Country (ISO 2)"><Input value={str(clientProfile.country)} maxLength={2} onChange={(e) => setClientProfile({ ...clientProfile, country: e.target.value.toUpperCase() })} /></Field>
                <Field label="Tax ID type"><Input value={str(clientProfile.tax_id_type)} placeholder="eu_vat, au_abn, nz_gst…" onChange={(e) => setClientProfile({ ...clientProfile, tax_id_type: e.target.value })} /></Field>
                <Field label="Tax ID value"><Input value={str(clientProfile.tax_id_value)} onChange={(e) => setClientProfile({ ...clientProfile, tax_id_value: e.target.value })} data-testid="tax-client-tax-id" /></Field>
              </div>
            )}
          </Card>
          <Card className="grid gap-3 p-4">
            <h2 className="text-base font-semibold">Vendor tax profile</h2>
            <div className="grid gap-2 sm:grid-cols-3">
              <Field label="Vendor ID">
                <Input
                  value={vendorId}
                  onChange={(e) => {
                    const next = e.target.value;
                    setVendorId(next);
                    vendorIdRef.current = next;
                    setVendorProfile(null);
                    setVendorLoadedId(null);
                  }}
                  data-testid="tax-vendor-id"
                />
              </Field>
              <div className="flex items-end"><Button size="sm" variant="secondary" disabled={!vendorId} data-testid="tax-vendor-load" onClick={() => void (async () => {
                const requestedId = vendorId;
                const res = await taxApi.vendorProfile(requestedId);
                if (vendorIdRef.current !== requestedId) return;
                if (res.ok) {
                  setVendorProfile(res.data?.profile ?? {});
                  setVendorLoadedId(requestedId);
                } else if (res.status === 404) {
                  setVendorProfile({});
                  setVendorLoadedId(requestedId);
                } else setActionError(res.message);
              })()}>Load</Button></div>
              <div className="flex items-end"><Button size="sm" disabled={!canManage || busy || !vendorId || vendorLoadedId !== vendorId || vendorProfile === null} onClick={() => void run(async () => {
                const savedId = vendorId;
                const res = await taxApi.saveVendorProfile(savedId, {
                  legal_name: str(vendorProfile?.legal_name) || null,
                  address_line1: str(vendorProfile?.address_line1) || null,
                  address_line2: str(vendorProfile?.address_line2) || null,
                  city: str(vendorProfile?.city) || null,
                  region: str(vendorProfile?.region) || null,
                  postal_code: str(vendorProfile?.postal_code) || null,
                  country: str(vendorProfile?.country) || null,
                  tax_id_type: str(vendorProfile?.tax_id_type) || null,
                  tax_id_value: str(vendorProfile?.tax_id_value) || null,
                  default_tax_treatment: str(vendorProfile?.default_tax_treatment) || null,
                  notes: str(vendorProfile?.notes) || null,
                  idempotency_key: newTaxKey(),
                });
                if (!res.ok) return { ok: false, message: res.message };
                if (vendorIdRef.current === savedId) {
                  setVendorProfile((res.data?.profile as Record<string, unknown>) ?? null);
                }
                return { ok: true, message: "" };
              }, "Vendor tax profile saved.")}>Save vendor profile</Button></div>
            </div>
            {vendorProfile && (
              <div className="grid gap-2 sm:grid-cols-2">
                <Field label="Legal name"><Input value={str(vendorProfile.legal_name)} onChange={(e) => setVendorProfile({ ...vendorProfile, legal_name: e.target.value })} /></Field>
                <Field label="Country (ISO 2)"><Input value={str(vendorProfile.country)} maxLength={2} onChange={(e) => setVendorProfile({ ...vendorProfile, country: e.target.value.toUpperCase() })} /></Field>
              </div>
            )}
          </Card>
          <Card className="grid gap-3 p-4">
            <h2 className="text-base font-semibold">Exemption certificates</h2>
            <div className="grid gap-2 sm:grid-cols-4">
              <Field label="Client ID"><Input value={exClientId} onChange={(e) => setExClientId(e.target.value)} data-testid="tax-ex-client-id" /></Field>
              <Field label="Jurisdiction (ISO 2)"><Input value={exCountry} maxLength={2} onChange={(e) => setExCountry(e.target.value.toUpperCase())} data-testid="tax-ex-country" /></Field>
              <Field label="Type">
                <select value={exType} onChange={(e) => setExType(e.target.value)} aria-label="Exemption type">
                  <option value="resale">Resale</option><option value="nonprofit">Nonprofit</option><option value="government">Government</option><option value="other">Other</option>
                </select>
              </Field>
              <Field label="Certificate number"><Input value={exNumber} onChange={(e) => setExNumber(e.target.value)} data-testid="tax-ex-number" /></Field>
            </div>
            <div className="flex flex-wrap gap-2">
              <Button size="sm" disabled={!canManage || busy || !exClientId || !exCountry || !exNumber} data-testid="tax-ex-add" onClick={() => void run(async () => {
                const res = await taxApi.createExemption({ client_id: exClientId, jurisdiction_country: exCountry, exemption_type: exType, certificate_number: exNumber, idempotency_key: newTaxKey() });
                if (!res.ok) return { ok: false, message: res.message };
                setExNumber("");
                const fresh = await taxApi.exemptions();
                setExemptions(fresh.ok ? asRecordArray(fresh.data?.items) : exemptions);
                return { ok: true, message: "" };
              }, "Exemption recorded.")}>Record exemption</Button>
              <Button size="sm" variant="secondary" disabled={busy} data-testid="tax-ex-refresh" onClick={() => void (async () => {
                const fresh = await taxApi.exemptions(exClientId || undefined);
                if (fresh.ok) setExemptions(asRecordArray(fresh.data?.items));
                else setActionError(errorText(fresh.message));
              })()}>Refresh list</Button>
            </div>
            <Field label="Void reason"><Input value={voidReason} onChange={(e) => setVoidReason(e.target.value)} /></Field>
            {exemptions.length === 0 ? <EmptyState message="No exemption certificates loaded." /> : (
              <ul className="grid gap-2 text-sm">{exemptions.map((e) => {
                const id = str(e.id);
                return (
                  <li key={id} className="grid gap-1" data-testid={`tax-exemption-${id}`}>
                    <span><Badge>{str(e.status)}</Badge> {str(e.jurisdiction_country)} · {str(e.exemption_type)} · {str(e.certificate_number)}</span>
                    <div className="flex flex-wrap gap-2">
                      {e.status === "recorded" && <Button size="sm" variant="secondary" disabled={!canManage || busy} onClick={() => void run(async () => {
                        const res = await taxApi.verifyExemption(id, { idempotency_key: newTaxKey() });
                        if (!res.ok) return { ok: false, message: res.message };
                        const fresh = await taxApi.exemptions();
                        setExemptions(fresh.ok ? asRecordArray(fresh.data?.items) : exemptions);
                        return { ok: true, message: "" };
                      }, "Exemption verified.")}>Verify</Button>}
                      {e.voided_at == null && e.status !== "revoked" && <Button size="sm" variant="ghost" disabled={!canManage || busy} onClick={() => void run(async () => {
                        const res = await taxApi.voidExemption(id, { reason: voidReason, idempotency_key: newTaxKey() });
                        if (!res.ok) return { ok: false, message: res.message };
                        const fresh = await taxApi.exemptions();
                        setExemptions(fresh.ok ? asRecordArray(fresh.data?.items) : exemptions);
                        return { ok: true, message: "" };
                      }, "Exemption voided.")}>Void</Button>}
                      <label className="text-xs">
                        Upload certificate
                        <input type="file" aria-label={`Upload certificate for ${id}`} onChange={(ev) => {
                          const file = ev.target.files?.[0];
                          if (!file) return;
                          void run(async () => {
                            const res = await taxApi.uploadExemptionAttachment(id, file);
                            return res.ok ? { ok: true, message: "" } : { ok: false, message: res.message };
                          }, "Certificate uploaded.");
                        }} />
                      </label>
                    </div>
                  </li>
                );
              })}</ul>
            )}
          </Card>
        </div>
      )}

      {tab === "preview" && (
        <Card className="grid gap-3 p-4" data-testid="tax-preview-panel">
          <h2 className="text-base font-semibold">Preview calculation</h2>
          <div className="grid gap-2 sm:grid-cols-3">
            <Field label="Client ID (optional)"><Input value={calcClientId} onChange={(e) => setCalcClientId(e.target.value)} data-testid="tax-calc-client" /></Field>
            <Field label="Currency"><Input value={calcCurrency} maxLength={3} data-testid="tax-calc-currency" onChange={(e) => setCalcCurrency(e.target.value.toUpperCase())} /></Field>
            <Field label="Tax point"><Input type="date" value={calcTaxPoint} data-testid="tax-calc-tax-point" onChange={(e) => setCalcTaxPoint(e.target.value)} /></Field>
            <Field label="Tax code">
              <select value={calcCodeId} onChange={(e) => setCalcCodeId(e.target.value)} aria-label="Calculation tax code" data-testid="tax-calc-code">
                {codes.map((c) => <option key={str(c.id)} value={str(c.id)}>{str(c.code)} — {str(c.label)}</option>)}
              </select>
            </Field>
            <Field label="Unit amount (minor)"><Input value={calcAmount} data-testid="tax-calc-amount" onChange={(e) => setCalcAmount(e.target.value)} /></Field>
          </div>
          <div>
            <Button size="sm" disabled={busy || !calcCodeId} data-testid="tax-calc-run" onClick={() => void run(async () => {
              const trimmed = calcAmount.trim();
              if (!/^-?\d+$/.test(trimmed)) {
                return { ok: false, message: "Unit amount must be a whole number of minor units." };
              }
              const amount = Number(trimmed);
              if (!Number.isSafeInteger(amount)) {
                return { ok: false, message: "Unit amount is out of range." };
              }
              const res = await taxApi.calculate({
                client_id: calcClientId || null,
                document_kind: "preview",
                currency: calcCurrency,
                tax_point: calcTaxPoint,
                lines: [{ id: "preview-1", description: "Preview line", quantity_milli: 1000, unit_amount_minor: amount, tax_code_id: calcCodeId, discount_minor: 0 }],
                rounding_policy: "per_line",
              });
              if (!res.ok) return { ok: false, message: res.message };
              setCalcResult(res.data);
              return { ok: true, message: "" };
            }, "Calculation complete.")}>Calculate</Button>
          </div>
          {calcResult && (
            <div className="grid gap-1 text-sm" data-testid="tax-calc-result">
              <p>Status: <Badge>{str(calcResult.status)}</Badge></p>
              <p>Net: {str((calcResult.subtotal_net as Record<string, unknown> | undefined)?.minor)} · Tax: {str((calcResult.tax_total as Record<string, unknown> | undefined)?.minor)} · Gross: {str((calcResult.gross_total as Record<string, unknown> | undefined)?.minor)} {str((calcResult.currency as Record<string, unknown> | undefined)?.minor ?? calcResult.currency)}</p>
              {asRecordArray(calcResult.missing_facts).length > 0 && (
                <ul className="text-xs" style={{ color: "var(--m-status-warning-fg)" }}>{asRecordArray(calcResult.missing_facts).map((f, i) => <li key={i}>{str(f.code)}: {str(f.detail)}</li>)}</ul>
              )}
            </div>
          )}
        </Card>
      )}
    </div>
  );
}
