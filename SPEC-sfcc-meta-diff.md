# SPEC — sfcc-meta-diff

Compare the SFCC metadata of two git refs and flag the changes that break
existing data or the code that reads it — the CI gate for destructive metadata
changes in a PR. The third of the `meta-*` family, after `meta-ref`.

## Where it lives

- New workspace crate `crates/sfcc-meta-diff`, binary `sfcc-meta-diff`.
- Depends on `isml_lsp`: `Metadata` (`default` + `absorb_ref` to read a ref
  without checkout, `scan` for the working tree) and `type_ids` / `attributes_of`
  / `attribute` / `knows` / `is_loaded`. Additive; no edits to existing crates.

## What it does (v1 slice)

`sfcc-meta-diff --base <ref>` compares the working tree's metadata against the
base ref's and flags the destructive changes. `--head <ref>` compares two refs
instead of the working tree.

| rule | fires on |
|---|---|
| `attribute-deleted` | an attribute in base, gone in head (head still extends the type) |
| `type-changed` | the value type differs |
| `now-mandatory` | the mandatory flag went false → true |
| `enum-value-removed` | an enum value present in base, gone in head |

Non-destructive changes pass: a new attribute, a widened enum, a type the head
drops entirely (a bigger, deliberate act this tool does not second-guess).

## Output

- **Human**: rule and message per change; a note when the base ref carries no
  metadata, so "no destructive changes" is not mistaken for "the base was read".
- **`--json`**; exit non-zero on any destructive change, to gate a PR or CI.

## Constraints (hard)

- Additive; `isml_lsp` consumed as a library. A finding names schema ids and
  counts — never an attribute value or a code literal. Nothing about any one
  project is hardcoded; the refs and metadata are discovered at runtime.

## Later (phase 2)

- **Delta Site Import**: generate the minimal XML/ZIP of what changed between the
  refs, to upload only the delta.
- Cross-check a deletion against code: an attribute deleted *and* still referenced
  is higher severity — pairs with `sfcc-meta-ref`.
