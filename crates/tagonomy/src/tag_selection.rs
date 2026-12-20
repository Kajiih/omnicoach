//! Include/exclude tag rules where narrower tags override broader ones.

use std::collections::BTreeSet;
use std::fmt;

use fixedbitset::{Block, FixedBitSet};
use thiserror::Error;

use crate::errors::Errors;
use crate::expr::Expr;
use crate::tag_set::TagSet;
use crate::vocabulary::{TagId, Vocabulary, VocabularyId};

/// What a directive, or a selection's default, decides for an item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Verdict {
    /// Keep the item.
    Include,
    /// Drop the item.
    Exclude,
}

/// A tag given both [`Verdict::Include`] and [`Verdict::Exclude`], which [`TagSelection::new`]
/// and [`TagSelection::override_with`] reject.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Error)]
#[error("conflicting include and exclude directives for tag #{}", self.tag.index())]
pub struct TagConflict {
    /// The conflicting tag.
    pub tag: TagId,
}

impl TagConflict {
    /// Returns a [`fmt::Display`] adapter formatting this conflict with the tag's canonical label
    /// from `vocabulary`.
    ///
    /// # Panics
    ///
    /// Panics when formatted if `self.tag` belongs to a different [`Vocabulary`].
    #[must_use]
    pub const fn display(self, vocabulary: &Vocabulary) -> TagConflictDisplay<'_> {
        TagConflictDisplay {
            conflict: self,
            vocabulary,
        }
    }
}

/// Vocabulary-backed [`fmt::Display`] adapter for a [`TagConflict`], returned by
/// [`TagConflict::display`].
#[derive(Debug, Clone, Copy)]
pub struct TagConflictDisplay<'a> {
    conflict: TagConflict,
    vocabulary: &'a Vocabulary,
}

impl fmt::Display for TagConflictDisplay<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "`{}` cannot be both included and excluded",
            self.vocabulary.info(self.conflict.tag).label
        )
    }
}

/// A [`TagSelection`]'s verdict on a [`TagSet`], and why.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TagDecision {
    /// The verdict.
    pub verdict: Verdict,
    /// What decided it.
    pub reason: TagReason,
}

/// What decided a [`TagDecision`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TagReason {
    /// No directive matched any tag of the set: the selection's default.
    Default,
    /// The directive on `tag`, applied through the item's explicit tag `source`.
    /// [`Vocabulary::chain`] lists the implications from `tag` down to `source`, and
    /// [`Vocabulary::chain_through`] prepends the root chain above `tag`.
    Tag {
        /// The directive's tag.
        tag: TagId,
        /// The item's explicit tag that implies `tag` (`tag` itself when explicit).
        source: TagId,
    },
}

/// Include/exclude rules over a [`Vocabulary`] where narrower tags override broader ones.
///
/// For example, if `ebpf` implies `linux` and `linux` implies `os`:
///
/// - Excluding `os` and including `linux` drops other `os` items while keeping `linux` and `ebpf`.
/// - Each explicit tag on an item is checked independently; if one branch resolves to
///   [`Verdict::Include`] and another resolves to [`Verdict::Exclude`], [`Verdict::Exclude`] wins.
/// - If no rule matches any of the item's tags, the selection falls back to its default verdict.
///
/// A `TagSelection` is owned and bound to the [`Vocabulary`] that created it: passing a different
/// [`Vocabulary`], [`TagSet`], or [`TagId`] panics deterministically. [`PartialEq`] compares
/// owning vocabulary identity, default verdict, and configured directives (not behavioral
/// equivalence across different directive sets).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TagSelection {
    vocabulary_id: VocabularyId,
    default: Verdict,
    tagged: FixedBitSet,
    excluded: FixedBitSet,
}

impl TagSelection {
    /// Builds a tag selection over `vocabulary` deciding `default` unless overridden by
    /// `directives`.
    ///
    /// # Panics
    ///
    /// Panics if any [`TagId`] in `directives` belongs to a different [`Vocabulary`].
    ///
    /// # Errors
    ///
    /// Returns every [`TagConflict`], ordered by [`TagId`], if any tag is given both
    /// verdicts.
    pub fn new(
        vocabulary: &Vocabulary,
        default: Verdict,
        directives: impl IntoIterator<Item = (TagId, Verdict)>,
    ) -> Result<Self, Errors<TagConflict>> {
        Self::from_parts(
            vocabulary.vocabulary_id(),
            vocabulary.tags().len(),
            default,
            directives,
        )
    }

    /// Builds a new tag selection by applying `directives` on top of `self`.
    ///
    /// Keeps [`Self::default_verdict`] and every directive from `self` not mentioned in
    /// `directives`; any tag in `directives` replaces only its own previous verdict in `self`
    /// without removing directives on narrower or broader tags (normal specificity precedence
    /// still applies to the merged selection). Repeating the same verdict for a tag within
    /// `directives` is allowed.
    ///
    /// # Panics
    ///
    /// Panics if any [`TagId`] in `directives` belongs to a different [`Vocabulary`].
    ///
    /// # Errors
    ///
    /// Returns every [`TagConflict`], ordered by [`TagId`], if `directives` itself gives the same
    /// tag both verdicts.
    pub fn override_with(
        &self,
        directives: impl IntoIterator<Item = (TagId, Verdict)>,
    ) -> Result<Self, Errors<TagConflict>> {
        let layer = Self::from_parts(
            self.vocabulary_id,
            self.tagged.len(),
            self.default,
            directives,
        )?;
        Ok(self.merge_layer(&layer))
    }

    /// The selection's verdict on `tags`, and why.
    ///
    /// # Panics
    ///
    /// Panics if `vocabulary` or `tags` belongs to a different [`Vocabulary`].
    #[must_use]
    pub fn decide(&self, vocabulary: &Vocabulary, tags: &TagSet) -> TagDecision {
        self.decide_skipping(vocabulary, tags, None)
    }

    /// Whether `self` includes `tags` (`self.decide(vocabulary, tags).verdict == Verdict::Include`).
    ///
    /// # Panics
    ///
    /// Panics if `vocabulary` or `tags` belongs to a different [`Vocabulary`].
    #[must_use]
    pub fn matches(&self, vocabulary: &Vocabulary, tags: &TagSet) -> bool {
        self.decide(vocabulary, tags).verdict == Verdict::Include
    }

    /// Converts this selection into an equivalent boolean [`Expr`].
    ///
    /// For every valid [`TagSet`] under `vocabulary`, `self.to_expr(vocabulary).matches(&tags)`
    /// returns the exact same result as `self.matches(vocabulary, &tags)`. Subtrees whose verdicts
    /// are uniform collapse to [`Expr::Tag`], falling back to [`Expr::ExplicitTag`] only for
    /// non-uniform excluded ancestors. This lets you combine a config-based selection with an
    /// ad-hoc CLI filter (`selection.to_expr(&vocab) & cli_query`) without expanding large
    /// subtrees.
    ///
    /// # Panics
    ///
    /// Panics if `vocabulary` is a different [`Vocabulary`].
    #[must_use]
    pub fn to_expr(&self, vocabulary: &Vocabulary) -> Expr {
        self.assert_owns_vocabulary(vocabulary);
        let tag_count = vocabulary.tags().len();
        let mut included = FixedBitSet::with_capacity(tag_count);
        let mut excluded = FixedBitSet::with_capacity(tag_count);

        for source in vocabulary.tags() {
            match self
                .source_decision(vocabulary, source, None)
                .map(|decision| decision.verdict)
            {
                Some(Verdict::Exclude) => excluded.insert(source.index()),
                Some(Verdict::Include) => included.insert(source.index()),
                None => {}
            }
        }

        match self.default {
            Verdict::Include => !Expr::any(collapse_excluded(vocabulary, &excluded)),
            Verdict::Exclude => {
                if included.is_clear() {
                    return Expr::None;
                }
                let include_terms: Vec<Expr> = maximal_members(vocabulary, &included)
                    .ones()
                    .map(|index| Expr::Tag(vocabulary.id_at(index)))
                    .collect();
                Expr::any(include_terms) & !Expr::any(collapse_excluded(vocabulary, &excluded))
            }
        }
    }

    /// The selection's default verdict when no directive matches.
    #[must_use]
    pub const fn default_verdict(&self) -> Verdict {
        self.default
    }

    /// The [`VocabularyId`] of the vocabulary this selection belongs to.
    #[must_use]
    pub const fn vocabulary_id(&self) -> VocabularyId {
        self.vocabulary_id
    }

    /// Builds a tag selection directly from a validated owner token and tag capacity.
    pub(crate) fn from_parts(
        vocabulary_id: VocabularyId,
        tag_count: usize,
        default: Verdict,
        directives: impl IntoIterator<Item = (TagId, Verdict)>,
    ) -> Result<Self, Errors<TagConflict>> {
        let mut included = FixedBitSet::with_capacity(tag_count);
        let mut excluded = FixedBitSet::with_capacity(tag_count);
        let mut tagged = FixedBitSet::with_capacity(tag_count);
        let mut conflicting = BTreeSet::new();

        for (tag, verdict) in directives {
            assert_eq!(
                tag.vocabulary_id(),
                vocabulary_id,
                "TagId belongs to a different Vocabulary"
            );
            let index = tag.index();
            let (same, opposite) = match verdict {
                Verdict::Include => (&mut included, &excluded),
                Verdict::Exclude => (&mut excluded, &included),
            };
            same.insert(index);
            tagged.insert(index);
            if opposite.contains(index) {
                conflicting.insert(tag);
            }
        }
        if conflicting.is_empty() {
            Ok(Self {
                vocabulary_id,
                default,
                tagged,
                excluded,
            })
        } else {
            Err(Errors::new(
                conflicting
                    .into_iter()
                    .map(|tag| TagConflict { tag })
                    .collect(),
            ))
        }
    }

    /// Number of tag slots in the owning vocabulary.
    pub(crate) fn tag_count(&self) -> usize {
        self.tagged.len()
    }

    /// Combines `self` with a validated override `layer` built on the same vocabulary.
    pub(crate) fn merge_layer(&self, layer: &Self) -> Self {
        let mut tagged = self.tagged.clone();
        tagged.union_with(&layer.tagged);
        let mut excluded = self.excluded.clone();
        excluded.difference_with(&layer.tagged);
        excluded.union_with(&layer.excluded);
        Self {
            vocabulary_id: self.vocabulary_id,
            default: self.default,
            tagged,
            excluded,
        }
    }

    /// Every tag carrying a directive in this selection paired with its [`Verdict`], in
    /// vocabulary order.
    pub(crate) fn directives(&self) -> impl Iterator<Item = (TagId, Verdict)> + '_ {
        let owner = self.vocabulary_id;
        self.tagged.ones().map(move |index| {
            let verdict = if self.excluded.contains(index) {
                Verdict::Exclude
            } else {
                Verdict::Include
            };
            (TagId::new(owner, index), verdict)
        })
    }

    /// Evaluates `tags` while ignoring `skipped` as if it had never been passed to [`Self::new`].
    pub(crate) fn decide_skipping(
        &self,
        vocabulary: &Vocabulary,
        tags: &TagSet,
        skipped: Option<TagId>,
    ) -> TagDecision {
        self.assert_owns_vocabulary(vocabulary);
        assert_eq!(
            tags.vocabulary_id(),
            self.vocabulary_id,
            "TagSet belongs to a different Vocabulary"
        );
        let skipped_index = skipped.map(TagId::index);
        let mut first_include = None;
        for &source in tags.explicit() {
            if let Some(decision) = self.source_decision(vocabulary, source, skipped_index) {
                if decision.verdict == Verdict::Exclude {
                    return decision;
                }
                first_include.get_or_insert(decision);
            }
        }
        first_include.unwrap_or(TagDecision {
            verdict: self.default,
            reason: TagReason::Default,
        })
    }

    fn assert_owns_vocabulary(&self, vocabulary: &Vocabulary) {
        assert_eq!(
            vocabulary.vocabulary_id(),
            self.vocabulary_id,
            "TagSelection belongs to a different Vocabulary"
        );
    }

    /// The winning directive decision contributed by explicit tag `source`, ignoring `skipped`.
    fn source_decision(
        &self,
        vocabulary: &Vocabulary,
        source: TagId,
        skipped: Option<usize>,
    ) -> Option<TagDecision> {
        let closure = vocabulary.closure(source);
        let mut first_include = None;
        for index in self.tagged.intersection(closure) {
            if Some(index) == skipped {
                continue;
            }
            let tag = vocabulary.id_at(index);
            if intersects_both_except(
                &self.tagged,
                closure,
                vocabulary.strict_narrower(tag),
                skipped,
            ) {
                continue;
            }
            let reason = TagReason::Tag { tag, source };
            if self.excluded.contains(index) {
                return Some(TagDecision {
                    verdict: Verdict::Exclude,
                    reason,
                });
            }
            first_include.get_or_insert(TagDecision {
                verdict: Verdict::Include,
                reason,
            });
        }
        first_include
    }
}

/// Covers `excluded` with [`Expr::Tag`] for maximal uniformly-excluded subtrees and
/// [`Expr::ExplicitTag`] for remaining non-uniform ancestors, in vocabulary order.
fn collapse_excluded(vocabulary: &Vocabulary, excluded: &FixedBitSet) -> Vec<Expr> {
    let mut uniform = FixedBitSet::with_capacity(vocabulary.tags().len());
    for index in excluded.ones() {
        if vocabulary
            .strict_narrower(vocabulary.id_at(index))
            .is_subset(excluded)
        {
            uniform.insert(index);
        }
    }
    let maximal_uniform = maximal_members(vocabulary, &uniform);
    excluded
        .ones()
        .filter_map(|index| {
            let tag = vocabulary.id_at(index);
            if maximal_uniform.contains(index) {
                Some(Expr::Tag(tag))
            } else if !uniform.contains(index) {
                Some(Expr::ExplicitTag(tag))
            } else {
                None
            }
        })
        .collect()
}

/// Returns the tags in `set` that have no strictly broader ancestor in `set`.
fn maximal_members(vocabulary: &Vocabulary, set: &FixedBitSet) -> FixedBitSet {
    let mut maximal = FixedBitSet::with_capacity(vocabulary.tags().len());
    for index in set.ones() {
        let closure = vocabulary.closure(vocabulary.id_at(index));
        if !intersects_both_except(set, closure, closure, Some(index)) {
            maximal.insert(index);
        }
    }
    maximal
}

/// Whether any bit other than `skipped` belongs to `base`, `first`, and `second`.
fn intersects_both_except(
    base: &FixedBitSet,
    first: &FixedBitSet,
    second: &FixedBitSet,
    skipped: Option<usize>,
) -> bool {
    let block_bits = Block::BITS as usize;
    let skipped_block = skipped.map(|index| (index / block_bits, index % block_bits));
    base.as_slice()
        .iter()
        .zip(first.as_slice())
        .zip(second.as_slice())
        .enumerate()
        .any(|(block_index, ((&word, &left), &right))| {
            let mut mask = word & left & right;
            if let Some((target_block, bit_offset)) = skipped_block
                && block_index == target_block
            {
                mask &= !(1 << bit_offset);
            }
            mask != 0
        })
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;
    use crate::tag::{Cardinality, Tag, TagGroup};

    const TOPIC: TagGroup = TagGroup::new("Topic", Cardinality::Any);
    const OS: Tag = Tag::new(&TOPIC, "os", "OS.");
    const LINUX: Tag = Tag::new(&TOPIC, "linux", "Linux.").with_implies(&[OS]);
    const KERNEL: Tag = Tag::new(&TOPIC, "kernel", "Kernel.").with_implies(&[OS]);
    const EBPF: Tag = Tag::new(&TOPIC, "ebpf", "eBPF.").with_implies(&[LINUX, KERNEL]);
    const SUPER_EBPF: Tag = Tag::new(&TOPIC, "super-ebpf", "Super eBPF.").with_implies(&[EBPF]);
    const SIBLING: Tag = Tag::new(&TOPIC, "sibling", "Sibling.").with_implies(&[OS]);
    const SIBLING_CHILD: Tag =
        Tag::new(&TOPIC, "sibling-child", "Sibling child.").with_implies(&[SIBLING]);
    const OTHER: Tag = Tag::new(&TOPIC, "other", "Other.");

    fn vocabulary() -> Vocabulary {
        Vocabulary::new([EBPF, SIBLING, OTHER]).unwrap()
    }

    fn deep_vocabulary() -> Vocabulary {
        Vocabulary::new([
            OS,
            LINUX,
            KERNEL,
            EBPF,
            SUPER_EBPF,
            SIBLING,
            SIBLING_CHILD,
            OTHER,
        ])
        .unwrap()
    }

    #[rstest]
    #[case::default_include(Verdict::Include, &[], &[])]
    #[case::default_exclude(Verdict::Exclude, &[], &[])]
    #[case::include_only_under_default_exclude(Verdict::Exclude, &["linux"], &[])]
    #[case::parent_include_child_exclude(Verdict::Exclude, &["os"], &["linux"])]
    #[case::parent_exclude_child_include(Verdict::Include, &["linux"], &["os"])]
    #[case::parent_exclude_child_include_default_exclude(Verdict::Exclude, &["linux"], &["os"])]
    #[case::diamond_tie_exclude_wins(Verdict::Exclude, &["linux"], &["kernel"])]
    fn to_expr_matches_tag_selection_across_all_tag_sets(
        #[case] default: Verdict,
        #[case] include: &[&str],
        #[case] exclude: &[&str],
    ) {
        let vocab = vocabulary();
        let directives = include
            .iter()
            .map(|label| (vocab.id(label).unwrap(), Verdict::Include))
            .chain(
                exclude
                    .iter()
                    .map(|label| (vocab.id(label).unwrap(), Verdict::Exclude)),
            );
        let selection = TagSelection::new(&vocab, default, directives).unwrap();
        let lowered = selection.to_expr(&vocab);

        let samples: &[&[Tag]] = &[
            &[],
            &[OS],
            &[LINUX],
            &[SIBLING],
            &[EBPF],
            &[OTHER],
            &[LINUX, SIBLING],
            &[EBPF, OTHER],
        ];
        let attached: Vec<TagSet> = samples
            .iter()
            .map(|raw| TagSet::new(&vocab, raw.iter().copied()).unwrap())
            .collect();
        let lowered_verdicts: Vec<bool> =
            attached.iter().map(|tags| lowered.matches(tags)).collect();
        let selection_verdicts: Vec<bool> = attached
            .iter()
            .map(|tags| selection.matches(&vocab, tags))
            .collect();
        assert_eq!(lowered_verdicts, selection_verdicts);
    }

    #[rstest]
    #[case::exclude_only_under_default_exclude_collapses_to_none(
        Verdict::Exclude,
        &[],
        &["os"],
        |_: &Vocabulary| Expr::None
    )]
    #[case::include_subtree_collapses_to_single_tag(
        Verdict::Exclude,
        &["os"],
        &[],
        |vocab: &Vocabulary| Expr::Tag(vocab.id("os").unwrap())
    )]
    #[case::include_with_excluded_child_collapses_both_sides(
        Verdict::Exclude,
        &["os"],
        &["linux"],
        |vocab: &Vocabulary| Expr::Tag(vocab.id("os").unwrap()) & !Expr::Tag(vocab.id("linux").unwrap())
    )]
    #[case::exclude_parent_with_included_child_collapses_uniform_sibling_subtree(
        Verdict::Include,
        &["linux"],
        &["os"],
        |vocab: &Vocabulary| !(
            Expr::ExplicitTag(vocab.id("os").unwrap())
                | Expr::ExplicitTag(vocab.id("kernel").unwrap())
                | Expr::Tag(vocab.id("sibling").unwrap())
        )
    )]
    #[case::three_level_alternation_collapses_uniform_diamond_branch_and_sibling(
        Verdict::Include,
        &["linux"],
        &["os", "ebpf"],
        |vocab: &Vocabulary| !(
            Expr::ExplicitTag(vocab.id("os").unwrap())
                | Expr::Tag(vocab.id("kernel").unwrap())
                | Expr::Tag(vocab.id("sibling").unwrap())
        )
    )]
    #[case::four_level_alternation_collapses_deep_leaf_while_keeping_non_uniform_ancestors_explicit(
        Verdict::Include,
        &["linux"],
        &["os", "super-ebpf"],
        |vocab: &Vocabulary| !(
            Expr::ExplicitTag(vocab.id("os").unwrap())
                | Expr::ExplicitTag(vocab.id("kernel").unwrap())
                | Expr::Tag(vocab.id("super-ebpf").unwrap())
                | Expr::Tag(vocab.id("sibling").unwrap())
        )
    )]
    #[case::diamond_tie_collapses_both_branches(
        Verdict::Exclude,
        &["linux"],
        &["kernel"],
        |vocab: &Vocabulary| Expr::Tag(vocab.id("linux").unwrap()) & !Expr::Tag(vocab.id("kernel").unwrap())
    )]
    #[case::diamond_three_level_override_keeps_non_uniform_excluded_ancestors_explicit(
        Verdict::Exclude,
        &["linux", "super-ebpf"],
        &["kernel"],
        |vocab: &Vocabulary| Expr::Tag(vocab.id("linux").unwrap())
            & !(Expr::ExplicitTag(vocab.id("kernel").unwrap())
                | Expr::ExplicitTag(vocab.id("ebpf").unwrap()))
    )]
    fn to_expr_collapses_uniform_subtrees_and_preserves_equivalence(
        #[case] default: Verdict,
        #[case] include: &[&str],
        #[case] exclude: &[&str],
        #[case] build_expected: fn(&Vocabulary) -> Expr,
    ) {
        let vocab = deep_vocabulary();
        let directives = include
            .iter()
            .map(|&label| (vocab.id(label).unwrap(), Verdict::Include))
            .chain(
                exclude
                    .iter()
                    .map(|&label| (vocab.id(label).unwrap(), Verdict::Exclude)),
            );
        let selection = TagSelection::new(&vocab, default, directives).unwrap();
        let lowered = selection.to_expr(&vocab);
        let expected_expr = build_expected(&vocab);

        let samples: &[&[Tag]] = &[
            &[],
            &[OS],
            &[LINUX],
            &[KERNEL],
            &[EBPF],
            &[SUPER_EBPF],
            &[SIBLING],
            &[SIBLING_CHILD],
            &[OTHER],
            &[LINUX, KERNEL],
            &[LINUX, SIBLING_CHILD],
            &[SUPER_EBPF, SIBLING],
            &[SUPER_EBPF, OTHER],
        ];
        let attached: Vec<TagSet> = samples
            .iter()
            .map(|raw| TagSet::new(&vocab, raw.iter().copied()).unwrap())
            .collect();
        let lowered_verdicts: Vec<bool> =
            attached.iter().map(|tags| lowered.matches(tags)).collect();
        let selection_verdicts: Vec<bool> = attached
            .iter()
            .map(|tags| selection.matches(&vocab, tags))
            .collect();

        assert_eq!(lowered, expected_expr);
        assert_eq!(lowered_verdicts, selection_verdicts);
    }

    #[test]
    fn to_expr_collapses_multi_block_subtree_with_override_to_two_tag_checks() {
        let root_slice: &'static [Tag] =
            Box::leak(vec![Tag::new(&TOPIC, "anime", "Root.")].into_boxed_slice());
        let branch_slice: &'static [Tag] = Box::leak(
            vec![Tag::new(&TOPIC, "studio", "Branch.").with_implies(root_slice)].into_boxed_slice(),
        );
        let mut tags = vec![root_slice[0], branch_slice[0]];
        tags.extend((0..100).map(|index| {
            let label: &'static str = Box::leak(format!("studio-{index}").into_boxed_str());
            Tag::new(&TOPIC, label, "Excluded leaf.").with_implies(branch_slice)
        }));
        tags.extend((0..1_398).map(|index| {
            let label: &'static str = Box::leak(format!("title-{index}").into_boxed_str());
            Tag::new(&TOPIC, label, "Included leaf.").with_implies(root_slice)
        }));

        let vocab = Vocabulary::new(tags.iter().copied()).unwrap();
        let root = vocab.id("anime").unwrap();
        let branch = vocab.id("studio").unwrap();
        let selection = TagSelection::new(
            &vocab,
            Verdict::Exclude,
            [(root, Verdict::Include), (branch, Verdict::Exclude)],
        )
        .unwrap();
        let lowered = selection.to_expr(&vocab);

        let probe_sets: Vec<TagSet> = [
            vec![root_slice[0]],
            vec![branch_slice[0]],
            vec![tags[50]],
            vec![tags[150]],
            vec![tags[1_499]],
            vec![tags[50], tags[1_499]],
        ]
        .into_iter()
        .map(|raw| TagSet::new(&vocab, raw).unwrap())
        .collect();
        let lowered_verdicts: Vec<bool> =
            probe_sets.iter().map(|set| lowered.matches(set)).collect();
        let selection_verdicts: Vec<bool> = probe_sets
            .iter()
            .map(|set| selection.matches(&vocab, set))
            .collect();

        assert_eq!(lowered, Expr::Tag(root) & !Expr::Tag(branch));
        assert_eq!(lowered_verdicts, selection_verdicts);
    }

    #[test]
    fn conflicting_tag_directives_are_rejected_in_tag_order() {
        let vocab = vocabulary();
        let [os, linux] = ["os", "linux"].map(|label| vocab.id(label).unwrap());
        let conflicts = TagSelection::new(
            &vocab,
            Verdict::Include,
            [
                (os, Verdict::Include),
                (linux, Verdict::Include),
                (os, Verdict::Exclude),
                (linux, Verdict::Exclude),
            ],
        )
        .unwrap_err();
        let mut expected = vec![TagConflict { tag: os }, TagConflict { tag: linux }];
        expected.sort_by_key(|conflict| conflict.tag);
        assert_eq!(conflicts.as_slice(), expected.as_slice());
        assert_eq!(
            conflicts[0].display(&vocab).to_string(),
            format!(
                "`{}` cannot be both included and excluded",
                vocab.info(conflicts[0].tag).label
            )
        );
        assert_eq!(
            conflicts[0].to_string(),
            format!(
                "conflicting include and exclude directives for tag #{}",
                conflicts[0].tag.index()
            )
        );
    }

    #[rstest]
    #[case::include_to_exclude(
        Verdict::Exclude,
        &[("linux", Verdict::Include), ("other", Verdict::Include)],
        &[("linux", Verdict::Exclude)],
        &[(&[LINUX][..], false), (&[OTHER][..], true), (&[SIBLING][..], false)],
    )]
    #[case::exclude_to_include_under_default_exclude(
        Verdict::Exclude,
        &[("linux", Verdict::Exclude), ("other", Verdict::Include)],
        &[("linux", Verdict::Include), ("linux", Verdict::Include)],
        &[(&[LINUX][..], true), (&[OTHER][..], true), (&[SIBLING][..], false)],
    )]
    #[case::broader_override_keeps_narrower_directive(
        Verdict::Include,
        &[("os", Verdict::Include), ("linux", Verdict::Include)],
        &[("os", Verdict::Exclude)],
        &[(&[LINUX][..], true), (&[SIBLING][..], false), (&[OTHER][..], true)],
    )]
    #[case::adds_new_include_tag_absent_from_base(
        Verdict::Exclude,
        &[("other", Verdict::Include)],
        &[("linux", Verdict::Include)],
        &[(&[LINUX][..], true), (&[OTHER][..], true), (&[SIBLING][..], false)],
    )]
    #[case::adds_new_narrower_exclude_tag_absent_from_base(
        Verdict::Include,
        &[("os", Verdict::Include)],
        &[("linux", Verdict::Exclude)],
        &[(&[LINUX][..], false), (&[SIBLING][..], true), (&[OTHER][..], true)],
    )]
    fn override_with_replaces_only_overridden_tags_and_matches_to_expr(
        #[case] default: Verdict,
        #[case] base_directives: &[(&str, Verdict)],
        #[case] override_directives: &[(&str, Verdict)],
        #[case] expected: &[(&[Tag], bool)],
    ) {
        let vocab = vocabulary();
        let resolve = |pairs: &[(&str, Verdict)]| {
            pairs
                .iter()
                .map(|&(label, verdict)| (vocab.id(label).unwrap(), verdict))
                .collect::<Vec<_>>()
        };
        let base = TagSelection::new(&vocab, default, resolve(base_directives)).unwrap();
        let overridden = base.override_with(resolve(override_directives)).unwrap();
        let lowered = overridden.to_expr(&vocab);
        let actual: Vec<(bool, bool)> = expected
            .iter()
            .map(|&(tags, _)| {
                let set = TagSet::new(&vocab, tags.iter().copied()).unwrap();
                (overridden.matches(&vocab, &set), lowered.matches(&set))
            })
            .collect();
        let expected_pairs: Vec<(bool, bool)> =
            expected.iter().map(|&(_, want)| (want, want)).collect();
        assert_eq!(actual, expected_pairs);
        assert_eq!(overridden.default_verdict(), default);
    }

    #[test]
    fn override_with_keeps_base_unmutated() {
        let vocab = vocabulary();
        let linux = vocab.id("linux").unwrap();
        let base =
            TagSelection::new(&vocab, Verdict::Exclude, [(linux, Verdict::Include)]).unwrap();
        let linux_tags = TagSet::new(&vocab, [LINUX]).unwrap();

        let overridden = base.override_with([(linux, Verdict::Exclude)]).unwrap();

        assert!(base.matches(&vocab, &linux_tags));
        assert!(!overridden.matches(&vocab, &linux_tags));
    }

    #[test]
    fn override_with_rejects_intra_layer_conflicts_in_tag_order() {
        let vocab = vocabulary();
        let [os, linux] = ["os", "linux"].map(|label| vocab.id(label).unwrap());
        let base =
            TagSelection::new(&vocab, Verdict::Exclude, [(linux, Verdict::Include)]).unwrap();

        let conflicts = base
            .override_with([
                (os, Verdict::Include),
                (linux, Verdict::Include),
                (os, Verdict::Exclude),
                (linux, Verdict::Exclude),
            ])
            .unwrap_err();
        let mut expected = vec![TagConflict { tag: os }, TagConflict { tag: linux }];
        expected.sort_by_key(|conflict| conflict.tag);
        assert_eq!(conflicts.as_slice(), expected.as_slice());
    }

    #[rstest]
    #[case::shared_in_later_block(&[105], &[105, 115], None, true)]
    #[case::masked_skipped_bit(&[105], &[105, 115], Some(105), false)]
    #[case::skipped_in_other_block_keeps_hit(&[105], &[105, 115], Some(1), true)]
    #[case::pairwise_without_common_triple(&[1], &[105], None, false)]
    fn intersects_both_except_handles_multi_block_bitsets(
        #[case] first_bits: &[usize],
        #[case] second_bits: &[usize],
        #[case] skipped: Option<usize>,
        #[case] expected: bool,
    ) {
        let make = |indices: &[usize]| {
            let mut set = FixedBitSet::with_capacity(130);
            for &index in indices {
                set.insert(index);
            }
            set
        };
        assert_eq!(
            intersects_both_except(
                &make(&[1, 105]),
                &make(first_bits),
                &make(second_bits),
                skipped
            ),
            expected
        );
    }

    #[test]
    fn owned_tag_selection_exposes_vocabulary_id_and_canonical_equality() {
        struct Bundle {
            vocabulary: Vocabulary,
            selection: TagSelection,
        }
        let vocab = vocabulary();
        let [os, linux] = ["os", "linux"].map(|label| vocab.id(label).unwrap());
        let direct = TagSelection::new(
            &vocab,
            Verdict::Include,
            [(os, Verdict::Exclude), (linux, Verdict::Include)],
        )
        .unwrap();
        let overridden = TagSelection::new(
            &vocab,
            Verdict::Include,
            [(linux, Verdict::Exclude), (os, Verdict::Exclude)],
        )
        .unwrap()
        .override_with([(linux, Verdict::Include)])
        .unwrap();
        let other_vocab = vocabulary();
        let [other_os, other_linux] = ["os", "linux"].map(|label| other_vocab.id(label).unwrap());
        let other = TagSelection::new(
            &other_vocab,
            Verdict::Include,
            [
                (other_os, Verdict::Exclude),
                (other_linux, Verdict::Include),
            ],
        )
        .unwrap();
        let bundle = Bundle {
            vocabulary: vocab,
            selection: direct,
        };

        assert_eq!(
            bundle.selection.vocabulary_id(),
            bundle.vocabulary.vocabulary_id()
        );
        assert_eq!(bundle.selection, overridden);
        assert_ne!(bundle.selection, other);
        assert!(bundle.selection.matches(
            &bundle.vocabulary,
            &TagSet::new(&bundle.vocabulary, [LINUX]).unwrap()
        ));
    }

    #[test]
    #[should_panic(expected = "TagId belongs to a different Vocabulary")]
    fn new_panics_on_tag_id_from_another_vocabulary() {
        let fixture = foreign_tag_fixture();
        let foreign = fixture.foreign.id("linux").unwrap();
        let _ = TagSelection::new(
            &fixture.owned,
            Verdict::Include,
            [(foreign, Verdict::Exclude)],
        );
    }

    #[test]
    #[should_panic(expected = "TagId belongs to a different Vocabulary")]
    fn override_with_panics_on_tag_id_from_another_vocabulary() {
        let fixture = foreign_tag_fixture();
        let foreign = fixture.foreign.id("linux").unwrap();
        let _ = fixture
            .selection
            .override_with([(foreign, Verdict::Exclude)]);
    }

    #[test]
    #[should_panic(expected = "TagSelection belongs to a different Vocabulary")]
    fn decide_panics_on_different_vocabulary_even_for_empty_tag_set() {
        let fixture = foreign_tag_fixture();
        let empty = TagSet::new(&fixture.owned, []).unwrap();
        let _ = fixture.selection.decide(&fixture.foreign, &empty);
    }

    #[test]
    #[should_panic(expected = "TagSet belongs to a different Vocabulary")]
    fn decide_panics_on_empty_tag_set_from_another_vocabulary() {
        let fixture = foreign_tag_fixture();
        let foreign = TagSet::new(&fixture.foreign, []).unwrap();
        let _ = fixture.selection.decide(&fixture.owned, &foreign);
    }

    #[test]
    #[should_panic(expected = "TagSelection belongs to a different Vocabulary")]
    fn to_expr_panics_on_different_vocabulary_even_when_empty() {
        let fixture = foreign_tag_fixture();
        let _ = fixture.selection.to_expr(&fixture.foreign);
    }

    struct ForeignTagFixture {
        owned: Vocabulary,
        foreign: Vocabulary,
        selection: TagSelection,
    }

    fn foreign_tag_fixture() -> ForeignTagFixture {
        let owned = vocabulary();
        let foreign = vocabulary();
        let selection = TagSelection::new(&owned, Verdict::Include, []).unwrap();
        ForeignTagFixture {
            owned,
            foreign,
            selection,
        }
    }
}
