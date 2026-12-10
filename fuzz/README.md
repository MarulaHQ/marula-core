# Fuzz targets

Three targets cover the edges where outside bytes reach the product:

| Target | Entry point | What it drives |
| --- | --- | --- |
| `import_parsers` | `core_domain::import_core` | `parse_csv_chunk`, `parse_json_chunk` and `build_specs` across all eight entity kinds |
| `webhook_receiver` | `core_domain::webhooks` | `t=…,v1=…` framing, the acceptance window, the MAC, and the envelope decode |
| `attachment_sniffing` | `core_domain::attachments` | extension, magic bytes and declared content type when they disagree |

Plugin ABI and plugin wire decoding are out of scope: that surface has its own conformance suite.

## Run one target

```bash
scripts/fuzz.sh import_parsers            # five minutes
FUZZ_SECONDS=60 scripts/fuzz.sh webhook_receiver
```

The script reads the dated nightly from `rust-toolchain.toml` in this directory, so the pin lives in one place. It needs `cargo-fuzz`:

```bash
cargo install cargo-fuzz --locked
```

The same targets run on a schedule, never on a pull request: `.github/workflows/fuzz.yml` runs each for at most five minutes and uploads `fuzz/artifacts/<target>/` when one fails.

## Corpus layout

Seeds live in `corpus/<target>/` and are committed. A crashing input found locally or in CI becomes a seed too: copy `artifacts/<target>/<crash-…>` into `corpus/<target>/` before the fix lands, so the regression cannot return.

`import_parsers` reads the file as both CSV text and JSON bytes. The other two use NUL-separated fields, which keeps a seed readable in an editor:

- `webhook_receiver`: `signature_header \0 body \0 secret \0 now_unix \0 tolerance_secs`
- `attachment_sniffing`: `filename \0 declared_content_type \0 total_size \0 head`

`now_unix` and `tolerance_secs` default to `0` and `REPLAY_TOLERANCE_SECS`; `total_size` defaults to the input length.
