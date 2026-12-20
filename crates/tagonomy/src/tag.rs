//! Compile-time tag and tag-group definitions.

/// How many tags from one [`TagGroup`] an item may carry, counting both explicit tags and broader
/// tags they imply.
///
/// For exclusive groups ([`Self::AtMostOne`] and [`Self::ExactlyOne`]), an item may still carry a
/// single chain of tags where each implies the next. For example, if `linux` implies `unix` inside
/// an `AtMostOne` `OS` group, carrying `linux` (which implies `unix`) is allowed, whereas carrying
/// both `linux` and `windows` is rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Cardinality {
    /// Any number, including none.
    Any,
    /// Zero or one tag (a chain where each implies the next, such as `linux -> unix`, counts as
    /// one).
    AtMostOne,
    /// One or more tags.
    AtLeastOne,
    /// Exactly one tag (or one implication chain): combines [`Self::AtLeastOne`] and
    /// [`Self::AtMostOne`].
    ExactlyOne,
}

impl Cardinality {
    /// Whether an item may carry at most one tag (or implication chain) from the group.
    #[must_use]
    pub const fn is_exclusive(self) -> bool {
        matches!(self, Self::AtMostOne | Self::ExactlyOne)
    }

    /// Whether every item must carry at least one of the group's tags.
    #[must_use]
    pub const fn is_required(self) -> bool {
        matches!(self, Self::AtLeastOne | Self::ExactlyOne)
    }
}

/// A named category of related tags (such as `"OS"` or `"Speed"`) with a rule for how many tags
/// from it an item may carry.
///
/// Groups organize tags and enforce cardinality; they are never attached to items or used as
/// selectors themselves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TagGroup {
    name: &'static str,
    cardinality: Cardinality,
}

impl TagGroup {
    /// Creates a tag group named `name` with cardinality rule `cardinality`.
    #[must_use]
    pub const fn new(name: &'static str, cardinality: Cardinality) -> Self {
        Self { name, cardinality }
    }

    /// The group's display name, e.g. `Consensus`. Never a tag or selector.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        self.name
    }

    /// How many of the group's tags an item may carry.
    #[must_use]
    pub const fn cardinality(&self) -> Cardinality {
        self.cardinality
    }
}

/// A named tag that items can carry.
///
/// A tag can imply broader tags via [`Tag::with_implies`], transitively: if `ebpf` implies `linux`
/// and `linux` implies `unix`, then any item tagged `ebpf` automatically carries `linux` and
/// `unix` too. A tag may imply more than one broader tag (for example, `ebpf` implying both
/// `linux` and `kernel`).
///
/// Implication cycles fail to compile because tags are plain `const` values:
///
/// ```compile_fail,E0391
/// # use tagonomy::{Cardinality, Tag, TagGroup};
/// const GROUP: TagGroup = TagGroup::new("Group", Cardinality::Any);
/// const FIRST: Tag = Tag::new(&GROUP, "first", "First.").with_implies(&[SECOND]);
/// const SECOND: Tag = Tag::new(&GROUP, "second", "Second.").with_implies(&[FIRST]);
/// # let _ = (FIRST, SECOND);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Tag {
    label: &'static str,
    group: &'static TagGroup,
    implies: &'static [Self],
    aliases: &'static [&'static str],
    description: &'static str,
    scope_note: Option<&'static str>,
}

impl Tag {
    /// Creates a tag in `group` with no implied tags, aliases, or scope note.
    #[must_use]
    pub const fn new(
        group: &'static TagGroup,
        label: &'static str,
        description: &'static str,
    ) -> Self {
        Self {
            label,
            group,
            implies: &[],
            aliases: &[],
            description,
            scope_note: None,
        }
    }

    /// Sets the broader tags this tag directly implies.
    #[must_use]
    pub const fn with_implies(mut self, implies: &'static [Self]) -> Self {
        self.implies = implies;
        self
    }

    /// Sets alternative labels that resolve to this tag (for example, `"bpf"` for `"ebpf"`).
    #[must_use]
    pub const fn with_aliases(mut self, aliases: &'static [&'static str]) -> Self {
        self.aliases = aliases;
        self
    }

    /// Sets a note explaining what belongs under this tag and what does not.
    #[must_use]
    pub const fn with_scope_note(mut self, scope_note: &'static str) -> Self {
        self.scope_note = Some(scope_note);
        self
    }

    /// The canonical label: what users type and what is displayed.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        self.label
    }

    /// The group the tag belongs to.
    #[must_use]
    pub const fn group(&self) -> &'static TagGroup {
        self.group
    }

    /// The broader tags this tag directly implies.
    #[must_use]
    pub const fn implies(&self) -> &'static [Self] {
        self.implies
    }

    /// Alternative labels that resolve to this tag. Only the canonical label is displayed.
    #[must_use]
    pub const fn aliases(&self) -> &'static [&'static str] {
        self.aliases
    }

    /// One-line description.
    #[must_use]
    pub const fn description(&self) -> &'static str {
        self.description
    }

    /// What belongs under the tag and what does not.
    #[must_use]
    pub const fn scope_note(&self) -> Option<&'static str> {
        self.scope_note
    }

    /// Whether the tag belongs to `group`.
    #[must_use]
    pub fn belongs_to(&self, group: &TagGroup) -> bool {
        self.group == group
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    const TOPIC: TagGroup = TagGroup::new("Topic", Cardinality::AtLeastOne);
    const VCS: Tag = Tag::new(&TOPIC, "vcs", "Version control.")
        .with_aliases(&["version-control"])
        .with_scope_note("Generic VCS.");
    const JJ: Tag = Tag::new(&TOPIC, "jj", "Jujutsu.").with_implies(&[VCS]);

    #[rstest]
    #[case::identical("Topic", Cardinality::AtLeastOne, true)]
    #[case::same_name_other_cardinality("Topic", Cardinality::Any, false)]
    #[case::other_length("Consensus", Cardinality::AtLeastOne, false)]
    #[case::same_length_other_text("Topix", Cardinality::AtLeastOne, false)]
    fn belongs_to_matches_group_equality(
        #[case] name: &'static str,
        #[case] cardinality: Cardinality,
        #[case] expected: bool,
    ) {
        let group = TagGroup::new(name, cardinality);
        assert_eq!(JJ.belongs_to(&group), expected);
    }

    #[rstest]
    #[case::any(Cardinality::Any, false, false)]
    #[case::at_most_one(Cardinality::AtMostOne, true, false)]
    #[case::at_least_one(Cardinality::AtLeastOne, false, true)]
    #[case::exactly_one(Cardinality::ExactlyOne, true, true)]
    fn cardinality_predicates_classify_axes(
        #[case] cardinality: Cardinality,
        #[case] exclusive: bool,
        #[case] required: bool,
    ) {
        assert_eq!(cardinality.is_exclusive(), exclusive);
        assert_eq!(cardinality.is_required(), required);
    }

    #[test]
    fn group_getters_expose_name_and_cardinality() {
        assert_eq!(TOPIC.name(), "Topic");
        assert_eq!(TOPIC.cardinality(), Cardinality::AtLeastOne);
    }

    #[test]
    fn builders_and_getters_round_trip_identity_and_docs() {
        let built = Tag::new(&TOPIC, "jj", "Jujutsu.")
            .with_implies(&[VCS])
            .with_aliases(&["jujutsu"])
            .with_scope_note("Jujutsu only.");
        assert_eq!(built.label(), "jj");
        assert_eq!(built.group(), &TOPIC);
        assert_eq!(built.description(), "Jujutsu.");
        assert_eq!(built.scope_note(), Some("Jujutsu only."));
    }

    #[test]
    fn builders_and_getters_round_trip_edges_and_aliases() {
        let built = Tag::new(&TOPIC, "jj", "Jujutsu.")
            .with_implies(&[VCS])
            .with_aliases(&["jujutsu"]);
        assert_eq!(built.implies(), &[VCS]);
        assert_eq!(built.aliases(), &["jujutsu"]);
    }
}
