//! Validated tags for a single item, storing both explicit tags and all tags they imply.

use std::borrow::Cow;

use fixedbitset::FixedBitSet;
use thiserror::Error;

use crate::errors::Errors;
use crate::tag::{Tag, TagGroup};
use crate::vocabulary::{TagId, Vocabulary, VocabularyId};

/// Why a list of tags is not a valid [`TagSet`] under a [`Vocabulary`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum TagSetError {
    /// A tag's label is not a canonical tag of the vocabulary.
    #[error("`{tag}` is not a tag of the vocabulary")]
    UnknownTag {
        /// The unknown tag's label.
        tag: Cow<'static, str>,
    },
    /// A tag shares its canonical label with a vocabulary tag defined differently.
    #[error("`{tag}` differs from the vocabulary's definition")]
    RedefinedTag {
        /// The redefined tag's label.
        tag: Cow<'static, str>,
    },
    /// The same tag appears more than once in the explicit list.
    #[error("`{tag}` is listed more than once")]
    RepeatedTag {
        /// The repeated tag's label.
        tag: Cow<'static, str>,
    },
    /// A tag is already implied by a more specific tag on the same item (for example, listing both
    /// `linux` and `ebpf` when `ebpf` already implies `linux`).
    #[error("remove `{tag}`, it is implied by `{implied_by}`")]
    RedundantTag {
        /// The implied broader tag's label.
        tag: Cow<'static, str>,
        /// The narrower explicit tag's label.
        implied_by: Cow<'static, str>,
    },
    /// None of the item's explicit or implied tags belong to a required group (`AtLeastOne` or
    /// `ExactlyOne`).
    #[error("carries no tag of group `{}`", group.name())]
    MissingGroup {
        /// The required group.
        group: &'static TagGroup,
    },
    /// Two of the item's explicit or implied tags belong to an exclusive group (`AtMostOne` or
    /// `ExactlyOne`) and neither implies the other (for example, `linux` and `windows`).
    #[error(
        "carries both `{}` and `{}`, which group `{}` allows only one of",
        conflicting[0],
        conflicting[1],
        group.name()
    )]
    ExclusiveGroup {
        /// The exclusive group.
        group: &'static TagGroup,
        /// The two conflicting tags' labels.
        conflicting: [Cow<'static, str>; 2],
    },
}

/// A redundant ancestor tag dropped by [`TagSet::normalize_ids`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PrunedTag {
    /// The broader tag that was dropped.
    pub redundant: TagId,
    /// A narrower surviving tag that already implies `redundant`.
    pub implied_by: TagId,
}

/// Output of [`TagSet::normalize_ids`]: the validated [`TagSet`] plus any repeated or redundant
/// tags removed during normalization.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NormalizedTagSet {
    /// The validated tag set with duplicates and redundant ancestors removed (preserving
    /// first-occurrence order).
    pub tags: TagSet,
    /// Tags that appeared more than once in the input (each reported once, in order of first
    /// duplication).
    pub duplicates: Vec<TagId>,
    /// Broader tags pruned because another input tag already implies them (in input order).
    pub pruned: Vec<PrunedTag>,
}

/// A single item's validated tags under a [`Vocabulary`].
///
/// Every `TagSet` guarantees three properties:
///
/// - **Most-specific explicit tags only**: no tag is repeated or already implied by another
///   explicit tag (for example, `[ebpf]` is valid; `[ebpf, linux]` is rejected as redundant).
/// - **Precomputed implied tags**: [`TagSet::carries`] checks both explicit tags and every broader
///   tag they imply in constant time.
/// - **Group rules satisfied**: every required group has at least one tag, and every exclusive
///   group has at most one tag (or one implication chain).
///
/// A `TagSet` is bound to the [`Vocabulary`] that created it: passing a [`TagId`] from another
/// vocabulary to [`Self::carries`] or [`Self::carries_explicit`] panics deterministically.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TagSet {
    vocabulary_id: VocabularyId,
    explicit: Vec<TagId>,
    effective: FixedBitSet,
}

impl TagSet {
    /// Validates `tags` against `vocabulary` and precomputes all tags they imply.
    ///
    /// # Errors
    ///
    /// Returns every [`TagSetError`] found across `tags` and `vocabulary`'s group rules.
    pub fn new(
        vocabulary: &Vocabulary,
        tags: impl IntoIterator<Item = Tag>,
    ) -> Result<Self, Errors<TagSetError>> {
        let mut errors = Vec::new();
        let mut explicit = Vec::new();
        let mut repeated = Vec::new();
        for tag in tags {
            match vocabulary.by_canonical_label(tag.label()) {
                None => errors.push(TagSetError::UnknownTag {
                    tag: Cow::Borrowed(tag.label()),
                }),
                Some(id) if vocabulary.sealed_tag(id) != Some(&tag) => {
                    errors.push(TagSetError::RedefinedTag {
                        tag: Cow::Borrowed(tag.label()),
                    });
                }
                Some(id) if explicit.contains(&id) => {
                    if !repeated.contains(&id) {
                        repeated.push(id);
                        errors.push(TagSetError::RepeatedTag {
                            tag: Cow::Borrowed(tag.label()),
                        });
                    }
                }
                Some(id) => explicit.push(id),
            }
        }
        finalize_strict(vocabulary, explicit, errors)
    }

    /// Validates pre-resolved `ids` against `vocabulary`, rejecting repeated or redundant tags as
    /// well as missing required groups and exclusive-group conflicts.
    ///
    /// # Panics
    ///
    /// Panics if any [`TagId`] in `ids` belongs to a different [`Vocabulary`].
    ///
    /// # Errors
    ///
    /// Returns every [`TagSetError`] found across `ids` and `vocabulary`'s group rules.
    pub fn from_ids(
        vocabulary: &Vocabulary,
        ids: impl IntoIterator<Item = TagId>,
    ) -> Result<Self, Errors<TagSetError>> {
        let mut errors = Vec::new();
        let mut explicit = Vec::new();
        let mut repeated = Vec::new();
        for id in ids {
            vocabulary.assert_owns(id);
            if explicit.contains(&id) {
                if !repeated.contains(&id) {
                    repeated.push(id);
                    errors.push(TagSetError::RepeatedTag {
                        tag: vocabulary.label_cow(id),
                    });
                }
            } else {
                explicit.push(id);
            }
        }
        finalize_strict(vocabulary, explicit, errors)
    }

    /// Deduplicates `ids` and prunes redundant ancestor tags while still enforcing required and
    /// exclusive group rules.
    ///
    /// Surviving explicit tags preserve their first-occurrence order from `ids`.
    ///
    /// # Panics
    ///
    /// Panics if any [`TagId`] in `ids` belongs to a different [`Vocabulary`].
    ///
    /// # Errors
    ///
    /// Returns every [`TagSetError::MissingGroup`] or [`TagSetError::ExclusiveGroup`] violation.
    pub fn normalize_ids(
        vocabulary: &Vocabulary,
        ids: impl IntoIterator<Item = TagId>,
    ) -> Result<NormalizedTagSet, Errors<TagSetError>> {
        let mut unique = Vec::new();
        let mut duplicates = Vec::new();
        for id in ids {
            vocabulary.assert_owns(id);
            if unique.contains(&id) {
                if !duplicates.contains(&id) {
                    duplicates.push(id);
                }
            } else {
                unique.push(id);
            }
        }

        let mut explicit = Vec::with_capacity(unique.len());
        let mut dropped = Vec::new();
        for &tag in &unique {
            if unique
                .iter()
                .any(|&other| other != tag && vocabulary.implies(other, tag))
            {
                dropped.push(tag);
            } else {
                explicit.push(tag);
            }
        }
        let pruned = dropped
            .into_iter()
            .filter_map(|redundant| {
                explicit
                    .iter()
                    .copied()
                    .find(|&survivor| vocabulary.implies(survivor, redundant))
                    .map(|implied_by| PrunedTag {
                        redundant,
                        implied_by,
                    })
            })
            .collect();

        let effective = compute_effective(vocabulary, &explicit);
        let mut errors = Vec::new();
        validate_groups(vocabulary, &effective, &mut errors);
        if errors.is_empty() {
            Ok(NormalizedTagSet {
                tags: Self {
                    vocabulary_id: vocabulary.vocabulary_id(),
                    explicit,
                    effective,
                },
                duplicates,
                pruned,
            })
        } else {
            Err(Errors::new(errors))
        }
    }

    /// The explicit tags, in the order given to [`Self::new`], [`Self::from_ids`], or
    /// [`Self::normalize_ids`].
    #[must_use]
    pub fn explicit(&self) -> &[TagId] {
        &self.explicit
    }

    /// Whether the set carries `tag`, explicitly or by implication.
    ///
    /// # Panics
    ///
    /// Panics if `tag` belongs to a different [`Vocabulary`].
    #[must_use]
    pub fn carries(&self, tag: TagId) -> bool {
        self.assert_owns(tag);
        self.effective.contains(tag.index())
    }

    /// Whether `tag` was attached explicitly (rather than only implied by a narrower tag).
    ///
    /// # Panics
    ///
    /// Panics if `tag` belongs to a different [`Vocabulary`].
    #[must_use]
    pub fn carries_explicit(&self, tag: TagId) -> bool {
        self.assert_owns(tag);
        self.explicit.contains(&tag)
    }

    /// Every tag carried explicitly or by implication, in vocabulary order.
    pub fn effective(&self) -> impl Iterator<Item = TagId> + '_ {
        let owner = self.vocabulary_id;
        self.effective
            .ones()
            .map(move |index| TagId::new(owner, index))
    }

    /// Whether the set carries zero tags.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.explicit.is_empty()
    }

    /// The [`VocabularyId`] of the vocabulary this tag set belongs to.
    #[must_use]
    pub const fn vocabulary_id(&self) -> VocabularyId {
        self.vocabulary_id
    }

    /// Structural equality comparing explicit tag indices regardless of vocabulary identity.
    pub(crate) fn eq_structural(&self, other: &Self) -> bool {
        self.explicit
            .iter()
            .map(|id| id.index())
            .eq(other.explicit.iter().map(|id| id.index()))
    }

    fn assert_owns(&self, tag: TagId) {
        assert_eq!(
            tag.vocabulary_id(),
            self.vocabulary_id,
            "TagId belongs to a different Vocabulary"
        );
    }
}

fn finalize_strict(
    vocabulary: &Vocabulary,
    explicit: Vec<TagId>,
    mut errors: Vec<TagSetError>,
) -> Result<TagSet, Errors<TagSetError>> {
    for &tag in &explicit {
        if let Some(&narrower) = explicit
            .iter()
            .find(|&&other| other != tag && vocabulary.implies(other, tag))
        {
            errors.push(TagSetError::RedundantTag {
                tag: vocabulary.label_cow(tag),
                implied_by: vocabulary.label_cow(narrower),
            });
        }
    }
    let effective = compute_effective(vocabulary, &explicit);
    validate_groups(vocabulary, &effective, &mut errors);
    if errors.is_empty() {
        Ok(TagSet {
            vocabulary_id: vocabulary.vocabulary_id(),
            explicit,
            effective,
        })
    } else {
        Err(Errors::new(errors))
    }
}

fn compute_effective(vocabulary: &Vocabulary, explicit: &[TagId]) -> FixedBitSet {
    let mut effective = FixedBitSet::with_capacity(vocabulary.tags().len());
    for &tag in explicit {
        effective.union_with(vocabulary.closure(tag));
    }
    effective
}

fn validate_groups(
    vocabulary: &Vocabulary,
    effective: &FixedBitSet,
    errors: &mut Vec<TagSetError>,
) {
    let mut members_by_group: Vec<Vec<TagId>> = vec![Vec::new(); vocabulary.groups().len()];
    for index in effective.ones() {
        let id = vocabulary.id_at(index);
        members_by_group[vocabulary.group_index(id)].push(id);
    }
    for (group, members) in vocabulary.groups().zip(&members_by_group) {
        if group.cardinality().is_required() && members.is_empty() {
            errors.push(TagSetError::MissingGroup { group });
        }
        if group.cardinality().is_exclusive()
            && let Some([first, second]) = vocabulary.first_incomparable_pair(members)
        {
            errors.push(TagSetError::ExclusiveGroup {
                group,
                conflicting: [vocabulary.label_cow(first), vocabulary.label_cow(second)],
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;
    use crate::tag::Cardinality;

    const TOPIC: TagGroup = TagGroup::new("Topic", Cardinality::AtLeastOne);
    const CONSENSUS: TagGroup = TagGroup::new("Consensus", Cardinality::ExactlyOne);
    const SCOPE: TagGroup = TagGroup::new("Scope", Cardinality::AtMostOne);
    const FREE: TagGroup = TagGroup::new("Free", Cardinality::Any);
    const VCS: Tag = Tag::new(&TOPIC, "vcs", "Version control.").with_aliases(&["version-control"]);
    const JJ: Tag = Tag::new(&TOPIC, "jj", "Jujutsu.").with_implies(&[VCS]);
    const TESTING: Tag = Tag::new(&TOPIC, "testing", "Testing.");
    const OPINIONATED: Tag = Tag::new(&CONSENSUS, "opinionated", "Opinionated.");
    const UNOPINIONATED: Tag = Tag::new(&CONSENSUS, "unopinionated", "Unopinionated.");
    const TESTS_ONLY: Tag = Tag::new(&SCOPE, "tests-only", "Tests only.");

    fn vocabulary() -> Vocabulary {
        Vocabulary::new([JJ, TESTING, OPINIONATED, UNOPINIONATED, TESTS_ONLY]).unwrap()
    }

    #[test]
    fn explicit_and_effective_queries_reflect_implication_closure() {
        let vocab = vocabulary();
        let set = TagSet::new(&vocab, [JJ, OPINIONATED, TESTS_ONLY]).unwrap();
        let [jj, vcs, testing] = ["jj", "vcs", "testing"].map(|label| vocab.id(label).unwrap());

        assert!(set.carries_explicit(jj));
        assert!(!set.carries_explicit(vcs));
        assert!(set.carries(vcs));
        assert!(!set.carries(testing));
    }

    #[test]
    fn effective_and_explicit_lists_preserve_expected_order() {
        let vocab = vocabulary();
        let set = TagSet::new(&vocab, [TESTS_ONLY, JJ, OPINIONATED]).unwrap();
        let explicit_labels: Vec<_> = set
            .explicit()
            .iter()
            .map(|&id| vocab.info(id).label)
            .collect();
        let effective_labels: Vec<_> = set.effective().map(|id| vocab.info(id).label).collect();

        assert_eq!(explicit_labels, ["tests-only", "jj", "opinionated"]);
        assert_eq!(effective_labels, ["jj", "opinionated", "tests-only", "vcs"]);
        assert!(!set.is_empty());
    }

    #[test]
    fn empty_tag_set_is_allowed_when_no_group_is_required() {
        let optional = Tag::new(&FREE, "optional", "Optional.");
        let vocab = Vocabulary::new([optional]).unwrap();
        let empty = TagSet::new(&vocab, []).unwrap();

        assert!(empty.is_empty());
        assert_eq!(empty.effective().count(), 0);
    }

    #[rstest]
    #[case::unknown_tag(
        &[JJ, OPINIONATED, Tag::new(&TOPIC, "other", "Other.")],
        &["`other` is not a tag of the vocabulary"]
    )]
    #[case::unregistered_tag_sharing_alias_label_is_unknown_not_redefined(
        &[JJ, OPINIONATED, Tag::new(&TOPIC, "version-control", "Version control.")],
        &["`version-control` is not a tag of the vocabulary"]
    )]
    #[case::redefined_tag(
        &[Tag::new(&TOPIC, "jj", "Other.").with_implies(&[VCS]), OPINIONATED],
        &[
            "`jj` differs from the vocabulary's definition",
            "carries no tag of group `Topic`"
        ]
    )]
    #[case::repeated_tag(
        &[JJ, OPINIONATED, JJ, JJ],
        &["`jj` is listed more than once"]
    )]
    #[case::redundant_ancestor(
        &[VCS, JJ, OPINIONATED],
        &["remove `vcs`, it is implied by `jj`"]
    )]
    #[case::missing_at_least_one(
        &[OPINIONATED],
        &["carries no tag of group `Topic`"]
    )]
    #[case::missing_exactly_one(
        &[JJ],
        &["carries no tag of group `Consensus`"]
    )]
    #[case::exclusive_conflict(
        &[JJ, OPINIONATED, UNOPINIONATED],
        &["carries both `opinionated` and `unopinionated`, which group `Consensus` allows only one of"]
    )]
    fn invalid_tag_sets_report_every_violation(#[case] tags: &[Tag], #[case] expected: &[&str]) {
        let vocab = vocabulary();
        let errors = TagSet::new(&vocab, tags.iter().copied()).unwrap_err();
        let messages: Vec<String> = errors.iter().map(ToString::to_string).collect();
        assert_eq!(messages, expected);
    }

    #[test]
    fn from_ids_accepts_valid_tags_in_input_order() {
        let vocab = vocabulary();
        let [tests_only, jj, vcs, opinionated] =
            ["tests-only", "jj", "vcs", "opinionated"].map(|label| vocab.id(label).unwrap());

        let valid = TagSet::from_ids(&vocab, [tests_only, jj, opinionated]).unwrap();
        assert_eq!(valid.explicit(), [tests_only, jj, opinionated]);
        assert_eq!(valid.vocabulary_id(), vocab.vocabulary_id());
        assert!(valid.carries(vcs));
    }

    #[rstest]
    #[case::two_copies(&["vcs", "jj", "jj", "opinionated", "unopinionated"])]
    #[case::four_copies(&["vcs", "jj", "jj", "jj", "jj", "opinionated", "unopinionated"])]
    fn from_ids_rejects_duplicates_redundancies_and_conflicts(#[case] input: &[&str]) {
        let vocab = vocabulary();
        let ids = input.iter().map(|label| vocab.id(label).unwrap());

        let errors = TagSet::from_ids(&vocab, ids).unwrap_err();
        let messages: Vec<String> = errors.iter().map(ToString::to_string).collect();
        assert_eq!(
            messages,
            [
                "`jj` is listed more than once",
                "remove `vcs`, it is implied by `jj`",
                "carries both `opinionated` and `unopinionated`, which group `Consensus` allows only one of",
            ]
        );
    }

    #[test]
    fn normalize_ids_deduplicates_and_prunes_multi_level_ancestors_to_surviving_antichain() {
        const JJ_WORKFLOW: Tag =
            Tag::new(&TOPIC, "jj-workflow", "JJ workflow.").with_implies(&[JJ]);
        let vocab = Vocabulary::new([JJ_WORKFLOW, TESTING, OPINIONATED, UNOPINIONATED]).unwrap();
        let [testing, vcs, jj, workflow, opinionated] =
            ["testing", "vcs", "jj", "jj-workflow", "opinionated"]
                .map(|label| vocab.id(label).unwrap());

        let normalized = TagSet::normalize_ids(
            &vocab,
            [
                testing,
                vcs,
                jj,
                vcs,
                opinionated,
                workflow,
                testing,
                testing,
            ],
        )
        .unwrap();
        let expected = NormalizedTagSet {
            tags: TagSet::from_ids(&vocab, [testing, opinionated, workflow]).unwrap(),
            duplicates: vec![vcs, testing],
            pruned: vec![
                PrunedTag {
                    redundant: vcs,
                    implied_by: workflow,
                },
                PrunedTag {
                    redundant: jj,
                    implied_by: workflow,
                },
            ],
        };

        assert_eq!(normalized, expected);
    }

    #[rstest]
    #[case::missing_required_group(&["opinionated"], &["carries no tag of group `Topic`"])]
    #[case::exclusive_conflict(
        &["vcs", "jj", "opinionated", "unopinionated"],
        &["carries both `opinionated` and `unopinionated`, which group `Consensus` allows only one of"]
    )]
    fn normalize_ids_still_enforces_group_cardinality(
        #[case] input: &[&str],
        #[case] expected: &[&str],
    ) {
        let vocab = vocabulary();
        let ids = input.iter().map(|label| vocab.id(label).unwrap());
        let errors = TagSet::normalize_ids(&vocab, ids).unwrap_err();
        let messages: Vec<String> = errors.iter().map(ToString::to_string).collect();
        assert_eq!(messages, expected);
    }

    #[test]
    #[should_panic(expected = "TagId belongs to a different Vocabulary")]
    fn from_ids_panics_on_foreign_tag_id() {
        let first = vocabulary();
        let second = vocabulary();
        let _ = TagSet::from_ids(&first, [second.id("jj").unwrap()]);
    }

    #[test]
    #[should_panic(expected = "TagId belongs to a different Vocabulary")]
    fn normalize_ids_panics_on_foreign_tag_id() {
        let first = vocabulary();
        let second = vocabulary();
        let _ = TagSet::normalize_ids(&first, [second.id("jj").unwrap()]);
    }

    #[test]
    #[should_panic(expected = "TagId belongs to a different Vocabulary")]
    fn carries_panics_on_foreign_tag_id() {
        let first = vocabulary();
        let second = vocabulary();
        let set = TagSet::new(&first, [JJ, OPINIONATED]).unwrap();
        let _ = set.carries(second.id("jj").unwrap());
    }

    #[test]
    #[should_panic(expected = "TagId belongs to a different Vocabulary")]
    fn carries_explicit_panics_on_foreign_tag_id() {
        let first = vocabulary();
        let second = vocabulary();
        let set = TagSet::new(&first, [JJ, OPINIONATED]).unwrap();
        let _ = set.carries_explicit(second.id("jj").unwrap());
    }

    #[test]
    fn open_tags_validate_via_ids_and_reject_sealed_tag_literal_collision() {
        use crate::vocabulary::{OpenTagSpec, VocabularyBuilder};

        let vocab = VocabularyBuilder::from_sealed([JJ, OPINIONATED, UNOPINIONATED])
            .open_group(&TOPIC)
            .add_tag(OpenTagSpec::new(&TOPIC, "custom-vcs", "Custom VCS.").with_implies(["jj"]))
            .build()
            .unwrap();
        let [custom, vcs, opinionated] =
            ["custom-vcs", "vcs", "opinionated"].map(|label| vocab.id(label).unwrap());

        let normalized = TagSet::normalize_ids(&vocab, [vcs, custom, opinionated]).unwrap();
        let sealed_shadow = Tag::new(&TOPIC, "custom-vcs", "Custom VCS.");
        let redefined = TagSet::new(&vocab, [sealed_shadow, OPINIONATED]).unwrap_err();

        assert_eq!(normalized.tags.explicit(), [custom, opinionated]);
        assert!(normalized.tags.carries(vcs));
        assert_eq!(
            redefined[0],
            TagSetError::RedefinedTag {
                tag: Cow::Borrowed("custom-vcs"),
            }
        );
    }

    #[test]
    fn group_errors_carry_typed_tag_group_references() {
        let vocab = vocabulary();
        let missing = TagSet::new(&vocab, [OPINIONATED]).unwrap_err();
        let exclusive = TagSet::new(&vocab, [JJ, OPINIONATED, UNOPINIONATED]).unwrap_err();

        assert_eq!(
            missing.as_slice(),
            [TagSetError::MissingGroup { group: &TOPIC }]
        );
        assert_eq!(
            exclusive.as_slice(),
            [TagSetError::ExclusiveGroup {
                group: &CONSENSUS,
                conflicting: [Cow::Borrowed("opinionated"), Cow::Borrowed("unopinionated")],
            }]
        );
    }
}
