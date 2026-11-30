# ADR 0036: Run the web and UI lint gate on Oxlint

**Date:** 2026-11-30
**Status:** Accepted
**Ruling:** `apps/web` and `packages/ui` lint with Oxlint. Oxlint parses
TypeScript itself, so no JavaScript linter package in the gate loads the
`typescript` compiler API and no TypeScript major can block it again.
`@shadcn/lint` keeps its six rules and exact options through Oxlint's
`jsPlugins` path. `native` stays on ESLint because its rule set is
ESLint-bound and it pins TypeScript 6.

## Context

PR #205 moves the workspace from TypeScript 5.9.3 to 7.0.2. TS 7 is the native
(Go) compiler rewrite. `typescript-eslint@8.74.0` drives the old compiler API
and refuses the version outright: its `typescript-estree` declares
`SUPPORTED_TYPESCRIPT_VERSIONS = ">=4.8.4 <6.1.0"` and `typescript-eslint`'s
entry point throws `typescript-eslint does not support TS 7.0.` The
`Web — lint · types · test` job fails at `pnpm turbo run lint` before typecheck
or tests run.

The repository never used type-aware linting. There is no
`parserOptions.project` or `projectService` in any config, so
`typescript-eslint` was present only to parse `.ts`/`.tsx` and host its
syntactic recommended rules. That is a compiler-API dependency for a parsing
job.

The 2026-09-21 decision in the ESLint config this migration removes chose ESLint
over Oxlint because Oxlint's JS plugin API was alpha and the repo had no
Oxlint anywhere. Two things changed:

- Oxlint 1.80 added the JS-plugin host; 1.95.0 is the version pinned here. It
  parses TypeScript natively and does not import the `typescript` package.
- Oxlint ships the React Compiler rule family the `eslint-plugin-react-hooks`
  v7 recommended set enables, plus classic `react/exhaustive-deps` and
  `react/rules-of-hooks`.

`@shadcn/lint` 0.2.5 documents the Oxlint path (`jsPlugins` plus
`settings.shadcn`, Oxlint ≥ 1.80), and both of its ESLint peers are optional,
so the ESLint path can be removed without a dangling peer.

## Decision

- `apps/web` and `packages/ui` run Oxlint 1.95.0. Their `lint` scripts keep
  the same file scope: `oxlint .` and `oxlint src tests`.
- Config lives in `apps/web/.oxlintrc.json` and `packages/ui/.oxlintrc.json`. Both
  turn the `correctness` category **off** and name every rule explicitly, so
  the gate cannot grow or lose rules through a category default. Severities are
  copied from the resolved ESLint config: 2 → `error`, 1 → `warn`.
- `apps/web` loads `@shadcn/lint` through `jsPlugins` and passes the same
  `settings.shadcn` (`componentImports`, `ignoreImports`, `mergeFunctions`,
  `note`). The six rules keep their severities and options; the three carve-out
  file sets stay overrides; `no-restricted-imports` keeps the same `paths` and
  `patterns`.
- `packages/ui` maps `@eslint/js` recommended, `typescript-eslint` recommended,
  and `eslint-plugin-react-hooks` recommended onto Oxlint's `eslint`,
  `typescript` and `react` plugins. The `@typescript-eslint/no-unused-vars`
  options carry over to `no-unused-vars`: `argsIgnorePattern` and
  `varsIgnorePattern` are `^_`, and `reportVarsOnlyUsedAsTypes` stays on so a
  value used only as a type is still reported.
- The Oxlint version is pinned exactly (`1.95.0`). 1.96.0 was published on the
  day this migration ran; the repository's `minimumReleaseAge` policy rejected it,
  and pinning the week-old release keeps the supply-chain control intact
  instead of adding twenty exclusion entries.
- `native` stays on ESLint. Its `eslint-config-expo` rule set has no Oxlint
  host, and `native` pins `typescript@^6.0.3`, inside typescript-eslint's
  supported range, so it never meets the TS 7 block.
- One lint runtime per package in the merge gate: ESLint is removed from
  `apps/web` and `packages/ui`, and Oxlint is not added to `native`.

## Rule parity

`status` is `ported` (same rule name, native implementation), `equivalent`
(same intent, different rule id or implementation), `lost` (no host), or `new`
(enabled with no ESLint counterpart). There are no `new` rows because the
category defaults are off.

### `packages/ui` (85 rules)

| Rule | Source config | Old severity | Oxlint rule | Oxlint severity | Status |
| --- | --- | --- | --- | --- | --- |
| `for-direction` | @eslint/js recommended | error | `for-direction` | error | ported |
| `no-async-promise-executor` | @eslint/js recommended | error | `no-async-promise-executor` | error | ported |
| `no-case-declarations` | @eslint/js recommended | error | `no-case-declarations` | error | ported |
| `no-compare-neg-zero` | @eslint/js recommended | error | `no-compare-neg-zero` | error | ported |
| `no-cond-assign` | @eslint/js recommended | error | `no-cond-assign` | error | ported |
| `no-constant-binary-expression` | @eslint/js recommended | error | `no-constant-binary-expression` | error | ported |
| `no-constant-condition` | @eslint/js recommended | error | `no-constant-condition` | error | ported |
| `no-control-regex` | @eslint/js recommended | error | `no-control-regex` | error | ported |
| `no-debugger` | @eslint/js recommended | error | `no-debugger` | error | ported |
| `no-delete-var` | @eslint/js recommended | error | `no-delete-var` | error | ported |
| `no-dupe-else-if` | @eslint/js recommended | error | `no-dupe-else-if` | error | ported |
| `no-duplicate-case` | @eslint/js recommended | error | `no-duplicate-case` | error | ported |
| `no-empty` | @eslint/js recommended | error | `no-empty` | error | ported |
| `no-empty-character-class` | @eslint/js recommended | error | `no-empty-character-class` | error | ported |
| `no-empty-pattern` | @eslint/js recommended | error | `no-empty-pattern` | error | ported |
| `no-empty-static-block` | @eslint/js recommended | error | `no-empty-static-block` | error | ported |
| `no-ex-assign` | @eslint/js recommended | error | `no-ex-assign` | error | ported |
| `no-extra-boolean-cast` | @eslint/js recommended | error | `no-extra-boolean-cast` | error | ported |
| `no-fallthrough` | @eslint/js recommended | error | `no-fallthrough` | error | ported |
| `no-global-assign` | @eslint/js recommended | error | `no-global-assign` | error | ported |
| `no-invalid-regexp` | @eslint/js recommended | error | `no-invalid-regexp` | error | ported |
| `no-irregular-whitespace` | @eslint/js recommended | error | `no-irregular-whitespace` | error | ported |
| `no-loss-of-precision` | @eslint/js recommended | error | `no-loss-of-precision` | error | ported |
| `no-misleading-character-class` | @eslint/js recommended | error | `no-misleading-character-class` | error | ported |
| `no-nonoctal-decimal-escape` | @eslint/js recommended | error | `no-nonoctal-decimal-escape` | error | ported |
| `no-octal` | @eslint/js recommended | error | — | — | lost |
| `no-prototype-builtins` | @eslint/js recommended | error | `no-prototype-builtins` | error | ported |
| `no-regex-spaces` | @eslint/js recommended | error | `no-regex-spaces` | error | ported |
| `no-self-assign` | @eslint/js recommended | error | `no-self-assign` | error | ported |
| `no-shadow-restricted-names` | @eslint/js recommended | error | `no-shadow-restricted-names` | error | ported |
| `no-sparse-arrays` | @eslint/js recommended | error | `no-sparse-arrays` | error | ported |
| `no-unassigned-vars` | @eslint/js recommended | error | `no-unassigned-vars` | error | ported |
| `no-unexpected-multiline` | @eslint/js recommended | error | `no-unexpected-multiline` | error | ported |
| `no-unsafe-finally` | @eslint/js recommended | error | `no-unsafe-finally` | error | ported |
| `no-unsafe-optional-chaining` | @eslint/js recommended | error | `no-unsafe-optional-chaining` | error | ported |
| `no-unused-labels` | @eslint/js recommended | error | `no-unused-labels` | error | ported |
| `no-unused-private-class-members` | @eslint/js recommended | error | `no-unused-private-class-members` | error | ported |
| `no-useless-assignment` | @eslint/js recommended | error | `no-useless-assignment` | error | ported |
| `no-useless-backreference` | @eslint/js recommended | error | `no-useless-backreference` | error | ported |
| `no-useless-catch` | @eslint/js recommended | error | `no-useless-catch` | error | ported |
| `no-useless-escape` | @eslint/js recommended | error | `no-useless-escape` | error | ported |
| `preserve-caught-error` | @eslint/js recommended | error | `preserve-caught-error` | error | ported |
| `require-yield` | @eslint/js recommended | error | `require-yield` | error | ported |
| `use-isnan` | @eslint/js recommended | error | `use-isnan` | error | ported |
| `valid-typeof` | @eslint/js recommended | error | `valid-typeof` | error | ported |
| `no-var` | typescript-eslint recommended (core replacement) | error | `no-var` | error | equivalent |
| `prefer-const` | typescript-eslint recommended (core replacement) | error | `prefer-const` | error | equivalent |
| `prefer-rest-params` | typescript-eslint recommended (core replacement) | error | `prefer-rest-params` | error | equivalent |
| `prefer-spread` | typescript-eslint recommended (core replacement) | error | `prefer-spread` | error | equivalent |
| `@typescript-eslint/ban-ts-comment` | typescript-eslint recommended | error | `typescript/ban-ts-comment` | error | equivalent |
| `@typescript-eslint/no-array-constructor` | typescript-eslint recommended | error | `eslint/no-array-constructor` | error | equivalent |
| `@typescript-eslint/no-duplicate-enum-values` | typescript-eslint recommended | error | `typescript/no-duplicate-enum-values` | error | equivalent |
| `@typescript-eslint/no-empty-object-type` | typescript-eslint recommended | error | `typescript/no-empty-object-type` | error | equivalent |
| `@typescript-eslint/no-explicit-any` | typescript-eslint recommended | error | `typescript/no-explicit-any` | error | equivalent |
| `@typescript-eslint/no-extra-non-null-assertion` | typescript-eslint recommended | error | `typescript/no-extra-non-null-assertion` | error | equivalent |
| `@typescript-eslint/no-misused-new` | typescript-eslint recommended | error | `typescript/no-misused-new` | error | equivalent |
| `@typescript-eslint/no-namespace` | typescript-eslint recommended | error | `typescript/no-namespace` | error | equivalent |
| `@typescript-eslint/no-non-null-asserted-optional-chain` | typescript-eslint recommended | error | `typescript/no-non-null-asserted-optional-chain` | error | equivalent |
| `@typescript-eslint/no-require-imports` | typescript-eslint recommended | error | `typescript/no-require-imports` | error | equivalent |
| `@typescript-eslint/no-this-alias` | typescript-eslint recommended | error | `typescript/no-this-alias` | error | equivalent |
| `@typescript-eslint/no-unnecessary-type-constraint` | typescript-eslint recommended | error | `typescript/no-unnecessary-type-constraint` | error | equivalent |
| `@typescript-eslint/no-unsafe-declaration-merging` | typescript-eslint recommended | error | `typescript/no-unsafe-declaration-merging` | error | equivalent |
| `@typescript-eslint/no-unsafe-function-type` | typescript-eslint recommended | error | `typescript/no-unsafe-function-type` | error | equivalent |
| `@typescript-eslint/no-unused-expressions` | typescript-eslint recommended | error | `eslint/no-unused-expressions` | error | equivalent |
| `@typescript-eslint/no-unused-vars` | typescript-eslint recommended | error | `eslint/no-unused-vars` | error | equivalent |
| `@typescript-eslint/no-wrapper-object-types` | typescript-eslint recommended | error | `typescript/no-wrapper-object-types` | error | equivalent |
| `@typescript-eslint/prefer-as-const` | typescript-eslint recommended | error | `typescript/prefer-as-const` | error | equivalent |
| `@typescript-eslint/prefer-namespace-keyword` | typescript-eslint recommended | error | `typescript/prefer-namespace-keyword` | error | equivalent |
| `@typescript-eslint/triple-slash-reference` | typescript-eslint recommended | error | `typescript/triple-slash-reference` | error | equivalent |
| `react-hooks/rules-of-hooks` | react-hooks recommended | error | `react/rules-of-hooks` | error | equivalent |
| `react-hooks/exhaustive-deps` | react-hooks recommended | warn | `react/exhaustive-deps` | warn | equivalent |
| `react-hooks/static-components` | react-hooks recommended | error | `react/static-components` | error | equivalent |
| `react-hooks/use-memo` | react-hooks recommended | error | `react/use-memo` | error | equivalent |
| `react-hooks/preserve-manual-memoization` | react-hooks recommended | error | `react/preserve-manual-memoization` | error | equivalent |
| `react-hooks/incompatible-library` | react-hooks recommended | warn | `react/incompatible-library` | warn | equivalent |
| `react-hooks/immutability` | react-hooks recommended | error | `react/immutability` | error | equivalent |
| `react-hooks/globals` | react-hooks recommended | error | `react/globals` | error | equivalent |
| `react-hooks/refs` | react-hooks recommended | error | `react/refs` | error | equivalent |
| `react-hooks/set-state-in-effect` | react-hooks recommended | error | `react/set-state-in-effect` | error | equivalent |
| `react-hooks/error-boundaries` | react-hooks recommended | error | `react/error-boundaries` | error | equivalent |
| `react-hooks/purity` | react-hooks recommended | error | `react/purity` | error | equivalent |
| `react-hooks/set-state-in-render` | react-hooks recommended | error | `react/set-state-in-render` | error | equivalent |
| `react-hooks/unsupported-syntax` | react-hooks recommended | warn | `react/unsupported-syntax` | warn | equivalent |
| `react-hooks/config` | react-hooks recommended | error | — | — | lost |
| `react-hooks/gating` | react-hooks recommended | error | — | — | lost |

### `apps/web` (7 rules)

| Rule | Source config | Old severity | Oxlint rule | Oxlint severity | Status |
| --- | --- | --- | --- | --- | --- |
| `shadcn/no-raw-colors` | @shadcn/lint | error | `shadcn/no-raw-colors` | error | ported |
| `shadcn/no-restyle` | @shadcn/lint | error | `shadcn/no-restyle` | error | ported |
| `shadcn/no-inline-styles` | @shadcn/lint | warn | `shadcn/no-inline-styles` | warn | ported |
| `shadcn/no-arbitrary-values` | @shadcn/lint | warn | `shadcn/no-arbitrary-values` | warn | ported |
| `shadcn/no-unknown-classes` | @shadcn/lint | error | `shadcn/no-unknown-classes` | error | ported |
| `shadcn/require-static-classes` | @shadcn/lint | warn | `shadcn/require-static-classes` | warn | ported |
| `no-restricted-imports` | apps/web import policy | error | `no-restricted-imports` | error | ported |

### The three lost rules, named

- **`no-octal`** (error, `@eslint/js`). Oxlint has no implementation. The loss
  is nil in practice: `.ts`/`.tsx` files are ES modules, where legacy octal
  literals are a parse error that Oxlint's parser raises before any rule runs.
  Follow-up: none needed; re-check only if this repo ever lints a script
  context.
- **`react-hooks/config`** (error). This rule validates the ESLint plugin's own
  options object, not source code. Oxlint has no plugin-options surface to
  validate and produces no source findings from it. Follow-up: none.
- **`react-hooks/gating`** (error). Same shape: it validates the React Compiler
  gating-mode plugin configuration, not source code. No source findings.
  Follow-up: none if the repo never adopts compiler gating through an ESLint
  config; revisit if it does.

No rule was downgraded, and no blanket disable was added. The two off-by-default
`eslint-disable` directives that Oxlint reports as unused were already reported
as unused by ESLint (36 warnings in both runs).

## Rejected alternatives

- **Stay on ESLint and pin TypeScript <6.1.** Keeps the compiler-API coupling
  and converts every future TypeScript major into a lint-gate incident. It also
  blocks #205 by policy rather than by need.
- **Biome.** Fast and TypeScript-independent, but it has no JS-plugin host, so
  `@shadcn/lint` cannot run. Dropping the six token rules would weaken the gate.
- **Hybrid (Oxlint plus ESLint for `@shadcn/lint`).** Two runtimes in the merge
  gate, two configs to keep in sync, and the ESLint half still drags
  `typescript-eslint` in. Rejected on the one-runtime constraint.
- **Migrate `native` too.** `eslint-config-expo` is an ESLint rule set with no
  Oxlint equivalent; reproducing it by hand would be a larger parity surface
  than the TS 7 block it would avoid, and `native` pins TS 6.

## Consequences

- The lint gate no longer imports any package that checks the installed
  TypeScript version. The TypeScript 7 proof installs
  `typescript@7.0.2` in `apps/web` and `packages/ui`, runs
  `pnpm turbo run lint`, and gets 5 successful tasks and 0 errors.
- Lint is faster on the same tree: `packages/ui` 4.15s → 0.58s,
  `apps/web` 6.75s → 1.51s (measured on this machine, warm cache).
- `apps/web` findings are unchanged at `file:line:rule`: 2795
  `no-arbitrary-values`, 2207 `no-inline-styles`, 32 `require-static-classes`,
  and 36 unused-directive warnings, 5070 total before and after.
- `packages/ui` stays at 0 findings. Probes confirm `no-unused-vars` (with the
  `^_` ignores), `react/refs`, and `react/set-state-in-effect` fire at error.
- `@shadcn/lint` probes at the same severities: raw hex → `no-arbitrary-values`
  warn (and `no-raw-colors` error for a raw palette class), off-token class →
  `no-arbitrary-values` warn, unknown class → `no-unknown-classes` error,
  restyle → `no-restyle` error, and `@phosphor-icons/react` plus a deep kit path
  → `no-restricted-imports` error. `eslint-disable-next-line` suppresses a
  shadcn finding, as it did under ESLint.
- Configs are JSONC, so they load on every Node version the repository
  supports (`docs/install-from-source.md` names Node 22 or 24). No TypeScript
  loader or type-stripping runtime is required.
- Oxlint's JS-plugin API is still labelled alpha and is outside semver. The
  exact Oxlint pin and the shadcn probe set in the evidence are what make a
  future bump reviewable.

## Rollback

Revert the commit. The ESLint configs are in git history at the parent commit,
and the removed devDependencies come back with `pnpm install`. No product code,
schema, or runtime behaviour changed in this migration, so rollback has no data
or deploy step.
