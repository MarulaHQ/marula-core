#!/usr/bin/env node
/**
 * publish-queue.mjs — a durable publication queue held in Git refs.
 *
 * GitHub Actions keeps one running and one pending job per concurrency group,
 * so a third package-bearing release replaces the pending one. This queue
 * stores one ref per waiting publisher under a branch namespace and grants a
 * publication turn by atomically pushing a small owner commit with a Git
 * lease. A lower-numbered run that arrives after another publisher owns the
 * turn waits for that owner instead of preempting it. Ownership changes use
 * compare-and-swap, so a stale cleanup cannot delete a newer owner.
 *
 *   node scripts/release/publish-queue.mjs acquire --name package-repo-publish
 *   node scripts/release/publish-queue.mjs release --name package-repo-publish
 *   node scripts/release/publish-queue.mjs --self-test
 *
 * The caller supplies GH_TOKEN, GH_REPO, GITHUB_RUN_ID, GITHUB_RUN_ATTEMPT and
 * GITHUB_JOB through the Actions environment.
 */
import { execFileSync } from "node:child_process";
import { chmodSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const BASE = "package-publish-queue";
const DEFAULT_POLL_SECONDS = 10;
const DEFAULT_TIMEOUT_SECONDS = 900;

let gitWork = null;

function fail(message) {
  throw new Error(message);
}

function safeJob(job) {
  return job.replace(/[^A-Za-z0-9._-]/g, "-");
}

function ownerBranch(name) {
  return `${BASE}/owner/${name}`;
}

function ownerRef(name) {
  return `refs/heads/${ownerBranch(name)}`;
}

export function queueRef(name, runId, attempt, job, sha) {
  if (!name || !/^[a-z0-9][a-z0-9-]*$/.test(name)) {
    fail(`--name must be lowercase letters, digits or dashes (got ${JSON.stringify(name)})`);
  }
  if (!runId || !/^[0-9]+$/.test(String(runId))) fail(`run id is invalid: ${runId}`);
  if (!attempt || !/^[0-9]+$/.test(String(attempt))) fail(`run attempt is invalid: ${attempt}`);
  if (!job) fail("job name is required");
  if (!sha || !/^[0-9a-f]{40}$/i.test(sha)) fail(`commit sha is invalid: ${sha}`);
  return {
    ref: `refs/heads/${BASE}/${name}/${runId}-${attempt}-${safeJob(job)}`,
    name,
    runId: Number(runId),
    attempt: Number(attempt),
    job: safeJob(job),
    sha,
  };
}

export function parseQueueRef(ref, name) {
  const escaped = name.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  const match = new RegExp(
    `^refs/heads/${BASE}/${escaped}/([0-9]+)-([0-9]+)-([A-Za-z0-9._-]+)$`,
  ).exec(ref);
  if (!match) return null;
  return {
    ref,
    runId: Number(match[1]),
    attempt: Number(match[2]),
    job: match[3],
  };
}

export function parseOwnerMessage(message) {
  const line = (message ?? "").split(/\r?\n/).find((entry) => entry.startsWith("{"));
  if (!line) return null;
  try {
    const info = JSON.parse(line);
    if (
      typeof info.name !== "string" ||
      !Number.isInteger(info.runId) ||
      !Number.isInteger(info.attempt) ||
      typeof info.job !== "string" ||
      typeof info.ref !== "string" ||
      typeof info.released !== "boolean"
    ) {
      return null;
    }
    return info;
  } catch {
    return null;
  }
}

export function orderQueueRefs(entries) {
  return [...entries].sort(
    (a, b) => a.runId - b.runId || a.attempt - b.attempt || a.job.localeCompare(b.job),
  );
}

function parseArgs(argv) {
  const [command, ...rest] = argv;
  const allowed = new Set(["name", "timeout", "poll", "help"]);
  const out = { command };
  for (let i = 0; i < rest.length; i += 1) {
    const token = rest[i];
    if (token === "-h" || token === "--help") {
      out.help = true;
      continue;
    }
    if (!token.startsWith("--")) fail(`unexpected argument ${token}`);
    const key = token.slice(2);
    if (!allowed.has(key)) fail(`unknown flag --${key}`);
    const value = rest[i + 1];
    if (value === undefined || value.startsWith("--")) fail(`--${key} needs a value`);
    out[key] = value;
    i += 1;
  }
  return out;
}

function envValue(name, fallback) {
  const value = process.env[name] ?? fallback;
  if (!value) fail(`${name} is required`);
  return value;
}

async function github(path, { method = "GET", body } = {}) {
  const token = envValue("GH_TOKEN");
  const repo = envValue("GH_REPO");
  const response = await fetch(`https://api.github.com/repos/${repo}${path}`, {
    method,
    headers: {
      Accept: "application/vnd.github+json",
      Authorization: `Bearer ${token}`,
      "Content-Type": "application/json",
      "User-Agent": "marula-release-queue",
      "X-GitHub-Api-Version": "2022-11-28",
    },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const text = await response.text();
  let data = null;
  if (text) {
    try {
      data = JSON.parse(text);
    } catch {
      data = text;
    }
  }
  if (!response.ok) {
    const error = new Error(
      `GitHub API ${method} ${path} answered ${response.status}: ${text.slice(0, 300)}`,
    );
    error.status = response.status;
    throw error;
  }
  return data;
}

async function listQueue(name) {
  const data = await github(`/git/matching-refs/heads/${BASE}/${name}`);
  const refs = Array.isArray(data) ? data.map((entry) => entry.ref) : [];
  return refs.map((ref) => parseQueueRef(ref, name)).filter(Boolean);
}

async function deleteRef(ref) {
  try {
    await github(`/git/refs/${ref.replace(/^refs\//, "")}`, { method: "DELETE" });
  } catch (error) {
    if (error.status !== 404 && error.status !== 422) throw error;
  }
}

async function runIsActive(runId) {
  try {
    const run = await github(`/actions/runs/${runId}`);
    return run.status !== "completed";
  } catch (error) {
    if (error.status === 404) return false;
    throw error;
  }
}

async function readOwner(name) {
  let ref;
  try {
    ref = await github(`/git/ref/heads/${ownerBranch(name)}`);
  } catch (error) {
    if (error.status === 404) return null;
    throw error;
  }
  const sha = ref.object?.sha;
  if (!sha) fail(`owner branch ${ownerRef(name)} carries no commit sha`);
  let commit;
  try {
    commit = await github(`/git/commits/${sha}`);
  } catch (error) {
    if (error.status === 404) return { invalid: true, sha };
    throw error;
  }
  const info = parseOwnerMessage(commit.message);
  if (!info || info.name !== name) return { invalid: true, sha };
  return { ...info, sha };
}

function ensureGitWork() {
  if (gitWork) return gitWork;
  const dir = mkdtempSync(join(tmpdir(), "marula-queue-git-"));
  chmodSync(dir, 0o700);
  const askpass = join(dir, "askpass.sh");
  writeFileSync(askpass, '#!/bin/sh\nprintf \'%s\\n\' "$GH_TOKEN"\n', { mode: 0o700 });
  execFileSync("git", ["init", "-q"], { cwd: dir });
  gitWork = {
    cwd: dir,
    env: {
      ...process.env,
      GIT_ASKPASS: askpass,
      GIT_TERMINAL_PROMPT: "0",
      GIT_AUTHOR_NAME: "Marula Release",
      GIT_AUTHOR_EMAIL: "releases@getmarula.com",
      GIT_COMMITTER_NAME: "Marula Release",
      GIT_COMMITTER_EMAIL: "releases@getmarula.com",
    },
  };
  return gitWork;
}

function cleanupGitWork() {
  if (!gitWork) return;
  rmSync(gitWork.cwd, { recursive: true, force: true });
  gitWork = null;
}

function ownerPayload(own, released) {
  return {
    name: own.name,
    runId: own.runId,
    attempt: own.attempt,
    job: own.job,
    ref: own.ref,
    released,
  };
}

function pushOwner(own, payload, expectSha) {
  const { cwd, env } = ensureGitWork();
  const tree = execFileSync("git", ["hash-object", "-t", "tree", "/dev/null"], {
    cwd,
    env,
    encoding: "utf8",
  }).trim();
  const commit = execFileSync(
    "git",
    ["commit-tree", tree, "-m", `package-publish-owner\n${JSON.stringify(payload)}`],
    { cwd, env, encoding: "utf8" },
  ).trim();
  const ref = ownerRef(own.name);
  const lease = expectSha ? `--force-with-lease=${ref}:${expectSha}` : `--force-with-lease=${ref}:`;
  try {
    execFileSync(
      "git",
      [
        "-c",
        "credential.username=x-access-token",
        "push",
        lease,
        `https://github.com/${envValue("GH_REPO")}.git`,
        `${commit}:${ref}`,
      ],
      { cwd, env, encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] },
    );
    return { ok: true, sha: commit };
  } catch (error) {
    const detail = error.stderr?.toString().trim() || error.message;
    if (/stale info|failed to push some refs|non-fast-forward|rejected|cannot lock ref/i.test(detail)) {
      return { ok: false, detail };
    }
    fail(`could not update publication owner through git: ${detail}`);
  }
}

function isOwnOwner(owner, own) {
  return (
    owner.name === own.name &&
    owner.runId === own.runId &&
    owner.attempt === own.attempt &&
    owner.job === own.job &&
    owner.ref === own.ref
  );
}

async function acquire(args) {
  const own = queueRef(
    args.name,
    envValue("GITHUB_RUN_ID"),
    envValue("GITHUB_RUN_ATTEMPT", "1"),
    envValue("GITHUB_JOB"),
    envValue("GITHUB_SHA"),
  );
  const timeout = Number(args.timeout ?? process.env.PUBLISH_QUEUE_TIMEOUT_SECONDS ?? DEFAULT_TIMEOUT_SECONDS);
  const poll = Number(args.poll ?? DEFAULT_POLL_SECONDS);
  if (!Number.isFinite(timeout) || timeout <= 0) fail("--timeout must be a positive number of seconds");
  if (!Number.isFinite(poll) || poll <= 0) fail("--poll must be a positive number of seconds");

  let created = false;
  try {
    await github("/git/refs", {
      method: "POST",
      body: { ref: own.ref, sha: own.sha },
    });
    created = true;
  } catch (error) {
    if (error.status !== 422) throw error;
  }
  if (!created) {
    const entries = await listQueue(own.name);
    if (!entries.some((entry) => entry.ref === own.ref)) {
      fail(`could not create queue entry ${own.ref}`);
    }
    console.log(`queue entry ${own.ref} already exists; waiting on it`);
  } else {
    console.log(`queued ${own.ref}`);
  }

  const deadline = Date.now() + timeout * 1000;
  const waitFor = async (reason) => {
    if (Date.now() >= deadline) fail(`timed out after ${timeout}s waiting for ${reason}`);
    console.log(`waiting for ${reason}`);
    await new Promise((resolve) => setTimeout(resolve, poll * 1000));
  };

  for (;;) {
    const entries = await listQueue(own.name);
    const active = [];
    for (const entry of entries) {
      if (entry.runId === own.runId && entry.attempt < own.attempt) {
        await deleteRef(entry.ref);
        continue;
      }
      if (entry.ref === own.ref) {
        active.push(entry);
        continue;
      }
      if (await runIsActive(entry.runId)) {
        active.push(entry);
      } else {
        console.log(`removing stale queue entry ${entry.ref}`);
        await deleteRef(entry.ref);
      }
    }
    const ordered = orderQueueRefs(active);
    if (ordered.length === 0 || ordered[0].ref !== own.ref) {
      const ahead = ordered.find((entry) => entry.ref !== own.ref);
      await waitFor(ahead ? ahead.ref : "the publication queue");
      continue;
    }

    const owner = await readOwner(own.name);
    if (owner && !owner.invalid) {
      if (isOwnOwner(owner, own) && !owner.released) {
        console.log(`acquired publication turn: ${own.ref}`);
        return;
      }
      if (owner.released) {
        // Fall through to atomically claim the released owner commit.
      } else if (owner.runId === own.runId && owner.attempt < own.attempt) {
        // A rerun supersedes the earlier attempt of its own workflow run.
      } else if (await runIsActive(owner.runId)) {
        await waitFor(`${ownerRef(own.name)} held by run ${owner.runId}`);
        continue;
      }
    }

    const expectSha = owner ? owner.sha : null;
    const claimed = pushOwner(own, ownerPayload(own, false), expectSha);
    if (claimed.ok) {
      console.log(`acquired publication turn: ${own.ref}`);
      return;
    }
    console.log(`${ownerRef(own.name)} changed concurrently; rechecking`);
  }
}

async function release(args) {
  const own = queueRef(
    args.name,
    envValue("GITHUB_RUN_ID"),
    envValue("GITHUB_RUN_ATTEMPT", "1"),
    envValue("GITHUB_JOB"),
    envValue("GITHUB_SHA"),
  );
  await deleteRef(own.ref);
  const owner = await readOwner(own.name);
  if (owner && !owner.invalid && isOwnOwner(owner, own) && !owner.released) {
    const released = pushOwner(own, ownerPayload(own, true), owner.sha);
    if (released.ok) {
      console.log(`released publication owner ${ownerRef(own.name)}`);
    } else {
      console.log(`could not mark ${ownerRef(own.name)} released: ${released.detail}`);
    }
  } else if (owner) {
    console.log(`leaving ${ownerRef(own.name)} in place; it belongs to another run`);
  }
  console.log(`left publication queue entry ${own.ref}`);
}

function assert(condition, message) {
  if (!condition) throw new Error(`self-test: ${message}`);
}

export function selfTest() {
  const ref = queueRef("package-repo-publish", "1234", "2", "release-linux-publish", "a".repeat(40));
  assert(
    ref.ref === "refs/heads/package-publish-queue/package-repo-publish/1234-2-release-linux-publish",
    "queue ref naming changed",
  );
  const parsed = parseQueueRef(ref.ref, "package-repo-publish");
  assert(parsed.runId === 1234 && parsed.attempt === 2 && parsed.job === "release-linux-publish", "queue ref parsing failed");
  assert(parseQueueRef("refs/heads/package-publish-queue/other/1-1-x", "package-repo-publish") === null, "foreign queue ref accepted");
  const ordered = orderQueueRefs([
    { runId: 200, attempt: 1, job: "b", ref: "b" },
    { runId: 100, attempt: 2, job: "a", ref: "a2" },
    { runId: 100, attempt: 1, job: "z", ref: "a1" },
  ]);
  assert(ordered.map((entry) => entry.ref).join(",") === "a1,a2,b", "queue ordering is not oldest-first");
  const owner = parseOwnerMessage(
    `package-publish-owner\n${JSON.stringify({ name: "package-repo-publish", runId: 2, attempt: 1, job: "publish", ref: ref.ref, released: false })}`,
  );
  assert(owner && owner.runId === 2 && owner.job === "publish" && owner.released === false, "owner commit message parsing failed");
  assert(parseOwnerMessage("not json") === null, "invalid owner message accepted");
  assert(ownerRef("package-repo-publish") === "refs/heads/package-publish-queue/owner/package-repo-publish", "owner branch naming changed");
  console.log("self-test: ok");
}

async function main() {
  try {
    const argv = process.argv.slice(2);
    if (argv.length === 1 && argv[0] === "--self-test") {
      selfTest();
      return;
    }
    const args = parseArgs(argv);
    if (args.help) {
      console.log(
        "usage: publish-queue.mjs acquire|release --name QUEUE [--timeout SECONDS] [--poll SECONDS]\n" +
          "       publish-queue.mjs --self-test",
      );
      return;
    }
    if (args.command === "acquire") {
      await acquire(args);
      return;
    }
    if (args.command === "release") {
      await release(args);
      return;
    }
    fail("command must be acquire or release");
  } finally {
    cleanupGitWork();
  }
}

if (import.meta.filename === process.argv[1]) {
  main().catch((error) => {
    console.error(`publish-queue: ${error.message}`);
    process.exit(1);
  });
}
