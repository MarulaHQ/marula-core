/**
 * The installer once an instance exists: a status board, four actions, and one
 * update screen that checks only when a person asks.
 *
 * The screens follow docs/install-lifecycle.md and the lifecycle design
 * contract: one rail, one main column, a header with a status pill, borders
 * over shadows, and the kit's components. Configure, Repair and Remove show
 * the exact command and its record-backed sentence while their own screens are
 * the next lane; nothing here pretends a write happened.
 */

import { useMemo, useState } from "react";
import {
  Card,
  CardBody,
  CardHeader,
  CardTitle,
  Icon,
  Pill,
} from "@marula-core/ui/kit";

import { errorMessage, transport } from "./api";
import { doctorFor, hasInstance, healthFor, orderedAdvisories, shellArg, toneFor, updateRowSentence, writeAccess } from "./lib/lifecycle";
import { effectiveValue } from "./lib/model";
import { DocsLink } from "./ui";
import type { Doctor, State, UpdateCheck } from "./types";

type Section = "overview" | "update" | "configure" | "repair" | "remove";

const SECTIONS: { id: Section; label: string }[] = [
  { id: "overview", label: "Overview" },
  { id: "update", label: "Update" },
  { id: "configure", label: "Configure" },
  { id: "repair", label: "Repair" },
  { id: "remove", label: "Remove" },
];

const DOCS = {
  lifecycle: "https://getmarula.com/docs/psa/v0.3/explanation/install-lifecycle",
  update: "https://getmarula.com/docs/psa/v0.3/how-to/update",
  repair: "https://getmarula.com/docs/psa/v0.3/how-to/repair",
  reconfigure: "https://getmarula.com/docs/psa/v0.3/how-to/reconfigure",
  uninstall: "https://getmarula.com/docs/psa/v0.3/how-to/uninstall",
};

/**
 * A directory whose record this build cannot read. It is not a first-run
 * directory: opening the wizard here would invite a fresh install over an
 * install the app does not understand.
 */
export function RefusedInstall({ state }: { state: State }) {
  return (
    <main className="mx-auto flex h-full max-w-[720px] flex-col justify-center gap-4 p-10">
      <Brand />
      <Card className="border-mc-attn">
        <CardBody className="flex flex-col gap-3">
          <div className="flex items-start gap-3">
            <Icon name="alert" size={16} className="mt-0.5 shrink-0 text-mc-attn-fg" />
            <div className="flex flex-col gap-1">
              <h1 className="m-0 text-[18px] font-semibold">This install cannot be managed from this app</h1>
              <p className="m-0 text-[13px] leading-[1.55] text-muted-foreground">
                {state.installation.reason ??
                  "The install record is newer than this build understands, so the app will not plan or write."}
              </p>
            </div>
          </div>
          <p className="m-0 text-[12.5px] leading-[1.55] text-muted-foreground">
            The directory is still readable. A newer installer can manage it, and the terminal can
            still show what is present:
          </p>
          <code className="overflow-x-auto rounded-ctl bg-muted px-2.5 py-2 font-mono text-[11px]">
            marula status --dir {shellArg(state.dir)}
          </code>
          <span className="font-mono text-[11px] text-muted-foreground">{state.dir}</span>
          <DocsLink href={DOCS.lifecycle}>Why the record is what a rebuild reads</DocsLink>
        </CardBody>
      </Card>
    </main>
  );
}

export function InstanceApp({ state, onReload }: { state: State; onReload: () => Promise<void> }) {
  const [section, setSection] = useState<Section>("overview");
  // A probe answers about the stack at the moment it ran. Refresh this screen
  // loads a new state object, so a result recorded against the old one is no
  // longer evidence; and a probe that resolves after a reload is dropped for
  // the same reason.
  const [doctor, setDoctor] = useState<{ checked: State; result: Doctor } | null>(null);
  const [busy, setBusy] = useState(false);
  const [check, setCheck] = useState<UpdateCheck | null>(null);
  const [checking, setChecking] = useState(false);
  const [checkError, setCheckError] = useState<string | null>(null);

  const guard = writeAccess(state);
  const currentDoctor = doctorFor(state, doctor);
  const health = healthFor(state, currentDoctor);
  // After Check again, the doctor's probe is newer than the state this screen
  // loaded with. A completed check lists the services it saw; an error did not
  // read the stack, so the loaded state is still the best answer.
  const services = currentDoctor && !currentDoctor.error ? currentDoctor.services : state.status.services;

  async function checkAgain() {
    setBusy(true);
    const checked = state;
    try {
      const next = await transport.doctor(
        state.installation.profile ?? state.defaults.profile ?? state.recommendation.profile ?? "",
      );
      setDoctor({ checked, result: next });
    } catch (error) {
      setDoctor({
        checked,
        result: { ok: false, checks: [], services: [], error: errorMessage(error) },
      });
    } finally {
      setBusy(false);
    }
  }

  async function checkForUpdates() {
    setChecking(true);
    setCheckError(null);
    try {
      setCheck(await transport.updateCheck());
    } catch (error) {
      setCheckError(errorMessage(error));
    } finally {
      setChecking(false);
    }
  }

  return (
    <div className="grid h-screen grid-cols-1 grid-rows-[auto_minmax(0,1fr)] lg:grid-cols-[232px_minmax(0,1fr)]">
      <nav
        aria-label="Install sections"
        className="flex flex-row items-center gap-3 border-b border-border bg-mc-side px-3 py-2.5 lg:flex-col lg:items-stretch lg:border-r lg:border-b-0 lg:px-3 lg:py-4"
      >
        <div className="px-1 lg:px-2">
          <Brand />
          <p className="m-0 mt-1 hidden text-[10px] uppercase tracking-[0.16em] text-muted-foreground lg:block">
            installer
          </p>
        </div>
        <div className="hidden flex-col gap-0.5 lg:mt-4 lg:flex">
          <span className="text-[11px] uppercase tracking-[0.1em] text-muted-foreground">this install</span>
          <span className="truncate text-[12.5px] font-medium">
            {state.installation.version ?? "unknown"} · {state.installation.profile ?? "unknown"}
          </span>
          <span className="truncate font-mono text-[10.5px] text-muted-foreground" title={state.dir}>
            {state.dir}
          </span>
        </div>
        <ul className="m-0 flex list-none flex-row gap-1 overflow-x-auto p-0 lg:mt-5 lg:flex-col">
          {SECTIONS.map((item) => (
            <li key={item.id}>
              <button
                type="button"
                aria-current={section === item.id ? "page" : undefined}
                onClick={() => setSection(item.id)}
                className={`flex h-9 w-full items-center whitespace-nowrap rounded-ctl px-2.5 text-left text-[13px] transition-colors ${
                  section === item.id
                    ? "font-semibold text-foreground shadow-[inset_2px_0_0_var(--mc-gold)]"
                    : "text-muted-foreground hover:bg-muted"
                }`}
              >
                {item.label}
              </button>
            </li>
          ))}
        </ul>
        <p className="m-0 mt-auto hidden text-[10px] text-muted-foreground lg:block">
          {transport.kind === "native" ? "native app" : "loopback fallback"} · no telemetry
        </p>
      </nav>

      <main className="flex min-h-full flex-col overflow-y-auto px-6 py-6 lg:px-10 lg:py-8">
        <header className="mb-6 flex items-start gap-4">
          <div className="flex min-w-0 flex-col gap-1">
            <h1 className="m-0 text-[22px] font-semibold leading-tight tracking-[-0.01em]">
              {section === "overview" ? "Overview" : SECTIONS.find((item) => item.id === section)?.label}
            </h1>
            <p className="m-0 max-w-[62ch] text-[13.5px] leading-[1.55] text-muted-foreground">
              {section === "overview"
                ? "What runs here, whether it answers, and the four things you can do about it."
                : section === "update"
                  ? "Change the version and the images. Every value, the shape and the data stay."
                  : section === "configure"
                    ? "Change one value through a reviewed diff."
                    : section === "repair"
                      ? "Restore missing files and start stopped services."
                      : "Remove the stack. Keep the data, or delete it after a backup."}
            </p>
          </div>
          <Pill tone={toneFor(health.state)} dot className="ml-auto mt-1 shrink-0 text-[11px]">
            {health.state === "healthy" ? "healthy" : health.state}
          </Pill>
        </header>

        {!guard.canWrite && guard.refusal ? (
          <Card className="mb-5 border-mc-attn">
            <CardBody className="flex gap-3">
              <Icon name="alert" size={16} className="mt-0.5 shrink-0 text-mc-attn-fg" />
              <div className="flex flex-col gap-1">
                <p className="m-0 text-[13.5px] font-semibold">This installer is older than the install</p>
                <p className="m-0 text-[12.5px] leading-[1.55] text-muted-foreground">{guard.refusal}</p>
                <DocsLink href={DOCS.lifecycle}>What this guard protects, and how to update it</DocsLink>
              </div>
            </CardBody>
          </Card>
        ) : null}

        {section === "overview" ? (
          <Overview
            state={state}
            services={services}
            health={health}
            check={check}
            busy={busy}
            onCheckAgain={() => void checkAgain()}
            onOpen={() => void transport.open(productUrl(state))}
            onSection={setSection}
          />
        ) : null}

        {section === "update" ? (
          <Update
            dir={state.dir}
            check={check}
            checking={checking}
            error={checkError}
            canWrite={guard.canWrite}
            guard={guard.refusal}
            onCheck={() => void checkForUpdates()}
            onReload={onReload}
          />
        ) : null}

        {section === "configure" ? (
          <Command
            title="Configure"
            sentence="Review a diff of one or more values, apply it, and run the doctor."
            command={`marula reconfigure --dir ${shellArg(state.dir)} --set NAME=value`}
            guard={guard.canWrite ? null : guard.refusal}
            docs={DOCS.reconfigure}
            safe="Change a value without reinstalling."
          />
        ) : null}

        {section === "repair" ? (
          <Command
            title="Repair"
            sentence="Restore the generated files the record can rebuild, start stopped services, and check the result."
            command={`marula repair --dir ${shellArg(state.dir)}`}
            guard={guard.canWrite ? null : guard.refusal}
            docs={DOCS.repair}
            safe="It does not change a value, rotate a secret, change the version, or delete data."
          />
        ) : null}

        {section === "remove" ? (
          <Remove rail={state.dir} canRemove={guard.canRemove} refusal={guard.refusal} />
        ) : null}
      </main>
    </div>
  );
}

function Brand() {
  return <span className="font-display text-[18px] tracking-[-0.01em]">Marula</span>;
}

function Overview({
  state,
  services,
  health,
  check,
  busy,
  onCheckAgain,
  onOpen,
  onSection,
}: {
  state: State;
  services: string[];
  health: { state: string; sentence: string };
  check: UpdateCheck | null;
  busy: boolean;
  onCheckAgain: () => void;
  onOpen: () => void;
  onSection: (section: Section) => void;
}) {
  const rows: { id: Section; label: string; sentence: string }[] = [
    { id: "update", label: "Update", sentence: updateRowSentence(check) },
    { id: "configure", label: "Configure", sentence: "change a value without reinstalling" },
    { id: "repair", label: "Repair", sentence: "restore missing files and stopped services" },
    { id: "remove", label: "Remove", sentence: "keep data by default" },
  ];
  return (
    <div className="flex max-w-[960px] flex-col gap-4">
      <Card>
        <CardBody className="flex flex-col gap-4">
          <div className="flex flex-wrap items-center gap-3">
            <div className="flex min-w-0 flex-col">
              <span className="text-[15px] font-semibold">
                Marula {state.installation.version ?? "unknown"} · {state.installation.profile ?? "unknown"}
              </span>
              <span className="truncate font-mono text-[11px] text-muted-foreground" title={state.dir}>
                {state.dir}
              </span>
            </div>
            <Pill tone={toneFor(health.state as never)} dot className="text-[11px]">
              {health.state}
            </Pill>
          </div>
          <p className="m-0 text-[13px] leading-[1.55] text-muted-foreground">
            {health.sentence}
            {services.length > 0 ? ` · ${services.length} services` : ""}
          </p>
          <div className="flex flex-wrap items-center gap-2">
            <button
              type="button"
              onClick={onOpen}
              className="rounded-ctl bg-primary px-3.5 py-2 text-[13px] font-semibold text-primary-foreground"
            >
              Open Marula
            </button>
            <button
              type="button"
              onClick={onCheckAgain}
              disabled={busy}
              className="flex items-center gap-1.5 rounded-ctl border border-border px-3.5 py-2 text-[13px] font-semibold hover:bg-muted disabled:text-muted-foreground"
            >
              <Icon name="refresh" size={13} /> {busy ? "Checking…" : "Check again"}
            </button>
          </div>
        </CardBody>
      </Card>

      <div className="flex flex-col overflow-hidden rounded-ctl border border-border">
        {rows.map((row, index) => (
          <button
            key={row.id}
            type="button"
            onClick={() => onSection(row.id)}
            className={`flex items-center gap-3 bg-card px-3.5 py-3 text-left hover:bg-muted ${
              index > 0 ? "border-t border-border" : ""
            }`}
          >
            <span className="flex min-w-0 flex-col">
              <span className="text-[13px] font-semibold">{row.label}</span>
              <span className="text-[12px] text-muted-foreground">{row.sentence}</span>
            </span>
            <Icon name="chev" size={14} className="ml-auto shrink-0 text-muted-foreground" />
          </button>
        ))}
      </div>

      <details className="rounded-ctl border border-border bg-card px-3.5 py-3">
        <summary className="cursor-pointer text-[12.5px] font-semibold">Details</summary>
        <dl className="m-0 mt-3 grid grid-cols-[auto_1fr] gap-x-4 gap-y-1.5 font-mono text-[11px]">
          <dt className="text-muted-foreground">record</dt>
          <dd className="m-0">{state.installation.source}</dd>
          <dt className="text-muted-foreground">target</dt>
          <dd className="m-0">{state.installation.target ?? "compose"}</dd>
          <dt className="text-muted-foreground">compose project</dt>
          <dd className="m-0">{state.installation.compose_project ?? "marula"}</dd>
          <dt className="text-muted-foreground">services</dt>
          <dd className="m-0">{services.length > 0 ? services.join(", ") : "none running"}</dd>
        </dl>
        <p className="m-0 mt-3 text-[12px] leading-[1.5] text-muted-foreground">
          The record is what repair and remove read. It carries no secret value.
        </p>
        <DocsLink href={DOCS.lifecycle}>The install lifecycle</DocsLink>
      </details>
    </div>
  );
}

function Update({
  dir,
  check,
  checking,
  error,
  canWrite,
  guard,
  onCheck,
  onReload,
}: {
  dir: string;
  check: UpdateCheck | null;
  checking: boolean;
  error: string | null;
  canWrite: boolean;
  guard: string | null;
  onCheck: () => void;
  onReload: () => Promise<void>;
}) {
  const advisories = check ? orderedAdvisories(check) : [];
  return (
    <div className="flex max-w-[960px] flex-col gap-4">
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

      <Card>
        <CardBody className="flex flex-col gap-4">
          <div className="flex flex-wrap items-center gap-3 font-mono text-[13px]">
            <span>{check?.installed ?? "…"}</span>
            <Icon name="chev" size={12} className="text-muted-foreground" />
            <span className="font-semibold">{check?.latest ?? "check to see"}</span>
            {check ? (
              <Pill tone={check.availability === "available" ? "attention" : "success"} className="ml-auto text-[11px]">
                {check.availability === "available" ? "available" : check.availability}
              </Pill>
            ) : null}
          </div>
          <p className="m-0 text-[13px] leading-[1.55] text-muted-foreground">
            {error ?? check?.error ?? check?.sentence ?? "No check has run in this window. Checking contacts the project once; nothing installs."}
          </p>
          <div className="flex flex-wrap items-center gap-2">
            <button
              type="button"
              onClick={onCheck}
              disabled={checking}
              className="flex items-center gap-1.5 rounded-ctl border border-border px-3.5 py-2 text-[13px] font-semibold hover:bg-muted disabled:text-muted-foreground"
            >
              <Icon name="refresh" size={13} /> {checking ? "Checking…" : "Check for updates"}
            </button>
            {check?.availability === "available" && canWrite ? (
              <button
                type="button"
                onClick={() => void onReload()}
                className="rounded-ctl border border-border px-3.5 py-2 text-[13px] font-semibold hover:bg-muted"
              >
                Refresh this screen
              </button>
            ) : null}
          </div>
        </CardBody>
      </Card>

      <div className="grid gap-4 lg:grid-cols-3">
        <Card>
          <CardHeader>
            <CardTitle className="text-[13px]">What changes</CardTitle>
          </CardHeader>
          <CardBody className="flex flex-col gap-1.5 text-[12.5px] text-muted-foreground">
            <span>the version and the images</span>
            <span>the schema, when the release carries a migration</span>
            <span>the record, after the doctor passes</span>
          </CardBody>
        </Card>
        <Card>
          <CardHeader>
            <CardTitle className="text-[13px]">What stays</CardTitle>
          </CardHeader>
          <CardBody className="flex flex-col gap-1.5 text-[12.5px] text-muted-foreground">
            <span>every value in marula.env</span>
            <span>the shape and the compose project</span>
            <span>the volumes, the backups and the release directory</span>
          </CardBody>
        </Card>
        <Card>
          <CardHeader>
            <CardTitle className="text-[13px]">After this</CardTitle>
          </CardHeader>
          <CardBody className="flex flex-col gap-1.5 text-[12.5px] text-muted-foreground">
            <span>a rollback restores files, not data</span>
            <span>the update takes a backup before it writes</span>
            <span>a failed doctor rolls the files back</span>
          </CardBody>
        </Card>
      </div>

      {!canWrite && guard ? (
        <Card className="border-mc-attn">
          <CardBody className="text-[12.5px] leading-[1.55] text-muted-foreground">{guard}</CardBody>
        </Card>
      ) : (
        <Card>
          <CardBody className="flex flex-col gap-2 text-[12.5px] leading-[1.55] text-muted-foreground">
            <p className="m-0">
              Applying needs the unpacked release directory, so the compose files and image digests are
              on disk before anything runs. The check above installs nothing.
            </p>
            <code className="overflow-x-auto rounded-ctl bg-muted px-2.5 py-2 font-mono text-[11px]">
              marula update --dir {shellArg(dir)} --apply --manifest release.json --release ./marula-&lt;version&gt;
            </code>
            <DocsLink href={DOCS.update}>How an update applies and rolls back</DocsLink>
          </CardBody>
        </Card>
      )}
    </div>
  );
}

function Command({
  title,
  sentence,
  command,
  guard,
  docs,
  safe,
}: {
  title: string;
  sentence: string;
  command: string;
  guard: string | null;
  docs: string;
  safe: string;
}) {
  return (
    <div className="flex max-w-[960px] flex-col gap-4">
      <Card>
        <CardHeader>
          <CardTitle className="text-[13px]">{title}</CardTitle>
        </CardHeader>
        <CardBody className="flex flex-col gap-3">
          <p className="m-0 text-[13px] leading-[1.55] text-muted-foreground">{sentence}</p>
          <code className="overflow-x-auto rounded-ctl bg-muted px-2.5 py-2 font-mono text-[11px]">
            {command}
          </code>
          <p className="m-0 text-[12px] leading-[1.5] text-muted-foreground">{safe}</p>
          {guard ? (
            <p className="m-0 text-[12px] leading-[1.5] text-mc-attn-fg">{guard}</p>
          ) : null}
          <DocsLink href={docs}>Read the command's refusals and exit codes</DocsLink>
        </CardBody>
      </Card>
    </div>
  );
}

function Remove({ rail, canRemove, refusal }: { rail: string; canRemove: boolean; refusal: string | null }) {
  return (
    <div className="flex max-w-[960px] flex-col gap-4">
      <Card>
        <CardHeader>
          <CardTitle className="text-[13px]">Two reach levels</CardTitle>
        </CardHeader>
        <CardBody className="flex flex-col gap-3">
          <label className="flex items-start gap-3 rounded-ctl border border-border px-3.5 py-3">
            <input type="radio" name="reach" defaultChecked disabled={!canRemove} className="mt-1" />
            <span className="flex flex-col">
              <span className="text-[13px] font-semibold">Keep my data (default)</span>
              <span className="text-[12px] leading-[1.5] text-muted-foreground">
                Containers and the network go. Volumes, marula.env, the overlays, the record and the
                backups stay, so an install can adopt them again.
              </span>
            </span>
          </label>
          <label className="flex items-start gap-3 rounded-ctl border border-border px-3.5 py-3">
            <input type="radio" name="reach" disabled={!canRemove} className="mt-1" />
            <span className="flex flex-col">
              <span className="text-[13px] font-semibold text-mc-st-breach-fg">Delete everything</span>
              <span className="text-[12px] leading-[1.5] text-muted-foreground">
                Volumes, owned files and backups go too, after a dump and a typed confirmation. This
                cannot be undone.
              </span>
            </span>
          </label>
          <code className="overflow-x-auto rounded-ctl bg-muted px-2.5 py-2 font-mono text-[11px]">
            marula uninstall --dir {shellArg(rail)}
          </code>
          <code className="overflow-x-auto rounded-ctl bg-muted px-2.5 py-2 font-mono text-[11px]">
            marula uninstall --dir {shellArg(rail)} --purge --confirm &lt;name&gt;
          </code>
          {!canRemove && refusal ? (
            <p className="m-0 text-[12px] leading-[1.5] text-mc-attn-fg">{refusal}</p>
          ) : null}
          <DocsLink href={DOCS.uninstall}>What the receipt lists, and what it keeps</DocsLink>
        </CardBody>
      </Card>
    </div>
  );
}

function productUrl(state: State): string {
  const web = effectiveValue("WEB_BASE_URL", state, state.installation.profile ?? "", {}).value;
  return web && web.startsWith("http") ? web : "http://localhost:8080";
}
