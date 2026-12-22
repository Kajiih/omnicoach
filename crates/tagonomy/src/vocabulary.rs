//! Validated tag vocabularies: implied-tag lookup, alias resolution, and conflict checks.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicU64, Ordering};

use fixedbitset::FixedBitSet;
use thiserror::Error;

use crate::errors::Errors;
use crate::tag::{Tag, TagGroup};

/// Whether a [`TagGroup`] in a [`Vocabulary`] accepts runtime tags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GroupPolicy {
    /// Compile-time [`Tag`] definitions only (default for [`Vocabulary::new`]).
    Sealed,
    /// Also accepts runtime [`OpenTagSpec`] definitions via [`VocabularyBuilder`] and
    /// [`Vocabulary::extend`].
    Open,
}

/// Borrowed metadata view of a tag in a [`Vocabulary`].
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TagInfo<'a> {
    /// The tag's canonical label.
    pub label: &'a str,
    /// The facet group this tag belongs to.
    pub group: &'static TagGroup,
    /// Short human-readable summary of what this tag means.
    pub description: &'a str,
    /// Optional scope note clarifying when this tag applies.
    pub scope_note: Option<&'a str>,
}

impl TagInfo<'_> {
    /// Whether this tag belongs to `group`.
    #[must_use]
    pub fn belongs_to(&self, group: &TagGroup) -> bool {
        self.group == group
    }
}

/// Runtime specification of a tag added via [`VocabularyBuilder`] or [`Vocabulary::extend`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct OpenTagSpec {
    label: Cow<'static, str>,
    group: &'static TagGroup,
    implies: Vec<Cow<'static, str>>,
    aliases: Vec<Cow<'static, str>>,
    description: Cow<'static, str>,
    scope_note: Option<Cow<'static, str>>,
}

impl OpenTagSpec {
    /// Creates a runtime tag specification belonging to `group`.
    #[must_use]
    pub fn new(
        group: &'static TagGroup,
        label: impl Into<Cow<'static, str>>,
        description: impl Into<Cow<'static, str>>,
    ) -> Self {
        Self {
            label: label.into(),
            group,
            implies: Vec::new(),
            aliases: Vec::new(),
            description: description.into(),
            scope_note: None,
        }
    }

    /// Sets the labels of broader tags this tag directly implies.
    ///
    /// Parent labels may refer to compile-time or runtime tags (including forward references within
    /// the same batch) by canonical label or alias.
    #[must_use]
    pub fn with_implies(
        mut self,
        implies: impl IntoIterator<Item = impl Into<Cow<'static, str>>>,
    ) -> Self {
        self.implies = implies.into_iter().map(Into::into).collect();
        self
    }

    /// Sets alternative labels that resolve to this tag.
    #[must_use]
    pub fn with_aliases(
        mut self,
        aliases: impl IntoIterator<Item = impl Into<Cow<'static, str>>>,
    ) -> Self {
        self.aliases = aliases.into_iter().map(Into::into).collect();
        self
    }

    /// Sets the optional scope note clarifying when this tag applies.
    #[must_use]
    pub fn with_scope_note(mut self, scope_note: impl Into<Cow<'static, str>>) -> Self {
        self.scope_note = Some(scope_note.into());
        self
    }
}

/// Builder for a [`Vocabulary`] combining compile-time [`Tag`]s with runtime [`OpenTagSpec`]s in
/// explicitly opened [`TagGroup`]s.
#[derive(Debug, Clone)]
pub struct VocabularyBuilder {
    sealed: Vec<Tag>,
    open_groups: Vec<&'static TagGroup>,
    open_tags: Vec<OpenTagSpec>,
}

impl VocabularyBuilder {
    /// Starts a builder from the compile-time `tags` (and every broader tag they imply).
    ///
    /// Every group defaults to [`GroupPolicy::Sealed`] until opened with [`Self::open_group`].
    #[must_use]
    pub fn from_sealed(tags: impl IntoIterator<Item = Tag>) -> Self {
        Self {
            sealed: tags.into_iter().collect(),
            open_groups: Vec::new(),
            open_tags: Vec::new(),
        }
    }

    /// Marks `group` as [`GroupPolicy::Open`], allowing [`OpenTagSpec`] entries in `group` during
    /// [`Self::build`] and subsequent [`Vocabulary::extend`] calls.
    ///
    /// Registers `group` even when zero compile-time tags belong to it, so it participates in
    /// [`Vocabulary::groups`], [`Vocabulary::group`], and label/group collision checks.
    #[must_use]
    pub fn open_group(mut self, group: &'static TagGroup) -> Self {
        self.open_groups.push(group);
        self
    }

    /// Queues a single runtime [`OpenTagSpec`] to append after the compile-time tags.
    #[must_use]
    pub fn add_tag(mut self, spec: OpenTagSpec) -> Self {
        self.open_tags.push(spec);
        self
    }

    /// Queues a batch of runtime [`OpenTagSpec`]s to append after the compile-time tags.
    #[must_use]
    pub fn add_tags(mut self, specs: impl IntoIterator<Item = OpenTagSpec>) -> Self {
        self.open_tags.extend(specs);
        self
    }

    /// Validates all compile-time tags, open groups, and runtime tags into one [`Vocabulary`].
    ///
    /// # Errors
    ///
    /// Returns every [`VocabularyError`] found at the earliest failing validation stage
    /// (label/group collisions and sealed-group checks, parent resolution, cycle detection,
    /// or unsatisfiable exclusive-group conflicts).
    pub fn build(self) -> Result<Vocabulary, Errors<VocabularyError>> {
        let owner = VocabularyId(next_owner_id());
        let mut interner = Interner::new(owner);
        let given: Vec<TagId> = self
            .sealed
            .into_iter()
            .filter_map(|tag| interner.add(tag))
            .collect();
        for id in given {
            interner.link(id);
        }
        let Interner {
            owner,
            tags: sealed_tags,
            parents,
            labels,
            mut duplicates,
        } = interner;
        let mut groups = Vec::new();
        let mut group_policies = Vec::new();
        let mut group_indices = Vec::with_capacity(sealed_tags.len());
        for tag in &sealed_tags {
            let index = register_group(
                &mut groups,
                &mut group_policies,
                &mut duplicates,
                tag.group(),
                GroupPolicy::Sealed,
            );
            group_indices.push(index);
        }
        for group in self.open_groups {
            let _ = register_group(
                &mut groups,
                &mut group_policies,
                &mut duplicates,
                group,
                GroupPolicy::Open,
            );
        }
        let mut draft = VocabularyDraft {
            owner,
            tags: Vec::with_capacity(sealed_tags.len() + self.open_tags.len()),
            parents,
            labels,
            groups,
            group_policies,
            group_indices,
            duplicates,
        };
        for (index, tag) in sealed_tags.into_iter().enumerate() {
            let id = TagId::new(owner, index);
            for &alias in tag.aliases() {
                draft.insert_label(Cow::Borrowed(alias), id);
            }
            draft.tags.push(TagRecord::Sealed(tag));
        }
        draft.finalize_with_open(self.open_tags)
    }
}

/// Opaque identity handle for a [`Vocabulary`] instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct VocabularyId(NonZeroU32);

/// Compact, 8-byte handle for a tag inside a [`Vocabulary`].
///
/// A `TagId` is bound to the [`Vocabulary`] that issued it (and tag sets, catalogs, and selections
/// built from that vocabulary). Passing a `TagId` to a different vocabulary panics
/// deterministically.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TagId {
    index: u32,
    owner: VocabularyId,
}

impl TagId {
    /// Creates a handle for position `index` owned by `owner`.
    pub(crate) fn new(owner: VocabularyId, index: usize) -> Self {
        #[expect(
            clippy::expect_used,
            reason = "tagonomy vocabularies contain fewer than u32::MAX tags"
        )]
        let index = u32::try_from(index).expect("vocabulary tag count exceeded u32::MAX");
        Self { index, owner }
    }

    /// The tag's zero-based index in its owning [`Vocabulary`].
    #[must_use]
    pub const fn index(self) -> usize {
        self.index as usize
    }

    /// The [`VocabularyId`] of the vocabulary that issued this handle.
    #[must_use]
    pub const fn vocabulary_id(self) -> VocabularyId {
        self.owner
    }
}

/// Why a set of tags is not a valid [`Vocabulary`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum VocabularyError {
    /// Two tags, aliases, or groups share the same name.
    ///
    /// Group names are compared loosely (ignoring ASCII case and treating spaces, `_`, and `-` as
    /// equal, so `"File scope"` collides with `"file-scope"`).
    #[error("`{label}` names more than one tag, alias or group")]
    DuplicateLabel {
        /// The colliding label or group name.
        label: Cow<'static, str>,
    },
    /// A runtime tag targets a group that is not marked [`GroupPolicy::Open`].
    #[error("open tag `{tag}` cannot be added to sealed group `{}`", group.name())]
    SealedGroup {
        /// The runtime tag's canonical label.
        tag: Cow<'static, str>,
        /// The target group.
        group: &'static TagGroup,
    },
    /// A runtime tag names a parent label that does not match any tag or alias in the vocabulary.
    #[error("open tag `{tag}` implies unknown parent `{parent}`")]
    UnknownParent {
        /// The runtime tag's canonical label.
        tag: Cow<'static, str>,
        /// The unresolved parent label.
        parent: Cow<'static, str>,
    },
    /// Implication edges among runtime tags form a cycle.
    #[error("implication cycle: {}", cycle.join(" -> "))]
    Cycle {
        /// Canonical labels along the cycle, starting and ending with the lexicographically
        /// smallest label in the cycle (for example, `["a", "b", "a"]`).
        cycle: Vec<String>,
    },
    /// A tag implies two conflicting tags from an exclusive group (for example, a `portable` tag
    /// implying both `linux` and `windows` in an `AtMostOne` `OS` group), so no valid item could
    /// ever carry it.
    #[error(
        "`{tag}` implies both `{}` and `{}`, which group `{}` allows only one of",
        conflicting[0],
        conflicting[1],
        group.name()
    )]
    Unsatisfiable {
        /// The conflicting tag's canonical label.
        tag: Cow<'static, str>,
        /// The exclusive group of the two conflicting tags.
        group: &'static TagGroup,
        /// Two tags from `group` implied by `tag` (possibly including `tag` itself) where neither
        /// implies the other.
        conflicting: [Cow<'static, str>; 2],
    },
}

/// Why a runtime label string (for example, from a CLI flag or config file) did not resolve to a
/// [`TagId`] in a [`Vocabulary`].
///
/// In Rust code, [`Tag`] and [`TagGroup`] are distinct types, so passing a group where a tag is
/// expected is already a compile error. [`Self::Group`] exists so string parsers like
/// [`Vocabulary::resolve`] can tell users they typed a group name instead of a tag name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Error)]
pub enum TagLookupError {
    /// The string matches a [`TagGroup`] name (for example, `"speed"` for `Speed`), not a tag.
    #[error("`{}` is a group, not a tag", .0.name())]
    Group(&'static TagGroup),
    /// The string matches no tag label or alias.
    #[error("the label names no tag or alias")]
    Unknown,
}

/// A validated set of tags with precomputed parent-tag implications and label lookups.
///
/// Building a `Vocabulary` automatically pulls in every broader tag implied by the input tags,
/// checks that all tag labels, aliases, and group names are unique, and verifies that no tag
/// implies two conflicting tags from an exclusive group.
#[derive(Debug, Clone)]
pub struct Vocabulary {
    id: VocabularyId,
    tags: Vec<TagRecord>,
    parents: Vec<Vec<TagId>>,
    children: Vec<Vec<TagId>>,
    /// For each tag, the set of tags it implies (including itself).
    closures: Vec<FixedBitSet>,
    /// For each tag, the strictly narrower tags that imply it.
    strict_narrower: Vec<FixedBitSet>,
    /// Canonical labels and aliases.
    labels: BTreeMap<Cow<'static, str>, TagId>,
    groups: Vec<&'static TagGroup>,
    group_policies: Vec<GroupPolicy>,
    /// For each tag, its group's index in `groups`.
    group_indices: Vec<usize>,
}

impl PartialEq for Vocabulary {
    fn eq(&self, other: &Self) -> bool {
        self.tags == other.tags
            && self.groups == other.groups
            && self.group_policies == other.group_policies
            && self.parents.len() == other.parents.len()
            && self
                .parents
                .iter()
                .zip(&other.parents)
                .all(|(left, right)| {
                    left.iter()
                        .map(|id| id.index())
                        .eq(right.iter().map(|id| id.index()))
                })
    }
}

impl Eq for Vocabulary {}

impl Vocabulary {
    /// Builds a compile-time vocabulary from `tags` plus any broader tags they imply.
    ///
    /// Directly passed `tags` come first (in input order), followed by any implied tags that were
    /// not listed directly (in the order first reached). Every group is [`GroupPolicy::Sealed`];
    /// use [`VocabularyBuilder`] to open specific groups for runtime tags.
    ///
    /// # Errors
    ///
    /// Returns every [`VocabularyError`] in a deterministic order. Duplicate labels are reported
    /// first on their own, since implication checks require unique labels.
    pub fn new(tags: impl IntoIterator<Item = Tag>) -> Result<Self, Errors<VocabularyError>> {
        VocabularyBuilder::from_sealed(tags).build()
    }

    /// Builds a new [`Vocabulary`] appending `open_tags` onto `self` without mutating `self`.
    ///
    /// Existing tag indices are preserved, and the returned vocabulary receives a fresh
    /// [`VocabularyId`]. Existing tags, aliases, and edges are never modified.
    ///
    /// # Errors
    ///
    /// Returns every [`VocabularyError`] found at the earliest failing validation stage.
    pub fn extend(
        &self,
        open_tags: impl IntoIterator<Item = OpenTagSpec>,
    ) -> Result<Self, Errors<VocabularyError>> {
        let owner = VocabularyId(next_owner_id());
        let parents = self
            .parents
            .iter()
            .map(|direct| {
                direct
                    .iter()
                    .map(|id| TagId::new(owner, id.index()))
                    .collect()
            })
            .collect();
        let labels = self
            .labels
            .iter()
            .map(|(label, id)| (label.clone(), TagId::new(owner, id.index())))
            .collect();
        let draft = VocabularyDraft {
            owner,
            tags: self.tags.clone(),
            parents,
            labels,
            groups: self.groups.clone(),
            group_policies: self.group_policies.clone(),
            group_indices: self.group_indices.clone(),
            duplicates: BTreeSet::new(),
        };
        draft.finalize_with_open(open_tags.into_iter().collect())
    }

    /// This vocabulary's opaque identity handle.
    #[must_use]
    pub const fn vocabulary_id(&self) -> VocabularyId {
        self.id
    }

    /// Metadata view of the tag at `id`.
    ///
    /// # Panics
    ///
    /// Panics if `id` belongs to a different [`Vocabulary`].
    #[must_use]
    pub fn info(&self, id: TagId) -> TagInfo<'_> {
        self.assert_owns(id);
        self.tags[id.index()].info()
    }

    /// The underlying compile-time [`Tag`] for `id`, or `None` if `id` was added at runtime.
    ///
    /// # Panics
    ///
    /// Panics if `id` belongs to a different [`Vocabulary`].
    #[must_use]
    pub fn sealed_tag(&self, id: TagId) -> Option<&Tag> {
        self.assert_owns(id);
        self.tags[id.index()].sealed_tag()
    }

    /// Whether `group` is registered as [`GroupPolicy::Sealed`] or [`GroupPolicy::Open`], or
    /// `None` if `group` is not registered in this vocabulary.
    #[must_use]
    pub fn group_policy(&self, group: &TagGroup) -> Option<GroupPolicy> {
        self.groups
            .iter()
            .position(|&existing| existing == group)
            .map(|index| self.group_policies[index])
    }

    /// The tag whose canonical label or alias is `label`.
    #[must_use]
    pub fn id(&self, label: &str) -> Option<TagId> {
        self.labels.get(label).copied()
    }

    /// Resolves a runtime tag label or alias string to its [`TagId`].
    ///
    /// # Errors
    ///
    /// Returns [`TagLookupError::Group`] if `label` matches a group name (ignoring ASCII case and
    /// `-`/`_`/space differences), or [`TagLookupError::Unknown`] if it matches nothing.
    pub fn resolve(&self, label: &str) -> Result<TagId, TagLookupError> {
        if let Some(id) = self.id(label) {
            return Ok(id);
        }
        Err(self
            .group(label)
            .map_or(TagLookupError::Unknown, TagLookupError::Group))
    }

    /// The tag whose canonical label (excluding aliases) is `label`.
    pub(crate) fn by_canonical_label(&self, label: &str) -> Option<TagId> {
        self.id(label).filter(|&id| self.info(id).label == label)
    }

    /// Finds a group by name, ignoring ASCII case and treating spaces, `_`, and `-` as equal (so
    /// `"file-scope"` matches `"File scope"`).
    #[must_use]
    pub fn group(&self, name: &str) -> Option<&'static TagGroup> {
        self.groups
            .iter()
            .copied()
            .find(|group| loosely_equal(name, group.name()))
    }

    /// Every tag, in vocabulary order: compile-time tags first (directly passed tags, followed by
    /// implied tags in discovery order), then runtime tags in insertion order.
    pub fn tags(&self) -> impl ExactSizeIterator<Item = TagId> + use<> {
        let owner = self.id;
        (0..self.tags.len()).map(move |index| TagId::new(owner, index))
    }

    /// Every registered group (including empty open groups registered via
    /// [`VocabularyBuilder::open_group`]), in registration order.
    pub fn groups(&self) -> impl ExactSizeIterator<Item = &'static TagGroup> + '_ {
        self.groups.iter().copied()
    }

    /// Every label [`Self::id`] resolves: canonical tag labels and aliases.
    pub fn labels(&self) -> impl Iterator<Item = &str> + '_ {
        self.labels.keys().map(Cow::as_ref)
    }

    /// Alternative labels that resolve to `id` (excluding its canonical label), in declaration
    /// order.
    ///
    /// # Panics
    ///
    /// Panics if `id` belongs to a different [`Vocabulary`].
    pub fn aliases(&self, id: TagId) -> impl ExactSizeIterator<Item = &str> + '_ {
        self.assert_owns(id);
        self.tags[id.index()].aliases()
    }

    /// The tags of `group`, in vocabulary order.
    pub fn members<'a>(&'a self, group: &TagGroup) -> impl Iterator<Item = TagId> + use<'a> {
        let group = *group;
        self.tags()
            .filter(move |&id| self.tags[id.index()].group() == &group)
    }

    /// Whether `narrower` implies `broader`. Every tag implies itself.
    ///
    /// # Panics
    ///
    /// Panics if either tag belongs to a different [`Vocabulary`].
    #[must_use]
    pub fn implies(&self, narrower: TagId, broader: TagId) -> bool {
        self.assert_owns(narrower);
        self.assert_owns(broader);
        self.closures[narrower.index()].contains(broader.index())
    }

    /// The broader tags `id` directly declares in `implies`, in declaration order (deduplicated).
    ///
    /// Reflects declared edges rather than a transitively reduced cover, and includes cross-group
    /// implications.
    ///
    /// # Panics
    ///
    /// Panics if `id` belongs to a different [`Vocabulary`].
    #[must_use]
    pub fn direct_parents(&self, id: TagId) -> &[TagId] {
        self.assert_owns(id);
        &self.parents[id.index()]
    }

    /// The narrower tags that directly declare `id` in `implies`, in vocabulary order.
    ///
    /// Reflects declared edges rather than a transitively reduced cover, and includes cross-group
    /// implications.
    ///
    /// # Panics
    ///
    /// Panics if `id` belongs to a different [`Vocabulary`].
    #[must_use]
    pub fn direct_children(&self, id: TagId) -> &[TagId] {
        self.assert_owns(id);
        &self.children[id.index()]
    }

    /// Every strictly broader tag that `id` implies across all groups (excluding `id` itself), in
    /// vocabulary order.
    ///
    /// Includes cross-group implications. To restrict to `id`'s own group, filter with
    /// `self.info(other).belongs_to(self.info(id).group)`.
    ///
    /// # Panics
    ///
    /// Panics if `id` belongs to a different [`Vocabulary`].
    pub fn ancestors(&self, id: TagId) -> impl Iterator<Item = TagId> + '_ {
        self.assert_owns(id);
        let owner = self.id;
        let index = id.index();
        self.closures[index]
            .ones()
            .filter(move |&other| other != index)
            .map(move |other| TagId::new(owner, other))
    }

    /// Every strictly narrower tag that implies `id` across all groups (excluding `id` itself), in
    /// vocabulary order.
    ///
    /// Includes cross-group implications. To restrict to `id`'s own group, filter with
    /// `self.info(other).belongs_to(self.info(id).group)`.
    ///
    /// # Panics
    ///
    /// Panics if `id` belongs to a different [`Vocabulary`].
    pub fn descendants(&self, id: TagId) -> impl Iterator<Item = TagId> + '_ {
        self.assert_owns(id);
        let owner = self.id;
        self.strict_narrower[id.index()]
            .ones()
            .map(move |other| TagId::new(owner, other))
    }

    /// Whether `id` implies no broader tags in any group.
    ///
    /// Considers cross-group implications as well as same-group parents.
    ///
    /// # Panics
    ///
    /// Panics if `id` belongs to a different [`Vocabulary`].
    #[must_use]
    pub fn is_root(&self, id: TagId) -> bool {
        self.assert_owns(id);
        self.parents[id.index()].is_empty()
    }

    /// Whether no narrower tag in any group implies `id`.
    ///
    /// Considers cross-group implications—for example, a tag in a sealed group is no longer a
    /// full-graph leaf once a runtime tag in an open group implies it.
    ///
    /// # Panics
    ///
    /// Panics if `id` belongs to a different [`Vocabulary`].
    #[must_use]
    pub fn is_leaf(&self, id: TagId) -> bool {
        self.assert_owns(id);
        self.children[id.index()].is_empty()
    }

    /// A shortest implication chain from `narrower` up to `broader`, listed from `broader`
    /// down to `narrower`; empty if `narrower` does not imply `broader`. Among chains of
    /// equal length, the one through earlier-declared parents wins.
    ///
    /// # Panics
    ///
    /// Panics if either tag belongs to a different [`Vocabulary`].
    #[must_use]
    pub fn chain(&self, narrower: TagId, broader: TagId) -> Vec<TagId> {
        self.assert_owns(narrower);
        self.assert_owns(broader);
        let reached = self.breadth_first(narrower);
        chain_from(&reached, narrower, broader)
    }

    /// A shortest implication chain from `id` up to a root tag (one that implies no broader
    /// tag), listed from that root down to `id`. Among roots at equal distance, the one
    /// reached through earlier-declared parents wins.
    ///
    /// # Panics
    ///
    /// Panics if `id` belongs to a different [`Vocabulary`].
    #[must_use]
    pub fn root_chain(&self, id: TagId) -> Vec<TagId> {
        self.assert_owns(id);
        let reached = self.breadth_first(id);
        let root = reached
            .iter()
            .map(|step| step.tag)
            .find(|&tag| self.parents[tag.index()].is_empty())
            .unwrap_or(id);
        chain_from(&reached, id, root)
    }

    /// A shortest implication chain from a root tag down through `through` to `narrower`, listed
    /// from that root down to `narrower`; empty if `narrower` does not imply `through`.
    ///
    /// Combines [`Self::root_chain`] for `through` with [`Self::chain`] from `narrower` up to
    /// `through` without repeating `through`. Among chains of equal length, the one through
    /// earlier-declared parents wins. This guarantees the returned path passes through `through`
    /// even when `narrower` has a shorter or earlier root path on another parent branch.
    ///
    /// # Panics
    ///
    /// Panics if either tag belongs to a different [`Vocabulary`].
    #[must_use]
    pub fn chain_through(&self, narrower: TagId, through: TagId) -> Vec<TagId> {
        if !self.implies(narrower, through) {
            return Vec::new();
        }
        let mut path = self.root_chain(through);
        path.extend(self.chain(narrower, through).into_iter().skip(1));
        path
    }

    /// Panics if `id` was issued by a different [`Vocabulary`].
    pub(crate) fn assert_owns(&self, id: TagId) {
        assert_eq!(
            id.vocabulary_id(),
            self.id,
            "TagId belongs to a different Vocabulary"
        );
    }

    /// Builds the [`TagId`] at `index` belonging to `self`.
    pub(crate) fn id_at(&self, index: usize) -> TagId {
        TagId::new(self.id, index)
    }

    /// The canonical label of `id` as a [`Cow<'static, str>`] (borrowed for sealed tags).
    pub(crate) fn label_cow(&self, id: TagId) -> Cow<'static, str> {
        self.assert_owns(id);
        self.tags[id.index()].label_cow()
    }

    /// Index of `id`'s group in [`Self::groups`].
    pub(crate) fn group_index(&self, id: TagId) -> usize {
        self.assert_owns(id);
        self.group_indices[id.index()]
    }

    /// The tags `id` implies, including itself.
    pub(crate) fn closure(&self, id: TagId) -> &FixedBitSet {
        self.assert_owns(id);
        &self.closures[id.index()]
    }

    /// The tags that strictly imply `id` (excluding `id` itself).
    pub(crate) fn strict_narrower(&self, id: TagId) -> &FixedBitSet {
        self.assert_owns(id);
        &self.strict_narrower[id.index()]
    }

    /// First pair of tags in `members` where neither implies the other.
    pub(crate) fn first_incomparable_pair(&self, members: &[TagId]) -> Option<[TagId; 2]> {
        members
            .iter()
            .flat_map(|&first| members.iter().map(move |&second| [first, second]))
            .find(|&[first, second]| !self.implies(first, second) && !self.implies(second, first))
    }

    /// Two tags of `tags` in `group` that do not imply each other, if `group` is exclusive.
    pub(crate) fn exclusive_conflict(
        &self,
        tags: &FixedBitSet,
        group: &TagGroup,
    ) -> Option<[TagId; 2]> {
        if !group.cardinality().is_exclusive() {
            return None;
        }
        let members: Vec<TagId> = tags
            .ones()
            .map(|index| self.id_at(index))
            .filter(|&member| self.tags[member.index()].group() == group)
            .collect();
        self.first_incomparable_pair(&members)
    }

    /// Finds tags that imply two conflicting tags in the same exclusive group, omitting tags whose
    /// conflict is already inherited from an implied parent tag.
    fn unsatisfiable(&self) -> Vec<VocabularyError> {
        let mut errors = Vec::new();
        for &group in &self.groups {
            if !group.cardinality().is_exclusive() {
                continue;
            }
            let group_conflicts: Vec<Option<[TagId; 2]>> = self
                .tags()
                .map(|id| self.exclusive_conflict(&self.closures[id.index()], group))
                .collect();
            for id in self.tags() {
                let Some([first, second]) = group_conflicts[id.index()] else {
                    continue;
                };
                let inherited = self.closures[id.index()]
                    .ones()
                    .any(|ancestor| ancestor != id.index() && group_conflicts[ancestor].is_some());
                if !inherited {
                    errors.push(VocabularyError::Unsatisfiable {
                        tag: self.tags[id.index()].label_cow(),
                        group,
                        conflicting: [
                            self.tags[first.index()].label_cow(),
                            self.tags[second.index()].label_cow(),
                        ],
                    });
                }
            }
        }
        errors
    }

    /// The tags `id` implies, excluding itself, nearest first, each with the tag it was
    /// first reached from.
    fn breadth_first(&self, id: TagId) -> Vec<Reached> {
        let mut seen = FixedBitSet::with_capacity(self.tags.len());
        seen.insert(id.index());
        let mut queue = VecDeque::from([id]);
        let mut reached = Vec::new();
        while let Some(current) = queue.pop_front() {
            for &parent in &self.parents[current.index()] {
                if !seen.contains(parent.index()) {
                    seen.insert(parent.index());
                    reached.push(Reached {
                        tag: parent,
                        from: current,
                    });
                    queue.push_back(parent);
                }
            }
        }
        reached
    }
}

/// Allocates a unique non-zero instance token for a [`Vocabulary`] or [`crate::Catalog`].
pub fn next_owner_id() -> NonZeroU32 {
    static NEXT_OWNER_ID: AtomicU64 = AtomicU64::new(1);
    let raw = NEXT_OWNER_ID.fetch_add(1, Ordering::Relaxed);
    #[expect(
        clippy::expect_used,
        reason = "monotonic u64 counter starting at 1 fits in NonZeroU32 for 4.29 billion instances"
    )]
    u32::try_from(raw)
        .ok()
        .and_then(NonZeroU32::new)
        .expect("tagonomy owner ID space exhausted")
}

/// Partially constructed [`Vocabulary`] shared by [`VocabularyBuilder::build`] and
/// [`Vocabulary::extend`].
struct VocabularyDraft {
    owner: VocabularyId,
    tags: Vec<TagRecord>,
    parents: Vec<Vec<TagId>>,
    labels: BTreeMap<Cow<'static, str>, TagId>,
    groups: Vec<&'static TagGroup>,
    group_policies: Vec<GroupPolicy>,
    group_indices: Vec<usize>,
    duplicates: BTreeSet<Cow<'static, str>>,
}

impl VocabularyDraft {
    fn finalize_with_open(
        mut self,
        open_tags: Vec<OpenTagSpec>,
    ) -> Result<Vocabulary, Errors<VocabularyError>> {
        let mut sealed_groups = Vec::new();
        let pending_parents = self.ingest_open_specs(open_tags, &mut sealed_groups);
        self.record_group_label_collisions();
        if !self.duplicates.is_empty() || !sealed_groups.is_empty() {
            let mut errors: Vec<VocabularyError> = self
                .duplicates
                .into_iter()
                .map(|label| VocabularyError::DuplicateLabel { label })
                .collect();
            errors.extend(sealed_groups);
            return Err(Errors::new(errors));
        }

        let unknown_parents = self.resolve_open_parents(pending_parents);
        if !unknown_parents.is_empty() {
            return Err(Errors::new(unknown_parents));
        }

        let children = compute_children(self.owner, &self.parents);
        let closures = match compute_closures(&self.parents, &children) {
            Ok(closures) => closures,
            Err(remaining_parents) => {
                return Err(Errors::new(find_cycles(
                    &self.tags,
                    &self.parents,
                    &remaining_parents,
                )));
            }
        };
        let strict_narrower = compute_strict_narrower(&closures);
        let vocabulary = Vocabulary {
            id: self.owner,
            tags: self.tags,
            parents: self.parents,
            children,
            closures,
            strict_narrower,
            labels: self.labels,
            groups: self.groups,
            group_policies: self.group_policies,
            group_indices: self.group_indices,
        };
        let unsatisfiable = vocabulary.unsatisfiable();
        if unsatisfiable.is_empty() {
            Ok(vocabulary)
        } else {
            Err(Errors::new(unsatisfiable))
        }
    }

    fn ingest_open_specs(
        &mut self,
        open_tags: Vec<OpenTagSpec>,
        sealed_groups: &mut Vec<VocabularyError>,
    ) -> Vec<PendingOpenParents> {
        let mut pending_parents = Vec::with_capacity(open_tags.len());
        for spec in open_tags {
            let group_index = self
                .groups
                .iter()
                .position(|&existing| existing == spec.group);
            let is_open =
                group_index.is_some_and(|index| self.group_policies[index] == GroupPolicy::Open);
            if !is_open {
                sealed_groups.push(VocabularyError::SealedGroup {
                    tag: spec.label.clone(),
                    group: spec.group,
                });
            }

            let id = TagId::new(self.owner, self.tags.len());
            self.insert_label(spec.label.clone(), id);
            for alias in &spec.aliases {
                self.insert_label(alias.clone(), id);
            }

            self.tags.push(TagRecord::Open {
                label: spec.label,
                group: spec.group,
                aliases: spec.aliases,
                description: spec.description,
                scope_note: spec.scope_note,
            });
            self.parents.push(Vec::new());
            self.group_indices.push(group_index.unwrap_or(0));
            pending_parents.push(PendingOpenParents {
                id,
                parents: spec.implies,
            });
        }
        pending_parents
    }

    fn insert_label(&mut self, label: Cow<'static, str>, id: TagId) {
        if self.labels.insert(label.clone(), id).is_some() {
            self.duplicates.insert(label);
        }
    }

    fn record_group_label_collisions(&mut self) {
        let colliding: Vec<Cow<'static, str>> = self
            .labels
            .keys()
            .filter(|label| {
                self.groups
                    .iter()
                    .any(|group| loosely_equal(label.as_ref(), group.name()))
            })
            .cloned()
            .collect();
        self.duplicates.extend(colliding);
    }

    fn resolve_open_parents(
        &mut self,
        pending_parents: Vec<PendingOpenParents>,
    ) -> Vec<VocabularyError> {
        let mut unknown_parents = Vec::new();
        for entry in pending_parents {
            for parent_label in entry.parents {
                if let Some(&parent_id) = self.labels.get(parent_label.as_ref()) {
                    if !self.parents[entry.id.index()].contains(&parent_id) {
                        self.parents[entry.id.index()].push(parent_id);
                    }
                } else {
                    unknown_parents.push(VocabularyError::UnknownParent {
                        tag: self.tags[entry.id.index()].label_cow(),
                        parent: parent_label,
                    });
                }
            }
        }
        unknown_parents
    }
}

/// Unresolved parent labels captured during Pass 1 for Pass 2 resolution.
struct PendingOpenParents {
    id: TagId,
    parents: Vec<Cow<'static, str>>,
}

/// Stored representation of either a compile-time sealed tag or a runtime open tag.
#[derive(Debug, Clone, PartialEq, Eq)]
enum TagRecord {
    Sealed(Tag),
    Open {
        label: Cow<'static, str>,
        group: &'static TagGroup,
        aliases: Vec<Cow<'static, str>>,
        description: Cow<'static, str>,
        scope_note: Option<Cow<'static, str>>,
    },
}

impl TagRecord {
    fn info(&self) -> TagInfo<'_> {
        match self {
            Self::Sealed(tag) => TagInfo {
                label: tag.label(),
                group: tag.group(),
                description: tag.description(),
                scope_note: tag.scope_note(),
            },
            Self::Open {
                label,
                group,
                aliases: _,
                description,
                scope_note,
            } => TagInfo {
                label: label.as_ref(),
                group,
                description: description.as_ref(),
                scope_note: scope_note.as_deref(),
            },
        }
    }

    fn aliases(&self) -> impl ExactSizeIterator<Item = &str> + '_ {
        let count = match self {
            Self::Sealed(tag) => tag.aliases().len(),
            Self::Open { aliases, .. } => aliases.len(),
        };
        (0..count).map(move |index| match self {
            Self::Sealed(tag) => tag.aliases()[index],
            Self::Open { aliases, .. } => aliases[index].as_ref(),
        })
    }

    const fn sealed_tag(&self) -> Option<&Tag> {
        match self {
            Self::Sealed(tag) => Some(tag),
            Self::Open { .. } => None,
        }
    }

    fn label_cow(&self) -> Cow<'static, str> {
        match self {
            Self::Sealed(tag) => Cow::Borrowed(tag.label()),
            Self::Open { label, .. } => label.clone(),
        }
    }

    const fn group(&self) -> &'static TagGroup {
        match self {
            Self::Sealed(tag) => tag.group(),
            Self::Open { group, .. } => group,
        }
    }
}

/// Registers `group` with `policy`, checking loose-name collisions against existing groups.
fn register_group(
    groups: &mut Vec<&'static TagGroup>,
    group_policies: &mut Vec<GroupPolicy>,
    duplicates: &mut BTreeSet<Cow<'static, str>>,
    group: &'static TagGroup,
    policy: GroupPolicy,
) -> usize {
    match groups
        .iter()
        .position(|existing| loosely_equal(existing.name(), group.name()))
    {
        Some(index) if groups[index] != group => {
            duplicates.insert(Cow::Borrowed(group.name()));
            index
        }
        Some(index) => {
            if policy == GroupPolicy::Open {
                group_policies[index] = GroupPolicy::Open;
            }
            index
        }
        None => {
            let index = groups.len();
            groups.push(group);
            group_policies.push(policy);
            index
        }
    }
}

/// Tags collected by label, with the labels that name two different tags.
struct Interner {
    owner: VocabularyId,
    tags: Vec<Tag>,
    parents: Vec<Vec<TagId>>,
    labels: BTreeMap<Cow<'static, str>, TagId>,
    duplicates: BTreeSet<Cow<'static, str>>,
}

impl Interner {
    const fn new(owner: VocabularyId) -> Self {
        Self {
            owner,
            tags: Vec::new(),
            parents: Vec::new(),
            labels: BTreeMap::new(),
            duplicates: BTreeSet::new(),
        }
    }

    /// Iteratively records the tags `root` and its ancestors directly imply, adding any implied
    /// tags not interned yet in pre-order depth-first discovery order.
    fn link(&mut self, root: TagId) {
        let mut stack = vec![(root, self.tags[root.index()].implies().iter())];
        while let Some((id, remaining_parents)) = stack.last_mut() {
            let id = *id;
            if let Some(&parent) = remaining_parents.next() {
                let added = self.add(parent);
                let parent_id = self.labels[parent.label()];
                if !self.parents[id.index()].contains(&parent_id) {
                    self.parents[id.index()].push(parent_id);
                }
                if let Some(added_id) = added {
                    let implies = self.tags[added_id.index()].implies().iter();
                    stack.push((added_id, implies));
                }
            } else {
                stack.pop();
            }
        }
    }

    /// Adds `tag` and returns its id if its label is new; otherwise records the label as a
    /// duplicate when it names a different tag.
    fn add(&mut self, tag: Tag) -> Option<TagId> {
        if let Some(&id) = self.labels.get(tag.label()) {
            if self.tags[id.index()] != tag {
                self.duplicates.insert(Cow::Borrowed(tag.label()));
            }
            return None;
        }
        let id = TagId::new(self.owner, self.tags.len());
        self.tags.push(tag);
        self.parents.push(Vec::new());
        self.labels.insert(Cow::Borrowed(tag.label()), id);
        Some(id)
    }
}

/// A tag reached by a breadth-first walk up the implications, and the tag it was reached from.
struct Reached {
    tag: TagId,
    from: TagId,
}

/// Whether `left` and `right` are equal ASCII case-insensitively, with spaces, underscores
/// and hyphens equivalent.
fn loosely_equal(left: &str, right: &str) -> bool {
    let normalize = |byte: u8| match byte {
        b' ' | b'_' => b'-',
        other => other.to_ascii_lowercase(),
    };
    left.bytes().map(normalize).eq(right.bytes().map(normalize))
}

/// For each tag, the narrower tags that directly declare it in `implies`, in vocabulary order.
fn compute_children(owner: VocabularyId, parents: &[Vec<TagId>]) -> Vec<Vec<TagId>> {
    let mut children = vec![Vec::new(); parents.len()];
    for (child, direct_parents) in parents.iter().enumerate() {
        for &parent in direct_parents {
            children[parent.index()].push(TagId::new(owner, child));
        }
    }
    children
}

/// Computes, for each tag, the set of tags it implies (including itself) in iterative
/// parents-first topological order.
///
/// Returns `Err(remaining_parents)` if any cycle prevented full topological ordering.
fn compute_closures(
    parents: &[Vec<TagId>],
    children: &[Vec<TagId>],
) -> Result<Vec<FixedBitSet>, Vec<usize>> {
    let len = parents.len();
    let mut remaining_parents: Vec<usize> = parents.iter().map(Vec::len).collect();
    let mut ready: VecDeque<usize> = remaining_parents
        .iter()
        .enumerate()
        .filter_map(|(index, &count)| (count == 0).then_some(index))
        .collect();
    let mut closures = vec![FixedBitSet::new(); len];
    let mut visited = 0_usize;
    while let Some(index) = ready.pop_front() {
        visited += 1;
        let mut closure = FixedBitSet::with_capacity(len);
        closure.insert(index);
        for &parent in &parents[index] {
            closure.union_with(&closures[parent.index()]);
        }
        closures[index] = closure;
        for &child in &children[index] {
            remaining_parents[child.index()] -= 1;
            if remaining_parents[child.index()] == 0 {
                ready.push_back(child.index());
            }
        }
    }
    if visited == len {
        Ok(closures)
    } else {
        Err(remaining_parents)
    }
}

/// Extracts cycles from the residual nodes left unvisited by Kahn's topological sort, trimming
/// any leading path prefix and rotating each cycle to start at its lexicographically smallest
/// canonical label.
fn find_cycles(
    tags: &[TagRecord],
    parents: &[Vec<TagId>],
    remaining_parents: &[usize],
) -> Vec<VocabularyError> {
    let mut color: Vec<VisitColor> = remaining_parents
        .iter()
        .map(|&remaining| {
            if remaining == 0 {
                VisitColor::Visited
            } else {
                VisitColor::Unvisited
            }
        })
        .collect();
    let mut cycles = BTreeSet::new();

    for start in 0..parents.len() {
        if color[start] != VisitColor::Unvisited {
            continue;
        }
        let mut path = vec![start];
        let mut stack = vec![(start, parents[start].iter())];
        color[start] = VisitColor::Visiting;

        while let Some((node, remaining_parents)) = stack.last_mut() {
            let node = *node;
            if let Some(&parent) = remaining_parents.next() {
                let next = parent.index();
                match color[next] {
                    VisitColor::Unvisited => {
                        color[next] = VisitColor::Visiting;
                        path.push(next);
                        stack.push((next, parents[next].iter()));
                    }
                    VisitColor::Visiting => {
                        if let Some(position) = path.iter().position(|&entry| entry == next) {
                            cycles.insert(canonicalize_cycle(tags, &path[position..]));
                        }
                    }
                    VisitColor::Visited => {}
                }
            } else {
                stack.pop();
                path.pop();
                color[node] = VisitColor::Visited;
            }
        }
    }

    cycles
        .into_iter()
        .map(|cycle| VocabularyError::Cycle { cycle })
        .collect()
}

/// Visit state for iterative three-color cycle extraction.
#[derive(Clone, Copy, PartialEq, Eq)]
enum VisitColor {
    Unvisited,
    Visiting,
    Visited,
}

/// Rotates `nodes` to start at its lexicographically smallest label and appends that label to
/// close the loop.
fn canonicalize_cycle(tags: &[TagRecord], nodes: &[usize]) -> Vec<String> {
    let mut labels: Vec<String> = nodes
        .iter()
        .map(|&index| tags[index].info().label.to_owned())
        .collect();
    if let Some((min_index, _)) = labels
        .iter()
        .enumerate()
        .min_by(|(_, left), (_, right)| left.cmp(right))
    {
        labels.rotate_left(min_index);
    }
    if let Some(first) = labels.first().cloned() {
        labels.push(first);
    }
    labels
}

/// For each tag, the strictly narrower tags that imply it.
fn compute_strict_narrower(closures: &[FixedBitSet]) -> Vec<FixedBitSet> {
    let len = closures.len();
    let mut narrower = vec![FixedBitSet::with_capacity(len); len];
    for (sub, closure) in closures.iter().enumerate() {
        for sup in closure.ones() {
            if sup != sub {
                narrower[sup].insert(sub);
            }
        }
    }
    narrower
}

/// Reconstructs the path from `broader` down to `narrower` recorded in `reached`; empty if
/// `broader` was not reached.
fn chain_from(reached: &[Reached], narrower: TagId, broader: TagId) -> Vec<TagId> {
    let mut chain = vec![broader];
    let mut current = broader;
    while current != narrower {
        let Some(step) = reached.iter().find(|step| step.tag == current) else {
            return Vec::new();
        };
        current = step.from;
        chain.push(current);
    }
    chain
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;
    use crate::tag::Cardinality;

    const TOPIC: TagGroup = TagGroup::new("Topic", Cardinality::Any);
    const OS: TagGroup = TagGroup::new("Operating system", Cardinality::AtMostOne);
    const SPEED: TagGroup = TagGroup::new("Speed", Cardinality::ExactlyOne);
    const OTHER_OS: TagGroup = TagGroup::new("Operating system", Cardinality::Any);
    const LOWERCASE_OS: TagGroup = TagGroup::new("operating_system", Cardinality::AtMostOne);
    const ROOT: Tag = Tag::new(&TOPIC, "root", "Root.");
    const VCS: Tag = Tag::new(&TOPIC, "vcs", "Root.");
    const JJ: Tag = Tag::new(&TOPIC, "jj", "Root.")
        .with_implies(&[VCS])
        .with_aliases(&["jujutsu"]);
    const KERNEL: Tag = Tag::new(&TOPIC, "kernel", "Root.");
    const UNIX: Tag = Tag::new(&OS, "unix", "Root.");
    const LINUX: Tag = Tag::new(&OS, "linux", "Root.").with_implies(&[UNIX]);
    const WINDOWS: Tag = Tag::new(&OS, "windows", "Root.");
    const FAST: Tag = Tag::new(&SPEED, "fast", "Root.");
    const SLOW: Tag = Tag::new(&SPEED, "slow", "Root.");
    const EBPF: Tag = Tag::new(&TOPIC, "ebpf", "Root.").with_implies(&[LINUX, KERNEL]);
    const DIAMOND: Tag = Tag::new(&TOPIC, "diamond", "Root.").with_implies(&[EBPF, LINUX]);
    const PORTABLE: Tag = Tag::new(&TOPIC, "portable", "Root.").with_implies(&[LINUX, WINDOWS]);
    const PORTABLE_TOOL: Tag = Tag::new(&TOPIC, "portable-tool", "Root.").with_implies(&[PORTABLE]);
    const PORTABLE_CONFUSED: Tag =
        Tag::new(&TOPIC, "portable-confused", "Root.").with_implies(&[PORTABLE, FAST, SLOW]);

    fn vocabulary(tags: &[Tag]) -> Vocabulary {
        Vocabulary::new(tags.iter().copied()).unwrap()
    }

    fn labels(vocabulary: &Vocabulary, ids: impl IntoIterator<Item = TagId>) -> Vec<&str> {
        ids.into_iter()
            .map(|id| vocabulary.info(id).label)
            .collect()
    }

    #[test]
    fn tag_id_is_eight_bytes_with_niche_and_preserves_index_and_owner() {
        let built = vocabulary(&[JJ, LINUX]);
        let id = TagId::new(built.vocabulary_id(), 7);
        assert_eq!(size_of::<TagId>(), 8);
        assert_eq!(size_of::<Option<TagId>>(), 8);
        assert_eq!(id.index(), 7);
        assert_eq!(id.vocabulary_id(), built.vocabulary_id());
    }

    #[rstest]
    #[case::empty(&[], &[])]
    #[case::given_after_a_tag_implying_it(&[JJ, ROOT, VCS], &["jj", "root", "vcs"])]
    #[case::implied_but_not_given(&[JJ, ROOT], &["jj", "root", "vcs"])]
    #[case::given_before_a_tag_implying_it(&[VCS, ROOT, JJ], &["vcs", "root", "jj"])]
    fn given_tags_keep_their_order_and_implied_tags_follow(
        #[case] given: &[Tag],
        #[case] expected: &[&str],
    ) {
        let built = vocabulary(given);
        assert_eq!(labels(&built, built.tags()), expected);
    }

    #[rstest]
    #[case::itself("linux", "linux", true)]
    #[case::parent("linux", "unix", true)]
    #[case::grandparent("ebpf", "unix", true)]
    #[case::second_parent("ebpf", "kernel", true)]
    #[case::descendant("unix", "linux", false)]
    #[case::sibling("linux", "kernel", false)]
    fn implication_is_the_reflexive_transitive_closure(
        #[case] narrower: &str,
        #[case] broader: &str,
        #[case] expected: bool,
    ) {
        let built = vocabulary(&[EBPF]);
        let [narrower_id, broader_id] = [narrower, broader].map(|label| built.id(label).unwrap());
        assert_eq!(built.implies(narrower_id, broader_id), expected);
    }

    #[test]
    fn strict_narrower_excludes_the_tag_itself() {
        let built = vocabulary(&[EBPF]);
        let unix = built.id("unix").unwrap();
        let narrower = labels(
            &built,
            built
                .strict_narrower(unix)
                .ones()
                .map(|index| built.id_at(index)),
        );
        assert_eq!(narrower, ["ebpf", "linux"]);
    }

    #[rstest]
    #[case::root_with_cross_group_descendants("unix", &[], &["linux"])]
    #[case::middle_node_with_direct_and_transitive_children("linux", &["unix"], &["diamond", "ebpf"])]
    #[case::cross_group_multi_parent("ebpf", &["linux", "kernel"], &["diamond"])]
    #[case::leaf_with_redundant_direct_parent("diamond", &["ebpf", "linux"], &[])]
    #[case::isolated_tag("root", &[], &[])]
    fn direct_parents_and_children_expose_declared_cross_group_edges(
        #[case] target: &str,
        #[case] expected_parents: &[&str],
        #[case] expected_children: &[&str],
    ) {
        let built = vocabulary(&[DIAMOND, ROOT]);
        let id = built.id(target).unwrap();

        assert_eq!(
            labels(&built, built.direct_parents(id).iter().copied()),
            expected_parents
        );
        assert_eq!(
            labels(&built, built.direct_children(id).iter().copied()),
            expected_children
        );
    }

    #[rstest]
    #[case::root("unix", &[], &["diamond", "ebpf", "linux"])]
    #[case::middle("linux", &["unix"], &["diamond", "ebpf"])]
    #[case::multi_parent("ebpf", &["linux", "unix", "kernel"], &["diamond"])]
    #[case::leaf("diamond", &["ebpf", "linux", "unix", "kernel"], &[])]
    #[case::isolated("root", &[], &[])]
    fn ancestors_and_descendants_exclude_self_and_span_groups(
        #[case] target: &str,
        #[case] expected_ancestors: &[&str],
        #[case] expected_descendants: &[&str],
    ) {
        let built = vocabulary(&[DIAMOND, ROOT]);
        let id = built.id(target).unwrap();

        assert_eq!(labels(&built, built.ancestors(id)), expected_ancestors);
        assert_eq!(labels(&built, built.descendants(id)), expected_descendants);
    }

    #[rstest]
    #[case::root_only("unix", true, false)]
    #[case::middle("linux", false, false)]
    #[case::leaf_only("diamond", false, true)]
    #[case::isolated_both("root", true, true)]
    fn root_and_leaf_predicates_classify_dag_endpoints(
        #[case] target: &str,
        #[case] expected_root: bool,
        #[case] expected_leaf: bool,
    ) {
        let built = vocabulary(&[DIAMOND, ROOT]);
        let id = built.id(target).unwrap();

        assert_eq!(built.is_root(id), expected_root);
        assert_eq!(built.is_leaf(id), expected_leaf);
    }

    #[test]
    fn duplicate_direct_parents_are_deduplicated_and_diamond_closures_wait_for_all_parents() {
        const DUPLICATE_PARENT: Tag =
            Tag::new(&TOPIC, "dup-parent", "Root.").with_implies(&[VCS, KERNEL, VCS]);
        let built = vocabulary(&[KERNEL, UNIX, DIAMOND, DUPLICATE_PARENT]);
        let [dup, vcs, ebpf, unix] =
            ["dup-parent", "vcs", "ebpf", "unix"].map(|label| built.id(label).unwrap());

        assert_eq!(
            labels(&built, built.direct_parents(dup).iter().copied()),
            ["vcs", "kernel"]
        );
        assert_eq!(
            labels(&built, built.direct_children(vcs).iter().copied()),
            ["dup-parent"]
        );
        assert_eq!(labels(&built, built.ancestors(dup)), ["kernel", "vcs"]);
        assert!(built.implies(ebpf, unix));
    }

    #[test]
    fn members_are_the_tags_of_a_group() {
        let built = vocabulary(&[EBPF]);
        assert_eq!(labels(&built, os_members(&built)), ["linux", "unix"]);
    }

    fn os_members(vocabulary: &Vocabulary) -> impl Iterator<Item = TagId> + '_ {
        let transient = OS;
        vocabulary.members(&transient)
    }

    #[rstest]
    #[case::itself("linux", "linux", &["linux"])]
    #[case::shortest_of_two_paths("diamond", "unix", &["unix", "linux", "diamond"])]
    #[case::through_the_second_parent("diamond", "kernel", &["kernel", "ebpf", "diamond"])]
    #[case::not_implied("linux", "kernel", &[])]
    fn a_chain_is_a_shortest_implication_path(
        #[case] narrower: &str,
        #[case] broader: &str,
        #[case] expected: &[&str],
    ) {
        let built = vocabulary(&[DIAMOND]);
        let [narrower_id, broader_id] = [narrower, broader].map(|label| built.id(label).unwrap());
        let chain = built.chain(narrower_id, broader_id);
        assert_eq!(labels(&built, chain), expected);
    }

    #[rstest]
    #[case::root_itself("unix", &["unix"])]
    #[case::single_parent("linux", &["unix", "linux"])]
    #[case::nearest_root_beats_deeper_earlier_parent("ebpf", &["kernel", "ebpf"])]
    #[case::earlier_parent_breaks_equal_depth_ties("diamond", &["kernel", "ebpf", "diamond"])]
    fn a_root_chain_reaches_the_nearest_root(#[case] tag: &str, #[case] expected: &[&str]) {
        let built = vocabulary(&[DIAMOND]);
        let id = built.id(tag).unwrap();
        assert_eq!(labels(&built, built.root_chain(id)), expected);
    }

    #[rstest]
    #[case::root_itself("unix", "unix", &["unix"])]
    #[case::non_root_itself("linux", "linux", &["unix", "linux"])]
    #[case::through_root("ebpf", "unix", &["unix", "linux", "ebpf"])]
    #[case::routes_through_longer_parent_branch("ebpf", "linux", &["unix", "linux", "ebpf"])]
    #[case::diamond_through_intermediate("diamond", "ebpf", &["kernel", "ebpf", "diamond"])]
    #[case::unrelated_tags("linux", "kernel", &[])]
    #[case::reversed_direction("unix", "linux", &[])]
    fn chain_through_routes_from_root_through_the_given_tag(
        #[case] narrower: &str,
        #[case] through: &str,
        #[case] expected: &[&str],
    ) {
        let built = vocabulary(&[DIAMOND]);
        let [narrower_id, through_id] = [narrower, through].map(|label| built.id(label).unwrap());
        let chain = built.chain_through(narrower_id, through_id);
        assert_eq!(labels(&built, chain), expected);
    }

    #[test]
    fn groups_are_listed_in_the_order_first_reached() {
        let built = vocabulary(&[JJ, LINUX]);
        let groups: Vec<_> = built.groups().map(TagGroup::name).collect();
        assert_eq!(groups, ["Topic", "Operating system"]);
    }

    #[test]
    fn labels_include_aliases_and_canonical_filter_excludes_aliases() {
        let built = vocabulary(&[JJ, LINUX]);
        let all_labels: Vec<_> = built.labels().collect();

        assert_eq!(all_labels, ["jj", "jujutsu", "linux", "unix", "vcs"]);
        assert_eq!(built.by_canonical_label("jj"), built.id("jujutsu"));
        assert_eq!(built.by_canonical_label("jujutsu"), None);
    }

    #[rstest]
    #[case::canonical("jj", Ok("jj"))]
    #[case::alias("jujutsu", Ok("jj"))]
    #[case::group("operating_SYSTEM", Err(TagLookupError::Group(&OS)))]
    #[case::unknown("tesing", Err(TagLookupError::Unknown))]
    fn resolve_distinguishes_tags_groups_and_unknown_labels(
        #[case] label: &str,
        #[case] expected: Result<&str, TagLookupError>,
    ) {
        let built = vocabulary(&[JJ, LINUX]);
        let expected_id = expected.map(|canonical| built.id(canonical).unwrap());
        assert_eq!(built.resolve(label), expected_id);
    }

    #[rstest]
    #[case::group(TagLookupError::Group(&OS), "`Operating system` is a group, not a tag")]
    #[case::unknown(TagLookupError::Unknown, "the label names no tag or alias")]
    fn tag_lookup_errors_explain_themselves(#[case] error: TagLookupError, #[case] expected: &str) {
        assert_eq!(error.to_string(), expected);
    }

    #[rstest]
    #[case::two_tags_one_label(
        &[VCS, Tag::new(&TOPIC, "vcs", "Other.")],
        &["`vcs` names more than one tag, alias or group"]
    )]
    #[case::redefined_tag_in_implies(
        &[JJ, Tag::new(&TOPIC, "vcs", "Other.")],
        &["`vcs` names more than one tag, alias or group"]
    )]
    #[case::alias_is_a_label(
        &[JJ, Tag::new(&TOPIC, "jujutsu", "Root.")],
        &["`jujutsu` names more than one tag, alias or group"]
    )]
    #[case::label_is_a_group_name(
        &[LINUX, Tag::new(&TOPIC, "operating-system", "Root.")],
        &["`operating-system` names more than one tag, alias or group"]
    )]
    #[case::two_groups_one_name(
        &[LINUX, Tag::new(&OTHER_OS, "bsd", "Root.")],
        &["`Operating system` names more than one tag, alias or group"]
    )]
    #[case::two_groups_loosely_one_name(
        &[LINUX, Tag::new(&LOWERCASE_OS, "bsd", "Root.")],
        &["`operating_system` names more than one tag, alias or group"]
    )]
    #[case::several_violations_in_label_order(
        &[JJ, Tag::new(&TOPIC, "jujutsu", "Root."), VCS, Tag::new(&TOPIC, "vcs", "Other.")],
        &[
            "`jujutsu` names more than one tag, alias or group",
            "`vcs` names more than one tag, alias or group"
        ]
    )]
    #[case::exclusive_tags_together(
        &[PORTABLE_TOOL],
        &[
            "`portable` implies both `linux` and `windows`, which group `Operating system` \
             allows only one of"
        ]
    )]
    #[case::child_introduces_conflict_in_second_exclusive_group(
        &[PORTABLE_CONFUSED],
        &[
            "`portable` implies both `linux` and `windows`, which group `Operating system` \
             allows only one of",
            "`portable-confused` implies both `fast` and `slow`, which group `Speed` \
             allows only one of"
        ]
    )]
    fn invalid_vocabularies_report_every_violation(
        #[case] tags: &[Tag],
        #[case] expected: &[&str],
    ) {
        let errors = Vocabulary::new(tags.iter().copied()).unwrap_err();
        let messages: Vec<String> = errors.iter().map(ToString::to_string).collect();
        assert_eq!(messages, expected);
    }

    #[test]
    fn chains_in_exclusive_and_non_exclusive_groups_are_satisfiable() {
        let both = Tag::new(&TOPIC, "both", "Root.").with_implies(&[VCS, KERNEL]);
        assert!(Vocabulary::new([LINUX, both]).is_ok());
    }

    #[test]
    fn vocabulary_equality_is_structural_while_ids_stay_distinct() {
        let first = vocabulary(&[JJ, LINUX]);
        let second = vocabulary(&[JJ, LINUX]);
        let different = vocabulary(&[JJ, WINDOWS]);

        assert_eq!(first, second);
        assert_ne!(first, different);
        assert_ne!(first.vocabulary_id(), second.vocabulary_id());
        assert_eq!(first.clone().vocabulary_id(), first.vocabulary_id());
    }

    #[test]
    #[should_panic(expected = "TagId belongs to a different Vocabulary")]
    fn vocabulary_info_panics_on_foreign_tag_id() {
        let first = vocabulary(&[JJ]);
        let second = vocabulary(&[JJ]);
        let _ = first.info(second.id("jj").unwrap());
    }

    #[test]
    #[should_panic(expected = "TagId belongs to a different Vocabulary")]
    fn vocabulary_implies_panics_on_foreign_broader_id() {
        let first = vocabulary(&[JJ]);
        let second = vocabulary(&[JJ]);
        let _ = first.implies(first.id("jj").unwrap(), second.id("vcs").unwrap());
    }

    const ENTITIES: TagGroup = TagGroup::new("Entities", Cardinality::Any);
    const EXCLUSIVE_OPEN: TagGroup = TagGroup::new("Edition", Cardinality::AtMostOne);

    fn sample_open_specs() -> Vec<OpenTagSpec> {
        vec![
            OpenTagSpec::new(&ENTITIES, String::from("character-a"), "A character.")
                .with_implies(["work-a", "work-a"])
                .with_aliases(["char-a"])
                .with_scope_note("Appears in work-a."),
            OpenTagSpec::new(&ENTITIES, "work-a", "A work.").with_implies(["jujutsu"]),
            OpenTagSpec::new(&TOPIC, "work-b", "Another work.").with_implies(["jj"]),
        ]
    }

    #[test]
    fn builder_and_extend_produce_structurally_equal_hybrid_vocabularies() {
        let built = VocabularyBuilder::from_sealed([JJ, LINUX])
            .open_group(&TOPIC)
            .open_group(&ENTITIES)
            .open_group(&ENTITIES)
            .add_tags(sample_open_specs())
            .build()
            .unwrap();
        let base = VocabularyBuilder::from_sealed([JJ, LINUX])
            .open_group(&TOPIC)
            .open_group(&ENTITIES)
            .build()
            .unwrap();
        let extended = base.extend(sample_open_specs()).unwrap();

        assert_eq!(built, extended);
        assert_ne!(built.vocabulary_id(), extended.vocabulary_id());
        assert_eq!(base.tags().len(), 4);
        assert_eq!(built.tags().len(), 7);
    }

    #[test]
    fn group_policy_reports_sealed_open_empty_open_and_unregistered_groups() {
        let built = VocabularyBuilder::from_sealed([JJ, LINUX])
            .open_group(&TOPIC)
            .open_group(&ENTITIES)
            .build()
            .unwrap();

        assert_eq!(built.group_policy(&TOPIC), Some(GroupPolicy::Open));
        assert_eq!(built.group_policy(&OS), Some(GroupPolicy::Sealed));
        assert_eq!(built.group_policy(&ENTITIES), Some(GroupPolicy::Open));
        assert_eq!(built.group_policy(&SPEED), None);
    }

    #[test]
    fn open_tags_expose_info_and_sealed_tag_distinction() {
        let built = VocabularyBuilder::from_sealed([JJ, LINUX])
            .open_group(&TOPIC)
            .open_group(&ENTITIES)
            .add_tags(sample_open_specs())
            .build()
            .unwrap();
        let [jj, character_a] = ["jj", "character-a"].map(|label| built.id(label).unwrap());

        assert!(built.info(character_a).belongs_to(&ENTITIES));
        assert!(!built.info(character_a).belongs_to(&TOPIC));
        assert_eq!(built.sealed_tag(jj), Some(&JJ));
        assert_eq!(built.sealed_tag(character_a), None);
    }

    #[test]
    fn open_tag_info_exposes_fields() {
        let built = VocabularyBuilder::from_sealed([JJ, LINUX])
            .open_group(&TOPIC)
            .open_group(&ENTITIES)
            .add_tags(sample_open_specs())
            .build()
            .unwrap();
        let character_a = built.id("character-a").unwrap();

        assert_eq!(
            built.info(character_a),
            TagInfo {
                label: "character-a",
                group: &ENTITIES,
                description: "A character.",
                scope_note: Some("Appears in work-a."),
            }
        );
    }

    #[test]
    fn open_tags_participate_in_cross_group_traversal_and_dedup_parents() {
        let built = VocabularyBuilder::from_sealed([JJ, LINUX])
            .open_group(&TOPIC)
            .open_group(&ENTITIES)
            .add_tags(sample_open_specs())
            .build()
            .unwrap();
        let [jj, vcs, character_a] =
            ["jj", "vcs", "character-a"].map(|label| built.id(label).unwrap());

        assert_eq!(
            labels(&built, built.direct_parents(character_a).iter().copied()),
            ["work-a"]
        );
        assert_eq!(
            labels(&built, built.direct_children(jj).iter().copied()),
            ["work-a", "work-b"]
        );
        assert_eq!(
            labels(&built, built.descendants(vcs)),
            ["jj", "character-a", "work-a", "work-b"]
        );
    }

    #[test]
    fn open_tag_aliases_and_forward_parents_resolve_and_appear_in_labels() {
        let built = VocabularyBuilder::from_sealed([JJ, LINUX])
            .open_group(&TOPIC)
            .open_group(&ENTITIES)
            .add_tags(sample_open_specs())
            .build()
            .unwrap();
        let character_a = built.id("character-a").unwrap();
        let all_labels: Vec<&str> = built.labels().collect();

        assert_eq!(built.resolve("char-a"), Ok(character_a));
        assert_eq!(built.by_canonical_label("character-a"), Some(character_a));
        assert_eq!(built.by_canonical_label("char-a"), None);
        assert_eq!(
            all_labels,
            [
                "char-a",
                "character-a",
                "jj",
                "jujutsu",
                "linux",
                "unix",
                "vcs",
                "work-a",
                "work-b",
            ]
        );
    }

    #[test]
    fn extend_rejects_sealed_groups_and_cycles_without_mutating_base() {
        let base = VocabularyBuilder::from_sealed([JJ, LINUX])
            .open_group(&ENTITIES)
            .add_tag(OpenTagSpec::new(&ENTITIES, "base-work", "Base work.").with_implies(["jj"]))
            .build()
            .unwrap();
        let sealed_error = base
            .extend([OpenTagSpec::new(&OS, "plan9", "Plan 9.")])
            .unwrap_err();
        let cycle_error = base
            .extend([
                OpenTagSpec::new(&ENTITIES, "loop-a", "A.").with_implies(["loop-b"]),
                OpenTagSpec::new(&ENTITIES, "loop-b", "B.").with_implies(["loop-a"]),
            ])
            .unwrap_err();

        assert_eq!(base.tags().len(), 5);
        assert_eq!(
            sealed_error.as_slice(),
            [VocabularyError::SealedGroup {
                tag: Cow::Borrowed("plan9"),
                group: &OS,
            }]
        );
        assert_eq!(
            sealed_error.to_string(),
            "open tag `plan9` cannot be added to sealed group `Operating system`"
        );
        assert_eq!(
            cycle_error.to_string(),
            "implication cycle: loop-a -> loop-b -> loop-a"
        );
    }

    #[rstest]
    #[case::sealed_registered_group(
        vec![OpenTagSpec::new(&OS, "plan9", "Plan 9.")],
        &["open tag `plan9` cannot be added to sealed group `Operating system`"]
    )]
    #[case::unregistered_group(
        vec![OpenTagSpec::new(&SPEED, "instant", "Instant.")],
        &["open tag `instant` cannot be added to sealed group `Speed`"]
    )]
    #[case::collides_with_sealed_label(
        vec![OpenTagSpec::new(&ENTITIES, "jj", "Shadow.")],
        &["`jj` names more than one tag, alias or group"]
    )]
    #[case::collides_with_sealed_alias(
        vec![OpenTagSpec::new(&ENTITIES, "jujutsu", "Shadow.")],
        &["`jujutsu` names more than one tag, alias or group"]
    )]
    #[case::open_alias_collides_with_open_label(
        vec![
            OpenTagSpec::new(&ENTITIES, "alpha", "Alpha.").with_aliases(["beta"]),
            OpenTagSpec::new(&ENTITIES, "beta", "Beta."),
        ],
        &["`beta` names more than one tag, alias or group"]
    )]
    #[case::open_alias_collides_with_empty_open_group(
        vec![OpenTagSpec::new(&ENTITIES, "alpha", "Alpha.").with_aliases(["entities"])],
        &["`entities` names more than one tag, alias or group"]
    )]
    #[case::unknown_parent(
        vec![OpenTagSpec::new(&ENTITIES, "alpha", "Alpha.").with_implies(["missing"])],
        &["open tag `alpha` implies unknown parent `missing`"]
    )]
    #[case::group_name_as_parent_is_unknown(
        vec![OpenTagSpec::new(&ENTITIES, "alpha", "Alpha.").with_implies(["topic"])],
        &["open tag `alpha` implies unknown parent `topic`"]
    )]
    fn builder_rejects_invalid_open_tags(
        #[case] open_tags: Vec<OpenTagSpec>,
        #[case] expected: &[&str],
    ) {
        let errors = VocabularyBuilder::from_sealed([JJ, LINUX])
            .open_group(&ENTITIES)
            .add_tags(open_tags)
            .build()
            .unwrap_err();
        let messages: Vec<String> = errors.iter().map(ToString::to_string).collect();
        assert_eq!(messages, expected);
    }

    #[test]
    fn open_group_loose_name_collision_with_sealed_group_is_rejected() {
        let errors = VocabularyBuilder::from_sealed([LINUX])
            .open_group(&LOWERCASE_OS)
            .build()
            .unwrap_err();
        assert_eq!(
            errors.as_slice(),
            [VocabularyError::DuplicateLabel {
                label: Cow::Borrowed("operating_system"),
            }]
        );
    }

    #[rstest]
    #[case::self_loop(
        &[("solo", &["solo"][..])],
        &["implication cycle: solo -> solo"]
    )]
    #[case::two_cycle_rotated_to_smallest_label(
        &[("beta", &["alpha"][..]), ("alpha", &["beta"][..])],
        &["implication cycle: alpha -> beta -> alpha"]
    )]
    #[case::three_cycle_trims_leading_tail(
        &[("tail", &["gamma"][..]), ("gamma", &["alpha"][..]), ("alpha", &["beta"][..]), ("beta", &["gamma"][..])],
        &["implication cycle: alpha -> beta -> gamma -> alpha"]
    )]
    #[case::disjoint_cycles_sorted_deterministically(
        &[("delta", &["charlie"][..]), ("charlie", &["delta"][..]), ("bravo", &["alpha"][..]), ("alpha", &["bravo"][..])],
        &["implication cycle: alpha -> bravo -> alpha", "implication cycle: charlie -> delta -> charlie"]
    )]
    #[case::cycle_node_with_acyclic_sealed_parent(
        &[("alpha", &["jj", "beta"][..]), ("beta", &["alpha"][..])],
        &["implication cycle: alpha -> beta -> alpha"]
    )]
    fn builder_reports_canonical_trimmed_cycles(
        #[case] graph: &[(&'static str, &'static [&'static str])],
        #[case] expected: &[&str],
    ) {
        let specs = graph.iter().map(|&(label, parents)| {
            OpenTagSpec::new(&ENTITIES, label, "Node.").with_implies(parents.iter().copied())
        });
        let errors = VocabularyBuilder::from_sealed([JJ])
            .open_group(&ENTITIES)
            .add_tags(specs)
            .build()
            .unwrap_err();
        let messages: Vec<String> = errors.iter().map(ToString::to_string).collect();
        assert_eq!(messages, expected);
    }

    #[test]
    fn builder_enforces_unsatisfiable_across_open_and_sealed_exclusive_groups() {
        let errors = VocabularyBuilder::from_sealed([LINUX, WINDOWS])
            .open_group(&ENTITIES)
            .open_group(&EXCLUSIVE_OPEN)
            .add_tag(
                OpenTagSpec::new(&ENTITIES, "dual-os", "Dual.").with_implies(["linux", "windows"]),
            )
            .add_tag(OpenTagSpec::new(&ENTITIES, "dual-child", "Child.").with_implies(["dual-os"]))
            .add_tag(OpenTagSpec::new(&EXCLUSIVE_OPEN, "first-ed", "First."))
            .add_tag(OpenTagSpec::new(&EXCLUSIVE_OPEN, "second-ed", "Second."))
            .add_tag(
                OpenTagSpec::new(&ENTITIES, "dual-edition", "Both editions.")
                    .with_implies(["first-ed", "second-ed"]),
            )
            .build()
            .unwrap_err();
        let messages: Vec<String> = errors.iter().map(ToString::to_string).collect();

        assert_eq!(
            errors.as_slice(),
            [
                VocabularyError::Unsatisfiable {
                    tag: Cow::Borrowed("dual-os"),
                    group: &OS,
                    conflicting: [Cow::Borrowed("linux"), Cow::Borrowed("windows")],
                },
                VocabularyError::Unsatisfiable {
                    tag: Cow::Borrowed("dual-edition"),
                    group: &EXCLUSIVE_OPEN,
                    conflicting: [Cow::Borrowed("first-ed"), Cow::Borrowed("second-ed")],
                },
            ]
        );
        assert_eq!(
            messages,
            [
                "`dual-os` implies both `linux` and `windows`, which group `Operating system` allows only one of",
                "`dual-edition` implies both `first-ed` and `second-ed`, which group `Edition` allows only one of",
            ]
        );
    }

    #[test]
    fn vocabulary_equality_distinguishes_group_policies_groups_parents_and_aliases() {
        let sealed_only = Vocabulary::new([JJ]).unwrap();
        let opened_topic = VocabularyBuilder::from_sealed([JJ])
            .open_group(&TOPIC)
            .build()
            .unwrap();
        let with_entities = VocabularyBuilder::from_sealed([JJ])
            .open_group(&TOPIC)
            .open_group(&ENTITIES)
            .build()
            .unwrap();
        let parent_jj = opened_topic
            .extend([OpenTagSpec::new(&TOPIC, "extra", "Extra.").with_implies(["jj"])])
            .unwrap();
        let parent_vcs = opened_topic
            .extend([OpenTagSpec::new(&TOPIC, "extra", "Extra.").with_implies(["vcs"])])
            .unwrap();
        let with_alias = opened_topic
            .extend([OpenTagSpec::new(&TOPIC, "extra", "Extra.")
                .with_implies(["jj"])
                .with_aliases(["ex"])])
            .unwrap();

        assert_ne!(sealed_only, opened_topic);
        assert_ne!(opened_topic, with_entities);
        assert_ne!(parent_jj, parent_vcs);
        assert_ne!(parent_jj, with_alias);
    }

    #[test]
    fn vocabulary_equality_distinguishes_same_alias_on_different_tags() {
        let base = VocabularyBuilder::from_sealed([JJ])
            .open_group(&ENTITIES)
            .build()
            .unwrap();
        let alias_on_first = base
            .extend([
                OpenTagSpec::new(&ENTITIES, "alpha", "Alpha.").with_aliases(["shared"]),
                OpenTagSpec::new(&ENTITIES, "beta", "Beta."),
            ])
            .unwrap();
        let alias_on_second = base
            .extend([
                OpenTagSpec::new(&ENTITIES, "alpha", "Alpha."),
                OpenTagSpec::new(&ENTITIES, "beta", "Beta.").with_aliases(["shared"]),
            ])
            .unwrap();

        assert_ne!(alias_on_first, alias_on_second);
    }

    #[test]
    fn empty_open_group_appears_in_groups_lookup_and_has_no_members() {
        let built = VocabularyBuilder::from_sealed([JJ])
            .open_group(&ENTITIES)
            .build()
            .unwrap();
        let group_names: Vec<&str> = built.groups().map(TagGroup::name).collect();

        assert_eq!(group_names, ["Topic", "Entities"]);
        assert_eq!(
            built.resolve("entities"),
            Err(TagLookupError::Group(&ENTITIES))
        );
        assert_eq!(built.members(&ENTITIES).count(), 0);
    }

    #[test]
    fn chained_extend_preserves_sealed_tags_and_allows_cross_batch_parents() {
        let base = VocabularyBuilder::from_sealed([JJ])
            .open_group(&ENTITIES)
            .build()
            .unwrap();
        let step_one = base
            .extend([OpenTagSpec::new(&ENTITIES, "work-a", "Work A.").with_implies(["jj"])])
            .unwrap();
        let step_two = step_one
            .extend([OpenTagSpec::new(&ENTITIES, "char-a", "Char A.").with_implies(["work-a"])])
            .unwrap();
        let [jj, char_a, vcs] = ["jj", "char-a", "vcs"].map(|label| step_two.id(label).unwrap());

        assert_eq!(step_two.sealed_tag(jj), Some(&JJ));
        assert_eq!(step_two.sealed_tag(char_a), None);
        assert!(step_two.implies(char_a, vcs));
        assert_ne!(step_one.vocabulary_id(), step_two.vocabulary_id());
    }

    #[rstest]
    #[case::sealed_multi("multi", &["zeta", "alpha"])]
    #[case::sealed_empty("fast", &[])]
    #[case::open_built_multi("work-a", &["z-alias", "a-alias"])]
    #[case::open_built_empty("plain-open", &[])]
    #[case::open_extended_owned_multi("work-c", &["z-ext", "a-ext"])]
    fn aliases_yield_declaration_order_for_sealed_open_and_extended_tags(
        #[case] label: &str,
        #[case] expected: &[&str],
    ) {
        const MULTI_ALIAS: Tag =
            Tag::new(&TOPIC, "multi", "Multi-alias.").with_aliases(&["zeta", "alpha"]);

        let base = VocabularyBuilder::from_sealed([MULTI_ALIAS, FAST])
            .open_group(&ENTITIES)
            .add_tags([
                OpenTagSpec::new(&ENTITIES, "work-a", "Work A.")
                    .with_aliases(["z-alias", "a-alias"]),
                OpenTagSpec::new(&ENTITIES, "plain-open", "No aliases."),
            ])
            .build()
            .unwrap();
        let extended = base
            .extend([OpenTagSpec::new(&ENTITIES, "work-c", "Work C.")
                .with_aliases([String::from("z-ext"), String::from("a-ext")])])
            .unwrap();

        let iter = extended.aliases(extended.id(label).unwrap());
        assert_eq!(iter.len(), expected.len());
        assert_eq!(iter.collect::<Vec<_>>(), expected);
    }

    #[test]
    fn vocabulary_equality_distinguishes_open_tag_alias_order() {
        let base = VocabularyBuilder::from_sealed([JJ])
            .open_group(&ENTITIES)
            .build()
            .unwrap();
        let first_order = base
            .extend([OpenTagSpec::new(&ENTITIES, "alpha", "Alpha.").with_aliases(["one", "two"])])
            .unwrap();
        let same_order_owned = base
            .extend([OpenTagSpec::new(&ENTITIES, "alpha", "Alpha.")
                .with_aliases([String::from("one"), String::from("two")])])
            .unwrap();
        let reversed_order = base
            .extend([OpenTagSpec::new(&ENTITIES, "alpha", "Alpha.").with_aliases(["two", "one"])])
            .unwrap();

        assert_eq!(first_order, same_order_owned);
        assert_ne!(first_order, reversed_order);
    }

    #[test]
    #[should_panic(expected = "TagId belongs to a different Vocabulary")]
    fn vocabulary_aliases_panics_on_foreign_tag_id() {
        let first = Vocabulary::new([JJ]).unwrap();
        let second = Vocabulary::new([JJ]).unwrap();
        let _ = first.aliases(second.id("jj").unwrap());
    }

    #[test]
    #[should_panic(expected = "TagId belongs to a different Vocabulary")]
    fn tag_id_from_base_vocabulary_panics_on_extended_vocabulary() {
        let base = VocabularyBuilder::from_sealed([JJ])
            .open_group(&ENTITIES)
            .build()
            .unwrap();
        let extended = base
            .extend([OpenTagSpec::new(&ENTITIES, "work-a", "Work A.")])
            .unwrap();
        let _ = extended.info(base.id("jj").unwrap());
    }
}
