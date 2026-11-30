# SPEC — sfcc-quota-guard

A fast, static detector of SFCC cartridge code patterns that blow API quotas or
degrade request latency. Reports ranked findings with `file:line`, a rule id,
the execution context (storefront / hook / job), a severity and a fix hint.

Not a style linter and not a type checker — it looks only for a short, curated
set of patterns that have a direct, known cost in B2C Commerce.

## Where it lives

- New workspace crate `crates/sfcc-quota-guard`, one binary `sfcc-quota-guard`.
- Depends on the `isml_lsp` library (already built as `lib isml_lsp`). It reuses,
  does not reimplement:
  - `js.rs` — `Parsed::new(path, text)` (tree-sitter JS/`.ds`, and JS extracted
    from `.isml` via `template_code`), `Script` for the walked AST.
  - `types.rs` — `Types::of(node) -> Option<"dw.catalog.ProductMgr">`, so a rule
    fires on the *resolved* receiver type, not on a name match.
  - `api.rs` — the `dw.*` API index, to know which classes are `*Mgr` and which
    members are queries vs. plain getters.
  - `cartridgepath.rs` / `workspace.rs` / `resolve.rs` — to discover cartridges
    and classify a file's execution context.
- CLI with `clap`, `main.rs` in the style of `log-diff` / `sfcc-upload`.

## Constraints (hard)

### Break nothing that `sfcc-eu` already uses

- **Additive only.** A new workspace member and a new binary. No edits to the
  behaviour or public signatures of `isml-lsp`, `sfcc-core`, `log-diff`,
  `sfcc-upload`, `sfcc-tui`, `sfcc-dap`; no version bumps to any of them.
- `isml_lsp` is consumed as a library — all its modules are already `pub`. If an
  internal method must be reached, only **widen** its visibility to `pub`; never
  change a signature or behaviour. Any such widening is called out in the PR.
- Existing CI jobs are left untouched; a new `sfcc-quota-guard` job is added next
  to them. The new crate must compile cleanly in the workspace so that building
  the other crates (and CI for them) is unaffected.

### Leak nothing sensitive; stay project-agnostic

- Reads **source code only**. The sole configuration read is cartridge *order*,
  through isml_lsp's `from_dw_json`, which already drops every key but
  `cartridge` (the rest are credentials). `dw.json` is never parsed directly.
- Findings carry identifiers, member paths and `file:line` **only** — never the
  *value* of a string or number literal. A hardcoded token, a hostname or a test
  datum cannot appear in human output or in `--json`.
- Nothing about any one project is hardcoded: no brand cartridge names, no
  site ids. The cartridge path is discovered at runtime and the rules target the
  standard `dw.*` API, so any SFCC checkout can run it.
- Test fixtures use invented values (per CONTRIBUTING).

## Inputs

- Positional paths (files or dirs). Default: the workspace cartridges.
- `--changed-only` — restrict to files in the working-tree `git diff` (plus
  staged), the same primitive `--changed-only` the lint should gate a commit on.
- Reads `cartridge_path` the way isml-lsp does (settings → `site.xml` → `dw.json`
  → metadata ref) only to classify context; it never needs a live instance.

## Execution context

Each file is classified so the same pattern can carry a different severity:

- **storefront** — runs on the request thread: controllers (`cartridge/controllers/`),
  templates (`cartridge/templates/`), and scripts reached from them (SFRA hooks
  on the request path).
- **hook** — OCAPI/SCAPI hooks and SFRA middleware registered in `package.json`
  `hooks`.
- **job** — job step scripts / `steptypes.json` entries.
- **unknown** — fall back to the pattern's base severity.

v1 may classify by path heuristics first; wiring `hooks.json` / `steptypes.json`
precisely is a follow-up.

## Rules (v1)

Each rule is `{ id, matcher, base severity, context modifier, message, fix }`.
"In a loop" means lexically inside a `for` / `for…of` / `while` / `do`, an
`.forEach`/`.map`/`.reduce` callback body, or an `<isloop>` (ISML).

| id                      | fires on                                                                                 | base  | storefront |
|-------------------------|------------------------------------------------------------------------------------------|-------|------------|
| `mgr-query-in-loop`     | a query method on a `dw.*.*Mgr` (receiver confirmed by `Types::of`) inside a loop         | warn  | **high**   |
| `service-call-in-loop`  | `…createService(…).call()` / a service handle `.call()` inside a loop                     | warn  | **high**   |
| `co-write-in-loop`      | `CustomObjectMgr.createCustomObject` / `.remove…` inside a loop                           | warn  | warn       |
| `transaction-in-loop`   | `dw.system.Transaction.wrap`/`begin` once per iteration (commit per item)                 | info  | warn       |
| `remote-include-in-loop`| `<isinclude url=…>` inside `<isloop>` (ISML)                                              | warn  | **high**   |
| `expensive-log-hot-path`| `Logger.debug/info` whose argument concatenates strings or calls `JSON.stringify`, not guarded by `isDebugEnabled()`, in storefront | info | warn |

- "Query method" is decided from `api.rs` where possible (a `*Mgr` member that
  returns a `dw.*` object or `SeekableIterator`), with a small curated allow/deny
  list for the known hot ones (`getProduct`, `queryProfiles`, `searchModel…`).
- A query inside a *doubly* nested loop escalates one severity level.

## Suppression

Inline, auditable, never silent:

```js
// quota-guard:allow mgr-query-in-loop reason="list bounded to 3 IDs from a SitePref"
var p = ProductMgr.getProduct(id);
```

- Must carry `reason="…"`. An `allow` without a reason is **ignored** — the
  finding is still reported, plus one `suppression-without-reason` meta-warning.
- ISML: `<iscomment>quota-guard:allow remote-include-in-loop reason="…"</iscomment>`
  on the line above the `<isinclude>`.

## Output

- **Human** (default): grouped by file, coloured by severity, each finding shows
  rule, severity, context, the costed explanation and the fix. Closes with a
  summary line — counts per severity, suppressed count, files scanned, timing.
  Messages follow the repo's plain, specific prose.
- **`--json`**: one array of `{ file, line, col, rule, severity, context,
  message, fix, suppressed }` for CI annotations and the MCP tool.
- **Exit code**: non-zero when any un-suppressed finding is at or above
  `--fail-on` (default `high`), so a git hook or CI job can gate on it.

## Surfaces (beyond v1)

The crate is the engine; these consume its `--json`:

1. Git hook (pre-push) — same install path as `sfcc-upload install-hook`.
2. CI job — annotate the PR diff.
3. isml-lsp diagnostics — surface findings in the editor as you type.
4. MCP tool `quota_check(paths)` — let an agent self-correct before uploading.

## Non-goals (v1)

- No cross-file dataflow. Analysis is intra-file AST + `isml_lsp` type inference.
- No autofix.
- No runtime/log correlation (that is `log-diff`'s and a future `sfcc-repro`'s job).

## Testing

- Fixture cartridges with known good/bad snippets (made-up values per
  CONTRIBUTING). One unit test per rule: snippet → expected findings, in the
  style of the `isml-lsp` tests.
- A `--changed-only` test over a temp git repo.

## Open questions

1. `--changed-only` baseline: working-tree diff only, or also `origin/main`
   merge-base when run in CI? Proposed default: working tree; `--since <ref>` to override.
2. Treating `.forEach`/`.map` callback bodies as loop bodies — confirm the AST
   walk in `js.rs` makes the callback body reachable as a loop context.
3. How precise to make context classification in v1 vs. path heuristics only.
