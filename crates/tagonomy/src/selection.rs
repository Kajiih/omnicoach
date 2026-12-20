//! Include/exclude rules over a [`Catalog`] combining exact item overrides with tag rules.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::num::NonZeroU32;

use crate::catalog::{Catalog, ItemId, Selector};
use crate::errors::Errors;
use crate::tag_selection::{TagReason, TagSelection, Verdict};
use crate::vocabulary::{TagId, VocabularyId};

/// A [`Selector`] given both [`Verdict::Include`] and [`Verdict::Exclude`], which
/// [`Selection::new`] and [`Selection::override_with`] reject.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Conflict {
    /// The conflicting selector.
    pub selector: Selector,
}

impl Conflict {
    /// Returns a [`fmt::Display`] adapter formatting this conflict with the selector's canonical
    /// name or tag label from `catalog`.
    ///
    /// # Panics
    ///
    /// Panics when formatted if `self.selector` belongs to a different [`Catalog`] or
    /// [`crate::Vocabulary`].
    #[must_use]
    pub const fn display<T>(self, catalog: &Catalog<T>) -> ConflictDisplay<'_, T> {
        ConflictDisplay {
            conflict: self,
            catalog,
        }
    }
}

impl fmt::Display for Conflict {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.selector {
            Selector::Item(item) => write!(
                formatter,
                "conflicting include and exclude directives for item #{}",
                item.index()
            ),
            Selector::Tag(tag) => write!(
                formatter,
                "conflicting include and exclude directives for tag #{}",
                tag.index()
            ),
        }
    }
}

impl std::error::Error for Conflict {}

/// Catalog-backed [`fmt::Display`] adapter for a [`Conflict`], returned by [`Conflict::display`].
#[derive(Debug)]
pub struct ConflictDisplay<'a, T = ()> {
    conflict: Conflict,
    catalog: &'a Catalog<T>,
}

impl<T> Clone for ConflictDisplay<'_, T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for ConflictDisplay<'_, T> {}

impl<T> fmt::Display for ConflictDisplay<'_, T> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let label = match self.conflict.selector {
            Selector::Item(item) => self.catalog.name(item),
            Selector::Tag(tag) => self.catalog.vocabulary().info(tag).label,
        };
        write!(formatter, "`{label}` cannot be both included and excluded")
    }
}

/// A [`Selection`]'s verdict on a catalog item, and why.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Decision {
    /// The verdict.
    pub verdict: Verdict,
    /// What decided it.
    pub reason: Reason,
}

/// What decided a [`Decision`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Reason {
    /// No directive selected the item: the selection's default.
    Default,
    /// A directive naming the item directly.
    Item,
    /// The directive on `tag`, applied through the item's explicit tag `source`.
    /// [`crate::Vocabulary::chain`] lists the implications from `tag` down to `source`, and
    /// [`crate::Vocabulary::chain_through`] prepends the root chain above `tag`.
    Tag {
        /// The directive's tag.
        tag: TagId,
        /// The item's explicit tag that implies `tag` (`tag` itself when explicit).
        source: TagId,
    },
}

/// Include/exclude rules over a [`Catalog`] where exact item names beat tags and narrower tags
/// override broader ones.
///
/// [`Self::decide`] evaluates an item in three steps:
///
/// 1. If a directive names the item directly, that directive wins over all tags.
/// 2. Otherwise, [`Self::tags`] checks the item's tags: along each tag's parent chain, the most
///    specific matching tag wins; if two branches disagree, [`Verdict::Exclude`] wins.
/// 3. If no directive matches, the selection's default verdict applies.
///
/// A `Selection` is owned and bound to the [`Catalog`] that created it: passing a different
/// [`Catalog`], [`ItemId`], or [`Selector`] panics deterministically. [`PartialEq`] compares
/// owning catalog identity, default verdict, and configured directives (not behavioral
/// equivalence across different directive sets).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Selection {
    catalog_id: NonZeroU32,
    items: BTreeMap<ItemId, Verdict>,
    tags: TagSelection,
}

impl Selection {
    /// Builds the selection over `catalog` deciding `default` unless overridden by
    /// `directives`.
    ///
    /// # Panics
    ///
    /// Panics if any [`Selector`] in `directives` belongs to a different [`Catalog`] or
    /// [`crate::Vocabulary`].
    ///
    /// # Errors
    ///
    /// Returns every [`Conflict`], in selector order (items before tags, then by id), if any
    /// selector is given both verdicts.
    pub fn new<T>(
        catalog: &Catalog<T>,
        default: Verdict,
        directives: impl IntoIterator<Item = (Selector, Verdict)>,
    ) -> Result<Self, Errors<Conflict>> {
        Self::from_parts(
            catalog.owner_id(),
            catalog.vocabulary().vocabulary_id(),
            catalog.vocabulary().tags().len(),
            default,
            directives,
        )
    }

    /// Builds a new selection by applying `directives` on top of `self`.
    ///
    /// Keeps [`Self::default_verdict`] and every directive not mentioned in `directives`; any item
    /// or tag in `directives` replaces only its own previous verdict in `self` without removing
    /// directives on other items or narrower/broader tags (normal specificity precedence still
    /// applies to the merged selection). Repeating the same verdict for a selector within
    /// `directives` is allowed.
    ///
    /// # Panics
    ///
    /// Panics if any [`Selector`] in `directives` belongs to a different [`Catalog`] or
    /// [`crate::Vocabulary`].
    ///
    /// # Errors
    ///
    /// Returns every [`Conflict`], in selector order (items before tags, then by id), if
    /// `directives` itself gives the same selector both verdicts.
    pub fn override_with(
        &self,
        directives: impl IntoIterator<Item = (Selector, Verdict)>,
    ) -> Result<Self, Errors<Conflict>> {
        let layer = Self::from_parts(
            self.catalog_id,
            self.tags.vocabulary_id(),
            self.tags.tag_count(),
            self.tags.default_verdict(),
            directives,
        )?;
        let mut items = self.items.clone();
        items.extend(layer.items);
        let tags = self.tags.merge_layer(&layer.tags);
        Ok(Self {
            catalog_id: self.catalog_id,
            items,
            tags,
        })
    }

    /// The selection's verdict on `item`, and why.
    ///
    /// # Panics
    ///
    /// Panics if `catalog` or `item` belongs to a different [`Catalog`].
    #[must_use]
    pub fn decide<T>(&self, catalog: &Catalog<T>, item: ItemId) -> Decision {
        self.decide_skipping(catalog, item, None)
    }

    /// Whether `self` includes `item` (`self.decide(catalog, item).verdict == Verdict::Include`).
    ///
    /// # Panics
    ///
    /// Panics if `catalog` or `item` belongs to a different [`Catalog`].
    #[must_use]
    pub fn matches<T>(&self, catalog: &Catalog<T>, item: ItemId) -> bool {
        self.decide(catalog, item).verdict == Verdict::Include
    }

    /// The selection's default verdict when no directive matches.
    #[must_use]
    pub const fn default_verdict(&self) -> Verdict {
        self.tags.default_verdict()
    }

    /// The underlying [`TagSelection`] (excluding item-specific overrides).
    #[must_use]
    pub const fn tags(&self) -> &TagSelection {
        &self.tags
    }

    /// Returns every directive that has no effect on any item in `catalog`, paired with its
    /// [`Verdict`], in selector order (items before tags, then by id).
    ///
    /// A directive is ineffective when removing it (while keeping all other directives) leaves
    /// every item's final [`Verdict`] unchanged — for example, including a tag that is already
    /// covered by the default verdict or by a broader included tag.
    ///
    /// # Panics
    ///
    /// Panics if `catalog` is a different [`Catalog`].
    #[must_use]
    pub fn ineffective<T>(&self, catalog: &Catalog<T>) -> Vec<(Selector, Verdict)> {
        self.assert_owns_catalog(catalog);
        let directives: Vec<(Selector, Verdict)> = self
            .items
            .iter()
            .map(|(&item, &verdict)| (Selector::Item(item), verdict))
            .chain(
                self.tags
                    .directives()
                    .map(|(tag, verdict)| (Selector::Tag(tag), verdict)),
            )
            .collect();
        if directives.is_empty() {
            return Vec::new();
        }
        let baseline: Vec<Verdict> = catalog
            .items()
            .map(|item| self.decide(catalog, item).verdict)
            .collect();
        directives
            .into_iter()
            .filter(|&(selector, _)| {
                catalog.items().zip(&baseline).all(|(item, &verdict)| {
                    self.decide_skipping(catalog, item, Some(selector)).verdict == verdict
                })
            })
            .collect()
    }

    fn from_parts(
        catalog_id: NonZeroU32,
        vocabulary_id: VocabularyId,
        tag_count: usize,
        default: Verdict,
        directives: impl IntoIterator<Item = (Selector, Verdict)>,
    ) -> Result<Self, Errors<Conflict>> {
        let mut items = BTreeMap::new();
        let mut tag_directives = Vec::new();
        let mut conflicting = BTreeSet::new();

        for (selector, verdict) in directives {
            match selector {
                Selector::Item(item) => {
                    assert_eq!(
                        item.owner(),
                        catalog_id,
                        "ItemId belongs to a different Catalog"
                    );
                    if items
                        .insert(item, verdict)
                        .is_some_and(|existing| existing != verdict)
                    {
                        conflicting.insert(selector);
                    }
                }
                Selector::Tag(tag) => tag_directives.push((tag, verdict)),
            }
        }
        let tags = match TagSelection::from_parts(vocabulary_id, tag_count, default, tag_directives)
        {
            Ok(built) => Some(built),
            Err(tag_conflicts) => {
                conflicting.extend(
                    tag_conflicts
                        .into_iter()
                        .map(|conflict| Selector::Tag(conflict.tag)),
                );
                None
            }
        };
        match tags {
            Some(built) if conflicting.is_empty() => Ok(Self {
                catalog_id,
                items,
                tags: built,
            }),
            _ => Err(Errors::new(
                conflicting
                    .into_iter()
                    .map(|selector| Conflict { selector })
                    .collect(),
            )),
        }
    }

    fn decide_skipping<T>(
        &self,
        catalog: &Catalog<T>,
        item: ItemId,
        skipped: Option<Selector>,
    ) -> Decision {
        self.assert_owns_catalog(catalog);
        catalog.assert_owns(item);
        if skipped != Some(Selector::Item(item))
            && let Some(&verdict) = self.items.get(&item)
        {
            return Decision {
                verdict,
                reason: Reason::Item,
            };
        }
        let skipped_tag = match skipped {
            Some(Selector::Tag(tag)) => Some(tag),
            Some(Selector::Item(_)) | None => None,
        };
        let tag_decision =
            self.tags
                .decide_skipping(catalog.vocabulary(), catalog.tags(item), skipped_tag);
        let reason = match tag_decision.reason {
            TagReason::Default => Reason::Default,
            TagReason::Tag { tag, source } => Reason::Tag { tag, source },
        };
        Decision {
            verdict: tag_decision.verdict,
            reason,
        }
    }

    fn assert_owns_catalog<T>(&self, catalog: &Catalog<T>) {
        assert_eq!(
            catalog.owner_id(),
            self.catalog_id,
            "Selection belongs to a different Catalog"
        );
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;
    use crate::catalog::Item;
    use crate::tag::{Cardinality, Tag, TagGroup};
    use crate::vocabulary::Vocabulary;

    const TOPIC: TagGroup = TagGroup::new("Topic", Cardinality::Any);
    const CONSENSUS: TagGroup = TagGroup::new("Consensus", Cardinality::ExactlyOne);
    const PARENT: Tag = Tag::new(&TOPIC, "parent", "Parent.");
    const CHILD: Tag = Tag::new(&TOPIC, "child", "Child.").with_implies(&[PARENT]);
    const SIBLING: Tag = Tag::new(&TOPIC, "sibling", "Sibling.").with_implies(&[PARENT]);
    const OTHER: Tag = Tag::new(&TOPIC, "other", "Other.");
    const OPINIONATED: Tag = Tag::new(&CONSENSUS, "opinionated", "Opinionated.");
    const OS: Tag = Tag::new(&TOPIC, "os", "OS.");
    const LINUX: Tag = Tag::new(&TOPIC, "linux", "Linux.").with_implies(&[OS]);
    const KERNEL: Tag = Tag::new(&TOPIC, "kernel", "Kernel.").with_implies(&[OS]);
    const EBPF: Tag = Tag::new(&TOPIC, "ebpf", "eBPF.").with_implies(&[LINUX, KERNEL]);

    fn one_rule_catalog(tags: &[Tag]) -> Catalog {
        let vocabulary = Vocabulary::new(tags.iter().copied()).unwrap();
        Catalog::new(vocabulary, [Item::named("rule", tags)]).unwrap()
    }

    fn format_decision(
        tags: &[Tag],
        default: Verdict,
        include: &[&str],
        exclude: &[&str],
    ) -> String {
        let catalog = one_rule_catalog(tags);
        let directives = [(include, Verdict::Include), (exclude, Verdict::Exclude)]
            .into_iter()
            .flat_map(|(labels, verdict)| {
                labels
                    .iter()
                    .map(|label| (catalog.resolve(label).unwrap(), verdict))
                    .collect::<Vec<_>>()
            });
        let selection = Selection::new(&catalog, default, directives).unwrap();
        let item = catalog.item("rule").unwrap();
        let decision = selection.decide(&catalog, item);
        assert_eq!(
            selection.matches(&catalog, item),
            decision.verdict == Verdict::Include
        );
        let reason = match decision.reason {
            Reason::Default => "default".to_owned(),
            Reason::Item => "item".to_owned(),
            Reason::Tag { tag, source } => {
                let vocabulary = catalog.vocabulary();
                let labels: Vec<_> = vocabulary
                    .chain(source, tag)
                    .into_iter()
                    .map(|id| vocabulary.info(id).label)
                    .collect();
                labels.join(" > ")
            }
        };
        format!("{:?} ({reason})", decision.verdict)
    }

    #[rstest]
    #[case::default_include(Verdict::Include, &[], &[], "Include (default)")]
    #[case::default_exclude(Verdict::Exclude, &[], &[], "Exclude (default)")]
    #[case::excluded_tag(Verdict::Include, &[], &["other"], "Exclude (other)")]
    #[case::ancestor_included(Verdict::Exclude, &["parent"], &[], "Include (parent > child)")]
    #[case::nearer_include_wins(Verdict::Exclude, &["child"], &["parent"], "Include (child)")]
    #[case::nearer_exclude_wins(Verdict::Exclude, &["parent"], &["child"], "Exclude (child)")]
    #[case::exclude_wins_across_topics(
        Verdict::Exclude,
        &["child"],
        &["other"],
        "Exclude (other)"
    )]
    #[case::exclude_wins_across_groups(
        Verdict::Exclude,
        &["opinionated"],
        &["parent"],
        "Exclude (parent > child)"
    )]
    #[case::included_item_beats_tags(
        Verdict::Exclude,
        &["rule"],
        &["parent", "other", "opinionated"],
        "Include (item)"
    )]
    #[case::excluded_item_beats_tags(
        Verdict::Exclude,
        &["parent", "other", "opinionated"],
        &["rule"],
        "Exclude (item)"
    )]
    fn nearest_directive_decides_and_exclusion_wins_across_branches(
        #[case] default: Verdict,
        #[case] include: &[&str],
        #[case] exclude: &[&str],
        #[case] expected: &str,
    ) {
        let tags = [CHILD, OTHER, OPINIONATED];
        assert_eq!(format_decision(&tags, default, include, exclude), expected);
    }

    #[test]
    fn each_explicit_tag_is_an_independent_reason() {
        let result = format_decision(
            &[CHILD, SIBLING, OPINIONATED],
            Verdict::Exclude,
            &["child"],
            &["parent"],
        );
        assert_eq!(result, "Exclude (parent > sibling)");
    }

    #[rstest]
    #[case::narrower_tag_on_one_path_wins(&["linux"], &["os"], "Include (linux > ebpf)")]
    #[case::incomparable_tags_exclusion_wins(&["linux"], &["kernel"], "Exclude (kernel > ebpf)")]
    #[case::shortest_chain_explains(&["os"], &[], "Include (os > linux > ebpf)")]
    fn diamond_specificity_follows_poset_order_not_path_counts(
        #[case] include: &[&str],
        #[case] exclude: &[&str],
        #[case] expected: &str,
    ) {
        assert_eq!(
            format_decision(&[EBPF, OPINIONATED], Verdict::Exclude, include, exclude),
            expected
        );
    }

    #[test]
    fn directive_naming_another_item_does_not_apply_and_tags_projection_is_exposed() {
        let vocabulary = Vocabulary::new([CHILD, OPINIONATED]).unwrap();
        let items = ["rule", "other-rule"].map(|name| Item::named(name, [CHILD, OPINIONATED]));
        let catalog = Catalog::new(vocabulary, items).unwrap();
        let [rule, other] = ["rule", "other-rule"].map(|name| catalog.item(name).unwrap());
        let selection = Selection::new(
            &catalog,
            Verdict::Include,
            [(Selector::Item(other), Verdict::Exclude)],
        )
        .unwrap();
        assert_eq!(
            selection.decide(&catalog, rule),
            Decision {
                verdict: Verdict::Include,
                reason: Reason::Default
            }
        );
        assert_eq!(selection.default_verdict(), Verdict::Include);
        assert_eq!(selection.tags().default_verdict(), Verdict::Include);
    }

    #[rstest]
    #[case::no_directives(Verdict::Include, &[], &[], &[])]
    #[case::implied_by_broader_selection(
        Verdict::Exclude,
        &["parent", "child"],
        &[],
        &[("child", Verdict::Include)]
    )]
    #[case::exception_in_either_direction(Verdict::Include, &["child"], &["parent"], &[])]
    #[case::implied_by_broader_exclusion(
        Verdict::Include,
        &[],
        &["parent", "child"],
        &[("child", Verdict::Exclude)]
    )]
    #[case::matches_default_verdict(
        Verdict::Include,
        &["other"],
        &[],
        &[("other", Verdict::Include)]
    )]
    #[case::item_included_matching_default(
        Verdict::Include,
        &["other-rule"],
        &[],
        &[("other-rule", Verdict::Include)]
    )]
    #[case::item_excluded_matching_default(
        Verdict::Exclude,
        &[],
        &["other-rule"],
        &[("other-rule", Verdict::Exclude)]
    )]
    #[case::item_exception(Verdict::Exclude, &["other-rule"], &[], &[])]
    #[case::items_before_tags_and_tag_id_order(
        Verdict::Include,
        &["other", "other-rule", "child"],
        &[],
        &[
            ("other-rule", Verdict::Include),
            ("child", Verdict::Include),
            ("other", Verdict::Include),
        ]
    )]
    #[case::mixed_include_and_exclude_ineffective_tags(
        Verdict::Include,
        &["other"],
        &["parent", "child"],
        &[("child", Verdict::Exclude), ("other", Verdict::Include)]
    )]
    fn ineffective_directives_change_no_verdict_without_cloning(
        #[case] default: Verdict,
        #[case] include: &[&str],
        #[case] exclude: &[&str],
        #[case] expected: &[(&str, Verdict)],
    ) {
        let vocabulary = Vocabulary::new([CHILD, SIBLING, OTHER, OPINIONATED]).unwrap();
        let items = [
            ("child-rule", CHILD),
            ("sibling-rule", SIBLING),
            ("other-rule", OTHER),
        ]
        .map(|(name, topic)| Item::named(name, [topic, OPINIONATED]));
        let catalog = Catalog::new(vocabulary, items).unwrap();
        let directives = [(include, Verdict::Include), (exclude, Verdict::Exclude)]
            .into_iter()
            .flat_map(|(labels, verdict)| {
                labels
                    .iter()
                    .map(|label| (catalog.resolve(label).unwrap(), verdict))
                    .collect::<Vec<_>>()
            });
        let selection = Selection::new(&catalog, default, directives).unwrap();
        let expected_directives: Vec<(Selector, Verdict)> = expected
            .iter()
            .map(|&(label, verdict)| (catalog.resolve(label).unwrap(), verdict))
            .collect();
        assert_eq!(selection.ineffective(&catalog), expected_directives);
    }

    #[rstest]
    #[case::narrower_tag_survives_broader_override("child-rule", true, true)]
    #[case::broader_tag_override_excludes_sibling("sibling-rule", true, false)]
    #[case::item_override_replaces_base_item("replaced-item", true, false)]
    #[case::untouched_base_item_preserved("kept-item", true, true)]
    #[case::newly_added_item_included("added-item", false, true)]
    #[case::newly_added_tag_included("added-tag-item", false, true)]
    #[case::unmatched_item_falls_back_to_default("fallback-item", false, false)]
    fn override_with_replaces_items_and_tags_while_preserving_base_and_precedence(
        #[case] rule_name: &str,
        #[case] expected_base: bool,
        #[case] expected_after_override: bool,
    ) {
        let vocabulary = Vocabulary::new([CHILD, SIBLING, OTHER, LINUX, OPINIONATED]).unwrap();
        let items = [
            ("child-rule", CHILD),
            ("sibling-rule", SIBLING),
            ("replaced-item", OTHER),
            ("kept-item", OTHER),
            ("added-item", OTHER),
            ("added-tag-item", LINUX),
            ("fallback-item", OTHER),
        ]
        .map(|(name, topic)| Item::named(name, [topic, OPINIONATED]));
        let catalog = Catalog::new(vocabulary, items).unwrap();
        let resolve = |label| catalog.resolve(label).unwrap();
        let item = catalog.item(rule_name).unwrap();

        let base = Selection::new(
            &catalog,
            Verdict::Exclude,
            [
                (resolve("parent"), Verdict::Include),
                (resolve("child"), Verdict::Include),
                (resolve("replaced-item"), Verdict::Include),
                (resolve("kept-item"), Verdict::Include),
            ],
        )
        .unwrap();
        let overridden = base
            .override_with([
                (resolve("parent"), Verdict::Exclude),
                (resolve("replaced-item"), Verdict::Exclude),
                (resolve("added-item"), Verdict::Include),
                (resolve("linux"), Verdict::Include),
            ])
            .unwrap();

        assert_eq!(base.matches(&catalog, item), expected_base);
        assert_eq!(overridden.matches(&catalog, item), expected_after_override);
        assert_eq!(overridden.default_verdict(), Verdict::Exclude);
    }

    #[test]
    fn override_with_rejects_intra_layer_conflicts_in_selector_order() {
        let catalog = one_rule_catalog(&[CHILD, OTHER, OPINIONATED]);
        let [rule, child, other] =
            ["rule", "child", "other"].map(|label| catalog.resolve(label).unwrap());
        let base = Selection::new(&catalog, Verdict::Include, [(rule, Verdict::Exclude)]).unwrap();
        let conflicts = base
            .override_with([
                (other, Verdict::Include),
                (child, Verdict::Include),
                (rule, Verdict::Include),
                (other, Verdict::Exclude),
                (child, Verdict::Exclude),
                (rule, Verdict::Exclude),
            ])
            .unwrap_err();
        assert_eq!(
            conflicts.as_slice(),
            [
                Conflict { selector: rule },
                Conflict { selector: child },
                Conflict { selector: other },
            ]
        );
    }

    #[test]
    fn conflicts_order_items_before_tags() {
        let catalog = one_rule_catalog(&[CHILD, OTHER, OPINIONATED]);
        let [rule, child, other] =
            ["rule", "child", "other"].map(|label| catalog.resolve(label).unwrap());
        let conflicting = [
            (other, Verdict::Include),
            (child, Verdict::Include),
            (rule, Verdict::Include),
            (other, Verdict::Exclude),
            (child, Verdict::Exclude),
            (rule, Verdict::Exclude),
        ];
        let conflicts = Selection::new(&catalog, Verdict::Include, conflicting).unwrap_err();
        let item_only = Selection::new(
            &catalog,
            Verdict::Include,
            [(rule, Verdict::Include), (rule, Verdict::Exclude)],
        )
        .unwrap_err();
        assert_eq!(
            conflicts.as_slice(),
            [
                Conflict { selector: rule },
                Conflict { selector: child },
                Conflict { selector: other },
            ]
        );
        assert_eq!(item_only.as_slice(), [Conflict { selector: rule }]);
    }

    #[test]
    fn conflict_display_formats_raw_ids_and_catalog_labels() {
        let catalog = one_rule_catalog(&[CHILD, OTHER, OPINIONATED]);
        let [rule, child] = ["rule", "child"].map(|label| catalog.resolve(label).unwrap());
        let item_conflict = Conflict { selector: rule };
        let tag_conflict = Conflict { selector: child };

        assert_eq!(
            item_conflict.to_string(),
            "conflicting include and exclude directives for item #0"
        );
        assert_eq!(
            tag_conflict.to_string(),
            "conflicting include and exclude directives for tag #0"
        );
        assert_eq!(
            item_conflict.display(&catalog).to_string(),
            "`rule` cannot be both included and excluded"
        );
        assert_eq!(
            tag_conflict.display(&catalog).to_string(),
            "`child` cannot be both included and excluded"
        );
    }

    #[test]
    fn repeating_the_same_verdict_on_a_selector_is_allowed() {
        let catalog = one_rule_catalog(&[CHILD, OTHER, OPINIONATED]);
        let [rule, child] = ["rule", "child"].map(|label| catalog.resolve(label).unwrap());
        let repeated = [
            (rule, Verdict::Exclude),
            (rule, Verdict::Exclude),
            (child, Verdict::Include),
            (child, Verdict::Include),
        ];
        assert!(Selection::new(&catalog, Verdict::Include, repeated).is_ok());
    }

    #[test]
    fn selection_clones_when_catalog_payload_is_not_clone() {
        struct NonClone;
        let vocabulary = Vocabulary::new([CHILD, OPINIONATED]).unwrap();
        let catalog = Catalog::new(
            vocabulary,
            [Item::new("rule", [CHILD, OPINIONATED], NonClone)],
        )
        .unwrap();
        let rule = catalog.item("rule").unwrap();
        let selection = Selection::new(
            &catalog,
            Verdict::Include,
            [(Selector::Item(rule), Verdict::Exclude)],
        )
        .unwrap();
        assert_eq!(
            selection.clone().decide(&catalog, rule),
            selection.decide(&catalog, rule)
        );
    }

    #[test]
    fn owned_selection_supports_canonical_equality_and_co_storage() {
        struct Bundle {
            catalog: Catalog,
            selection: Selection,
        }
        let catalog = one_rule_catalog(&[CHILD, OTHER, OPINIONATED]);
        let [rule, child] = ["rule", "child"].map(|label| catalog.resolve(label).unwrap());
        let direct = Selection::new(
            &catalog,
            Verdict::Exclude,
            [(rule, Verdict::Include), (child, Verdict::Exclude)],
        )
        .unwrap();
        let overridden = Selection::new(
            &catalog,
            Verdict::Exclude,
            [(rule, Verdict::Exclude), (child, Verdict::Include)],
        )
        .unwrap()
        .override_with([(rule, Verdict::Include), (child, Verdict::Exclude)])
        .unwrap();
        let other_catalog = one_rule_catalog(&[CHILD, OTHER, OPINIONATED]);
        let [other_rule, other_child] =
            ["rule", "child"].map(|label| other_catalog.resolve(label).unwrap());
        let same_directives_other_catalog = Selection::new(
            &other_catalog,
            Verdict::Exclude,
            [
                (other_rule, Verdict::Include),
                (other_child, Verdict::Exclude),
            ],
        )
        .unwrap();
        let bundle = Bundle {
            catalog,
            selection: direct,
        };

        assert_eq!(bundle.selection, overridden);
        assert_ne!(bundle.selection, same_directives_other_catalog);
        assert!(
            bundle
                .selection
                .matches(&bundle.catalog, bundle.catalog.item("rule").unwrap())
        );
    }

    #[test]
    #[should_panic(expected = "ItemId belongs to a different Catalog")]
    fn new_panics_on_item_id_from_another_catalog() {
        let fixture = foreign_catalog_fixture();
        let foreign = fixture.foreign.item("rule").unwrap();
        let _ = Selection::new(
            &fixture.owned,
            Verdict::Include,
            [(Selector::Item(foreign), Verdict::Exclude)],
        );
    }

    #[test]
    #[should_panic(expected = "TagId belongs to a different Vocabulary")]
    fn new_panics_on_tag_id_from_another_catalog() {
        let fixture = foreign_catalog_fixture();
        let foreign = fixture.foreign.vocabulary().id("child").unwrap();
        let _ = Selection::new(
            &fixture.owned,
            Verdict::Include,
            [(Selector::Tag(foreign), Verdict::Exclude)],
        );
    }

    #[test]
    #[should_panic(expected = "ItemId belongs to a different Catalog")]
    fn override_with_panics_on_item_id_from_another_catalog() {
        let fixture = foreign_catalog_fixture();
        let foreign = fixture.foreign.item("rule").unwrap();
        let _ = fixture
            .selection
            .override_with([(Selector::Item(foreign), Verdict::Exclude)]);
    }

    #[test]
    #[should_panic(expected = "TagId belongs to a different Vocabulary")]
    fn override_with_panics_on_tag_id_from_another_catalog() {
        let fixture = foreign_catalog_fixture();
        let foreign = fixture.foreign.vocabulary().id("child").unwrap();
        let _ = fixture
            .selection
            .override_with([(Selector::Tag(foreign), Verdict::Exclude)]);
    }

    #[test]
    #[should_panic(expected = "Selection belongs to a different Catalog")]
    fn decide_panics_on_different_catalog_before_item_lookup() {
        let fixture = foreign_catalog_fixture();
        let owned_rule = fixture.owned.item("rule").unwrap();
        let selection = Selection::new(
            &fixture.owned,
            Verdict::Include,
            [(Selector::Item(owned_rule), Verdict::Exclude)],
        )
        .unwrap();
        let _ = selection.decide(&fixture.foreign, owned_rule);
    }

    #[test]
    #[should_panic(expected = "Selection belongs to a different Catalog")]
    fn decide_panics_on_different_catalog_sharing_cloned_vocabulary() {
        let vocabulary = Vocabulary::new([CHILD, OPINIONATED]).unwrap();
        let owned = Catalog::new(
            vocabulary.clone(),
            [Item::named("rule", [CHILD, OPINIONATED])],
        )
        .unwrap();
        let foreign =
            Catalog::new(vocabulary, [Item::named("rule", [CHILD, OPINIONATED])]).unwrap();
        let selection = Selection::new(&owned, Verdict::Include, []).unwrap();
        let foreign_rule = foreign.item("rule").unwrap();
        let _ = selection.decide(&foreign, foreign_rule);
    }

    #[test]
    #[should_panic(expected = "ItemId belongs to a different Catalog")]
    fn decide_panics_on_item_id_from_another_catalog() {
        let fixture = foreign_catalog_fixture();
        let foreign = fixture.foreign.item("rule").unwrap();
        let _ = fixture.selection.decide(&fixture.owned, foreign);
    }

    #[test]
    #[should_panic(expected = "Selection belongs to a different Catalog")]
    fn ineffective_panics_on_different_catalog_even_when_empty() {
        let fixture = foreign_catalog_fixture();
        let _ = fixture.selection.ineffective(&fixture.foreign);
    }

    struct ForeignCatalogFixture {
        owned: Catalog,
        foreign: Catalog,
        selection: Selection,
    }

    fn foreign_catalog_fixture() -> ForeignCatalogFixture {
        let owned = one_rule_catalog(&[CHILD, OPINIONATED]);
        let foreign = one_rule_catalog(&[CHILD, OPINIONATED]);
        let selection = Selection::new(&owned, Verdict::Include, []).unwrap();
        ForeignCatalogFixture {
            owned,
            foreign,
            selection,
        }
    }
}
