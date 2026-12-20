# `tagonomy` `0.2`: Compile-Time & Runtime Tag Vocabularies and Ergonomics Design

## TL;DR

- **Pit of success — sealed by default, explicitly open at named group boundaries**: `Vocabulary::new` stays a compile-time sealed taxonomy (`const` `Tag` and `TagGroup`, `E0391` compile-time cycle rejection), while `VocabularyBuilder` and `Vocabulary::extend` let consumers mark specific `TagGroup`s as `Open` for runtime user-defined tags (`100s–5,000` works, characters, or projects) that parse into the same unified DAG and `FixedBitSet` engine (`2` dependencies: `fixedbitset` and `thiserror`, zero `unsafe`).
- **Soundness & scale fixes**: Replace recursive 2-color DFS (`visit_post_order`) with an iterative 3-color DFS / Kahn topological sort with cycle reporting, replace per-tag `ExplicitTag` enumeration in `TagSelection::to_expr(&vocab)` with an exact poset collapse (reducing `--select=anime --ignore=studio` across `1,500` descendants from `1,499` branches to `2` checks), and add sealed required-group exhaustion checks to `Expr::lint`.
- **Consolidated pre-`0.2` API cleanup**: Encapsulate `Tag` and `TagGroup` behind `const fn` constructors (`with_*` builders + `const fn` getters) so future additive fields never break struct literals, wrap multi-errors in `Errors<E>`, upgrade `TagId` / `ItemId` to single-owner 8-byte handles (`TagId::index`, `TagId::vocabulary_id`, `Vocabulary::vocabulary_id`, `TagSet::vocabulary_id`), make `TagSelection` and `Selection` owned and lifetime-free, add `TagSet::{from_ids, normalize_ids}`, and expose `=explicit` query syntax with accurate `Display` adapters.
- **Explicit boundary**: Rich entity own-properties, non-propagating cross-domain links (`derived_from`, `see_also`), and role-bearing resource edges (`creator` vs. `depicts`) stay **outside `0.2`** behind owner-bound `TagId` / `VocabularyId` sidecar hooks so single-poset soundness holds.

---

## 1. Problem & Consumer Profiles

`tagonomy 0.0.1` ([ADR 013](../decisions/013_tagonomy_crate.md), [03_design.md](03_design.md)) targets compile-time vocabularies where every label is `&'static str` and cycles are rejected by `rustc` (`E0391`). Two distinct Rust consumer patterns share the same poset, validation, and query engine:

| Consumer Pattern | Vocabulary Profile | Requirements |
| :--- | :--- | :--- |
| **Static rule / test catalogs (`omnicoach`)** | Small (`~35` tags), fully known at compile time. | Zero-boilerplate `const` declarations, compile-time cycle and type safety, named-item `Catalog<T>` and `Selection`. |
| **Two-speed knowledge / media organizers** | Slowly evolving compiled core facets (`~200` tags: status, traits, top-level topics) alongside `100s–5,000` runtime user-defined entities (works, characters, projects). | Runtime tag loading without recompiling Rust, `Open → Open` and `Open → Sealed` implications, fast antichain normalization, `=explicit` direct-tag queries, downward hierarchy inspection, and collapsed `TagSelection::to_expr(&vocab)`. |

Moving user entities into compiled `const` tags forces a Rust recompile on every user addition and couples binaries to personal data; moving core facets into runtime strings sacrifices compile-time checks where schema is static. Treating `Tag` (compile-time boundary) and `OpenTagSpec` (runtime boundary) as two boundary schemas that parse into **one** immutable `Vocabulary` serves both profiles without splitting downstream code paths.

### Figure 1: `tagonomy 0.2` adds a runtime layer inside one implication hierarchy while keeping rich entity data outside the core

```mermaid
flowchart LR
    subgraph CORE["Inside tagonomy 0.2 (Single Implication Poset)"]
        direction LR
        subgraph INPUTS["Two-Speed Vocabulary"]
            direction TB
            OPEN["Open Layer\nRuntime user tags\n(works, characters, projects)"]
            SEALED["Sealed Core\nCompile-time facets\n(static schema groups)"]
            OPEN -- "implies (one-way)" --> SEALED
        end
        ENGINE["Unified DAG Engine\nIterative cycle check\nTagSet normalization\n=explicit queries\nCollapsed to_expr(&vocab)"]
        HOOK["Sidecar Bridge\nSingle-owner TagId +\nindex() and VocabularyId"]

        INPUTS --> ENGINE --> HOOK
    end

    subgraph CONSUMER["Outside tagonomy (Consumer Sidecars / Post-0.2)"]
        direction TB
        META["Per-Facet Metadata\nTyped entity & facet structs\n(own-properties never propagate)"]
        LINKS["Non-Propagating Links\nderived_from, adapted_from, see_also"]
        ROLES["Resource Edge Roles\ncreator vs. depicts / about"]
        META ~~~ LINKS ~~~ ROLES
    end

    HOOK -. "reachability only" .-> CONSUMER

    style ENGINE fill:#eef4ff,stroke:#4a76c5,stroke-width:1.5px,color:#1a1a1a
    style CONSUMER fill:#fafafa,stroke:#888888,stroke-dasharray: 5 5,color:#1a1a1a
```

---

## 2. Core Design

### 2.1 Hybrid `Sealed` + `Open` Vocabulary

- **`GroupPolicy::{Sealed, Open}` lives on `Vocabulary`, not on `TagGroup`:**
  - `Vocabulary::new(tags)` marks every group `GroupPolicy::Sealed` (preserving default behavior).
  - `VocabularyBuilder::from_sealed(tags)` adds `.open_group(&GROUP)` (which registers `&GROUP` even when zero sealed tags belong to it, participating in loose group-name collision checks) and `.add_tag(OpenTagSpec)` / `.add_tags(...)`, finishing with `.build() -> Result<Vocabulary, Errors<VocabularyError>>`.
  - `Vocabulary::extend(&self, open_specs) -> Result<Vocabulary, Errors<VocabularyError>>` appends a batch of open tags onto an existing vocabulary without mutating `self` (batch-oriented, not for single-tag loops).
  - `Vocabulary::group_policy(&self, group: &TagGroup) -> Option<GroupPolicy>` reports the policy for any registered group.
- **Internal representation (`TagRecord`):**
  - Replace `tags: Vec<Tag>` in [vocabulary.rs](../../../crates/tagonomy/src/vocabulary.rs) with internal `TagRecord` entries holding either a sealed `Tag` (zero heap allocations via `Cow::Borrowed`) or an owned open record (`Cow<'static, str>` for `label`, `description`, optional `scope_note`, plus `group: &'static TagGroup`).
  - Expose `Vocabulary::info(&self, id: TagId) -> TagInfo<'_>` (`#[non_exhaustive]`, borrowing `&'_ str` from `&self` so `&'static Vocabulary` still yields `&'static str`) and `Vocabulary::sealed_tag(&self, id: TagId) -> Option<&Tag>` for sealed-only callers (such as `omnicoach`'s `registered_topics()`), which also distinguishes compile-time vs. runtime tags without duplicating a boolean field on `TagInfo`.
  - `VocabularyError` and `TagSetError` own their label fields (`Cow<'static, str>` / `String`) instead of requiring `&'static str`, and carry typed `group: &'static TagGroup` fields on group-scoped variants (`VocabularyError::{SealedGroup, Unsatisfiable}`, `TagSetError::{MissingGroup, ExclusiveGroup}`).
- **Invariants enforced by construction and validation:**
  1. **Stable tag prefix:** Sealed tags occupy the leading prefix in discovery order before any runtime open tags, and `Vocabulary::extend` preserves all existing tag indices.
  2. **Allowed implication directions:** Both acyclic `Open → Open` and `Open → Sealed` implications are allowed; `Sealed → Open` edges and mutations to sealed tags are unrepresentable in the append-only `OpenTagSpec` API.
  3. **Ordered multi-pass ingest:** Pass 1 validates `SealedGroup` and `DuplicateLabel` (across canonical labels, aliases, and loosely equal group names). Pass 2 resolves `OpenTagSpec::with_implies` (supporting forward references within the batch, resolving aliases, deduplicating repeated parents, and reporting `UnknownParent`). Pass 3 builds precomputed `children` and runs Kahn's topological sort to compute `FixedBitSet` `closures` (`total_len` bits each); if residual unvisited nodes remain, iterative three-color DFS extracts `VocabularyError::Cycle { cycle: Vec<String> }`, trimmed to the cycle itself and rotated to its lexicographically smallest label. Pass 4 computes `strict_narrower` and runs unified post-closure `Unsatisfiable` checks across exclusive groups.
  4. **Persistence contract:** Persisted consumer storage (frontmatter, TOML, SQLite) must store canonical string labels, never positional `TagId` indices. Consumers rewriting user files should preserve unrecognized tags rather than silently stripping them.

### 2.2 `Tag` & `TagGroup` Encapsulation

- **Encapsulated compile-time declarations ([tag.rs](../../../crates/tagonomy/src/tag.rs)):**
  - Make `Tag` and `TagGroup` fields private so future additions (such as hidden search aliases or deprecation metadata) never break struct literals.
  - Provide `TagGroup::new(name, cardinality)` and `const fn` getters (`name()`, `cardinality()`).
  - Rename `Tag`'s `const fn` builders to `with_implies`, `with_aliases`, and `with_scope_note`, freeing `label()`, `group()`, `implies()`, `aliases()`, `description()`, and `scope_note()` as `const fn` getters.
- **Label lookup & listings:**
  - Store `BTreeMap<Cow<'static, str>, TagId>` mapping canonical labels and aliases to their `TagId` (`by_canonical_label` checks `self.info(id).label == label`).
  - Keep `Vocabulary::resolve(&str) -> Result<TagId, TagLookupError>` intact and widen `Vocabulary::labels()` and `Catalog::labels()` from `&'static str` to `&str`.

### 2.3 Single-Owner 8-Byte `TagId` / `ItemId` & Sidecar Bridge

- **Single-owner handles (`8` bytes, `Copy`, lifetime-free):**
  - `TagId { index: u32, owner: VocabularyId }` (`index` declared first so derived `Ord` matches vocabulary order) and symmetric `ItemId { index: u32, owner: NonZeroU32 }` (kept private since `Catalog<T>` stores payloads inline and needs no external sidecar guard).
  - Every `Vocabulary::new`, `VocabularyBuilder::build`, and `Vocabulary::extend` mints a fresh `VocabularyId(NonZeroU32)` (preserved across `Clone`).
  - **Why single-owner rather than split-owner (`sealed_id` + `open_id`):** Allowing a `TagId` from `v1` to pass validation on `v2 = v1.extend(...)` silently misclassifies items when a `v1`-lowered `Expr` (such as `!ExplicitTag(anime)` from `--ignore=anime --select=studio`) runs against a `TagSet` carrying a new open child of `anime` (`v2`), causes data-dependent short-circuit panics in `Expr::matches`, creates asymmetric behavior on chained `v0.extend(a)?.extend(b)?`, and forces `TagSet` to store `16` extra bytes to reconstruct `effective()`. Single-owner `TagId` adds only `4–8` bytes to `TagSet`, catches stale queries deterministically, and matches `ItemId`.
  - Implement structural `PartialEq` on `Vocabulary` and `Catalog<T>` (comparing indices/labels, ignoring instance IDs) so identical builds remain equal.
- **Zero-generics sidecar hooks:**
  - Expose `TagId::index(self) -> usize`, `TagId::vocabulary_id(self) -> VocabularyId`, `Vocabulary::vocabulary_id(&self) -> VocabularyId`, and `TagSet::vocabulary_id(&self) -> VocabularyId`. Consumers with sparse per-facet metadata use `BTreeMap<TagId, V>` directly, while dense consumers can index a `Vec<Option<V>>` via `TagId::index()` guarded by `VocabularyId`.

### 2.4 Exact `TagSelection::to_expr(&vocab)` Poset Collapse

Let `Incl` and `Excl` be the sets of vocabulary tags whose per-tag verdict under [TagSelection](../../../crates/tagonomy/src/tag_selection.rs) is `Include` or `Exclude`.

- **`Include` side (`default = Exclude`):** Every descendant of any `u ∈ Incl` has a non-empty directive set in its closure (hence lies in `Incl ∪ Excl`, never `None`), and the outer expression already conjoins with `!excluded`. Therefore **`include_sources` never needs `Expr::ExplicitTag`**: emit `Expr::Tag(u)` for each maximal (broadest) `u ∈ Incl`.
- **`Exclude` side:** Emit `Expr::Tag(u)` for each maximal `u ∈ Excl` whose strict descendants are uniformly excluded (`strict_narrower(u) ⊆ Excl`, a single bitset subset check), and `Expr::ExplicitTag(s)` only for remaining uncovered non-uniform `s ∈ Excl` (in deterministic `TagId` order).

### Figure 2: Exact poset collapse cuts `--select=anime --ignore=studio` from 1,500 explicit checks to 2 tag checks

```mermaid
flowchart LR
    subgraph DAG["Input: --select=anime --ignore=studio (default: Exclude)"]
        direction BT
        ANIME["anime  [Include]"]
        STUDIO["studio  [Exclude]"]
        WORK["title_1\n(inherits Exclude)"]
        OTHER["1,498 other anime tags\n(inherit Include)"]

        STUDIO -- "implies" --> ANIME
        WORK -- "implies" --> STUDIO
        OTHER -- "implies" --> ANIME
    end

    subgraph OUT["Generated Expr"]
        direction TB
        V0["0.0.1 Explicit Enumeration\n1,499 ExplicitTag OR branches\n+ 2 ExplicitTag excludes"]
        EXACT["0.2 Exact Poset Collapse\nanime & !studio\n(2 Tag checks total)"]
    end

    DAG --> V0
    DAG --> EXACT

    style EXACT fill:#eaf7ee,stroke:#2e8540,stroke-width:2px,color:#1a1a1a
    style V0 fill:#fdf2f2,stroke:#c53030,color:#1a1a1a
```

**Tightness boundary:** Under `default = Include`, `--ignore=anime --select=studio` over `1,498` flat direct children under `anime` cannot collapse to `!(anime & !studio)`: a multi-tagged item `[studio, other-anime]` must be excluded (`Exclude` beats `Include` across independent branches), whereas `!(anime & !studio)` would wrongly include it.

### 2.5 Consumer Ergonomics & Error Wrappers

- **Precomputed traversal on `Vocabulary`:** Expose `direct_parents(id) -> &[TagId]`, `direct_children(id) -> &[TagId]` (declared implication edges, not Hasse transitive reduction, including cross-group `Open → Sealed` edges), `ancestors(id)` (strict broader), `descendants(id)` (strict narrower), `is_root(id)`, `is_leaf(id)`, and `members<'a>(&'a self, group: &TagGroup) -> impl Iterator<Item = TagId> + use<'a>` (decoupling the iterator lifetime from `group`).
- **Owned `TagSelection` and `Selection` ([tag_selection.rs](../../../crates/tagonomy/src/tag_selection.rs), [selection.rs](../../../crates/tagonomy/src/selection.rs)):**
  - Store owner tokens (`VocabularyId` / `Catalog` owner) rather than borrowing `&'a Vocabulary` or `&'a Catalog<T>`, making `TagSelection` and `Selection` owned, lifetime-free, and non-generic (`Clone, PartialEq, Eq, Hash`) so callers can store selections alongside runtime vocabularies or inside config structs.
  - Pass `&Vocabulary` / `&Catalog<T>` only to evaluation and lowering methods (`decide`, `matches`, `to_expr`, `ineffective`), keep `override_with(&self, directives)` owner-checked without needing `&Vocabulary` / `&Catalog<T>`, expose `default_verdict()` and `TagSelection::vocabulary_id()`, and remove `From<TagSelection> for Expr`.
- **`TagSet::from_ids` and `TagSet::normalize_ids` ([tag_set.rs](../../../crates/tagonomy/src/tag_set.rs)):**
  - `from_ids(vocab, ids)` enforces strict antichain and cardinality rules (panicking on wrong-vocabulary `TagId`, matching `carries` and `Vocabulary::info`).
  - `normalize_ids(vocab, ids)` deduplicates repeats and prunes redundant ancestors (preserving first-occurrence order of surviving maximal tags and returning pruned diagnostics) while still rejecting `MissingGroup` and `ExclusiveGroup`.
  - Bucket `effective.ones()` once in ascending bit order for group validation instead of re-scanning per group.
- **`=explicit` query operator, sealed required-group linting & accurate `Display` adapters ([expr.rs](../../../crates/tagonomy/src/expr.rs)):**
  - Treat `=` as `TokenKind::Explicit` only when it starts a token while leaving `is_ident_char('=') == true`, so `=parent`, `!=parent`, and internal-`=` labels (`status=done`, `=status=done`) all parse cleanly with exact error spans on bare `=`, `= foo`, `=(a)`, `=not`, and `=group`.
  - Introduce `TagRef { pub tag: TagId, pub explicit: bool }` for two-sided explicitness on `ExprWarning::Redundant` (plus `negated: bool` so `=os & os` vs. `!os & !=os` and `!unix & !linux` format accurately), `ImpliesNegated`, and `Antichain.narrower`.
  - Add `ContradictionKind::RequiredGroup { group }` and `TautologyKind::RequiredGroup { group }` to flag queries whose effective literals exclude or cover every member of a `GroupPolicy::Sealed` required group (`!fast & !slow`, `fast | slow`, single-root literals, cross-group parents, and De Morgan duals). Restricting to `GroupPolicy::Sealed` and `Scope::Effective` keeps every `Expr::lint` warning invariant under `Vocabulary::extend` and sound for `=explicit` references.
  - Add `expr.display(&vocab)`, `warning.display(&vocab)`, `tag_conflict.display(&vocab)`, and `conflict.display(&catalog)` (documenting human-display formatting for `Expr::All` / `Expr::None`, which `Expr::parse` does not accept as literals).
- **`?`-friendly `Errors<E>` wrapper & naming alignment:** Wrap multi-error returns in `Errors<E>` implementing `Display`, `std::error::Error` (with `source() -> None` to avoid duplicate error #1 output in `anyhow` `{:#}`), `Deref<Target = [E]>`, and `IntoIterator`. Implement `Display` + `Error` (ID-based fallback) on `TagConflict` and `Conflict` so `TagSelection::new` and `Selection::new` also work with `?`, and rename `Catalog`'s `LabelError` to `LookupError` to parallel `TagLookupError`.

---

## 3. Memory & Performance Budget

Dense `FixedBitSet` stores `ceil(N / 64) × 8` bytes per bitset (`2 × N` bitsets in `Vocabulary` for `closures` + `strict_narrower`):

| Tag Count `N` | Single `FixedBitSet` | `Vocabulary` Closures (`2 × N`) | `5,000` `TagSet`s | Assessment |
| ---: | ---: | ---: | ---: | :--- |
| `200` | `32 B` | `12.8 KB` | `0.16 MB` | Negligible |
| `2,500` | `320 B` | `1.60 MB` | `1.60 MB` | Comfortable with dense bitsets |
| `5,000` | `632 B` | `6.32 MB` | `3.16 MB` | Acceptable; monitor build time |
| `20,000` | `2,504 B` | `100.2 MB` | `12.5 MB` | Transition trigger for sparse closures |

`FixedBitSet` stays private behind `Vocabulary` and `TagSet`, so sparse storage can replace it later without an API break if a consumer crosses `~10,000` tags.

---

## 4. Explicit Non-Goals & Deferred Triggers

Keeping `0.2` lean avoids speculative abstractions and preserves RICR:

| Item | Status | Rationale / Concrete Revisit Trigger |
| :--- | :--- | :--- |
| **Hidden search aliases (W3C SKOS `hiddenLabel`)** | Deferred | Accepts permanent unlisted terms (alternate romanizations, common misspellings) on input while omitting them from `labels()` without implying retirement. Keep strictly separate from schema deprecation; add `with_hidden_aliases` additively once a consumer needs unlisted search synonyms. |
| **Schema deprecation lifecycle (`deprecated_aliases` + warning channels)** | Deferred | Temporary soft-migration aliases require warning channels across `Vocabulary`, `Catalog`, and `Expr::parse`, not just one lookup method. Keep strictly separate from hidden search aliases; add only when a consumer needs non-breaking config renames rather than clean migrations. |
| **Dense sidecar container (`TagTable<V>`)** | Deferred | Sparse consumers use `BTreeMap<TagId, V>` directly, while dense consumers can wrap `Vec<Option<V>>` using `TagId::index()` and `Vocabulary::vocabulary_id()`. Add a dedicated container only if ≥2 consumers duplicate dense owner-checked per-tag tables. |
| **Dynamic runtime `TagGroup`s (`GroupId`)** | Deferred | Neither static catalogs nor two-speed personal organizers need config-created groups; replacing `&'static TagGroup` breaks standalone `Display` across 5 error enums (and touches 7 error/warning enums overall). Revisit if a consumer requires user-defined groups at runtime. |
| **Graduation / upgrade `CollisionPolicy`** | Deferred | Silent or heuristic merging of an open tag with a newly added sealed tag risks semantic hijacking (RFC 6648 App. B). Fail loudly on `DuplicateLabel` in `0.2`; revisit when a consumer hits real schema-upgrade collisions. Never require syntactic `x-` prefixes on open tags. |
| **Optional `serde` feature (`DeserializeSeed`)** | Deferred | `TagSet` and `Expr` store IDs rather than strings, so `serde` requires wrapper/seed boilerplate that ~3 lines of `info(id).label` + `normalize_ids` already replace. Revisit if consumers show real serialization friction. |
| **`TagSet::from_labels` / `normalize_labels`** | Deferred | Consumers already resolve strings via `Vocabulary::resolve` to emit tailored unknown/group diagnostics. Add only if repeated boilerplate emerges across ≥2 consumers. |
| **Multi-clause SAT / unit propagation in `Expr::lint`** | Deferred | Single-clause NNF checks catch implication, antichain, exclusive-group, and sealed required-group contradictions/tautologies with linear cost and clear diagnostics. Revisit only if real user queries regularly produce cross-clause unsatisfiability (such as `(a | b) & !a & !b`). |
| **Open-tag items in `Catalog<T>`** | Deferred | `Catalog<T>` serves compile-time named selector registries (`omnicoach`). Keep `Catalog` sealed-tag-only in `0.2` (widening `Catalog::labels()` to `&str`). |
| **Post-`0.2` entities, non-propagating links, & edge roles** | Out of scope for `0.2` | Prototype separately after `0.2` sidecars are battle-tested. Per-facet sidecars (`BTreeMap<TagId, V>` or `TagId::index()` + `VocabularyId` tables) avoid generic `Vocabulary<M>` virality; inert `related` edges (`see_also` for `omnicoach` `scope_note`s + `derived_from` for media graphs) are the main candidate to evaluate later; role-bearing resource links (`creator` vs. `about`) stay outside `TagSet`. Do not evolve `tagonomy` into an archetype ECS, OWL triple store, or eager file rewriter. |

---

## 5. Staged Implementation Plan Toward `0.2`

Each stage leaves `cargo test`, `cargo clippy --all-targets`, `cargo mutants --in-diff`, `wasm32` checks, and `omnicoach` green:

1. **Stage 1 — Non-Breaking Engine Upgrades (completed):**
   - Exact poset collapse in `TagSelection::to_expr()` (verified against `TagSelection::matches` on diamonds, multi-level alternations, and synthetic `1,500`-tag subtrees).
   - Precomputed traversal methods on `Vocabulary` (`direct_parents`, `direct_children`, `ancestors`, `descendants`, `is_root`, `is_leaf`).
   - Internal iterative topological sort replacing recursive `visit_post_order`.
   - Leading-prefix `=explicit` syntax in `Expr::parse` (preserving internal `=`) and `Expr::display(&vocab)`.
2. **Stage 2 — Compile-Time + Runtime Vocabulary & Consolidated Breaking API (completed):**
   - `Errors<E>` wrapper (`Display`, `Error` with `source() -> None`, `Deref`, `IntoIterator`) + `Display`/`Error` on `TagConflict` and `Conflict` + conflict `Display` adapters.
   - `Tag` / `TagGroup` encapsulation (`TagGroup::new`, `Tag::with_*` builders, `const fn` getters).
   - Single-owner 8-byte `TagId` / `ItemId`, `VocabularyId`, `TagId::{index, vocabulary_id}`, `TagSet::vocabulary_id`, structural `PartialEq` on `Vocabulary` and `Catalog`, and `TagSet::{from_ids, normalize_ids}` with single-pass group validation.
   - `TagRecord` (`Cow<'static, str>`), `GroupPolicy`, `OpenTagSpec`, `VocabularyBuilder`, `Vocabulary::extend()`, iterative cycle detection returning `VocabularyError::Cycle`, `UnknownParent`, `SealedGroup`, `#[non_exhaustive] TagInfo<'a>`, `Vocabulary::info`, `sealed_tag`, and `group_policy`.
   - Two-sided `TagRef` + `Redundant` polarity + `ExprWarning::display(&vocab)`.
   - Single-pass `omnicoach` migration ([rule_declaration/taxonomy.rs](../../../src/rule_declaration/taxonomy.rs), [rule_selection/taxonomy.rs](../../../src/rule_selection/taxonomy.rs), [rule_selection.rs](../../../src/rule_selection.rs)).
3. **Stage 3 — Pre-Release API Polish, Owned Selections, Sealed Required-Group Linting & Cold-Reader Docs (completed):**
   - Pre-release API consistency pass: `SealedGroup`, `OpenTagSpec::with_implies`, `Vocabulary::sealed_tag`, `LookupError`, typed `group: &'static TagGroup` fields on `VocabularyError` and `TagSetError`, `Hash` on `OpenTagSpec` and `NormalizedTagSet`, and `Vocabulary::members<'a>(&'a self, group: &TagGroup) -> impl Iterator<Item = TagId> + use<'a>`.
   - Owned, lifetime-free `TagSelection` and non-generic `Selection` (`&Vocabulary` / `&Catalog<T>` passed to `decide`, `matches`, `to_expr`, `ineffective`; `override_with` without `&Vocabulary` / `&Catalog<T>`; `default_verdict()`; removed `From<TagSelection> for Expr`).
   - Sealed required-group exhaustion linting (`ContradictionKind::RequiredGroup` / `TautologyKind::RequiredGroup`), scoped to `GroupPolicy::Sealed` required groups and `Scope::Effective` literals for `Vocabulary::extend` invariance and `=explicit` soundness.
   - Cold-reader user-facing documentation pass across `crates/tagonomy` (`README.md`, `lib.rs`, and public rustdoc), replacing internal design jargon with plain compile-time/runtime descriptions. (Crate version bump remains a separate release decision.)

---

## References

- [OpenJDK JEP 409: Sealed Classes (Bierman, 2021)](https://openjdk.org/jeps/409) & [Rust RFC 2008: non_exhaustive](https://github.com/rust-lang/rfcs/blob/master/text/2008-non-exhaustive.md) — Sealed-by-default hierarchies with explicit open branches that preserve exhaustiveness across the sealed core.
- [HL7 FHIR R5 §4.1: Using Codes in Resources](https://hl7.org/fhir/terminologies.html) — Per-slot `required` vs. `extensible` terminology bindings and Rule 2 requiring narrower local specializations to carry their broader standard concept (`Open → Sealed`).
- [FaceTag: Integrating Bottom-up and Top-down Classification in a Social Tagging System (Quintarelli, Resmini & Rosati, SWAP 2006)](https://ceur-ws.org/Vol-201/05.pdf) — Fixed facet skeleton with per-facet closed vs. open policies and shallow user hierarchies inside open facets.
- [Usage Patterns of Collaborative Tagging Systems (Golder & Huberman, 2005/2006, arXiv:cs/0508082)](https://arxiv.org/abs/cs/0508082) & [Folksonomies: Tidying up Tags? (Guy & Tonkin, D-Lib, 2006)](https://www.dlib.org/dlib/january06/guy/01guy.html) — Empirical evidence on unguided tag drift, ad-hoc hierarchy hacks, synonymy/basic-level recall loss, and extrinsic vs. intrinsic tag dimensions.
- [W3C SKOS Reference (Miles & Bechhofer, 2009)](https://www.w3.org/TR/skos-reference/) & [From ISO 2788 to ISO 25964 (Dextre Clarke & Zeng, ISQ 2012)](https://www.niso.org/sites/default/files/2017-11/isqv24no1.pdf) — Closed-world requirement for completeness checks, concept-ID vs. lexical-label separation (`prefLabel`/`altLabel`/`hiddenLabel`), and one-way scheme extension.
- [The Pit of Success (Mariani & Abrams, 2003)](https://learn.microsoft.com/en-us/archive/blogs/brada/the-pit-of-success), [Parse, don't validate (King, 2019)](https://lexi-lambda.github.io/blog/2019/11/05/parse-don-t-validate/), & [IAB RFC 6709 §3.1: Limited Extensibility (2012)](https://www.rfc-editor.org/rfc/rfc6709.txt) — Making the safe path the default API, parsing distinct boundary schemas into one invariant-preserving model, and limiting extensibility to concrete needs.
- [IETF RFC 6648: Deprecating the "X-" Prefix (2012)](https://www.rfc-editor.org/rfc/rfc6648.txt), [W3C XML Schema 1.1 Guide to Versioning §8.4](https://www.w3.org/TR/xmlschema-guide2versioning/), & [Protocol Buffers Enum Guide](https://protobuf.dev/programming-guides/enum/) — Graduation collision hazards, why origin prefixes (`x-`) create permanent debt, and preserving unrecognized values on round-trip persistence.
- [On the Composition of ISO 25964 Hierarchical Relations (Alexiev, Isaac & Lindenthal, IJDL 2015/2016)](https://doi.org/10.1007/s00799-015-0162-2), [W3C OWL 2 Direct Semantics](https://www.w3.org/TR/owl2-direct-semantics/), & [ISO/IEC 13250-2 TMDM](https://www.isotopicmaps.org/sam/sam-model/) — Grounding the post-`0.2` firewall separating reachability entailment from own-properties, non-propagating associative links, and role-bearing resource edges.
