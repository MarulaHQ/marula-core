# The CI sccache bucket

`marula-ci-sccache` is the R2 bucket behind `SCCACHE_BUCKET` in
`.github/workflows/ci.yml` and `.github/workflows/release-installer.yml`. It
holds sccache objects for the test shards and the release builds, on Standard
storage.

sccache objects are immutable and content-addressed, and sccache keeps no index
of what a future build might ask for. An object is never superseded: a new build
writes new keys beside the old ones, and an object written for an old tag stays
valid for that tag. A remote backend evicts nothing, so the only deletion cut is
age, applied per key prefix.

## Policy

| Rule | Prefix | Expiry |
|---|---|---|
| CI test cache | `sccache/linux-x64` | 14 days |
| PR preview builds | `sccache/release-<os>-<arch>-preview` | 7 days |
| Tagged release builds | `sccache/release-<os>-<arch>-release` | 30 days |
| Incomplete multipart uploads | all | 7 days |

`<os>-<arch>` is one of `macos-arm64`, `linux-x64`, `linux-arm64` and
`windows-x64`, mirroring the `build` matrix in `release-installer.yml`, and the
ref-type suffixes are `preview` and `release`, taken from that workflow's
expression. Windows is listed although sccache is switched off there, so turning
it on later cannot create objects with no expiry rule. The ref type is the last
segment of the prefix and R2 lifecycle matches prefixes, not suffixes, so each
platform and ref type gets its own rule.

`scripts/r2-sccache-lifecycle.sh` owns the set. It writes the whole lifecycle
configuration in one call, so applying it is idempotent and cannot leave a stale
rule behind.

```sh
scripts/r2-sccache-lifecycle.sh check   # read-only; exit 1 when the bucket drifts
scripts/r2-sccache-lifecycle.sh apply   # set the rules, then check
```

Both halves need `wrangler` on `PATH`, authenticated against the account that
owns the bucket. The day counts and the bucket name are environment variables.
The platform list and both prefixes are read from the workflow files, so a
platform added to the matrix gets a rule without editing the script. If a
platform is removed from the matrix, its existing objects stop matching a rule:
delete that prefix. The matrix is the policy.

## Why the windows differ

The two workflows do different jobs with the same bucket, and the prefix already
separates them: `release-installer.yml` writes `...-${ref_type == 'tag' ?
'release' : 'preview'}`. A tag build cannot read a pull request's objects by
design, so its cache only ever hits an earlier tag.

Tags are uneven: the public release history shows clusters of tags followed by
gaps of a week or more. A window shorter than a gap starts the tag leg cold, so
release objects keep thirty days to cover a quiet stretch.

A tag invalidates nothing by itself. Between two tags, dependency crates with an
unchanged `Cargo.lock` hit, workspace crates whose sources changed miss, and a
toolchain bump changes the compiler in every Rust key at once.

Preview objects are the disposable half. They exist to make the next build of
the same pull request cheap, and a week covers that. The test cache serves every
shard on every push, so it keeps two weeks.

## The free tier

The free tier is 10 GB-month of Standard storage. A release build of this
workspace writes far more unique objects than that, so a cache with a usable
working set is billable. Storage is billed on the daily peak averaged over the
month, which one large release day is enough to move, and a window short enough
to fit 10 GB would be shorter than the gap between builds that could reuse an
object.

For reference, 100 GB of Standard storage costs about $1.50/month at list price,
with the first 10 GB free. Operations and egress are not the cost driver;
storage is.

## Why not Infrequent Access

Infrequent Access storage saves a third of the storage price but adds $0.01/GB
retrieval and a 30-day minimum storage duration. A cache is read on every build,
so the retrieval charge would exceed the storage saving within days.

## Reading the bucket

```sh
wrangler r2 bucket info marula-ci-sccache     # size, object count, storage class
wrangler r2 bucket lifecycle list marula-ci-sccache
```

Cloudflare applies a changed lifecycle to existing objects within about 24
hours, so size does not drop the moment a shorter rule is applied. Deleted
cache objects cost a rebuild, never correctness: sccache regenerates them from
the sources.
