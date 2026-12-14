# `marula status`

`marula status` answers one question: what is installed here, and is it
healthy. It is read-only. It never writes, and it never makes a network call.

```sh
marula status --dir /srv/marula
marula status --dir /srv/marula --json
```

## What it reads

- `install.json`, when the directory has one.
- `marula.env` and `VERSION`, for an install that predates the record.
- The Compose project, for the services that are up.
- The descriptor, for the services the recorded shape should have up.

An install from before `install.json` is adopted for the report the same way
the mutating verbs adopt it. When `marula.env` names no shape, the report says
the expected set is unknown rather than calling the stack healthy from an empty
list.

## The output

```
Marula 0.9.0 at /srv/marula (split)
Health   healthy — 6 services

Install  recorded · compose · images registry · restart unless-stopped
Record   schema 1 · project marula
Compose  /srv/marula/deploy/docker-compose.yml
Services core-api, worker, web, postgres, garage, glitchtip

Run `marula update --check --manifest release.json` to see whether a newer release exists.
```

`Health` is one of four values: `healthy` (every recorded long-running service
is up), `needs repair` (some are up and some are not), `not running` (none are,
or Docker did not answer), and `no install here`. An adopted install with no
shape marker reports `running` and says the expected set is unknown.

## `--json`

```json
{
  "schema": "marula.status/1",
  "installed": {
    "source": "recorded",
    "dir": "/srv/marula",
    "profile": "split",
    "version": "0.9.0",
    "target": "compose",
    "images": "registry",
    "restart": "unless-stopped",
    "record": {
      "schema_version": 1,
      "compose_project": "marula",
      "compose_file": "/srv/marula/deploy/docker-compose.yml"
    }
  },
  "health": {
    "state": "healthy",
    "sentence": "healthy — 6 services",
    "services": ["core-api", "worker"],
    "expected": ["core-api", "worker"],
    "expected_known": true,
    "error": null
  },
  "error": null
}
```

The object carries the same `schema`, `plan`, `changes`, `keeps`, `manual` and
`error` keys as the other lifecycle verbs, so one reader handles every verb.
`plan`, `changes`, `keeps` and `manual` are `null` here: status proposes no
work. `installed` is `null` when the directory holds no install.

## Exit codes

- `0` — the report was printed, including "no install here".
- `2` — the directory holds a record this build cannot read, so status cannot
  answer. The reason is printed, and the JSON `error` names it.

## Related

- [`install-lifecycle.md`](install-lifecycle.md) is the contract for the four
  acts and the record they read.
- [`update.md`](update.md), [`repair.md`](repair.md),
  [`reconfigure.md`](reconfigure.md) and [`uninstall.md`](uninstall.md) are the
  verbs that change what status reports.
