# SPEC — sfcc-meta-ref

The cross-reference between SFCC code and the metadata XML. Two faces:

- **`check`** — **broken** references (code names a custom attribute or site
  preference the metadata does not define, on a type the metadata *does* extend)
  and, later, **dead** metadata (defined, referenced nowhere).
- **`find <attribute>`** — every place a custom attribute is used (a later slice).

This is the in-house answer to the gap PR #18 (LemMinX) tried to fill: validating
metadata usage, with no foreign language server and no XSDs.

## Where it lives

- New workspace crate `crates/sfcc-meta-ref`, one binary `sfcc-meta-ref`.
- Depends on the `isml_lsp` library. It reuses, does not reimplement:
  - `metadata.rs` — `Metadata::scan(roots)` / `absorb_ref(roots, ref)`, and
    `knows(type)`, `attribute(type, id)`, `attributes_of(type)`, `is_loaded()`.
  - `custom.rs` — `accesses(line)` (every `x.custom.y`, with the candidate object
    types and the attribute offset) and `preferences(line)`
    (`getCustomPreferenceValue('x')` → `SitePreferences`).
- Additive only: no edits to any existing crate beyond the workspace member and
  the CI/release lists.

## The conservative rule (why it will not cry wolf)

The metadata in a checkout is partial, so absence is not proof of a typo. Three
gates, all from `isml_lsp`:

1. If `metadata.is_loaded()` is false — no metadata XML found at all — report
   **nothing**. An unknown attribute and an absent schema look identical.
2. If the metadata never mentions a referenced type (`!knows(type)`), skip it.
3. A reference is **broken** only when the metadata extends at least one of the
   receiver's candidate types *and* none of those known types defines the
   attribute. An ambiguous receiver (e.g. `paymentInstrument` → order's or
   customer's) is fine if either known type has it.

Typing comes from `custom.rs`'s receiver-name heuristic — the same one isml-lsp
uses for `.custom.` completion — so a receiver it cannot place yields nothing.
AST-precise typing via `Types::of` is a later refinement.

## Rules (v1 slice)

| id                        | fires on                                                                 |
|---------------------------|--------------------------------------------------------------------------|
| `broken-custom-attribute` | `x.custom.attr` where the metadata extends `x`'s type but not with `attr` |
| `broken-site-preference`  | `getCustomPreferenceValue('x')` where `SitePreferences` is loaded but has no `x` |

Each broken custom attribute carries the closest defined attribute id (edit
distance ≤ 2) as a "did you mean" suggestion.

`find <attribute>` / `find <Type>.<attribute>` is implemented: a pure code
search that lists every access location, with the receiver type beside each.

`dead` is implemented as its own command: custom attributes the metadata defines
but no code references. Heuristic — a dynamic `custom[expr]` access or a
concatenated preference name is invisible — so it only informs and never gates
(exit 0). It reads the extended types through `isml_lsp`'s `Metadata::type_ids`,
the one additive accessor this crate needed, and prints `Type.attribute` with no
line, since a dead attribute points at the schema, not a line of code.

## Later

- Custom object types by id (`CustomObjectMgr.getCustomObject('Type', …)`),
  service ids and job ids.

## Inputs

- Positional paths, or the workspace cartridges. `--changed-only` for the
  working-tree diff.
- Metadata source: the working tree is scanned for
  `*objecttype-extensions.xml` / `*objecttype-definitions.xml`. `--metadata-ref
  <git-ref>` reads a mirror branch instead, as isml-lsp's `metadata_ref` does.

## Output

- **Human**: grouped by file; each line shows the rule, the message, and the
  suggestion. A note when no metadata was loaded, so "0 broken" is not mistaken
  for "all good". Summary with counts.
- **`--json`**: `{ file, line, col, rule, message, suggestion? }`.
- **Exit code**: non-zero when any broken reference is found, to gate a hook or CI.

## Constraints (hard)

- **Break nothing.** Additive; `isml_lsp` consumed as a library (its `custom` and
  `metadata` modules are already `pub`). No signature or behaviour change to any
  existing crate.
- **Leak nothing.** A finding carries a type id, an attribute id and `file:line`.
  Attribute ids are schema names, not secrets; attribute *values* (enum values,
  defaults) are never emitted. Project-agnostic: the type map and the metadata are
  discovered at runtime, so any SFCC checkout runs it.

## Testing

- Fixture metadata built from an XML string in a temp dir (as the `metadata.rs`
  tests do), then `check` over sample source lines: a typo is broken with a
  suggestion, a defined attribute is clean, a type the metadata never mentions is
  silent, an unknown preference is broken.
