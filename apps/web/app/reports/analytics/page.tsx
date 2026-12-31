// /reports/analytics — business-analytics report surfaces (issue 419-issue 422):
// utilization trends, forecast-vs-actual MRR variance, profitability and
// churn cohorts. One page, four tabs, each over the matching authenticated
// analytics endpoint in `crates/core-api/src/routes/analytics_reports.rs`.
//
// The page owns only the tab shell and the reference lists (org base currency,
// users, clients, teams, contracts, service types); each panel owns its own
// filters, loading/empty/error states and drill-down.
"use client";

export const dynamic = "force-dynamic";

import { Button, SurfaceHeader } from "@marula-core/ui";
import Link from "next/link";
import { useEffect, useMemo, useState } from "react";
import { SurfaceTabs } from "../../../components/insight/surface-tabs";
import { ChurnCohortsPanel } from "../../../components/reports/analytics/churn-panel";
import { MrrVariancePanel } from "../../../components/reports/analytics/mrr-panel";
import { ProfitabilityPanel } from "../../../components/reports/analytics/profitability-panel";
import { UtilizationPanel } from "../../../components/reports/analytics/utilization-panel";
import { api, useRequireAuth } from "../../../lib/api";
import { getClients, getOrgUsers } from "../../../lib/directory-cache";
import { useTimeCategories } from "../../../lib/use-time-categories";
import type {
  AnalyticsClientOption,
  AnalyticsContractOption,
  AnalyticsServiceTypeOption,
  AnalyticsTeamOption,
  AnalyticsUserOption,
} from "../../../lib/analytics-reports";
import "../../../components/insight/insight-table.css";

type AnalyticsTab = "utilization" | "mrr" | "profitability" | "churn";

const TABS = [
  { id: "utilization", label: "Utilization" },
  { id: "mrr", label: "MRR variance" },
  { id: "profitability", label: "Profitability" },
  { id: "churn", label: "Churn cohorts" },
] as const;

async function loadAllOrgUsers(): Promise<AnalyticsUserOption[]> {
  const limit = 200;
  let offset = 0;
  let total = Number.POSITIVE_INFINITY;
  const users: AnalyticsUserOption[] = [];
  while (offset < total) {
    const result = await getOrgUsers({ limit, offset });
    if (result.data === undefined) {
      throw result.error ?? new Error("The staff directory could not be loaded.");
    }
    const page = result.data;
    for (const user of page.users) {
      if (!user.is_active) continue;
      users.push({
        id: user.id,
        display_name: user.display_name,
        email: user.email,
      });
    }
    offset += page.users.length;
    total = page.total;
    if (page.users.length === 0) break;
  }
  return users;
}

function referenceLoadFailed(
  result: PromiseSettledResult<{ data?: unknown; response?: Response } | null>,
): boolean {
  if (result.status === "rejected") return true;
  const value = result.value;
  if (value === null || value.data !== undefined) return false;
  // A 403 is a permission-based exclusion, not a recoverable load failure.
  return value.response?.status !== 403;
}

export default function AnalyticsReportsPage() {
  const auth = useRequireAuth();
  const { categories } = useTimeCategories();

  const [tab, setTab] = useState<AnalyticsTab>("utilization");
  const [baseCurrency, setBaseCurrency] = useState<string | null>(null);
  const [users, setUsers] = useState<AnalyticsUserOption[]>([]);
  const [usersError, setUsersError] = useState<string | null>(null);
  const [referenceErrors, setReferenceErrors] = useState({
    clients: false,
    teams: false,
    contracts: false,
  });
  const [referenceReload, setReferenceReload] = useState(0);
  const [clients, setClients] = useState<AnalyticsClientOption[]>([]);
  const [teams, setTeams] = useState<AnalyticsTeamOption[]>([]);
  const [contracts, setContracts] = useState<AnalyticsContractOption[]>([]);

  const isOwnerOrAdmin =
    auth.status === "authed" &&
    (auth.me?.roles ?? []).some((role) => role === "owner" || role === "admin");
  const permissions = auth.status === "authed" ? (auth.me?.permissions ?? []) : [];
  // These lists are permission-gated on the API; skip requests the caller
  // cannot make so they are not offered a retry for an inaccessible list.
  const canListClients = permissions.includes("clients:view");
  const canListTeams = permissions.includes("scheduling:view");
  const canListContracts =
    permissions.includes("commercial:view") && permissions.includes("financial:read");

  const serviceTypes = useMemo<AnalyticsServiceTypeOption[]>(
    () =>
      (categories ?? []).map((category) => ({
        slug: category.slug,
        label: category.label,
      })),
    [categories],
  );

  useEffect(() => {
    if (auth.status !== "authed") return;
    let cancelled = false;
    setUsersError(null);
    setReferenceErrors({ clients: false, teams: false, contracts: false });
    // `/api/v1/org/users` needs manage_users or manage_boards, which only
    // owners/admins have; read-only members skip the directory request.
    if (!isOwnerOrAdmin) setUsers([]);
    void (async () => {
      const [orgRes, usersRes, clientsRes, teamsRes, contractsRes] = await Promise.allSettled([
        api.api.GET("/api/v1/org"),
        isOwnerOrAdmin ? loadAllOrgUsers() : Promise.resolve<AnalyticsUserOption[]>([]),
        canListClients ? getClients() : Promise.resolve(null),
        canListTeams ? api.api.GET("/api/v1/scheduling-groups") : Promise.resolve(null),
        canListContracts ? api.api.GET("/api/v1/contracts") : Promise.resolve(null),
      ]);
      if (cancelled) return;
      if (orgRes.status === "fulfilled" && orgRes.value.data !== undefined) {
        setBaseCurrency(orgRes.value.data.base_currency ?? null);
      }
      if (!isOwnerOrAdmin) {
        setUsers([]);
        setUsersError(null);
      } else if (usersRes.status === "fulfilled") {
        setUsers(usersRes.value);
      } else {
        setUsers([]);
        setUsersError("The staff directory could not be loaded.");
      }
      if (
        canListClients &&
        clientsRes.status === "fulfilled" &&
        clientsRes.value?.data !== undefined
      ) {
        setClients(
          clientsRes.value.data.map((client) => ({
            id: client.id,
            name: client.name,
          })),
        );
      } else {
        setClients([]);
      }
      if (
        canListTeams &&
        teamsRes.status === "fulfilled" &&
        teamsRes.value?.data !== undefined
      ) {
        setTeams(
          teamsRes.value.data.map((team) => ({
            id: team.id,
            name: team.name,
          })),
        );
      } else {
        setTeams([]);
      }
      if (
        canListContracts &&
        contractsRes.status === "fulfilled" &&
        contractsRes.value?.data !== undefined
      ) {
        setContracts(
          contractsRes.value.data.map((contract) => ({
            id: contract.id,
            name: contract.name,
            number: contract.number,
            client_id: contract.client_id,
          })),
        );
      } else {
        setContracts([]);
      }
      setReferenceErrors({
        clients: canListClients && referenceLoadFailed(clientsRes),
        teams: canListTeams && referenceLoadFailed(teamsRes),
        contracts: canListContracts && referenceLoadFailed(contractsRes),
      });
    })();
    return () => {
      cancelled = true;
    };
  }, [
    auth.status,
    referenceReload,
    isOwnerOrAdmin,
    canListClients,
    canListTeams,
    canListContracts,
  ]);

  if (auth.status !== "authed") return null;

  const failedReferenceLists = [
    referenceErrors.clients ? "clients" : null,
    referenceErrors.teams ? "teams" : null,
    referenceErrors.contracts ? "contracts" : null,
  ].filter((label): label is string => label !== null);

  return (
    <main className="mx-auto grid w-full max-w-6xl gap-4 p-6">
      <SurfaceHeader
        className="m-rise"
        eyebrow={
          <Link href="/reports" className="underline underline-offset-2">
            Reports
          </Link>
        }
        title="Analytics reports"
        meta={
          <span
            className="inline-flex h-6 items-center rounded-full px-2.5 text-[12px] font-semibold"
            style={{ background: "var(--m-surface-2)", color: "var(--m-text-secondary)" }}
          >
            {baseCurrency !== null ? `Base currency ${baseCurrency}` : "Business analytics"}
          </span>
        }
        actions={
          <div className="flex flex-wrap items-center gap-2">
            <Button asChild variant="secondary" size="sm">
              <Link href="/reports">All reports</Link>
            </Button>
            <Button asChild variant="ghost" size="sm">
              <Link href="/dashboards">Dashboards</Link>
            </Button>
          </div>
        }
      />

      {isOwnerOrAdmin && usersError !== null ? (
        <div
          role="alert"
          className="flex flex-wrap items-center gap-2 rounded-[var(--m-radius-control)] px-3 py-2 text-[13px] font-medium"
          style={{
            background: "var(--m-status-danger-bg)",
            color: "var(--m-status-danger-fg)",
          }}
        >
          <span className="flex-1">{usersError}</span>
          <Button
            variant="secondary"
            size="sm"
            onClick={() => setReferenceReload((value) => value + 1)}
          >
            Retry directory
          </Button>
        </div>
      ) : null}

      {failedReferenceLists.length > 0 ? (
        <div
          role="alert"
          className="flex flex-wrap items-center gap-2 rounded-[var(--m-radius-control)] px-3 py-2 text-[13px] font-medium"
          style={{
            background: "var(--m-status-danger-bg)",
            color: "var(--m-status-danger-fg)",
          }}
        >
          <span className="flex-1">
            Some report filter lists could not be loaded ({failedReferenceLists.join(", ")}).
          </span>
          <Button
            variant="secondary"
            size="sm"
            onClick={() => setReferenceReload((value) => value + 1)}
          >
            Retry reference data
          </Button>
        </div>
      ) : null}

      <div className="flex flex-wrap items-center gap-3">
        <SurfaceTabs
          tabs={TABS}
          activeId={tab}
          onChange={(id) => setTab(id as AnalyticsTab)}
          label="Analytics report sections"
        />
      </div>

      {tab === "utilization" ? (
        <UtilizationPanel
          users={users}
          clients={clients}
          teams={teams}
          serviceTypes={serviceTypes}
          canFilterUsers={isOwnerOrAdmin}
        />
      ) : null}
      {tab === "mrr" ? <MrrVariancePanel clients={clients} baseCurrency={baseCurrency} /> : null}
      {tab === "profitability" ? (
        <ProfitabilityPanel
          clients={clients}
          contracts={contracts}
          serviceTypes={serviceTypes}
          baseCurrency={baseCurrency}
        />
      ) : null}
      {tab === "churn" ? <ChurnCohortsPanel baseCurrency={baseCurrency} /> : null}
    </main>
  );
}
