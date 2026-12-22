# tagonomy

Structured tag vocabularies, validated item tag sets, named item catalogs, boolean filter queries, and include/exclude selection rules for Rust.

## What It Gives You

- **Compile-time and runtime tag vocabularies (`Tag`, `TagGroup`, `Vocabulary`, `VocabularyBuilder`, `OpenTagSpec`)**: Define core facet tags as plain `const` values organized into groups (`TagGroup`) with cardinality rules (`Any`, `AtMostOne`, `AtLeastOne`, `ExactlyOne`). Tags can imply broader tags (for example, `ebpf` implies both `linux` and `kernel`, and `linux` implies `os`), accept aliases (`bpf` → `ebpf`, queryable per tag via `Vocabulary::aliases`), carry descriptions and scope notes, and expose direct and transitive hierarchy traversal (`direct_parents`, `direct_children`, `ancestors`, `descendants`, `is_root`, `is_leaf`). Groups are fixed at compile time by default (`GroupPolicy::Sealed`, so cycles fail to compile with `rustc E0391`); explicitly opening a group (`VocabularyBuilder::open_group`, `Vocabulary::extend`) lets you add runtime `OpenTagSpec` tags in the same hierarchy, with build-time cycle detection and exclusive-group conflict checks.
- **Validated item tags (`TagSet`) & optional named registries (`Catalog<T>`)**: Validate one item's tags into a `TagSet` (`TagSet::new`, `TagSet::from_ids`, or ancestor-pruning `TagSet::normalize_ids`) without inventing unique item names. `TagSet` rejects duplicates, redundant parent tags, missing required groups, and conflicting exclusive tags, while precomputing implied tags for constant-time `tags.carries(os)` checks. Owner-bound 8-byte `TagId`s (`index()`, `vocabulary_id()`) let consumers key external maps or tables without generics on `Vocabulary`. When items *do* have unique names that users can type alongside tags (such as lint rules), index them in a `Catalog<T>` (`Catalog::new_with` passes each item's `ItemId` to your builder after validating all items).
- **Boolean filter queries (`Expr`)**: Parse user queries like `"(linux | kernel) & !slow"` or `"=os & !slow"` (supporting bare slugs via `Expr::is_bare_label`, double-quoted labels like `"R&B"` or `="foo bar"`, leading `=` direct-only matching, `!`/`not`, `&`/`&&`/`and`, `|`/`||`/`or` with zero parser dependencies), format expressions and lint warnings back with automatic minimal quoting (`Expr::display(&vocab)`, `ExprWarning::display(&vocab)`), match against any `TagSet`, and run `Expr::lint` to catch contradictions (`ebpf & !os`, `fast & slow`, `!fast & !slow`), tautologies (`os | !ebpf`, `!fast | !slow`, `fast | slow`), and redundancies (`linux & os`, `!os & !=os`).
- **Include/exclude overrides (`TagSelection`, `Selection`)**: Resolve config-style include/exclude lists where exact item names beat tags, narrower tags override broader ones, and `Exclude` wins ties across independent branches. Layer CLI or profile overrides on top with `override_with(...)`, format conflicts with `.display(&vocab)` / `.display(&catalog)`, inspect `decide(...)` + `Vocabulary::chain_through(...)`, find no-op config entries with `ineffective(&catalog)`, or convert a `TagSelection` into a compact equivalent `Expr` (`to_expr(&vocab)`). All multi-error constructors return `?`-friendly `Errors<E>`.

## Examples

### 1. Vocabularies, Validated `TagSet`s, and Boolean `Expr` Queries

```rust
use tagonomy::{Cardinality, Expr, Tag, TagGroup, TagSet, Vocabulary};

const AREA: TagGroup = TagGroup::new("Area", Cardinality::AtLeastOne);
const SPEED: TagGroup = TagGroup::new("Speed", Cardinality::ExactlyOne);

const OS: Tag = Tag::new(&AREA, "os", "Operating-system behavior.");
const LINUX: Tag = Tag::new(&AREA, "linux", "Linux.").with_implies(&[OS]);
const KERNEL: Tag = Tag::new(&AREA, "kernel", "Kernel.").with_implies(&[OS]);
const EBPF: Tag = Tag::new(&AREA, "ebpf", "eBPF programs.")
    .with_implies(&[LINUX, KERNEL])
    .with_aliases(&["bpf"]);
const USERSPACE: Tag = Tag::new(&AREA, "userspace", "Userspace programs.");
const FAST: Tag = Tag::new(&SPEED, "fast", "Fast.");
const SLOW: Tag = Tag::new(&SPEED, "slow", "Slow.");

// Implied tags (`linux`, `kernel`, `os`) are pulled into the vocabulary automatically.
let vocab = Vocabulary::new([EBPF, USERSPACE, FAST, SLOW]).unwrap();
let os = vocab.id("os").unwrap();

// Validating an item's tags expands implied parents for fast lookup:
let probe = TagSet::new(&vocab, [EBPF, SLOW]).unwrap();
let syscall = TagSet::new(&vocab, [LINUX, FAST]).unwrap();
assert!(probe.carries(os)); // `ebpf` implies `linux` implies `os`

// Redundant ancestors and conflicting exclusive tags are rejected loudly:
assert!(TagSet::new(&vocab, [EBPF, LINUX, SLOW]).is_err()); // `linux` already implied by `ebpf`
assert!(TagSet::new(&vocab, [LINUX, FAST, SLOW]).is_err()); // `Speed` allows only one

// Parse and evaluate boolean filter queries (aliases like `bpf` resolve automatically):
let query = Expr::parse(&vocab, "(linux | kernel) & !slow").unwrap();
assert!(query.lint(&vocab).is_empty());
assert!(!query.matches(&probe));
assert!(query.matches(&syscall));

// Static query linting catches impossible, always-true, and redundant queries:
let warnings = Expr::parse(&vocab, "bpf & !os").unwrap().lint(&vocab);
assert_eq!(
    warnings[0].display(&vocab).to_string(),
    "`ebpf` implies `os`, so `ebpf` and `!os` cannot both hold"
);
assert!(!Expr::parse(&vocab, "fast & slow").unwrap().lint(&vocab).is_empty());
assert!(!Expr::parse(&vocab, "linux & os").unwrap().lint(&vocab).is_empty());
```

### 2. Extending Vocabularies at Runtime (`VocabularyBuilder`, `OpenTagSpec`, `TagSet::normalize_ids`)

Keep core facet groups fixed at compile time (`GroupPolicy::Sealed`) while opening specific groups (`GroupPolicy::Open`) for runtime tags that share the same implication hierarchy and queries:

```rust
use tagonomy::{Cardinality, OpenTagSpec, Tag, TagGroup, TagSet, VocabularyBuilder};

const TOPIC: TagGroup = TagGroup::new("Topic", Cardinality::Any);
const ENTITIES: TagGroup = TagGroup::new("Entities", Cardinality::Any);
const ANIME: Tag = Tag::new(&TOPIC, "anime", "Animated series and films.");

let vocab = VocabularyBuilder::from_sealed([ANIME])
    .open_group(&ENTITIES)
    .add_tags([
        OpenTagSpec::new(&ENTITIES, "character-a", "Main character.").with_implies(["work-a"]),
        OpenTagSpec::new(&ENTITIES, "work-a", "Animated series.").with_implies(["anime"]),
    ])
    .build()
    .unwrap();

let anime = vocab.id("anime").unwrap();
let character = vocab.id("character-a").unwrap();

// `normalize_ids` deduplicates repeats and prunes redundant ancestors (`anime`):
let normalized = TagSet::normalize_ids(&vocab, [anime, character, character]).unwrap();
assert_eq!(normalized.tags.explicit(), [character]);
assert!(normalized.tags.carries(anime));
```

### 3. Include/Exclude Rules (`TagSelection`) Combined with a CLI `Expr`

```rust
use tagonomy::{Expr, TagSelection, Verdict};

// Given the `vocab`, `probe` ([ebpf, slow]), and `syscall` ([linux, fast]) from above:
let os = vocab.id("os").unwrap();
let linux = vocab.id("linux").unwrap();

// Exclude all `os` items, except re-include `linux` (and `ebpf`, which implies `linux`):
let config_selection = TagSelection::new(
    &vocab,
    Verdict::Include,
    [(os, Verdict::Exclude), (linux, Verdict::Include)],
)
.unwrap();

assert!(config_selection.matches(&vocab, &probe));
assert!(config_selection.matches(&vocab, &syscall));

// Convert the config selection into an equivalent `Expr` and combine with an ad-hoc CLI filter:
let cli_filter = Expr::parse(&vocab, "!slow").unwrap();
let combined = config_selection.to_expr(&vocab) & cli_filter;
assert!(!combined.matches(&probe));
assert!(combined.matches(&syscall));
```

### 4. Named Items with `Catalog` and `Selection`

When items also have unique names users can include or exclude directly (like lint rules or test cases), wrap them in a `Catalog` and resolve directives with `Selection`:

```rust
use tagonomy::{Catalog, Item, Reason, Selection, Verdict};

// Given `vocab`, `EBPF`, `LINUX`, `KERNEL`, `FAST`, and `SLOW` from Example 1:
let catalog = Catalog::new(
    vocab,
    [
        Item::named("probe-test", [EBPF, SLOW]),
        Item::named("syscall-test", [LINUX, FAST]),
        Item::named("scheduler-test", [KERNEL, FAST]),
    ],
)
.unwrap();

// Include `os`, exclude `slow`, but force-include `probe-test` by exact item name:
let resolve = |label| catalog.resolve(label).unwrap();
let selection = Selection::new(
    &catalog,
    Verdict::Exclude,
    [
        (resolve("os"), Verdict::Include),
        (resolve("slow"), Verdict::Exclude),
        (resolve("probe-test"), Verdict::Include),
    ],
)
.unwrap();

// Exact item name beats tags; `decide` explains which selector won:
let probe = catalog.item("probe-test").unwrap();
assert_eq!(selection.decide(&catalog, probe).verdict, Verdict::Include);
assert_eq!(selection.decide(&catalog, probe).reason, Reason::Item);

// Layer higher-precedence CLI overrides without mutating the base selection:
let cli_overridden = selection
    .override_with([(resolve("probe-test"), Verdict::Exclude)])
    .unwrap();
assert!(!cli_overridden.matches(&catalog, probe));
assert!(selection.matches(&catalog, probe));

// For tag-based decisions, `Vocabulary::chain_through` gives the full root-to-source path
// through the deciding tag (even on a multi-parent diamond):
let tag_only = Selection::new(
    &catalog,
    Verdict::Exclude,
    [(resolve("os"), Verdict::Include), (resolve("kernel"), Verdict::Include)],
)
.unwrap();
if let Reason::Tag { tag, source } = tag_only.decide(&catalog, probe).reason {
    let vocab = catalog.vocabulary();
    let path: Vec<_> = vocab
        .chain_through(source, tag)
        .into_iter()
        .map(|id| vocab.info(id).label)
        .collect();
    assert_eq!(path, ["os", "kernel", "ebpf"]);
}
```
