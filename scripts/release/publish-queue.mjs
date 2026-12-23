#!/usr/bin/env node
/**
 * publish-queue.mjs — a durable publication queue held in Git refs.
 *
 * GitHub Actions keeps one running and one pending job per concurrency group,
 * so a third package-bearing release replaces the pending one. This queue
 * stores one ref per waiting publisher under a branch namespace and one
 * atomically claimed owner tag. The lowest waiting ref may claim ownership;
 * ownership itself is what grants a publication turn, so a later-arriving
 * lower-numbered run waits for the current owner to release. Released or
 * failed runs leave no permanent state: stale waiting refs and owner tags are
 * removed once their workflow run has completed.
 *
 *   node scripts/release/publish-queue.mjs acquire --name package-repo-publish
 *   node scripts/release/publish-queue.mjs release --name package-repo-publish
 *   node scripts/release/publish-queue.mjs --self-test
 *
 * The caller supplies GH_TOKEN, GH_REPO, GITHUB_RUN_ID, GITHUB_RUN_ATTEMPT and
 * GITHUB_JOB through the Actions environment.
 */
const BASE = "package-publish-queue";
const DEFAULT_POLL_SECONDS = 10;
const DEFAULT_TIMEOUT_SECONDS = 900;

function fail(message) {
  throw new Error(message);
}

function safeJob(job) {
  return job.replace(/[^A-Za-z0-9._-]/g, "-");
}

function ownerTag(name) {
  return `package-publish-owner-${name}`;
}

function ownerRef(name) {
  return `refs/tags/${ownerTag(name)}`;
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
      typeof info.ref !== "string"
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
    ref = await github(`/git/ref/tags/${ownerTag(name)}`);
  } catch (error) {
    if (error.status === 404) return null;
    throw error;
  }
  const tagSha = ref.object?.sha;
  if (!tagSha) fail(`owner ref ${ownerRef(name)} carries no object sha`);
  let tagObject;
  try {
    tagObject = await github(`/git/tags/${tagSha}`);
  } catch (error) {
    if (error.status === 404) return { invalid: true, tagSha };
    throw error;
  }
  const info = parseOwnerMessage(tagObject.message);
  if (!info || info.name !== name) return { invalid: true, tagSha };
  return { ...info, tagSha };
}

async function claimOwner(own) {
  const payload = {
    name: own.name,
    runId: own.runId,
    attempt: own.attempt,
    job: own.job,
    ref: own.ref,
  };
  const tag = await github("/git/tags", {
    method: "POST",
    body: {
      tag: ownerTag(own.name),
      message: `package-publish-owner\n${JSON.stringify(payload)}`,
      object: own.sha,
      type: "commit",
    },
  });
  try {
    await github("/git/refs", {
      method: "POST",
      body: { ref: ownerRef(own.name), sha: tag.sha },
    });
    return true;
  } catch (error) {
    if (error.status === 422) return false;
    throw error;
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
    if (owner) {
      if (!owner.invalid && isOwnOwner(owner, own)) {
        console.log(`acquired publication turn: ${own.ref}`);
        return;
      }
      if (!owner.invalid && (await runIsActive(owner.runId))) {
        await waitFor(`${ownerRef(own.name)} held by run ${owner.runId}`);
        continue;
      }
      console.log(`removing stale owner ${ownerRef(own.name)}`);
      await deleteRef(ownerRef(own.name));
      continue;
    }

    if (await claimOwner(own)) {
      console.log(`acquired publication turn: ${own.ref}`);
      return;
    }
    console.log(`${ownerRef(own.name)} was claimed concurrently; rechecking`);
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
  if (owner && !owner.invalid && isOwnOwner(owner, own)) {
    await deleteRef(ownerRef(own.name));
    console.log(`released publication owner ${ownerRef(own.name)}`);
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
    `package-publish-owner\n${JSON.stringify({ name: "package-repo-publish", runId: 2, attempt: 1, job: "publish", ref: ref.ref })}`,
  );
  assert(owner && owner.runId === 2 && owner.job === "publish", "owner tag message parsing failed");
  assert(parseOwnerMessage("not json") === null, "invalid owner message accepted");
  assert(ownerRef("package-repo-publish") === "refs/tags/package-publish-owner-package-repo-publish", "owner tag naming changed");
  console.log("self-test: ok");
}

async function main() {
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
}

if (import.meta.filename === process.argv[1]) {
  main().catch((error) => {
    console.error(`publish-queue: ${error.message}`);
    process.exit(1);
  });
}
