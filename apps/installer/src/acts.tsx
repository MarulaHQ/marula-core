/**
 * The lifecycle review screens: Configure's diff, Repair's plan and doctor,
 * Update's local apply, and Remove's ledger and receipt.
 *
 * Purpose: implement docs/install-lifecycle.md (issue 283) without adding an engine
 * rule. Every plan, diff, check and receipt arrives from the engine; the
 * screens select a completion, draw it, and submit the reviewed request.
 *
 * Non-purpose: no local URL assembly, no secret rendering. Secret rows read
 * `set` or `changed`, and the engine masks before the payload reaches this file.
 */

import { useEffect, useMemo, useState } from "react";
import {
  Banner,
  Button,
  Callout,
  Card,
  CardBody,
  CardHeader,
  CardTitle,
  Field,
  Icon,
  Input,
  Pill,
  Select,
  Switch,
} from "@marula-core/ui/kit";

import { errorMessage, transport } from "./api";
import {
  changedParamNames,
  configureSets,
  confirmName,
  effectLabel,
  orderedChanges,
  removalConfirmOk,
  removalReceipt,
  updatePathsReady,
} from "./lib/act";
import { effectiveValue, groupLabel, humanLabel } from "./lib/model";
import { DocsLink } from "./ui";
import type {
  ActStep,
  Check,
  Doctor,
  Param,
  ReconfigureView,
  RepairView,
  State,
  UninstallView,
  UpdateActView,
} from "./types";

export const DOCS = {
  lifecycle: "https://getmarula.com/docs/psa/v0.3/explanation/install-lifecycle",
  update: "https://getmarula.com/docs/psa/v0.3/how-to/update",
  repair: "https://getmarula.com/docs/psa/v0.3/how-to/repair",
  reconfigure: "https://getmarula.com/docs/psa/v0.3/how-to/reconfigure",
  uninstall: "https://getmarula.com/docs/psa/v0.3/how-to/uninstall",
};

/* ------------------------------------------------------------ shared parts */

export function ErrorBanner({ message }: { message: string | null }) {
  if (!message) return null;
  return (
    <Banner icon={<Icon name="alert" size={16} />}>
      <span className="block whitespace-pre-line font-mono text-[12px]">{message}</span>
    </Banner>
  );
}

export function ActSteps({ title, steps }: { title: string; steps: ActStep[] }) {
  return (
    <Card>
      <CardHeader>
        <CardTitle className="text-[14px]">{title}</CardTitle>
        <span className="ml-auto font-mono text-[11px] tabular-nums text-muted-foreground">
          {steps.length}
        </span>
      </CardHeader>
      <CardBody className="gap-0">
        {steps.length === 0 ? (
          <p className="m-0 text-[13px] text-muted-foreground">Nothing to do.</p>
        ) : (
          steps.map((step) => (
            <div
              key={`${step.number}-${step.step}`}
              className="grid grid-cols-[24px_minmax(0,1fr)] gap-3 border-b border-border py-2.5 last:border-b-0"
            >
              <span className="pt-0.5 font-mono text-[11px] tabular-nums text-muted-foreground">
                {String(step.number).padStart(2, "0")}
              </span>
              <div className="min-w-0">
                <code className="break-words font-mono text-[11.5px] leading-[1.55]">{step.step}</code>
                <p className="m-0 mt-1 text-[12.5px] leading-[1.5] text-muted-foreground">{step.reason}</p>
                <p className="m-0 mt-1 font-mono text-[10px] text-muted-foreground/80">{step.source}</p>
              </div>
            </div>
          ))
        )}
      </CardBody>
    </Card>
  );
}

export function CheckResults({ checks, title = "Doctor" }: { checks: Check[]; title?: string }) {
  if (checks.length === 0) return null;
  const ok = checks.every((check) => check.ok);
  return (
    <Card>
      <CardHeader>
        <CardTitle className="text-[14px]">{title}</CardTitle>
        <Pill tone={ok ? "success" : "attention"} className="ml-auto" dot>
          {ok ? "healthy" : "not healthy"}
        </Pill>
      </CardHeader>
      <CardBody className="gap-1.5">
        {checks.map((check) => (
          <div
            key={check.name}
            className="grid grid-cols-[16px_150px_minmax(0,1fr)] items-baseline gap-2 text-[12px]"
          >
            <Icon
              name={check.ok ? "check" : "alert"}
              size={13}
              className={check.ok ? "text-[var(--mc-green)]" : "text-mc-attn-fg"}
            />
            <span className="truncate font-mono text-[11px]">{check.name}</span>
            <span className="text-muted-foreground">{check.detail}</span>
          </div>
        ))}
      </CardBody>
    </Card>
  );
}

function ReviewSummary({ rows }: { rows: { label: string; value: string }[] }) {
  return (
    <Card>
      <CardBody className="grid grid-cols-2 gap-x-6 gap-y-2 sm:grid-cols-4">
        {rows.map((row) => (
          <div key={row.label} className="flex min-w-0 flex-col">
            <span className="text-[10px] uppercase tracking-[0.1em] text-muted-foreground">
              {row.label}
            </span>
            <span className="truncate text-[13px] font-medium" title={row.value}>
              {row.value}
            </span>
          </div>
        ))}
      </CardBody>
    </Card>
  );
}

function WorkingPanel({ title, steps }: { title: string; steps: ActStep[] }) {
  return (
    <Card aria-live="polite">
      <CardHeader>
        <CardTitle className="text-[14px]">{title}</CardTitle>
        <Icon name="refresh" size={14} className="ml-auto text-muted-foreground" />
      </CardHeader>
      <CardBody className="gap-2">
        <p className="m-0 text-[12.5px] leading-[1.55] text-muted-foreground">
          Running the reviewed steps. This returns when the stack's healthchecks pass, not when the
          command exits.
        </p>
        <ol className="m-0 flex list-none flex-col gap-1 p-0">
          {steps.map((step) => (
            <li key={`${step.number}-${step.step}`} className="font-mono text-[11px] text-muted-foreground">
              {String(step.number).padStart(2, "0")}  {step.step}
            </li>
          ))}
        </ol>
      </CardBody>
    </Card>
  );
}

function AppliedList({ applied }: { applied: string[] }) {
  if (applied.length === 0) return null;
  return (
    <Card>
      <CardHeader>
        <CardTitle className="text-[14px]">Steps that ran</CardTitle>
      </CardHeader>
      <CardBody className="gap-1">
        {applied.map((line) => (
          <p key={line} className="m-0 flex items-start gap-2 font-mono text-[11px]">
            <Icon name="check" size={13} className="mt-0.5 shrink-0 text-[var(--mc-green)]" />
            <span className="break-words">{line}</span>
          </p>
        ))}
      </CardBody>
    </Card>
  );
}

function NotesCard({ title, items }: { title: string; items: string[] }) {
  if (items.length === 0) return null;
  return (
    <Card>
      <CardHeader>
        <CardTitle className="text-[14px]">{title}</CardTitle>
      </CardHeader>
      <CardBody className="gap-1.5">
        {items.map((item) => (
          <p key={item} className="m-0 flex items-start gap-2 text-[12.5px] leading-[1.55]">
            <Icon name="chev" size={13} className="mt-0.5 shrink-0 text-muted-foreground" />
            <span>{item}</span>
          </p>
        ))}
      </CardBody>
    </Card>
  );
}

/* ---------------------------------------------------------------- repair */

export function RepairScreen({
  state,
  disabled,
  onBusy,
  onReload,
  onSection,
}: {
  state: State;
  disabled: boolean;
  onBusy: (busy: boolean) => void;
  onReload: () => Promise<void>;
  onSection: (section: "configure") => void;
}) {
  const profile = state.installation.profile ?? state.defaults.profile ?? "";
  const [plan, setPlan] = useState<RepairView | null>(null);
  const [doctor, setDoctor] = useState<Doctor | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [working, setWorking] = useState(false);
  const [result, setResult] = useState<RepairView | null>(null);
  const [restoreFrom, setRestoreFrom] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    void (async () => {
      try {
        const next = await transport.repairPlan({});
        if (!cancelled) {
          setPlan(next);
          setError(null);
        }
      } catch (failure) {
        if (!cancelled) setError(errorMessage(failure));
      } finally {
        if (!cancelled) setLoading(false);
      }
      try {
        const verdict = await transport.doctor(profile);
        if (!cancelled) setDoctor(verdict);
      } catch (failure) {
        if (!cancelled) setDoctor({ ok: false, checks: [], services: [], error: errorMessage(failure) });
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [state, profile]);

  async function chooseRestore(path: string) {
    if (!path || working || disabled) return;
    setError(null);
    try {
      // The restore is its own reviewed plan: the engine requires the plan the
      // operator saw to match the request the apply carries.
      const next = await transport.repairPlan({ restore_from: path });
      setPlan(next);
      setRestoreFrom(path);
    } catch (failure) {
      setError(errorMessage(failure));
    }
  }

  async function runRepair(restore?: string) {
    if (working || disabled) return;
    if (plan?.error) return;
    setWorking(true);
    setError(null);
    onBusy(true);
    try {
      const view = await transport.repairApply(restore ? { restore_from: restore } : {});
      setResult(view);
      setRestoreFrom(null);
      if (!view.error) {
        setDoctor({
          ok: view.doctor.length > 0 && view.doctor.every((check) => check.ok),
          checks: view.doctor,
          services: doctor?.services ?? [],
          error: null,
        });
        await onReload();
      }
    } catch (failure) {
      setError(errorMessage(failure));
    } finally {
      setWorking(false);
      onBusy(false);
    }
  }

  const refusal = plan?.error ?? null;
  const missingEnv = refusal?.message.includes("marula.env") ?? false;
  const blocked = !plan || refusal !== null;

  return (
    <div className="flex max-w-[960px] flex-col gap-4">
      <ErrorBanner message={error} />
      {loading && !plan ? <Callout>Reading this install and running the doctor…</Callout> : null}

      {plan ? <ReviewSummary rows={summaryRows(state, plan)} /> : null}

      {doctor ? (
        doctor.error ? (
          <Banner icon={<Icon name="alert" size={16} />}>
            <span className="block font-mono text-[12px]">{doctor.error}</span>
          </Banner>
        ) : (
          <CheckResults checks={doctor.checks} />
        )
      ) : null}

      {refusal ? (
        <Card className="border-mc-attn">
          <CardHeader>
            <CardTitle className="text-[14px]">
              {missingEnv ? "marula.env is missing" : "Repair cannot run"}
            </CardTitle>
            <Icon name="alert" size={14} className="ml-auto text-mc-attn-fg" />
          </CardHeader>
          <CardBody className="gap-3">
            <p className="m-0 whitespace-pre-line text-[12.5px] leading-[1.55]">{refusal.message}</p>
            <DocsLink href={DOCS.repair}>What repair can and cannot rebuild</DocsLink>
            {plan && plan.backups.length > 0 ? (
              restoreFrom ? (
                <div className="flex flex-wrap items-center gap-2 rounded-ctl border border-border px-3 py-2.5">
                  <span className="min-w-0 flex-1 break-all font-mono text-[11px]">
                    Restore the recorded files from {restoreFrom}? The current files are backed up
                    first.
                  </span>
                  <Button size="sm" variant="outline" onClick={() => setRestoreFrom(null)} disabled={working}>
                    Cancel
                  </Button>
                  <Button size="sm" variant="primary" onClick={() => void runRepair(restoreFrom)} disabled={working || disabled}>
                    Restore files
                  </Button>
                </div>
              ) : (
                <Button
                  size="sm"
                  variant="outline"
                  onClick={() => void chooseRestore(plan.backups[0] ?? "")}
                  disabled={working || disabled}
                >
                  Restore from backup
                </Button>
              )
            ) : null}
          </CardBody>
        </Card>
      ) : null}

      {plan && plan.drift.length > 0 ? (
        <Card className="border-mc-attn">
          <CardHeader>
            <CardTitle className="text-[14px]">Drifted from the record</CardTitle>
            <Pill tone="attention" className="ml-auto text-[10.5px]">
              left alone
            </Pill>
          </CardHeader>
          <CardBody className="gap-3">
            <p className="m-0 text-[12.5px] leading-[1.55]">
              These files changed after install and repair will not overwrite them silently:
            </p>
            <ul className="m-0 flex list-none flex-col gap-1 p-0 font-mono text-[11.5px]">
              {plan.drift.map((name) => (
                <li key={name}>{name}</li>
              ))}
            </ul>
            <div className="flex flex-wrap items-center gap-2">
              <Button size="sm" variant="outline" onClick={() => onSection("configure")}>
                Configure a value
              </Button>
              {plan.backups.length > 0 ? (
                restoreFrom ? (
                  <span className="flex flex-wrap items-center gap-2">
                    <code className="break-all font-mono text-[11px]">{restoreFrom}</code>
                    <Button size="sm" variant="outline" onClick={() => setRestoreFrom(null)} disabled={working}>
                      Cancel
                    </Button>
                    <Button size="sm" variant="primary" onClick={() => void runRepair(restoreFrom)} disabled={working || disabled}>
                      Restore files
                    </Button>
                  </span>
                ) : (
                  <Button
                    size="sm"
                    variant="outline"
                    onClick={() => void chooseRestore(plan.backups[0] ?? "")}
                    disabled={working || disabled}
                  >
                    Restore from backup
                  </Button>
                )
              ) : null}
            </div>
          </CardBody>
        </Card>
      ) : null}

      {plan && !refusal ? (
        <>
          {plan.plan.length === 0 ? (
            <Callout icon={<Icon name="check" size={16} className="mt-0.5 shrink-0 text-[var(--mc-green)]" />}>
              Nothing to repair: the recorded files are present and the services are running.
            </Callout>
          ) : (
            <ActSteps title="What repair will do" steps={plan.plan} />
          )}
          <NotesCard title="Notes" items={plan.notes} />
          <Card>
            <CardHeader>
              <CardTitle className="text-[14px]">What it will not do</CardTitle>
            </CardHeader>
            <CardBody className="gap-1.5 text-[12.5px] leading-[1.55] text-muted-foreground">
              <span>It does not change a value, rotate a secret, change the version, or delete data.</span>
              <span>It does not overwrite a file that drifted from the record without your confirmation.</span>
            </CardBody>
          </Card>
        </>
      ) : null}

      {working ? <WorkingPanel title="Repairing" steps={plan?.plan ?? []} /> : null}

      <RepairOutcome result={result} />

      {plan && !refusal && !working ? (
        <div className="flex items-center justify-end gap-2.5 border-t border-border pt-4">
          <span className="mr-auto text-[12px] text-muted-foreground">
            A plan writes nothing until you press Repair.
          </span>
          <Button variant="primary" onClick={() => void runRepair()} disabled={working || disabled || blocked}>
            Repair
          </Button>
        </div>
      ) : null}
    </div>
  );
}

/** The repair result card, presentational so its success and failure states are testable. */
export function RepairOutcome({ result }: { result: RepairView | null }) {
  if (!result) return null;
  return (
    <>
      {result.error ? (
        <ErrorBanner message={result.error.message} />
      ) : (
        <Callout icon={<Icon name="check" size={16} className="mt-0.5 shrink-0 text-[var(--mc-green)]" />}>
          {result.applied.length === 0
            ? "Nothing to repair. The record and the stack are healthy."
            : `Repaired. ${result.applied.length} step${result.applied.length === 1 ? "" : "s"} ran and the doctor answered.`}
        </Callout>
      )}
      <AppliedList applied={result.applied} />
      <CheckResults checks={result.doctor} />
    </>
  );
}

function summaryRows(state: State, view: RepairView): { label: string; value: string }[] {
  return [
    { label: "install", value: view.installed?.dir ?? state.dir },
    { label: "version", value: view.installed?.version ?? state.installation.version ?? "unknown" },
    { label: "shape", value: view.installed?.profile ?? state.installation.profile ?? "unknown" },
    {
      label: "services",
      value: state.status.services.length > 0 ? state.status.services.join(", ") : "none running",
    },
  ];
}

/* --------------------------------------------------------- configure */

export function ConfigureScreen({
  state,
  disabled,
  onBusy,
  onReload,
}: {
  state: State;
  disabled: boolean;
  onBusy: (busy: boolean) => void;
  onReload: () => Promise<void>;
}) {
  const recordedProfile = state.installation.profile ?? state.defaults.profile ?? "";
  const [profile, setProfile] = useState(recordedProfile);
  const [overrides, setOverrides] = useState<Record<string, string>>({});
  const [onlyChanged, setOnlyChanged] = useState(true);
  const [query, setQuery] = useState("");
  const [plan, setPlan] = useState<ReconfigureView | null>(null);
  const [result, setResult] = useState<ReconfigureView | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [working, setWorking] = useState(false);

  useEffect(() => {
    setProfile(state.installation.profile ?? state.defaults.profile ?? "");
    setOverrides({});
    setPlan(null);
  }, [state]);

  const changed = useMemo(
    () => new Set(changedParamNames(state, profile, overrides)),
    [state, profile, overrides],
  );
  const sets = useMemo(() => configureSets(state, profile, overrides), [state, profile, overrides]);

  const groups = useMemo(() => {
    const needle = query.trim().toLowerCase();
    const filtered = state.params.filter((param) => {
      if (onlyChanged && !changed.has(param.name)) return false;
      if (!needle) return true;
      return (
        param.name.toLowerCase().includes(needle) ||
        param.description.toLowerCase().includes(needle) ||
        param.consequence.toLowerCase().includes(needle) ||
        humanLabel(param.name).toLowerCase().includes(needle)
      );
    });
    const byGroup = new Map<string, Param[]>();
    for (const param of filtered) {
      const list = byGroup.get(param.group) ?? [];
      list.push(param);
      byGroup.set(param.group, list);
    }
    return [...byGroup.entries()];
  }, [state.params, query, onlyChanged, changed]);

  function setParam(name: string, value: string, secret: boolean) {
    setPlan(null);
    setOverrides((current) => {
      const before = effectiveValue(name, state, profile, {}).value ?? "";
      const next = { ...current };
      if (value === "" || (!secret && value === before)) {
        delete next[name];
      } else {
        next[name] = value;
      }
      return next;
    });
  }

  const shapeChanged = profile !== recordedProfile;
  const hasWork = sets.length > 0 || shapeChanged;

  async function review() {
    if (!hasWork || loading || disabled) return;
    setLoading(true);
    setError(null);
    setResult(null);
    try {
      const next = await transport.reconfigurePlan({
        sets,
        profile: shapeChanged ? profile : undefined,
      });
      setPlan(next);
    } catch (failure) {
      setError(errorMessage(failure));
    } finally {
      setLoading(false);
    }
  }

  async function apply() {
    if (working || disabled || !plan || plan.error) return;
    setWorking(true);
    setError(null);
    onBusy(true);
    try {
      const view = await transport.reconfigureApply({
        sets,
        profile: shapeChanged ? profile : undefined,
      });
      setResult(view);
      if (!view.error) {
        await onReload();
      }
    } catch (failure) {
      setError(errorMessage(failure));
    } finally {
      setWorking(false);
      onBusy(false);
    }
  }

  return (
    <div className="flex max-w-[960px] flex-col gap-4">
      <ErrorBanner message={error} />

      <Card>
        <CardHeader>
          <CardTitle className="text-[14px]">Settings</CardTitle>
          <Pill tone={changed.size > 0 ? "gold" : "neutral"} className="ml-auto text-[10.5px]">
            {changed.size} changed
          </Pill>
        </CardHeader>
        <CardBody className="gap-4">
          <div className="flex flex-wrap items-end gap-3">
            <label className="flex h-ctl min-w-0 flex-[1_1_260px] items-center gap-2 rounded-ctl border border-border bg-card px-3 text-muted-foreground">
              <Icon name="search" size={15} />
              <span className="sr-only">Search settings</span>
              <input
                type="search"
                value={query}
                onChange={(event) => setQuery(event.target.value)}
                placeholder="Name, group, or a word from what it changes"
                className="min-w-0 flex-1 border-0 bg-transparent py-1 text-[13px] text-foreground outline-none placeholder:text-muted-foreground"
              />
            </label>
            <label className="flex items-center gap-2 text-[12.5px]">
              <Switch checked={onlyChanged} onCheckedChange={setOnlyChanged} />
              Changed only
            </label>
          </div>
          <Field label="Shape" hint={shapeChanged ? "A shape change restarts or recreates services. Data does not move between shapes." : "The shape this install records."}>
            <Select
              value={profile}
              disabled={working || loading || disabled}
              onChange={(event) => {
                setProfile(event.target.value);
                setPlan(null);
              }}
              aria-label="Shape"
            >
              {state.profiles.map((candidate) => (
                <option key={candidate.name} value={candidate.name}>
                  {candidate.title} ({candidate.name})
                </option>
              ))}
            </Select>
          </Field>
        </CardBody>
      </Card>

      {groups.length === 0 ? (
        <Callout>
          {onlyChanged && changed.size === 0
            ? "No changes yet. Edit a value below, or switch Changed only off to see every setting."
            : "No setting matches that search."}
        </Callout>
      ) : null}

      {groups.map(([group, params]) => (
        <Card key={group}>
          <CardHeader>
            <CardTitle className="text-[13px]">{groupLabel(group)}</CardTitle>
            <span className="ml-auto font-mono text-[11px] text-muted-foreground">{params.length}</span>
          </CardHeader>
          <CardBody className="gap-0 p-0">
            {params.map((param) => (
              <ConfigureRow
                key={param.name}
                param={param}
                state={state}
                profile={profile}
                overrides={overrides}
                changed={changed.has(param.name)}
                disabled={working || loading || disabled}
                onSet={setParam}
              />
            ))}
          </CardBody>
        </Card>
      ))}

      <div className="flex flex-wrap items-center justify-end gap-2.5 border-t border-border pt-4">
        <span className="mr-auto text-[12px] text-muted-foreground">
          Review builds the diff from the engine before anything is written.
        </span>
        <Button variant="primary" onClick={() => void review()} disabled={!hasWork || loading || working || disabled}>
          {loading ? "Building the diff…" : "Review changes"}
        </Button>
      </div>

      {plan ? (
        plan.error ? (
          <ErrorBanner message={plan.error.message} />
        ) : (
          <>
            <ReconfigureReview view={plan} state={state} recordedProfile={recordedProfile} />
            <div className="flex flex-wrap items-center justify-end gap-2.5 border-t border-border pt-4">
              <span className="mr-auto text-[12px] text-muted-foreground">
                The diff is the plan; applying writes it and runs the doctor.
              </span>
              <Button variant="primary" onClick={() => void apply()} disabled={working || loading || disabled || plan.error !== null}>
                Apply changes
              </Button>
            </div>
          </>
        )
      ) : null}

      {working ? <WorkingPanel title="Reconfiguring" steps={plan?.plan ?? []} /> : null}

      {result ? (
        <>
          {result.error ? (
            <ErrorBanner message={result.error.message} />
          ) : (
            <Callout icon={<Icon name="check" size={16} className="mt-0.5 shrink-0 text-[var(--mc-green)]" />}>
              {result.applied.length === 0
                ? "Nothing to change."
                : `Reconfigured. ${result.applied.length} step${result.applied.length === 1 ? "" : "s"} ran and the doctor answered.`}
            </Callout>
          )}
          <AppliedList applied={result.applied} />
          <CheckResults checks={result.doctor} />
        </>
      ) : null}
    </div>
  );
}

/** The reconfigure review body: summary, diff, services and plan. */
export function ReconfigureReview({
  view,
  state,
  recordedProfile,
}: {
  view: ReconfigureView;
  state: State;
  recordedProfile: string;
}) {
  const rows = orderedChanges(view);
  return (
    <>
      <ReviewSummary
        rows={[
          { label: "install", value: view.installed?.dir ?? state.dir },
          { label: "version", value: view.installed?.version ?? state.installation.version ?? "unknown" },
          {
            label: "shape",
            value: view.profile ? `${view.profile.from} → ${view.profile.to}` : recordedProfile,
          },
          { label: "changed values", value: `${rows.length}` },
        ]}
      />
      {view.profile && view.profile.from !== view.profile.to ? (
        <Card>
          <CardHeader>
            <CardTitle className="text-[14px]">
              Shape changes: {view.profile.from} → {view.profile.to}
            </CardTitle>
          </CardHeader>
          <CardBody className="gap-1.5 text-[12.5px] leading-[1.55]">
            <span>Stops: {view.services.removed.length > 0 ? view.services.removed.join(", ") : "none"}</span>
            <span>Starts: {view.services.added.length > 0 ? view.services.added.join(", ") : "none"}</span>
            <span className="text-muted-foreground">Data does not move between shapes.</span>
          </CardBody>
        </Card>
      ) : null}
      {rows.length > 0 ? (
        <Card>
          <CardHeader>
            <CardTitle className="text-[14px]">Review changes</CardTitle>
            <span className="ml-auto font-mono text-[11px] text-muted-foreground">{rows.length}</span>
          </CardHeader>
          <CardBody className="gap-0 p-0">
            {rows.map(({ kind, row }) => (
              <div
                key={`${kind}-${row.name}`}
                className="grid grid-cols-[minmax(0,1fr)_auto] gap-3 border-b border-border px-3.5 py-3 last:border-b-0"
              >
                <div className="min-w-0">
                  <div className="flex flex-wrap items-center gap-2">
                    <span className="text-[13px] font-medium">{humanLabel(row.name)}</span>
                    <Pill tone="gold" className="text-[10px] uppercase">
                      {kind}
                    </Pill>
                    <Pill tone="neutral" className="text-[10px]">
                      {effectLabel(row.effect)}
                    </Pill>
                  </div>
                  <code className="mt-0.5 block truncate font-mono text-[10.5px] text-muted-foreground">
                    {row.name}
                  </code>
                  <p className="m-0 mt-1 text-[12px] leading-[1.5] text-muted-foreground">
                    {row.consequence}
                  </p>
                </div>
                <div className="flex items-baseline gap-2 font-mono text-[11.5px]">
                  <span className="max-w-[180px] truncate text-muted-foreground" title={row.secret ? "hidden" : row.before ?? ""}>
                    {row.secret ? (row.before ? "set" : "unset") : row.before ?? "unset"}
                  </span>
                  <Icon name="chev" size={12} className="text-muted-foreground" />
                  <span className="max-w-[180px] truncate font-semibold" title={row.secret ? "hidden" : row.after ?? ""}>
                    {row.secret ? (row.after ? (row.before ? "changed" : "set") : "unset") : row.after ?? "unset"}
                  </span>
                </div>
              </div>
            ))}
          </CardBody>
        </Card>
      ) : (
        <Callout>This change moves the shape and no value.</Callout>
      )}
      {view.services.restart.length > 0 || view.services.recreate.length > 0 ? (
        <Card>
          <CardHeader>
            <CardTitle className="text-[14px]">Services</CardTitle>
          </CardHeader>
          <CardBody className="gap-1.5 text-[12.5px]">
            {view.services.restart.length > 0 ? (
              <span>Restarts: {view.services.restart.join(", ")}</span>
            ) : null}
            {view.services.recreate.length > 0 ? (
              <span>Recreates: {view.services.recreate.join(", ")}</span>
            ) : null}
          </CardBody>
        </Card>
      ) : null}
      <ActSteps title="What reconfigure will do" steps={view.plan} />
      <NotesCard title="Notes" items={view.notes} />
      <NotesCard title="Still yours to do" items={view.manual} />
      <Card>
        <CardHeader>
          <CardTitle className="text-[14px]">What stays</CardTitle>
        </CardHeader>
        <CardBody className="gap-1.5 text-[12.5px] text-muted-foreground">
          {view.keeps.map((item) => (
            <span key={item}>{item}</span>
          ))}
          <span className="font-mono text-[11px]">
            marula.env is copied under backups/ before the write.
          </span>
        </CardBody>
      </Card>
    </>
  );
}

function ConfigureRow({
  param,
  state,
  profile,
  overrides,
  changed,
  disabled,
  onSet,
}: {
  param: Param;
  state: State;
  profile: string;
  overrides: Record<string, string>;
  changed: boolean;
  disabled: boolean;
  onSet: (name: string, value: string, secret: boolean) => void;
}) {
  const before = effectiveValue(param.name, state, profile, {});
  const current = overrides[param.name];
  const value = current ?? (param.secret ? "" : before.value ?? "");
  const displayBefore = param.secret ? (before.value ? "set" : "unset") : before.value ?? "unset";

  return (
    <div className="border-b border-border px-3.5 py-3 last:border-b-0">
      <div className="flex flex-wrap items-start gap-3">
        <div className="min-w-0 flex-1">
          <div className="flex flex-wrap items-center gap-2">
            <span className="text-[13px] font-medium">{humanLabel(param.name)}</span>
            <code className="font-mono text-[10.5px] text-muted-foreground">{param.name}</code>
            {changed ? (
              <>
                <Pill tone="gold" className="text-[10px] uppercase">
                  changed
                </Pill>
                <Pill tone="neutral" className="text-[10px]">
                  {effectLabel(param.effect)}
                </Pill>
              </>
            ) : null}
          </div>
          <p className="m-0 mt-1 text-[12px] leading-[1.5] text-muted-foreground">
            {changed ? param.consequence : param.description}
          </p>
          {!param.secret ? (
            <p className="m-0 mt-1 font-mono text-[11px] text-muted-foreground">current: {displayBefore}</p>
          ) : (
            <p className="m-0 mt-1 text-[11px] text-muted-foreground">
              current: <span className="font-mono">{displayBefore}</span> · the value is never shown
            </p>
          )}
        </div>
        <div className="w-full sm:w-[300px]">
          <ParamEditor
            param={param}
            value={value}
            disabled={disabled}
            onSet={(next) => onSet(param.name, next, param.secret)}
          />
        </div>
      </div>
    </div>
  );
}

function ParamEditor({
  param,
  value,
  disabled,
  onSet,
}: {
  param: Param;
  value: string;
  disabled: boolean;
  onSet: (value: string) => void;
}) {
  if (param.values.length > 0) {
    const known = param.values.includes(value);
    return (
      <Select value={known ? value : ""} onChange={(event) => onSet(event.target.value)} aria-label={param.name} disabled={disabled}>
        {known ? null : <option value="">{value ? `${value} (current)` : "choose…"}</option>}
        {param.values.map((option) => (
          <option key={option} value={option}>
            {option.charAt(0).toUpperCase() + option.slice(1)}
          </option>
        ))}
      </Select>
    );
  }
  if (param.kind === "boolean") {
    const checked = value.toLowerCase() === "true" || value === "1";
    return (
      <label className="flex items-center gap-2.5 text-[13px]">
        <Switch checked={checked} onCheckedChange={(next) => onSet(next ? "true" : "false")} disabled={disabled} />
        {checked ? "on" : "off"}
      </label>
    );
  }
  return (
    <Input
      type={param.secret ? "password" : "text"}
      value={value}
      placeholder={param.secret ? "type a new value to change it" : param.default ?? "not set"}
      onChange={(event) => onSet(event.target.value)}
      spellCheck={false}
      autoComplete="off"
      disabled={disabled}
      aria-label={param.name}
    />
  );
}

/* ---------------------------------------------------------------- remove */

export function RemoveScreen({
  state,
  canRemove,
  refusal,
  disabled,
  onBusy,
  onReload,
}: {
  state: State;
  canRemove: boolean;
  refusal: string | null;
  disabled: boolean;
  onBusy: (busy: boolean) => void;
  onReload: () => Promise<void>;
}) {
  const [reach, setReach] = useState<"keep" | "purge">("keep");
  const [removeImages, setRemoveImages] = useState(false);
  const [typed, setTyped] = useState("");
  const [plan, setPlan] = useState<UninstallView | null>(null);
  const [planFor, setPlanFor] = useState<string | null>(null);
  const [result, setResult] = useState<UninstallView | null>(null);
  const [loading, setLoading] = useState(true);
  const [working, setWorking] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);
  const purge = reach === "purge";
  const optionKey = `${purge}:${removeImages}`;

  useEffect(() => {
    if (!canRemove) {
      setLoading(false);
      setPlan(null);
      setPlanFor(null);
      return;
    }
    let cancelled = false;
    const requested = `${purge}:${removeImages}`;
    setLoading(true);
    setPlan(null);
    setPlanFor(null);
    void (async () => {
      try {
        const next = await transport.uninstallPlan({ purge, remove_images: removeImages });
        if (!cancelled) {
          setPlan(next);
          setPlanFor(requested);
          setError(null);
        }
      } catch (failure) {
        if (!cancelled) setError(errorMessage(failure));
      } finally {
        if (!cancelled) setLoading(false);
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [state, purge, removeImages, canRemove]);

  // A plan answers for the options it was built for. Changing the reach or the
  // image toggle invalidates it immediately, before the replacement finishes.
  const activePlan = planFor === optionKey ? plan : null;
  const confirmed = !purge || removalConfirmOk(state.dir, typed);
  const blocked =
    loading || !canRemove || !activePlan || activePlan.error !== null || activePlan.refused.length > 0;

  async function runRemoval() {
    if (working || disabled || blocked || !confirmed) return;
    setWorking(true);
    setError(null);
    setCopied(false);
    onBusy(true);
    try {
      const view = await transport.uninstallApply({
        purge,
        remove_images: removeImages,
        confirm: purge ? typed.trim() : undefined,
      });
      setResult(view);
      if (!view.error && !view.failed && !purge) {
        await onReload();
      }
    } catch (failure) {
      setError(errorMessage(failure));
    } finally {
      setWorking(false);
      onBusy(false);
    }
  }

  const shown = result ?? activePlan;

  return (
    <div className="flex max-w-[960px] flex-col gap-4">
      <ErrorBanner message={error} />
      {!canRemove && refusal ? (
        <Card className="border-mc-attn">
          <CardBody className="text-[12.5px] leading-[1.55] text-mc-attn-fg">{refusal}</CardBody>
        </Card>
      ) : null}

      <Card>
        <CardHeader>
          <CardTitle className="text-[14px]">Two reach levels</CardTitle>
        </CardHeader>
        <CardBody className="gap-3">
          <label className="flex items-start gap-3 rounded-ctl border border-border px-3.5 py-3">
            <input
              type="radio"
              name="reach"
              checked={reach === "keep"}
              onChange={() => {
                setReach("keep");
                setTyped("");
                setResult(null);
              }}
              disabled={!canRemove || working || disabled}
              className="mt-1"
            />
            <span className="flex flex-col">
              <span className="text-[13px] font-semibold">Keep my data (default)</span>
              <span className="text-[12px] leading-[1.5] text-muted-foreground">
                Containers and the network go. Volumes, marula.env, the overlays, the record and the
                backups stay, so an install can adopt them again.
              </span>
            </span>
          </label>
          <label className="flex items-start gap-3 rounded-ctl border border-border px-3.5 py-3">
            <input
              type="radio"
              name="reach"
              checked={reach === "purge"}
              onChange={() => {
                setReach("purge");
                setResult(null);
              }}
              disabled={!canRemove || working || disabled}
              className="mt-1"
            />
            <span className="flex flex-col">
              <span className="text-[13px] font-semibold">Delete everything</span>
              <span className="text-[12px] leading-[1.5] text-muted-foreground">
                Volumes, owned files and backups go too, after a dump and a typed confirmation. This
                cannot be undone.
              </span>
            </span>
          </label>
          <label className="flex items-center gap-2.5 text-[12.5px]">
            <input
              type="checkbox"
              checked={removeImages}
              onChange={(event) => {
                setRemoveImages(event.target.checked);
                setResult(null);
              }}
              disabled={!canRemove || working || disabled}
            />
            Also remove the image digests this install pins
          </label>
          <DocsLink href={DOCS.uninstall}>What the receipt lists, and what it keeps</DocsLink>
        </CardBody>
      </Card>

      {loading && !activePlan ? <Callout>Reading what this install owns…</Callout> : null}

      {activePlan && activePlan.error ? <ErrorBanner message={activePlan.error.message} /> : null}
      {activePlan && activePlan.refused.length > 0 ? (
        <Card className="border-mc-attn">
          <CardHeader>
            <CardTitle className="text-[14px]">This removal cannot be proved</CardTitle>
            <Icon name="alert" size={14} className="ml-auto text-mc-attn-fg" />
          </CardHeader>
          <CardBody className="gap-1.5">
            {activePlan.refused.map((item) => (
              <p key={item} className="m-0 font-mono text-[11.5px]">
                {item}
              </p>
            ))}
          </CardBody>
        </Card>
      ) : null}

      {shown && !shown.error ? (
        <>
          <Card>
            <CardHeader>
              <CardTitle className="text-[14px]">What will be removed</CardTitle>
              <span className="ml-auto font-mono text-[11px] tabular-nums text-muted-foreground">
                {shown.plan.length}
              </span>
            </CardHeader>
            <CardBody className="gap-0 p-0">
              {shown.plan.length === 0 ? (
                <p className="m-0 px-3.5 py-3 text-[12.5px] text-muted-foreground">
                  No resource of this install is left.
                </p>
              ) : (
                shown.plan.map((step) => (
                  <div
                    key={`${step.step}-${step.action}`}
                    className="grid grid-cols-[24px_minmax(0,1fr)] gap-3 border-b border-border px-3.5 py-2.5 last:border-b-0"
                  >
                    <span className="pt-0.5 font-mono text-[11px] tabular-nums text-muted-foreground">
                      {String(step.step).padStart(2, "0")}
                    </span>
                    <div className="min-w-0">
                      <code className="break-words font-mono text-[11.5px]">{step.action}</code>
                      <p className="m-0 mt-1 text-[12px] text-muted-foreground">
                        <span className="font-mono text-[10.5px]">{step.resource}</span> · {step.reason}
                      </p>
                    </div>
                  </div>
                ))
              )}
            </CardBody>
          </Card>

          <div className="grid gap-4 lg:grid-cols-2">
            <NotesCard title="What will be kept" items={shown.kept} />
            <NotesCard title="Still yours to do" items={[...shown.left, ...shown.manual]} />
          </div>
          <NotesCard title="Notes" items={activePlan?.notes ?? []} />
        </>
      ) : null}

      {purge && activePlan && !activePlan.error ? (
        <Card>
          <CardHeader>
            <CardTitle className="text-[14px]">Back up first</CardTitle>
          </CardHeader>
          <CardBody className="flex flex-col gap-2">
            <p className="m-0 text-[12.5px] leading-[1.55] text-muted-foreground">
              A database dump and a copy of marula.env are written to{" "}
              <code className="font-mono text-[11.5px]">{activePlan.backup_planned ?? "backups/"}</code> before
              anything is removed. If the dump fails, the removal stops.
            </p>
            <Field
              label={`Type "${confirmName(state.dir)}" to confirm`}
              hint="The directory's name, its full path, or delete. The engine checks the same answer."
              error={typed.trim() !== "" && !confirmed ? "That does not name this install." : undefined}
            >
              <Input
                value={typed}
                onChange={(event) => setTyped(event.target.value)}
                spellCheck={false}
                autoComplete="off"
                disabled={working || disabled}
              />
            </Field>
          </CardBody>
        </Card>
      ) : null}

      {working ? <WorkingPanel title={purge ? "Deleting the install" : "Removing the stack"} steps={activePlan?.plan.map(removalStepAsAct) ?? []} /> : null}

      {result ? (
        <>
          {result.error || result.failed ? (
            <ErrorBanner message={result.error?.message ?? result.failed ?? null} />
          ) : (
            <Callout icon={<Icon name="check" size={16} className="mt-0.5 shrink-0 text-[var(--mc-green)]" />}>
              {result.removed.length} step{result.removed.length === 1 ? "" : "s"} ran. What was kept is
              listed in the receipt below.
            </Callout>
          )}
          <ReceiptCard
            view={result}
            copied={copied}
            onCopy={async () => {
              try {
                await navigator.clipboard.writeText(removalReceipt(result));
                setCopied(true);
              } catch {
                setCopied(false);
              }
            }}
            onSave={() => saveReceipt(result)}
          />
          {result.error || result.failed || purge ? (
            <div className="flex justify-end">
              <Button variant="outline" onClick={() => void onReload()}>
                Done
              </Button>
            </div>
          ) : null}
        </>
      ) : null}

      {activePlan && !result && !working ? (
        <div className="flex flex-wrap items-center justify-end gap-2.5 border-t border-border pt-4">
          <span className="mr-auto text-[12px] text-muted-foreground">
            {purge
              ? "Deleting volumes, owned files and backups cannot be undone."
              : "Containers and the network go; volumes, marula.env and backups stay."}
          </span>
          {purge ? (
            <Button variant="danger" onClick={() => void runRemoval()} disabled={working || disabled || blocked || !confirmed}>
              Delete Marula and its data
            </Button>
          ) : (
            <Button variant="primary" onClick={() => void runRemoval()} disabled={working || disabled || blocked}>
              Remove Marula
            </Button>
          )}
        </div>
      ) : null}
    </div>
  );
}

function removalStepAsAct(step: UninstallView["plan"][number]): ActStep {
  return {
    number: step.step,
    step: step.action,
    reason: step.reason,
    source: step.resource,
  };
}

function saveReceipt(view: UninstallView) {
  if (typeof document === "undefined" || typeof URL === "undefined") return;
  const text = removalReceipt(view);
  const blob = new Blob([text], { type: "text/plain;charset=utf-8" });
  const url = URL.createObjectURL(blob);
  const anchor = document.createElement("a");
  anchor.href = url;
  anchor.download = "marula-uninstall-receipt.txt";
  anchor.click();
  URL.revokeObjectURL(url);
}

export function ReceiptCard({
  view,
  copied,
  onCopy,
  onSave,
}: {
  view: UninstallView;
  copied: boolean;
  onCopy: () => void | Promise<void>;
  onSave: () => void;
}) {
  const text = removalReceipt(view);
  return (
    <Card>
      <CardHeader>
        <CardTitle className="text-[14px]">Receipt</CardTitle>
        <div className="ml-auto flex gap-2">
          <Button size="sm" variant="outline" onClick={() => void onCopy()}>
            {copied ? "Copied" : "Copy receipt"}
          </Button>
          <Button size="sm" variant="outline" onClick={onSave}>
            Save receipt
          </Button>
        </div>
      </CardHeader>
      <CardBody className="gap-3">
        <div className="grid gap-3 lg:grid-cols-4">
          <ReceiptList title="Removed" items={view.removed} empty="nothing" />
          <ReceiptList title="Residual (not removed)" items={view.residual} empty="nothing" />
          <ReceiptList title="Kept" items={view.kept} empty="nothing listed" />
          <ReceiptList title="Still yours to do" items={[...view.left, ...view.manual]} empty="nothing" />
        </div>
        {view.reach !== "purge" ? (
          <p className="m-0 text-[12px] leading-[1.5] text-muted-foreground">
            To come back, run <code className="font-mono text-[11px]">marula install --apply</code> on
            this directory; the kept volumes and marula.env are adopted again.
          </p>
        ) : null}
        {view.backup ? (
          <p className="m-0 font-mono text-[11px] text-muted-foreground">Backup (verified): {view.backup}</p>
        ) : null}
        <details>
          <summary className="cursor-pointer text-[12px] font-semibold">Show receipt as text</summary>
          <pre className="mt-2 max-h-[240px] overflow-auto whitespace-pre-wrap rounded-card bg-[var(--mc-bar)] p-3 font-mono text-[11px] leading-[1.6] text-[var(--mc-cream)]">
            {text}
          </pre>
        </details>
      </CardBody>
    </Card>
  );
}

function ReceiptList({ title, items, empty }: { title: string; items: string[]; empty: string }) {
  return (
    <div className="flex flex-col gap-1">
      <h3 className="m-0 text-[10px] font-semibold uppercase tracking-[0.08em] text-muted-foreground">
        {title}
      </h3>
      {items.length === 0 ? (
        <span className="text-[12px] text-muted-foreground">{empty}</span>
      ) : (
        items.map((item) => (
          <span key={item} className="break-words font-mono text-[11px]">
            {item}
          </span>
        ))
      )}
    </div>
  );
}

/* ---------------------------------------------------------------- update */

export function UpdateApplyPanel({
  state,
  disabled,
  onBusy,
  onReload,
}: {
  state: State;
  disabled: boolean;
  onBusy: (busy: boolean) => void;
  onReload: () => Promise<void>;
}) {
  const [manifest, setManifest] = useState("");
  const [release, setRelease] = useState("");
  const [plan, setPlan] = useState<UpdateActView | null>(null);
  const [result, setResult] = useState<UpdateActView | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [working, setWorking] = useState(false);

  useEffect(() => {
    setPlan(null);
  }, [state]);

  const ready = updatePathsReady(manifest, release);
  const request = { manifest: manifest.trim(), release: release.trim(), profile: state.installation.profile ?? undefined };

  async function review() {
    if (!ready || loading || disabled) return;
    setLoading(true);
    setError(null);
    setResult(null);
    try {
      setPlan(await transport.updatePlan(request));
    } catch (failure) {
      setError(errorMessage(failure));
    } finally {
      setLoading(false);
    }
  }

  async function apply() {
    if (working || disabled || !plan || plan.error) return;
    setWorking(true);
    setError(null);
    onBusy(true);
    try {
      const view = await transport.updateApply(request);
      setResult(view);
      if (!view.error && !view.rolled_back) {
        setPlan(null);
        await onReload();
      }
    } catch (failure) {
      setError(errorMessage(failure));
    } finally {
      setWorking(false);
      onBusy(false);
    }
  }

  const advisories = plan?.advisories ?? [];

  return (
    <div className="flex flex-col gap-4">
      <ErrorBanner message={error} />
      <Card>
        <CardHeader>
          <CardTitle className="text-[14px]">Apply an unpacked release</CardTitle>
        </CardHeader>
        <CardBody className="flex flex-col gap-3">
          <p className="m-0 text-[12.5px] leading-[1.55] text-muted-foreground">
            Applying takes the signed release document and the directory you unpacked from the release
            archive. The signature is verified before the plan is built.
          </p>
          <Field label="Signed release document" hint="The release-set release.json, with release.json.sig beside it.">
            <Input
              value={manifest}
              onChange={(event) => {
                setManifest(event.target.value);
                setPlan(null);
              }}
              placeholder="/srv/marula-update/release.json"
              spellCheck={false}
              disabled={working || loading || disabled}
            />
          </Field>
          <Field label="Unpacked release directory" hint="The directory the release archive made: it holds deploy/docker-compose.yml and release.json.">
            <Input
              value={release}
              onChange={(event) => {
                setRelease(event.target.value);
                setPlan(null);
              }}
              placeholder="/srv/marula-update/marula-0.10.0-linux-x64"
              spellCheck={false}
              disabled={working || loading || disabled}
            />
          </Field>
          <div className="flex justify-end">
            <Button variant="outline" onClick={() => void review()} disabled={!ready || loading || working || disabled}>
              {loading ? "Building the plan…" : "Review update"}
            </Button>
          </div>
        </CardBody>
      </Card>

      {plan?.error ? <ErrorBanner message={plan.error.message} /> : null}
      {plan && !plan.error ? (
        <>
          {advisories.length > 0 ? (
            <Card className="border-mc-attn">
              <CardBody className="flex flex-col gap-2">
                {advisories.map((advisory) => (
                  <div key={advisory.id} className="flex items-start gap-3">
                    <Pill tone={advisory.severity === "security" ? "breached" : "attention"} className="text-[10.5px]">
                      {advisory.severity}
                    </Pill>
                    <div className="flex min-w-0 flex-col">
                      <span className="text-[13px] font-semibold">
                        {advisory.id}: {advisory.summary}
                      </span>
                      <span className="text-[12px] text-muted-foreground">fixed in {advisory.fixed_in}</span>
                    </div>
                  </div>
                ))}
              </CardBody>
            </Card>
          ) : null}
          <ReviewSummary
            rows={[
              { label: "installed", value: plan.installed || state.installation.version || "unknown" },
              { label: "new version", value: plan.version },
              { label: "shape", value: plan.profile },
              { label: "backup", value: plan.backup ?? "backups/" },
            ]}
          />
          <NotesCard title="Before you apply" items={plan.notes} />
          <ActSteps title="What will change" steps={plan.plan} />
          <NotesCard title="What stays" items={plan.keeps} />
          <NotesCard title="Still yours to do" items={plan.manual} />
          <Callout>
            A failed apply or a failed doctor rolls these files back to the backup. Rollback restores
            files, not the database or the object store; take a database backup when the release
            changes the schema.
          </Callout>
          <div className="flex flex-wrap items-center justify-end gap-2.5 border-t border-border pt-4">
            <span className="mr-auto text-[12px] text-muted-foreground">
              Applying takes a backup before it writes and runs the doctor before it reports done.
            </span>
            <Button variant="primary" onClick={() => void apply()} disabled={working || loading || disabled}>
              Update to {plan.version}
            </Button>
          </div>
        </>
      ) : null}

      {working ? <WorkingPanel title="Updating" steps={plan?.plan ?? []} /> : null}

      <UpdateOutcome result={result} />
    </div>
  );
}

/** The update result card, presentational so success and rollback are testable. */
export function UpdateOutcome({ result }: { result: UpdateActView | null }) {
  if (!result) return null;
  return (
    <>
      {result.error || result.rolled_back ? (
        <ErrorBanner message={result.error?.message ?? result.rolled_back ?? null} />
      ) : (
        <Callout icon={<Icon name="check" size={16} className="mt-0.5 shrink-0 text-[var(--mc-green)]" />}>
          Updated to {result.version}. {result.applied.length} step{result.applied.length === 1 ? "" : "s"}{" "}
          ran and the doctor answered.
        </Callout>
      )}
      {result.restored && result.restored.length > 0 ? (
        <NotesCard title="Files rolled back" items={result.restored} />
      ) : null}
      {result.restore_error ? <ErrorBanner message={`Rollback could not restore every file: ${result.restore_error}`} /> : null}
      <AppliedList applied={result.applied} />
      <CheckResults checks={result.doctor} />
    </>
  );
}
