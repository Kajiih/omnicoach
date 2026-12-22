//! Boolean tag filter expressions, infix string parser, and static query checks.

use std::borrow::Cow;
use std::fmt;
use std::iter::Peekable;
use std::ops::{BitAnd, BitOr, Not, Range};
use std::str::CharIndices;

use fixedbitset::FixedBitSet;
use thiserror::Error;

use crate::tag::TagGroup;
use crate::tag_set::TagSet;
use crate::vocabulary::{GroupPolicy, TagId, TagLookupError, Vocabulary};

/// A boolean filter expression over a [`TagSet`], combining tags with `AND`, `OR`, and `NOT`.
///
/// Build expressions from user input with [`Expr::parse`], or in Rust with `&`, `|`, `!`,
/// [`Expr::all`], and [`Expr::any`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Expr {
    /// Matches every [`TagSet`].
    All,
    /// Matches no [`TagSet`].
    None,
    /// Matches items that carry this tag directly or via implication (for example, `os` matches an
    /// item tagged `ebpf`).
    Tag(TagId),
    /// Matches only items that list this tag directly, not merely by implication (for example,
    /// `ExplicitTag(os)` matches `[os]` but not `[ebpf]`).
    ExplicitTag(TagId),
    /// Negation (`!expr`): matches when the inner expression does not.
    Not(Box<Self>),
    /// Logical `AND`: matches when every child matches (matches everything when empty).
    And(Vec<Self>),
    /// Logical `OR`: matches when at least one child matches (matches nothing when empty).
    Or(Vec<Self>),
}

impl Expr {
    /// Combines `expressions` with `AND`, flattening nested `And`s ([`Self::All`] when empty).
    #[must_use]
    pub fn all(expressions: impl IntoIterator<Item = Self>) -> Self {
        let mut flat = Vec::new();
        for expression in expressions {
            match expression {
                Self::All => {}
                Self::And(children) => flat.extend(children),
                other => flat.push(other),
            }
        }
        match flat.len() {
            0 => Self::All,
            1 => flat.pop().unwrap_or(Self::All),
            _ => Self::And(flat),
        }
    }

    /// Combines `expressions` with `OR`, flattening nested `Or`s ([`Self::None`] when empty).
    #[must_use]
    pub fn any(expressions: impl IntoIterator<Item = Self>) -> Self {
        let mut flat = Vec::new();
        for expression in expressions {
            match expression {
                Self::None => {}
                Self::Or(children) => flat.extend(children),
                other => flat.push(other),
            }
        }
        match flat.len() {
            0 => Self::None,
            1 => flat.pop().unwrap_or(Self::None),
            _ => Self::Or(flat),
        }
    }

    /// Combines `self` and `right` with `AND`.
    #[must_use]
    pub fn and(self, right: Self) -> Self {
        Self::all([self, right])
    }

    /// Combines `self` and `right` with `OR`.
    #[must_use]
    pub fn or(self, right: Self) -> Self {
        Self::any([self, right])
    }

    /// Evaluates whether `tags` matches this expression.
    ///
    /// # Panics
    ///
    /// Panics if an evaluated [`TagId`] in `self` belongs to a different [`Vocabulary`] than
    /// `tags`.
    #[must_use]
    pub fn matches(&self, tags: &TagSet) -> bool {
        match self {
            Self::All => true,
            Self::None => false,
            Self::Tag(id) => tags.carries(*id),
            Self::ExplicitTag(id) => tags.carries_explicit(*id),
            Self::Not(inner) => !inner.matches(tags),
            Self::And(children) => children.iter().all(|child| child.matches(tags)),
            Self::Or(children) => children.iter().any(|child| child.matches(tags)),
        }
    }

    /// Parses a boolean tag query such as `"(linux | kernel) & !slow"` against `vocabulary`.
    ///
    /// Supported operators, from highest to lowest precedence:
    ///
    /// 1. Parentheses: `( ... )`
    /// 2. Negation: `!` or `not`
    /// 3. `AND`: `&`, `&&`, or `and`
    /// 4. `OR`: `|`, `||`, or `or`
    ///
    /// Prefixing a tag label immediately with `=` (such as `=unix`, `!=unix`, or `="foo bar"`,
    /// with no space after `=`) produces [`Self::ExplicitTag`], matching only items that list that
    /// tag directly rather than via implication. Internal `=` characters remain part of bare tag
    /// labels (for example, `status=done` and `=status=done`).
    ///
    /// Keyword operators (`not`, `and`, `or`) are matched ASCII case-insensitively. Any label that
    /// satisfies [`Self::is_bare_label`] can be written unquoted (so `kebab-case`, `path/style`,
    /// and `key=value` tags work without quotes). Any label can also be wrapped in double quotes
    /// (`"..."`) to include whitespace, operators, a leading `=`, or keywords, with escape
    /// sequences `\"`, `\\`, `\n`, `\r`, and `\t`.
    ///
    /// # Errors
    ///
    /// Returns [`ExprParseError`] with the UTF-8 byte span of the invalid token or end of input.
    pub fn parse(vocabulary: &Vocabulary, input: &str) -> Result<Self, ExprParseError> {
        let tokens = tokenize(input)?;
        if tokens.is_empty() {
            return Err(ExprParseError {
                span: 0..input.len(),
                kind: ExprParseErrorKind::Empty,
            });
        }
        let mut parser = Parser {
            remaining: &tokens,
            vocabulary,
            end_offset: input.len(),
        };
        let expression = parser.parse_or()?;
        if let Some((trailing, _)) = parser.remaining.split_first() {
            return Err(ExprParseError {
                span: trailing.span.clone(),
                kind: ExprParseErrorKind::UnexpectedToken {
                    token: trailing.text.to_owned(),
                },
            });
        }
        Ok(expression)
    }

    /// Whether `label` can be written unquoted in [`Self::parse`] (and is emitted unquoted by
    /// [`Self::display`]).
    ///
    /// Returns `true` when `label` is non-empty, does not start with `=`, contains no whitespace,
    /// control characters, or query delimiters (`(`, `)`, `!`, `&`, `|`, `"`), and is not an ASCII
    /// case-insensitive keyword (`not`, `and`, `or`). Labels returning `false` remain valid in a
    /// [`Vocabulary`] and can still be queried in double quotes (`"..."`).
    #[must_use]
    pub fn is_bare_label(label: &str) -> bool {
        !label.is_empty()
            && !label.starts_with('=')
            && label.chars().all(is_ident_char)
            && keyword_kind(label).is_none()
    }

    /// Returns a [`fmt::Display`] adapter that formats `self` with canonical tag labels from
    /// `vocabulary` and minimal parentheses.
    ///
    /// Non-constant expressions use the same syntax [`Self::parse`] accepts (`=label` for
    /// [`Self::ExplicitTag`], `!`, `&`, `|`), automatically double-quoting and escaping labels
    /// where [`Self::is_bare_label`] is `false` so normalized non-constant queries round-trip
    /// through [`Self::parse`]. [`Self::All`] and [`Self::None`] format as `<all>` and `<none>`
    /// as diagnostic placeholders (not [`Self::parse`] keywords).
    ///
    /// # Panics
    ///
    /// Panics when formatted if any [`TagId`] in `self` belongs to a different [`Vocabulary`].
    #[must_use]
    pub const fn display<'a>(&'a self, vocabulary: &'a Vocabulary) -> ExprDisplay<'a> {
        ExprDisplay {
            expression: self,
            vocabulary,
        }
    }

    /// Checks `self` for queries that can never match, always match, or repeat an already-implied
    /// tag under `vocabulary`.
    ///
    /// Negations are pushed inward first (for example, `!(fast & slow)` becomes `!fast | !slow`)
    /// so negated expressions receive the same warnings as positive ones. Required-group checks
    /// ([`ContradictionKind::RequiredGroup`] and [`TautologyKind::RequiredGroup`]) apply only to
    /// [`GroupPolicy::Sealed`] required groups so warnings remain invariant under
    /// [`Vocabulary::extend`].
    ///
    /// # Panics
    ///
    /// Panics if any [`TagId`] in `self` belongs to a different [`Vocabulary`].
    #[must_use]
    pub fn lint(&self, vocabulary: &Vocabulary) -> Vec<ExprWarning> {
        match to_nnf(self, false) {
            Self::All => vec![ExprWarning::Tautology(TautologyKind::ConstantAll)],
            Self::None => vec![ExprWarning::Contradiction(ContradictionKind::ConstantNone)],
            normalized => {
                let mut warnings = Vec::new();
                lint_nnf(&normalized, vocabulary, &mut warnings);
                if let Some(literal) = extract_literal(&normalized)
                    && literal.scope == Scope::Effective
                {
                    for group in exhausted_required_groups(&[literal.tag], vocabulary) {
                        warnings.push(match literal.polarity {
                            Polarity::Positive => {
                                ExprWarning::Tautology(TautologyKind::RequiredGroup { group })
                            }
                            Polarity::Negative => {
                                ExprWarning::Contradiction(ContradictionKind::RequiredGroup {
                                    group,
                                })
                            }
                        });
                    }
                }
                warnings
            }
        }
    }
}

impl BitAnd for Expr {
    type Output = Self;

    fn bitand(self, rhs: Self) -> Self::Output {
        self.and(rhs)
    }
}

impl BitOr for Expr {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self::Output {
        self.or(rhs)
    }
}

impl Not for Expr {
    type Output = Self;

    fn not(self) -> Self::Output {
        match self {
            Self::All => Self::None,
            Self::None => Self::All,
            other => Self::Not(Box::new(other)),
        }
    }
}

/// Vocabulary-backed [`fmt::Display`] adapter for an [`Expr`], returned by [`Expr::display`].
#[derive(Debug, Clone, Copy)]
pub struct ExprDisplay<'a> {
    expression: &'a Expr,
    vocabulary: &'a Vocabulary,
}

impl fmt::Display for ExprDisplay<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.fmt_node(self.expression, Precedence::Or, formatter)
    }
}

const DISPLAY_ALL: &str = "<all>";
const DISPLAY_NONE: &str = "<none>";

impl ExprDisplay<'_> {
    fn fmt_node(
        &self,
        expression: &Expr,
        parent_precedence: Precedence,
        formatter: &mut fmt::Formatter<'_>,
    ) -> fmt::Result {
        match expression {
            Expr::All => formatter.write_str(DISPLAY_ALL),
            Expr::None => formatter.write_str(DISPLAY_NONE),
            Expr::Tag(id) => fmt_label(self.vocabulary.info(*id).label, formatter),
            Expr::ExplicitTag(id) => {
                formatter.write_str("=")?;
                fmt_label(self.vocabulary.info(*id).label, formatter)
            }
            Expr::Not(inner) => {
                formatter.write_str("!")?;
                self.fmt_node(inner, Precedence::Not, formatter)
            }
            Expr::And(children) => match children.as_slice() {
                [] => formatter.write_str(DISPLAY_ALL),
                [only] => self.fmt_node(only, parent_precedence, formatter),
                many => self.fmt_joined(
                    many,
                    " & ",
                    Precedence::And,
                    Precedence::And < parent_precedence,
                    formatter,
                ),
            },
            Expr::Or(children) => match children.as_slice() {
                [] => formatter.write_str(DISPLAY_NONE),
                [only] => self.fmt_node(only, parent_precedence, formatter),
                many => self.fmt_joined(
                    many,
                    " | ",
                    Precedence::Or,
                    Precedence::Or < parent_precedence,
                    formatter,
                ),
            },
        }
    }

    fn fmt_joined(
        &self,
        children: &[Expr],
        separator: &str,
        precedence: Precedence,
        wrap: bool,
        formatter: &mut fmt::Formatter<'_>,
    ) -> fmt::Result {
        if wrap {
            formatter.write_str("(")?;
        }
        for (index, child) in children.iter().enumerate() {
            if index > 0 {
                formatter.write_str(separator)?;
            }
            self.fmt_node(child, precedence, formatter)?;
        }
        if wrap {
            formatter.write_str(")")?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Precedence {
    Or,
    And,
    Not,
}

/// Syntax or label-lookup failure when parsing an [`Expr`] string.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{kind}")]
pub struct ExprParseError {
    /// UTF-8 byte span in the input string.
    pub span: Range<usize>,
    /// Specific parse failure reason.
    pub kind: ExprParseErrorKind,
}

/// Specific reason an [`Expr::parse`] call rejected its input.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ExprParseErrorKind {
    /// The input string contained no tokens.
    #[error("expression is empty")]
    Empty,
    /// An operator, closing parenthesis, control character, or adjacent token appeared where an
    /// operand or operator was expected.
    #[error("unexpected token `{token}`")]
    UnexpectedToken {
        /// The offending token text as written.
        token: String,
    },
    /// The input ended right after an operator or opening parenthesis.
    #[error("unexpected end of expression")]
    UnexpectedEnd,
    /// An opening `(` had no matching `)`.
    #[error("unclosed `(`")]
    UnclosedParen,
    /// An opening `"` had no matching closing `"`.
    #[error("unclosed `\"`")]
    UnclosedString,
    /// A backslash inside a quoted label was followed by an unrecognized escape character.
    #[error("invalid escape `{escape}`")]
    InvalidEscape {
        /// The offending escape sequence as written (for example, `\q`).
        escape: String,
    },
    /// A tag label token (bare or quoted) named a [`TagGroup`] instead of a tag.
    #[error("`{label}` names group `{}`, not a tag", group.name())]
    Group {
        /// The unescaped label.
        label: String,
        /// The matched tag group.
        group: &'static TagGroup,
    },
    /// A tag label token (bare or quoted) matched no canonical tag or alias in the vocabulary.
    #[error("unknown tag `{label}`")]
    UnknownTag {
        /// The unrecognized unescaped label.
        label: String,
    },
}

/// Reference to a tag inside an [`ExprWarning`], distinguishing effective matching (`tag`) from
/// explicit direct-only matching (`=tag`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TagRef {
    /// The referenced tag.
    pub tag: TagId,
    /// Whether the reference requires direct assignment (`=tag`) rather than matching via
    /// implication (`tag`).
    pub explicit: bool,
}

impl TagRef {
    /// An effective tag reference (`tag`).
    #[must_use]
    pub const fn effective(tag: TagId) -> Self {
        Self {
            tag,
            explicit: false,
        }
    }

    /// An explicit direct-only tag reference (`=tag`).
    #[must_use]
    pub const fn explicit(tag: TagId) -> Self {
        Self {
            tag,
            explicit: true,
        }
    }
}

/// A query-hygiene warning reported by [`Expr::lint`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExprWarning {
    /// A clause or literal (or [`Expr::None`]) can never match any valid [`TagSet`] (for example,
    /// `ebpf & !os`, `fast & slow`, or `!fast & !slow`).
    Contradiction(ContradictionKind),
    /// A clause or literal (or [`Expr::All`]) matches every valid [`TagSet`] (for example,
    /// `os | !ebpf`, `!fast | !slow`, or `fast | slow`).
    Tautology(TautologyKind),
    /// A tag in an `AND` or `OR` clause is already covered by another tag in the same clause (for
    /// example, `os` in `linux & os`, `linux` in `os | linux`, or `!=os` in `!os & !=os`).
    Redundant {
        /// The redundant tag reference.
        redundant: TagRef,
        /// The other tag reference in the clause that already covers it.
        covered_by: TagRef,
        /// Whether both references are negated in the normalized clause (for example, `true` for
        /// `!unix & !linux` and `!unix | !=unix`, `false` for `unix & linux` and `unix | linux`).
        negated: bool,
    },
}

impl ExprWarning {
    /// Returns a [`fmt::Display`] adapter formatting this warning with canonical tag labels from
    /// `vocabulary`.
    ///
    /// Tag references format as [`Expr`] literals (auto-quoted when [`Expr::is_bare_label`] is
    /// `false`), while group names stay unquoted display names.
    ///
    /// # Panics
    ///
    /// Panics when formatted if any [`TagId`] in `self` belongs to a different [`Vocabulary`].
    #[must_use]
    pub const fn display(self, vocabulary: &Vocabulary) -> ExprWarningDisplay<'_> {
        ExprWarningDisplay {
            warning: self,
            vocabulary,
        }
    }
}

/// Vocabulary-backed [`fmt::Display`] adapter for an [`ExprWarning`], returned by
/// [`ExprWarning::display`].
#[derive(Debug, Clone, Copy)]
pub struct ExprWarningDisplay<'a> {
    warning: ExprWarning,
    vocabulary: &'a Vocabulary,
}

impl fmt::Display for ExprWarningDisplay<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.warning {
            ExprWarning::Contradiction(kind) => self.fmt_contradiction(kind, formatter),
            ExprWarning::Tautology(kind) => self.fmt_tautology(kind, formatter),
            ExprWarning::Redundant {
                redundant,
                covered_by,
                negated,
            } => {
                let red = self.literal(redundant, negated);
                if redundant == covered_by {
                    write!(formatter, "`{red}` is repeated")
                } else {
                    let cov = self.literal(covered_by, negated);
                    write!(
                        formatter,
                        "`{red}` is redundant because `{cov}` already covers it"
                    )
                }
            }
        }
    }
}

impl<'a> ExprWarningDisplay<'a> {
    fn fmt_contradiction(
        &self,
        kind: ContradictionKind,
        formatter: &mut fmt::Formatter<'_>,
    ) -> fmt::Result {
        match kind {
            ContradictionKind::ConstantNone => {
                formatter.write_str("expression never matches (<none>)")
            }
            ContradictionKind::ImpliesNegated { positive, negated } => {
                let pos = self.literal(positive, false);
                let neg = self.literal(negated, true);
                if positive == negated {
                    write!(formatter, "`{pos}` and `{neg}` cannot both hold")
                } else {
                    let neg_plain = self.literal(negated, false);
                    write!(
                        formatter,
                        "`{pos}` implies `{neg_plain}`, so `{pos}` and `{neg}` cannot both hold"
                    )
                }
            }
            ContradictionKind::Antichain {
                narrower,
                explicit_broader,
            } => {
                let narrow = self.literal(narrower, false);
                let broader = self.literal(TagRef::effective(explicit_broader), false);
                let explicit = self.literal(TagRef::explicit(explicit_broader), false);
                write!(
                    formatter,
                    "`{narrow}` implies `{broader}`, so `{narrow}` and `{explicit}` cannot both \
                     hold"
                )
            }
            ContradictionKind::ExclusiveGroup {
                group,
                conflicting: [first, second],
            } => write!(
                formatter,
                "`{}` and `{}` cannot both hold in exclusive group `{}`",
                self.literal(TagRef::effective(first), false),
                self.literal(TagRef::effective(second), false),
                group.name()
            ),
            ContradictionKind::RequiredGroup { group } => write!(
                formatter,
                "every tag in required group `{}` is excluded",
                group.name()
            ),
        }
    }

    fn fmt_tautology(
        &self,
        kind: TautologyKind,
        formatter: &mut fmt::Formatter<'_>,
    ) -> fmt::Result {
        match kind {
            TautologyKind::ConstantAll => formatter.write_str("expression always matches (<all>)"),
            TautologyKind::ImpliesNegated { positive, negated } => {
                let pos = self.literal(positive, false);
                let neg = self.literal(negated, true);
                if positive == negated {
                    write!(formatter, "`{pos}` or `{neg}` always holds")
                } else {
                    let neg_plain = self.literal(negated, false);
                    write!(
                        formatter,
                        "`{neg_plain}` implies `{pos}`, so `{pos}` or `{neg}` always holds"
                    )
                }
            }
            TautologyKind::Antichain {
                narrower,
                explicit_broader,
            } => {
                let narrow = self.literal(narrower, false);
                let neg_narrow = self.literal(narrower, true);
                let broader = self.literal(TagRef::effective(explicit_broader), false);
                let neg_explicit = self.literal(TagRef::explicit(explicit_broader), true);
                write!(
                    formatter,
                    "`{narrow}` implies `{broader}`, so `{neg_narrow}` or `{neg_explicit}` always \
                     holds"
                )
            }
            TautologyKind::ExclusiveGroup {
                group,
                conflicting: [first, second],
            } => write!(
                formatter,
                "`{}` or `{}` always holds because exclusive group `{}` forbids both",
                self.literal(TagRef::effective(first), true),
                self.literal(TagRef::effective(second), true),
                group.name()
            ),
            TautologyKind::RequiredGroup { group } => write!(
                formatter,
                "every tag in required group `{}` is covered",
                group.name()
            ),
        }
    }

    const fn literal(&self, tag_ref: TagRef, negated: bool) -> LiteralDisplay<'a> {
        LiteralDisplay {
            tag_ref,
            negated,
            vocabulary: self.vocabulary,
        }
    }
}

/// Formats one literal (`label`, `=label`, `!label`, or `!=label`) without intermediate allocation.
struct LiteralDisplay<'a> {
    tag_ref: TagRef,
    negated: bool,
    vocabulary: &'a Vocabulary,
}

impl fmt::Display for LiteralDisplay<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.negated {
            formatter.write_str("!")?;
        }
        if self.tag_ref.explicit {
            formatter.write_str("=")?;
        }
        fmt_label(self.vocabulary.info(self.tag_ref.tag).label, formatter)
    }
}

/// Why an `AND` clause (or literal) in an [`Expr`] can never match any valid [`TagSet`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ContradictionKind {
    /// [`Expr::None`] (or `!Expr::All`) appeared in an `AND` clause or as the whole query.
    ConstantNone,
    /// A required tag implies a negated tag in the same `AND` clause (for example, `ebpf & !os` or
    /// `linux & !linux`).
    ImpliesNegated {
        /// The required tag reference.
        positive: TagRef,
        /// The negated implied tag reference.
        negated: TagRef,
    },
    /// Requiring both a narrower tag (`ebpf` or `=ebpf`) and an explicit broader tag (`=os`) can
    /// never match, because [`TagSet`] rejects listing a broader tag alongside a narrower one that
    /// already implies it.
    Antichain {
        /// The strictly narrower tag reference.
        narrower: TagRef,
        /// The broader tag required explicitly.
        explicit_broader: TagId,
    },
    /// Required tags in an `AND` clause imply two conflicting tags from an exclusive group (for
    /// example, `fast & slow`, or `ebpf & windows` when `ebpf` implies `linux`).
    ExclusiveGroup {
        /// The exclusive group.
        group: &'static TagGroup,
        /// Two conflicting tags in `group`.
        conflicting: [TagId; 2],
    },
    /// Effective negations exclude every tag of a [`GroupPolicy::Sealed`] required group (for
    /// example, `!fast & !slow`).
    RequiredGroup {
        /// The sealed required group whose members are all excluded.
        group: &'static TagGroup,
    },
}

impl ContradictionKind {
    const fn into_tautology(self) -> TautologyKind {
        match self {
            Self::ConstantNone => TautologyKind::ConstantAll,
            Self::ImpliesNegated { positive, negated } => TautologyKind::ImpliesNegated {
                positive: negated,
                negated: positive,
            },
            Self::Antichain {
                narrower,
                explicit_broader,
            } => TautologyKind::Antichain {
                narrower,
                explicit_broader,
            },
            Self::ExclusiveGroup { group, conflicting } => {
                TautologyKind::ExclusiveGroup { group, conflicting }
            }
            Self::RequiredGroup { group } => TautologyKind::RequiredGroup { group },
        }
    }
}

/// Why an `OR` clause (or literal) in an [`Expr`] matches every valid [`TagSet`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TautologyKind {
    /// [`Expr::All`] (or `!Expr::None`) appeared in an `OR` clause or as the whole query.
    ConstantAll,
    /// A negated narrower tag appears alongside a broader required tag in an `OR` clause (for
    /// example, `os | !ebpf` or `linux | !linux`): every item either has `ebpf` (and therefore
    /// `os`) or does not.
    ImpliesNegated {
        /// The required broader tag reference.
        positive: TagRef,
        /// The negated narrower tag reference.
        negated: TagRef,
    },
    /// `!ebpf | !=os` matches every valid [`TagSet`], because no valid set can list both a
    /// narrower tag and an explicit broader tag it already implies.
    Antichain {
        /// The strictly narrower tag reference.
        narrower: TagRef,
        /// The broader tag negated explicitly.
        explicit_broader: TagId,
    },
    /// Negating two conflicting tags from an exclusive group in an `OR` clause (for example,
    /// `!fast | !slow`, or `!(fast & slow)`) matches every valid item, because no item can carry
    /// both.
    ExclusiveGroup {
        /// The exclusive group.
        group: &'static TagGroup,
        /// Two conflicting tags in `group`.
        conflicting: [TagId; 2],
    },
    /// Effective positive tags cover every tag of a [`GroupPolicy::Sealed`] required group (for
    /// example, `fast | slow`).
    RequiredGroup {
        /// The sealed required group whose members are all covered.
        group: &'static TagGroup,
    },
}

/// Formats `label` bare when [`Expr::is_bare_label`] holds, otherwise in minimal double quotes.
fn fmt_label(label: &str, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    if Expr::is_bare_label(label) {
        return formatter.write_str(label);
    }
    formatter.write_str("\"")?;
    for character in label.chars() {
        match character {
            '"' => formatter.write_str("\\\"")?,
            '\\' => formatter.write_str("\\\\")?,
            '\n' => formatter.write_str("\\n")?,
            '\r' => formatter.write_str("\\r")?,
            '\t' => formatter.write_str("\\t")?,
            other => write!(formatter, "{other}")?,
        }
    }
    formatter.write_str("\"")
}

struct Parser<'a, 'b> {
    remaining: &'b [Token<'a>],
    vocabulary: &'b Vocabulary,
    end_offset: usize,
}

impl Parser<'_, '_> {
    fn parse_or(&mut self) -> Result<Expr, ExprParseError> {
        let first = self.parse_and()?;
        let mut operands = vec![first];
        while let Some((token, rest)) = self.remaining.split_first() {
            if matches!(token.kind, TokenKind::Or) {
                self.remaining = rest;
                operands.push(self.parse_and()?);
            } else {
                break;
            }
        }
        Ok(Expr::any(operands))
    }

    fn parse_and(&mut self) -> Result<Expr, ExprParseError> {
        let first = self.parse_not()?;
        let mut operands = vec![first];
        while let Some((token, rest)) = self.remaining.split_first() {
            if matches!(token.kind, TokenKind::And) {
                self.remaining = rest;
                operands.push(self.parse_not()?);
            } else {
                break;
            }
        }
        Ok(Expr::all(operands))
    }

    fn parse_not(&mut self) -> Result<Expr, ExprParseError> {
        let Some((token, rest)) = self.remaining.split_first() else {
            return Err(self.unexpected_end());
        };
        if matches!(token.kind, TokenKind::Not) {
            self.remaining = rest;
            return Ok(!self.parse_not()?);
        }
        self.parse_atom()
    }

    fn parse_atom(&mut self) -> Result<Expr, ExprParseError> {
        let Some((token, rest)) = self.remaining.split_first() else {
            return Err(self.unexpected_end());
        };
        self.remaining = rest;
        match &token.kind {
            TokenKind::OpenParen => {
                let inner = self.parse_or()?;
                match self.remaining.split_first() {
                    Some((close, after)) if matches!(close.kind, TokenKind::CloseParen) => {
                        self.remaining = after;
                        Ok(inner)
                    }
                    Some((other, _)) => Err(ExprParseError {
                        span: other.span.clone(),
                        kind: ExprParseErrorKind::UnexpectedToken {
                            token: other.text.to_owned(),
                        },
                    }),
                    None => Err(ExprParseError {
                        span: token.span.clone(),
                        kind: ExprParseErrorKind::UnclosedParen,
                    }),
                }
            }
            TokenKind::Explicit => match self.remaining.split_first() {
                Some((next, after)) if next.span.start == token.span.end => match &next.kind {
                    TokenKind::Ident(label) => {
                        self.remaining = after;
                        self.resolve_tag(label, next.span.clone())
                            .map(Expr::ExplicitTag)
                    }
                    _ => Err(ExprParseError {
                        span: next.span.clone(),
                        kind: ExprParseErrorKind::UnexpectedToken {
                            token: next.text.to_owned(),
                        },
                    }),
                },
                Some(_) => Err(ExprParseError {
                    span: token.span.clone(),
                    kind: ExprParseErrorKind::UnexpectedToken {
                        token: token.text.to_owned(),
                    },
                }),
                None => Err(self.unexpected_end()),
            },
            TokenKind::Ident(label) => self.resolve_tag(label, token.span.clone()).map(Expr::Tag),
            TokenKind::CloseParen
            | TokenKind::And
            | TokenKind::Or
            | TokenKind::Not
            | TokenKind::Unexpected => Err(ExprParseError {
                span: token.span.clone(),
                kind: ExprParseErrorKind::UnexpectedToken {
                    token: token.text.to_owned(),
                },
            }),
        }
    }

    fn resolve_tag(&self, label: &str, span: Range<usize>) -> Result<TagId, ExprParseError> {
        match self.vocabulary.resolve(label) {
            Ok(id) => Ok(id),
            Err(TagLookupError::Group(group)) => Err(ExprParseError {
                span,
                kind: ExprParseErrorKind::Group {
                    label: label.to_owned(),
                    group,
                },
            }),
            Err(TagLookupError::Unknown) => Err(ExprParseError {
                span,
                kind: ExprParseErrorKind::UnknownTag {
                    label: label.to_owned(),
                },
            }),
        }
    }

    const fn unexpected_end(&self) -> ExprParseError {
        ExprParseError {
            span: self.end_offset..self.end_offset,
            kind: ExprParseErrorKind::UnexpectedEnd,
        }
    }
}

#[derive(Debug, Clone)]
struct Token<'a> {
    kind: TokenKind<'a>,
    text: &'a str,
    span: Range<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TokenKind<'a> {
    OpenParen,
    CloseParen,
    Explicit,
    Not,
    And,
    Or,
    Ident(Cow<'a, str>),
    Unexpected,
}

fn tokenize(input: &str) -> Result<Vec<Token<'_>>, ExprParseError> {
    let mut chars = input.char_indices().peekable();
    let mut tokens = Vec::new();
    while let Some((start, character)) = chars.next() {
        if character.is_whitespace() {
            continue;
        }
        let token = match character {
            '(' => Token {
                kind: TokenKind::OpenParen,
                text: "(",
                span: start..start + 1,
            },
            ')' => Token {
                kind: TokenKind::CloseParen,
                text: ")",
                span: start..start + 1,
            },
            '!' => Token {
                kind: TokenKind::Not,
                text: "!",
                span: start..start + 1,
            },
            '=' => Token {
                kind: TokenKind::Explicit,
                text: "=",
                span: start..start + 1,
            },
            '&' => {
                let end = if chars.next_if(|&(_, next)| next == '&').is_some() {
                    start + 2
                } else {
                    start + 1
                };
                Token {
                    kind: TokenKind::And,
                    text: &input[start..end],
                    span: start..end,
                }
            }
            '|' => {
                let end = if chars.next_if(|&(_, next)| next == '|').is_some() {
                    start + 2
                } else {
                    start + 1
                };
                Token {
                    kind: TokenKind::Or,
                    text: &input[start..end],
                    span: start..end,
                }
            }
            '"' => tokenize_quoted(input, start, &mut chars)?,
            control if control.is_control() => {
                let end = start + control.len_utf8();
                Token {
                    kind: TokenKind::Unexpected,
                    text: &input[start..end],
                    span: start..end,
                }
            }
            _ => {
                let mut end = start + character.len_utf8();
                while let Some((next_index, next_character)) =
                    chars.next_if(|&(_, next)| is_ident_char(next))
                {
                    end = next_index + next_character.len_utf8();
                }
                let text = &input[start..end];
                let kind = keyword_kind(text).unwrap_or(TokenKind::Ident(Cow::Borrowed(text)));
                Token {
                    kind,
                    text,
                    span: start..end,
                }
            }
        };
        tokens.push(token);
    }
    Ok(tokens)
}

fn tokenize_quoted<'a>(
    input: &'a str,
    start: usize,
    chars: &mut Peekable<CharIndices<'a>>,
) -> Result<Token<'a>, ExprParseError> {
    let content_start = start + 1;
    let mut unescaped: Option<String> = None;
    while let Some((index, character)) = chars.next() {
        match character {
            '"' => {
                let end = index + 1;
                let value = unescaped
                    .map_or_else(|| Cow::Borrowed(&input[content_start..index]), Cow::Owned);
                return Ok(Token {
                    kind: TokenKind::Ident(value),
                    text: &input[start..end],
                    span: start..end,
                });
            }
            '\\' => {
                let Some((escaped_index, escaped_char)) = chars.next() else {
                    break;
                };
                let replacement = match escaped_char {
                    '"' => '"',
                    '\\' => '\\',
                    'n' => '\n',
                    'r' => '\r',
                    't' => '\t',
                    _ => {
                        let end = escaped_index + escaped_char.len_utf8();
                        return Err(ExprParseError {
                            span: index..end,
                            kind: ExprParseErrorKind::InvalidEscape {
                                escape: input[index..end].to_owned(),
                            },
                        });
                    }
                };
                let buffer =
                    unescaped.get_or_insert_with(|| input[content_start..index].to_owned());
                buffer.push(replacement);
            }
            other => {
                if let Some(buffer) = &mut unescaped {
                    buffer.push(other);
                }
            }
        }
    }
    Err(ExprParseError {
        span: start..start + 1,
        kind: ExprParseErrorKind::UnclosedString,
    })
}

const fn is_ident_char(character: char) -> bool {
    !character.is_whitespace()
        && !character.is_control()
        && !matches!(character, '(' | ')' | '!' | '&' | '|' | '"')
}

const fn keyword_kind(text: &str) -> Option<TokenKind<'static>> {
    if text.eq_ignore_ascii_case("not") {
        Some(TokenKind::Not)
    } else if text.eq_ignore_ascii_case("and") {
        Some(TokenKind::And)
    } else if text.eq_ignore_ascii_case("or") {
        Some(TokenKind::Or)
    } else {
        None
    }
}

/// Pushes `!` inward to individual tags (`!(a & b)` -> `!a | !b`) and flattens nested `And`/`Or`.
fn to_nnf(expression: &Expr, negated: bool) -> Expr {
    match expression {
        Expr::All => {
            if negated {
                Expr::None
            } else {
                Expr::All
            }
        }
        Expr::None => {
            if negated {
                Expr::All
            } else {
                Expr::None
            }
        }
        Expr::Tag(id) => {
            if negated {
                Expr::Not(Box::new(Expr::Tag(*id)))
            } else {
                Expr::Tag(*id)
            }
        }
        Expr::ExplicitTag(id) => {
            if negated {
                Expr::Not(Box::new(Expr::ExplicitTag(*id)))
            } else {
                Expr::ExplicitTag(*id)
            }
        }
        Expr::Not(inner) => to_nnf(inner, !negated),
        Expr::And(children) => {
            let mapped = children.iter().map(|child| to_nnf(child, negated));
            if negated {
                Expr::any(mapped)
            } else {
                Expr::all(mapped)
            }
        }
        Expr::Or(children) => {
            let mapped = children.iter().map(|child| to_nnf(child, negated));
            if negated {
                Expr::all(mapped)
            } else {
                Expr::any(mapped)
            }
        }
    }
}

fn lint_nnf(expression: &Expr, vocabulary: &Vocabulary, warnings: &mut Vec<ExprWarning>) {
    match expression {
        Expr::All | Expr::None => {}
        Expr::Tag(id) | Expr::ExplicitTag(id) => vocabulary.assert_owns(*id),
        Expr::Not(inner) => lint_nnf(inner, vocabulary, warnings),
        Expr::And(children) => {
            for child in children {
                lint_nnf(child, vocabulary, warnings);
            }
            lint_clause(ClauseMode::Conjunction, children, vocabulary, warnings);
        }
        Expr::Or(children) => {
            for child in children {
                lint_nnf(child, vocabulary, warnings);
            }
            lint_clause(ClauseMode::Disjunction, children, vocabulary, warnings);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClauseMode {
    Conjunction,
    Disjunction,
}

fn lint_clause(
    mode: ClauseMode,
    children: &[Expr],
    vocabulary: &Vocabulary,
    warnings: &mut Vec<ExprWarning>,
) {
    let mut findings = Vec::new();
    let absorbing = match mode {
        ClauseMode::Conjunction => Expr::None,
        ClauseMode::Disjunction => Expr::All,
    };
    if children.contains(&absorbing) {
        findings.push(ClauseFinding::Contradiction(
            ContradictionKind::ConstantNone,
        ));
    }
    let literals: Vec<Literal> = match mode {
        ClauseMode::Conjunction => children.iter().filter_map(extract_literal).collect(),
        ClauseMode::Disjunction => children
            .iter()
            .filter_map(extract_literal)
            .map(Literal::negated)
            .collect(),
    };
    analyze_conjunction(&literals, vocabulary, &mut findings);
    warnings.extend(findings.into_iter().map(|finding| match (mode, finding) {
        (ClauseMode::Conjunction, ClauseFinding::Contradiction(kind)) => {
            ExprWarning::Contradiction(kind)
        }
        (ClauseMode::Disjunction, ClauseFinding::Contradiction(kind)) => {
            ExprWarning::Tautology(kind.into_tautology())
        }
        (ClauseMode::Conjunction, ClauseFinding::TrivialLiteralGroup(group)) => {
            ExprWarning::Tautology(TautologyKind::RequiredGroup { group })
        }
        (ClauseMode::Disjunction, ClauseFinding::TrivialLiteralGroup(group)) => {
            ExprWarning::Contradiction(ContradictionKind::RequiredGroup { group })
        }
        (
            ClauseMode::Conjunction,
            ClauseFinding::Redundant {
                redundant,
                covered_by,
                negated,
            },
        ) => ExprWarning::Redundant {
            redundant,
            covered_by,
            negated,
        },
        (
            ClauseMode::Disjunction,
            ClauseFinding::Redundant {
                redundant,
                covered_by,
                negated,
            },
        ) => ExprWarning::Redundant {
            redundant,
            covered_by,
            negated: !negated,
        },
    }));
}

enum ClauseFinding {
    Contradiction(ContradictionKind),
    TrivialLiteralGroup(&'static TagGroup),
    Redundant {
        redundant: TagRef,
        covered_by: TagRef,
        negated: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Literal {
    tag: TagId,
    polarity: Polarity,
    scope: Scope,
}

impl Literal {
    const fn negated(self) -> Self {
        Self {
            polarity: match self.polarity {
                Polarity::Positive => Polarity::Negative,
                Polarity::Negative => Polarity::Positive,
            },
            ..self
        }
    }

    const fn tag_ref(self) -> TagRef {
        TagRef {
            tag: self.tag,
            explicit: matches!(self.scope, Scope::Explicit),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Polarity {
    Positive,
    Negative,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scope {
    Effective,
    Explicit,
}

fn extract_literal(expression: &Expr) -> Option<Literal> {
    match expression {
        Expr::Tag(tag) => Some(Literal {
            tag: *tag,
            polarity: Polarity::Positive,
            scope: Scope::Effective,
        }),
        Expr::ExplicitTag(tag) => Some(Literal {
            tag: *tag,
            polarity: Polarity::Positive,
            scope: Scope::Explicit,
        }),
        Expr::Not(inner) => match inner.as_ref() {
            Expr::Tag(tag) => Some(Literal {
                tag: *tag,
                polarity: Polarity::Negative,
                scope: Scope::Effective,
            }),
            Expr::ExplicitTag(tag) => Some(Literal {
                tag: *tag,
                polarity: Polarity::Negative,
                scope: Scope::Explicit,
            }),
            _ => None,
        },
        _ => None,
    }
}

fn analyze_conjunction(
    literals: &[Literal],
    vocabulary: &Vocabulary,
    findings: &mut Vec<ClauseFinding>,
) {
    for &first in literals {
        if first.polarity != Polarity::Positive {
            continue;
        }
        for &second in literals {
            match (second.polarity, second.scope) {
                (Polarity::Negative, Scope::Effective)
                    if vocabulary.implies(first.tag, second.tag) =>
                {
                    findings.push(ClauseFinding::Contradiction(
                        ContradictionKind::ImpliesNegated {
                            positive: first.tag_ref(),
                            negated: second.tag_ref(),
                        },
                    ));
                }
                (Polarity::Negative, Scope::Explicit)
                    if first.scope == Scope::Explicit && first.tag == second.tag =>
                {
                    findings.push(ClauseFinding::Contradiction(
                        ContradictionKind::ImpliesNegated {
                            positive: first.tag_ref(),
                            negated: second.tag_ref(),
                        },
                    ));
                }
                (Polarity::Positive, Scope::Explicit)
                    if first.tag != second.tag && vocabulary.implies(first.tag, second.tag) =>
                {
                    findings.push(ClauseFinding::Contradiction(ContradictionKind::Antichain {
                        narrower: first.tag_ref(),
                        explicit_broader: second.tag,
                    }));
                }
                _ => {}
            }
        }
    }

    let mut positive_closure = FixedBitSet::with_capacity(vocabulary.tags().len());
    for &literal in literals {
        if literal.polarity == Polarity::Positive {
            positive_closure.union_with(vocabulary.closure(literal.tag));
        }
    }
    for group in vocabulary.groups() {
        if let Some(conflicting) = vocabulary.exclusive_conflict(&positive_closure, group) {
            findings.push(ClauseFinding::Contradiction(
                ContradictionKind::ExclusiveGroup { group, conflicting },
            ));
        }
    }

    let negated_effective: Vec<TagId> = literals
        .iter()
        .filter(|literal| {
            literal.polarity == Polarity::Negative && literal.scope == Scope::Effective
        })
        .map(|literal| literal.tag)
        .collect();
    let clause_exhausted = exhausted_required_groups(&negated_effective, vocabulary);
    for &group in &clause_exhausted {
        findings.push(ClauseFinding::Contradiction(
            ContradictionKind::RequiredGroup { group },
        ));
    }

    let mut trivial_groups = Vec::new();
    for &literal in literals {
        if literal.polarity == Polarity::Positive && literal.scope == Scope::Effective {
            for group in exhausted_required_groups(&[literal.tag], vocabulary) {
                if !clause_exhausted.contains(&group) && !trivial_groups.contains(&group) {
                    trivial_groups.push(group);
                    findings.push(ClauseFinding::TrivialLiteralGroup(group));
                }
            }
        }
    }

    collect_redundancies(literals, vocabulary, findings);
}

/// Sealed required groups whose every member implies at least one tag in `covering`.
fn exhausted_required_groups(
    covering: &[TagId],
    vocabulary: &Vocabulary,
) -> Vec<&'static TagGroup> {
    if covering.is_empty() {
        return Vec::new();
    }
    let mut covered = FixedBitSet::with_capacity(vocabulary.tags().len());
    for &tag in covering {
        covered.insert(tag.index());
        covered.union_with(vocabulary.strict_narrower(tag));
    }
    vocabulary
        .groups()
        .filter(|group| {
            group.cardinality().is_required()
                && vocabulary.group_policy(group) == Some(GroupPolicy::Sealed)
                && vocabulary
                    .members(group)
                    .all(|member| covered.contains(member.index()))
        })
        .collect()
}

/// Emits at most one [`ClauseFinding::Redundant`] per literal position.
fn collect_redundancies(
    literals: &[Literal],
    vocabulary: &Vocabulary,
    findings: &mut Vec<ClauseFinding>,
) {
    for (position, &candidate) in literals.iter().enumerate() {
        let negated = candidate.polarity == Polarity::Negative;
        if literals[..position].contains(&candidate) {
            let tag_ref = candidate.tag_ref();
            findings.push(ClauseFinding::Redundant {
                redundant: tag_ref,
                covered_by: tag_ref,
                negated,
            });
            continue;
        }
        let subsuming = literals.iter().find_map(|&other| {
            if candidate.polarity != other.polarity || candidate == other {
                return None;
            }
            let covered = match candidate.polarity {
                Polarity::Positive => positive_implies(vocabulary, other, candidate),
                Polarity::Negative => positive_implies(vocabulary, candidate, other),
            };
            covered.then(|| other.tag_ref())
        });
        if let Some(covered_by) = subsuming {
            findings.push(ClauseFinding::Redundant {
                redundant: candidate.tag_ref(),
                covered_by,
                negated,
            });
        }
    }
}

fn positive_implies(vocabulary: &Vocabulary, premise: Literal, conclusion: Literal) -> bool {
    conclusion.scope == Scope::Effective && vocabulary.implies(premise.tag, conclusion.tag)
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;
    use crate::tag::{Cardinality, Tag};

    const AREA: TagGroup = TagGroup::new("Area", Cardinality::AtLeastOne);
    const OS: TagGroup = TagGroup::new("Operating system", Cardinality::AtMostOne);
    const SPEED: TagGroup = TagGroup::new("Speed", Cardinality::ExactlyOne);
    const UNIX: Tag = Tag::new(&OS, "unix", "Unix.");
    const LINUX: Tag = Tag::new(&OS, "linux", "Linux.").with_implies(&[UNIX]);
    const WINDOWS: Tag = Tag::new(&OS, "windows", "Windows.");
    const KERNEL: Tag = Tag::new(&AREA, "kernel", "Kernel.");
    const EBPF: Tag = Tag::new(&AREA, "ebpf", "eBPF.")
        .with_implies(&[LINUX, KERNEL])
        .with_aliases(&["bpf"]);
    const USERSPACE: Tag = Tag::new(&AREA, "userspace", "Userspace.");
    const FAST: Tag = Tag::new(&SPEED, "fast", "Fast.");
    const SLOW: Tag = Tag::new(&SPEED, "slow", "Slow.");

    fn vocabulary() -> Vocabulary {
        Vocabulary::new([EBPF, USERSPACE, WINDOWS, FAST, SLOW]).unwrap()
    }

    #[rstest]
    #[case::tag_and_not("(linux | windows) & !slow", &[EBPF, FAST], true)]
    #[case::excluded_by_not("(linux | windows) & !slow", &[EBPF, SLOW], false)]
    #[case::keyword_operators_case_insensitive("bpf AND NOT slow", &[EBPF, FAST], true)]
    #[case::double_operators_and_precedence("windows || unix && fast", &[EBPF, FAST], true)]
    #[case::and_binds_tighter_than_or("windows | unix & slow", &[EBPF, FAST], false)]
    #[case::double_negation("!!bpf & not !fast", &[EBPF, FAST], true)]
    #[case::explicit_matches_direct_tag("=unix & fast", &[UNIX, USERSPACE, FAST], true)]
    #[case::explicit_rejects_implied_only("=unix & fast", &[EBPF, FAST], false)]
    #[case::effective_and_negated_explicit("unix & !=unix", &[EBPF, FAST], true)]
    #[case::explicit_resolves_alias("=bpf", &[EBPF, FAST], true)]
    fn parsed_expressions_evaluate_precedence_and_aliases(
        #[case] query: &str,
        #[case] item_tags: &[Tag],
        #[case] expected: bool,
    ) {
        let vocab = vocabulary();
        let set = TagSet::new(&vocab, item_tags.iter().copied()).unwrap();
        let parsed = Expr::parse(&vocab, query).unwrap();
        assert_eq!(parsed.matches(&set), expected);
    }

    #[test]
    fn empty_and_constant_combinators_flatten_identities() {
        let vocab = vocabulary();
        let [unix, ebpf] = ["unix", "ebpf"].map(|label| vocab.id(label).unwrap());

        assert_eq!(Expr::all([]), Expr::All);
        assert_eq!(Expr::any([]), Expr::None);
        assert_eq!(
            (Expr::Tag(unix) | Expr::None) & (Expr::Tag(ebpf) & Expr::All),
            Expr::And(vec![Expr::Tag(unix), Expr::Tag(ebpf)])
        );
    }

    #[test]
    fn explicit_tag_and_negated_constants_evaluate_against_tag_set() {
        let vocab = vocabulary();
        let unix = vocab.id("unix").unwrap();
        let set = TagSet::new(&vocab, [EBPF, FAST]).unwrap();
        let strict_descendant = Expr::Tag(unix) & !Expr::ExplicitTag(unix);

        assert!(strict_descendant.matches(&set));
        assert!((!Expr::None).matches(&set));
        assert!(!(!Expr::All).matches(&set));
    }

    #[test]
    fn internal_equals_stays_part_of_tag_labels() {
        const STATUS_DONE: Tag = Tag::new(&AREA, "status=done", "Status done.");
        let vocab = Vocabulary::new([STATUS_DONE, FAST]).unwrap();
        let id = vocab.id("status=done").unwrap();

        assert_eq!(Expr::parse(&vocab, "status=done").unwrap(), Expr::Tag(id));
        assert_eq!(
            Expr::parse(&vocab, "=status=done").unwrap(),
            Expr::ExplicitTag(id)
        );
    }

    #[rstest]
    #[case::constant_all(|_: &Vocabulary| Expr::All, "<all>")]
    #[case::constant_none(|_: &Vocabulary| Expr::None, "<none>")]
    #[case::empty_and(|_: &Vocabulary| Expr::And(Vec::new()), "<all>")]
    #[case::empty_or(|_: &Vocabulary| Expr::Or(Vec::new()), "<none>")]
    #[case::singleton_and_preserves_parent_parens(
        |vocab: &Vocabulary| !Expr::And(vec![Expr::Or(vec![
            Expr::Tag(vocab.id("linux").unwrap()),
            Expr::Tag(vocab.id("windows").unwrap()),
        ])]),
        "!(linux | windows)"
    )]
    #[case::singleton_or_preserves_parent_parens(
        |vocab: &Vocabulary| !Expr::Or(vec![Expr::And(vec![
            Expr::Tag(vocab.id("linux").unwrap()),
            Expr::Tag(vocab.id("windows").unwrap()),
        ])]),
        "!(linux & windows)"
    )]
    #[case::explicit_and_negated_explicit(
        |vocab: &Vocabulary| Expr::parse(vocab, "unix & !=unix").unwrap(),
        "unix & !=unix"
    )]
    #[case::double_negation(
        |vocab: &Vocabulary| Expr::parse(vocab, "!!linux").unwrap(),
        "!!linux"
    )]
    #[case::or_inside_and_is_parenthesized(
        |vocab: &Vocabulary| Expr::parse(vocab, "(linux | windows) & !slow").unwrap(),
        "(linux | windows) & !slow"
    )]
    #[case::and_inside_or_omits_redundant_parens(
        |vocab: &Vocabulary| Expr::parse(vocab, "windows | unix & fast").unwrap(),
        "windows | unix & fast"
    )]
    #[case::negated_and_is_parenthesized(
        |vocab: &Vocabulary| Expr::parse(vocab, "!(fast & slow)").unwrap(),
        "!(fast & slow)"
    )]
    #[case::nested_and_omits_redundant_parens(
        |vocab: &Vocabulary| Expr::And(vec![
            Expr::Tag(vocab.id("unix").unwrap()),
            Expr::And(vec![
                Expr::Tag(vocab.id("linux").unwrap()),
                Expr::Tag(vocab.id("fast").unwrap()),
            ]),
        ]),
        "unix & linux & fast"
    )]
    #[case::aliases_display_as_canonical_labels(
        |vocab: &Vocabulary| Expr::parse(vocab, "bpf & =bpf").unwrap(),
        "ebpf & =ebpf"
    )]
    fn display_formats_minimal_parens_and_canonical_labels(
        #[case] build: fn(&Vocabulary) -> Expr,
        #[case] expected: &str,
    ) {
        let vocab = vocabulary();
        let expression = build(&vocab);
        assert_eq!(expression.display(&vocab).to_string(), expected);
    }

    #[rstest]
    #[case::explicit_and_negated("unix & !=unix")]
    #[case::mixed_precedence("(linux | windows) & !slow")]
    #[case::and_in_or("windows | unix & fast")]
    #[case::negated_conjunction("!(fast & slow)")]
    #[case::negated_disjunction("!(linux | windows)")]
    #[case::double_negation("!!linux")]
    fn display_round_trips_through_parse_for_non_constant_queries(#[case] input: &str) {
        let vocab = vocabulary();
        let parsed = Expr::parse(&vocab, input).unwrap();
        let rendered = parsed.display(&vocab).to_string();
        assert_eq!(Expr::parse(&vocab, &rendered).unwrap(), parsed);
    }

    #[rstest]
    #[case::empty("   ", 0..3, "expression is empty")]
    #[case::trailing_and("linux &", 7..7, "unexpected end of expression")]
    #[case::dangling_not("!", 1..1, "unexpected end of expression")]
    #[case::open_paren_at_end("(", 1..1, "unexpected end of expression")]
    #[case::unclosed_paren("(linux & fast", 0..1, "unclosed `(`")]
    #[case::empty_parens("()", 1..2, "unexpected token `)`")]
    #[case::missing_operator_inside_parens("(linux fast)", 7..11, "unexpected token `fast`")]
    #[case::trailing_token("linux fast", 6..10, "unexpected token `fast`")]
    #[case::trailing_bang("linux !", 6..7, "unexpected token `!`")]
    #[case::leading_and("& linux", 0..1, "unexpected token `&`")]
    #[case::triple_amp("linux &&& fast", 8..9, "unexpected token `&`")]
    #[case::double_and_error("linux && &&", 9..11, "unexpected token `&&`")]
    #[case::double_or_error("linux || ||", 9..11, "unexpected token `||`")]
    #[case::single_or_error("linux | |", 8..9, "unexpected token `|`")]
    #[case::group_label("speed & linux", 0..5, "`speed` names group `Speed`, not a tag")]
    #[case::unknown_tag("linxu", 0..5, "unknown tag `linxu`")]
    #[case::single_char_unknown("  x", 2..3, "unknown tag `x`")]
    #[case::multibyte_utf8_unknown("  éß", 2..6, "unknown tag `éß`")]
    #[case::bare_equals("=", 1..1, "unexpected end of expression")]
    #[case::bare_equals_trailing_space("= ", 2..2, "unexpected end of expression")]
    #[case::trailing_equals("linux & =", 9..9, "unexpected end of expression")]
    #[case::space_after_equals("= linux", 0..1, "unexpected token `=`")]
    #[case::equals_before_paren("=(linux)", 1..2, "unexpected token `(`")]
    #[case::equals_before_bang("=!linux", 1..2, "unexpected token `!`")]
    #[case::double_equals("==linux", 1..2, "unexpected token `=`")]
    #[case::equals_before_keyword("=not", 1..4, "unexpected token `not`")]
    #[case::equals_group("=speed", 1..6, "`speed` names group `Speed`, not a tag")]
    #[case::equals_unknown("=linxu", 1..6, "unknown tag `linxu`")]
    #[case::missing_operator_before_equals("linux =fast", 6..7, "unexpected token `=`")]
    fn parse_reports_exact_spans_and_reasons(
        #[case] input: &str,
        #[case] expected_span: Range<usize>,
        #[case] expected_message: &str,
    ) {
        let vocab = vocabulary();
        let error = Expr::parse(&vocab, input).unwrap_err();
        assert_eq!(error.span, expected_span);
        assert_eq!(error.to_string(), expected_message);
    }

    #[rstest]
    #[case::positive_and_negated_unrelated("linux & !slow")]
    #[case::broader_and_negated_narrower("unix & !linux")]
    #[case::disjoint_optional_group("linux | windows")]
    #[case::mixed_boolean_tree("(linux | windows) & !slow")]
    fn lint_accepts_satisfiable_irredundant_queries(#[case] query: &str) {
        let vocab = vocabulary();
        let warnings = Expr::parse(&vocab, query).unwrap().lint(&vocab);
        assert_eq!(warnings, []);
    }

    #[test]
    fn lint_detects_conjunction_contradictions_with_exact_kinds() {
        let vocab = vocabulary();
        let [unix, linux, windows, ebpf, fast, slow] =
            ["unix", "linux", "windows", "ebpf", "fast", "slow"]
                .map(|label| vocab.id(label).unwrap());

        assert_eq!(
            Expr::parse(&vocab, "ebpf & !unix").unwrap().lint(&vocab),
            [ExprWarning::Contradiction(
                ContradictionKind::ImpliesNegated {
                    positive: TagRef::effective(ebpf),
                    negated: TagRef::effective(unix),
                }
            )]
        );
        assert_eq!(
            Expr::parse(&vocab, "!!linux & !linux")
                .unwrap()
                .lint(&vocab),
            [ExprWarning::Contradiction(
                ContradictionKind::ImpliesNegated {
                    positive: TagRef::effective(linux),
                    negated: TagRef::effective(linux),
                }
            )]
        );
        assert_eq!(
            Expr::parse(&vocab, "fast & slow").unwrap().lint(&vocab),
            [ExprWarning::Contradiction(
                ContradictionKind::ExclusiveGroup {
                    group: &SPEED,
                    conflicting: [fast, slow],
                }
            )]
        );
        assert_eq!(
            Expr::parse(&vocab, "ebpf & windows").unwrap().lint(&vocab),
            [ExprWarning::Contradiction(
                ContradictionKind::ExclusiveGroup {
                    group: &OS,
                    conflicting: [windows, linux],
                }
            )]
        );
    }

    #[test]
    fn lint_detects_disjunction_tautologies_and_de_morgan_duals() {
        let vocab = vocabulary();
        let [unix, linux, ebpf, fast, slow] =
            ["unix", "linux", "ebpf", "fast", "slow"].map(|label| vocab.id(label).unwrap());

        assert_eq!(
            Expr::parse(&vocab, "!(unix | !ebpf)").unwrap().lint(&vocab),
            [ExprWarning::Contradiction(
                ContradictionKind::ImpliesNegated {
                    positive: TagRef::effective(ebpf),
                    negated: TagRef::effective(unix),
                }
            )]
        );
        assert_eq!(
            Expr::parse(&vocab, "unix | !ebpf").unwrap().lint(&vocab),
            [ExprWarning::Tautology(TautologyKind::ImpliesNegated {
                positive: TagRef::effective(unix),
                negated: TagRef::effective(ebpf),
            })]
        );
        assert_eq!(
            Expr::parse(&vocab, "linux | !linux").unwrap().lint(&vocab),
            [ExprWarning::Tautology(TautologyKind::ImpliesNegated {
                positive: TagRef::effective(linux),
                negated: TagRef::effective(linux),
            })]
        );
        assert_eq!(
            Expr::parse(&vocab, "!(fast & slow)").unwrap().lint(&vocab),
            [ExprWarning::Tautology(TautologyKind::ExclusiveGroup {
                group: &SPEED,
                conflicting: [fast, slow],
            })]
        );
    }

    #[test]
    fn lint_flags_root_constant_all_and_none() {
        let vocab = vocabulary();

        assert_eq!(
            Expr::All.lint(&vocab),
            [ExprWarning::Tautology(TautologyKind::ConstantAll)]
        );
        assert_eq!(
            Expr::None.lint(&vocab),
            [ExprWarning::Contradiction(ContradictionKind::ConstantNone)]
        );
        assert_eq!(
            (Expr::All & Expr::None).lint(&vocab),
            [ExprWarning::Contradiction(ContradictionKind::ConstantNone)]
        );
        assert_eq!(
            (Expr::None | Expr::All).lint(&vocab),
            [ExprWarning::Tautology(TautologyKind::ConstantAll)]
        );
    }

    #[test]
    fn lint_accepts_satisfiable_explicit_tag_combinations() {
        let vocab = vocabulary();
        let [unix, linux, ebpf, userspace] =
            ["unix", "linux", "ebpf", "userspace"].map(|label| vocab.id(label).unwrap());

        assert_eq!(
            (Expr::Tag(unix) & !Expr::ExplicitTag(unix)).lint(&vocab),
            []
        );
        assert_eq!(
            (Expr::Tag(userspace) & Expr::ExplicitTag(unix)).lint(&vocab),
            []
        );
        assert_eq!(
            (Expr::ExplicitTag(unix) | Expr::ExplicitTag(linux)).lint(&vocab),
            []
        );
        assert_eq!(
            (Expr::ExplicitTag(unix) | !Expr::ExplicitTag(ebpf)).lint(&vocab),
            []
        );
    }

    #[test]
    fn lint_handles_antichain_and_constant_branches() {
        let vocab = vocabulary();
        let [unix, linux, ebpf] = ["unix", "linux", "ebpf"].map(|label| vocab.id(label).unwrap());

        assert_eq!(
            (Expr::ExplicitTag(unix) | !Expr::Tag(unix)).lint(&vocab),
            []
        );
        assert_eq!(
            (Expr::Tag(ebpf) & Expr::ExplicitTag(unix)).lint(&vocab),
            [ExprWarning::Contradiction(ContradictionKind::Antichain {
                narrower: TagRef::effective(ebpf),
                explicit_broader: unix,
            })]
        );
        assert_eq!(
            (!Expr::Tag(ebpf) | !Expr::ExplicitTag(unix)).lint(&vocab),
            [ExprWarning::Tautology(TautologyKind::Antichain {
                narrower: TagRef::effective(ebpf),
                explicit_broader: unix,
            })]
        );
        assert_eq!(
            Expr::And(vec![Expr::Tag(linux), Expr::None]).lint(&vocab),
            [ExprWarning::Contradiction(ContradictionKind::ConstantNone)]
        );
    }

    #[test]
    fn lint_handles_explicit_negation_tautology_and_constant_all() {
        let vocab = vocabulary();
        let [unix, ebpf] = ["unix", "ebpf"].map(|label| vocab.id(label).unwrap());

        assert_eq!(
            (Expr::Tag(unix) | !Expr::ExplicitTag(ebpf)).lint(&vocab),
            [ExprWarning::Tautology(TautologyKind::ImpliesNegated {
                positive: TagRef::effective(unix),
                negated: TagRef::explicit(ebpf),
            })]
        );
        assert_eq!(
            (Expr::ExplicitTag(unix) & !Expr::ExplicitTag(unix)).lint(&vocab),
            [ExprWarning::Contradiction(
                ContradictionKind::ImpliesNegated {
                    positive: TagRef::explicit(unix),
                    negated: TagRef::explicit(unix),
                }
            )]
        );
        assert_eq!(
            (Expr::ExplicitTag(unix) | !Expr::ExplicitTag(unix)).lint(&vocab),
            [ExprWarning::Tautology(TautologyKind::ImpliesNegated {
                positive: TagRef::explicit(unix),
                negated: TagRef::explicit(unix),
            })]
        );
        assert_eq!(
            Expr::Or(vec![Expr::Tag(unix), Expr::All]).lint(&vocab),
            [ExprWarning::Tautology(TautologyKind::ConstantAll)]
        );
    }

    #[rstest]
    #[case::and_ancestor_subsumed(
        "unix & linux & ebpf",
        &[
            "`unix` is redundant because `linux` already covers it",
            "`linux` is redundant because `ebpf` already covers it",
        ]
    )]
    #[case::and_negated_child_subsumed(
        "!unix & !linux",
        &["`!linux` is redundant because `!unix` already covers it"]
    )]
    #[case::and_explicit_covers_effective(
        "=unix & unix",
        &["`unix` is redundant because `=unix` already covers it"]
    )]
    #[case::and_negated_effective_covers_negated_explicit(
        "!unix & !=unix",
        &["`!=unix` is redundant because `!unix` already covers it"]
    )]
    #[case::or_child_subsumed(
        "unix | linux",
        &["`linux` is redundant because `unix` already covers it"]
    )]
    #[case::or_explicit_covered_by_effective(
        "unix | =unix",
        &["`=unix` is redundant because `unix` already covers it"]
    )]
    #[case::or_negated_ancestor_subsumed(
        "!unix | !linux",
        &["`!unix` is redundant because `!linux` already covers it"]
    )]
    #[case::or_negated_effective_covered_by_negated_explicit(
        "!unix | !=unix",
        &["`!unix` is redundant because `!=unix` already covers it"]
    )]
    #[case::triple_duplicate_emits_once_per_extra(
        "linux & linux & linux",
        &["`linux` is repeated", "`linux` is repeated"]
    )]
    #[case::disjunction_negated_explicit_duplicate(
        "!=unix | !=unix",
        &["`!=unix` is repeated"]
    )]
    fn lint_redundancy_reports_exact_polarity_explicitness_and_display(
        #[case] query: &str,
        #[case] expected: &[&str],
    ) {
        let vocab = vocabulary();
        let messages: Vec<String> = Expr::parse(&vocab, query)
            .unwrap()
            .lint(&vocab)
            .into_iter()
            .map(|warning| warning.display(&vocab).to_string())
            .collect();
        assert_eq!(messages, expected);
    }

    #[rstest]
    #[case::constant_none(
        |_: &Vocabulary| Expr::None,
        &["expression never matches (<none>)"]
    )]
    #[case::constant_all(
        |_: &Vocabulary| Expr::All,
        &["expression always matches (<all>)"]
    )]
    #[case::contradiction_same_explicit(
        |vocab: &Vocabulary| Expr::parse(vocab, "=unix & !=unix").unwrap(),
        &["`=unix` and `!=unix` cannot both hold"]
    )]
    #[case::contradiction_explicit_implies_negated(
        |vocab: &Vocabulary| Expr::parse(vocab, "=ebpf & !unix").unwrap(),
        &["`=ebpf` implies `unix`, so `=ebpf` and `!unix` cannot both hold"]
    )]
    #[case::contradiction_antichain_explicit_narrower(
        |vocab: &Vocabulary| Expr::parse(vocab, "=ebpf & =unix").unwrap(),
        &["`=ebpf` implies `unix`, so `=ebpf` and `=unix` cannot both hold"]
    )]
    #[case::contradiction_exclusive_group(
        |vocab: &Vocabulary| Expr::parse(vocab, "fast & slow").unwrap(),
        &["`fast` and `slow` cannot both hold in exclusive group `Speed`"]
    )]
    #[case::contradiction_required_group(
        |vocab: &Vocabulary| Expr::parse(vocab, "!fast & !slow").unwrap(),
        &["every tag in required group `Speed` is excluded"]
    )]
    #[case::tautology_same_explicit(
        |vocab: &Vocabulary| Expr::parse(vocab, "=unix | !=unix").unwrap(),
        &["`=unix` or `!=unix` always holds"]
    )]
    #[case::tautology_explicit_implies_positive(
        |vocab: &Vocabulary| Expr::parse(vocab, "unix | !=ebpf").unwrap(),
        &["`=ebpf` implies `unix`, so `unix` or `!=ebpf` always holds"]
    )]
    #[case::tautology_antichain(
        |vocab: &Vocabulary| Expr::parse(vocab, "!=ebpf | !=unix").unwrap(),
        &["`=ebpf` implies `unix`, so `!=ebpf` or `!=unix` always holds"]
    )]
    #[case::tautology_exclusive_group(
        |vocab: &Vocabulary| Expr::parse(vocab, "!(fast & slow)").unwrap(),
        &["`!fast` or `!slow` always holds because exclusive group `Speed` forbids both"]
    )]
    #[case::tautology_required_group(
        |vocab: &Vocabulary| Expr::parse(vocab, "fast | slow").unwrap(),
        &["every tag in required group `Speed` is covered"]
    )]
    fn warning_display_formats_every_contradiction_and_tautology_kind(
        #[case] build: fn(&Vocabulary) -> Expr,
        #[case] expected: &[&str],
    ) {
        let vocab = vocabulary();
        let messages: Vec<String> = build(&vocab)
            .lint(&vocab)
            .into_iter()
            .map(|warning| warning.display(&vocab).to_string())
            .collect();
        assert_eq!(messages, expected);
    }

    #[test]
    fn warning_display_borrows_only_vocabulary_not_the_warning_value() {
        let vocab = vocabulary();
        let display = Expr::parse(&vocab, "fast & slow")
            .unwrap()
            .lint(&vocab)
            .into_iter()
            .next()
            .map(|warning| warning.display(&vocab))
            .unwrap();
        assert_eq!(
            display.to_string(),
            "`fast` and `slow` cannot both hold in exclusive group `Speed`"
        );
    }

    #[rstest]
    #[case::flat_required_contradiction("!fast & !slow", &[ExprWarning::Contradiction(ContradictionKind::RequiredGroup { group: &SPEED })])]
    #[case::flat_required_de_morgan_contradiction("!(fast | slow)", &[ExprWarning::Contradiction(ContradictionKind::RequiredGroup { group: &SPEED })])]
    #[case::hierarchical_required_contradiction("!kernel & !userspace", &[ExprWarning::Contradiction(ContradictionKind::RequiredGroup { group: &AREA })])]
    #[case::flat_required_tautology("fast | slow", &[ExprWarning::Tautology(TautologyKind::RequiredGroup { group: &SPEED })])]
    #[case::flat_required_de_morgan_tautology("!(!fast & !slow)", &[ExprWarning::Tautology(TautologyKind::RequiredGroup { group: &SPEED })])]
    #[case::hierarchical_required_tautology("kernel | userspace", &[ExprWarning::Tautology(TautologyKind::RequiredGroup { group: &AREA })])]
    #[case::child_does_not_cover_uncovered_parent_contradiction("!ebpf & !userspace", &[])]
    #[case::child_does_not_cover_uncovered_parent_tautology("ebpf | userspace", &[])]
    #[case::nested_contradiction_in_disjunction("(!fast & !slow) | linux", &[ExprWarning::Contradiction(ContradictionKind::RequiredGroup { group: &SPEED })])]
    #[case::nested_tautology_in_conjunction("(fast | slow) & linux", &[ExprWarning::Tautology(TautologyKind::RequiredGroup { group: &SPEED })])]
    #[case::explicit_negations_do_not_exhaust_required_group("!=fast & !=slow", &[])]
    #[case::explicit_positives_do_not_cover_required_group("=fast | =slow", &[])]
    #[case::mixed_explicit_and_effective_do_not_cover_required_group("=fast | slow", &[])]
    #[case::optional_group_is_never_exhausted("!unix & !windows", &[])]
    #[case::optional_group_disjunction_is_not_tautology("unix | windows", &[])]
    fn lint_detects_sealed_required_group_exhaustion_and_preserves_explicit_soundness(
        #[case] query: &str,
        #[case] expected: &[ExprWarning],
    ) {
        let vocab = vocabulary();
        let warnings = Expr::parse(&vocab, query).unwrap().lint(&vocab);
        assert_eq!(warnings, expected);
    }

    #[rstest]
    #[case::top_level_positive("kernel", &[ExprWarning::Tautology(TautologyKind::RequiredGroup { group: &AREA })])]
    #[case::top_level_negative("!kernel", &[ExprWarning::Contradiction(ContradictionKind::RequiredGroup { group: &AREA })])]
    #[case::top_level_explicit_positive("=kernel", &[])]
    #[case::top_level_explicit_negative("!=kernel", &[])]
    #[case::nested_positive_in_conjunction("kernel & fast", &[ExprWarning::Tautology(TautologyKind::RequiredGroup { group: &AREA })])]
    #[case::nested_negative_in_disjunction("!kernel | !fast", &[ExprWarning::Contradiction(ContradictionKind::RequiredGroup { group: &AREA })])]
    #[case::de_morgan_negated_conjunction("!(kernel & fast)", &[ExprWarning::Contradiction(ContradictionKind::RequiredGroup { group: &AREA })])]
    #[case::de_morgan_negated_disjunction("!(!kernel | !fast)", &[ExprWarning::Tautology(TautologyKind::RequiredGroup { group: &AREA })])]
    #[case::strictly_narrower_child_does_not_cover_parent("ebpf", &[])]
    #[case::strictly_narrower_child_negation_leaves_parent("!ebpf", &[])]
    #[case::nested_explicit_in_conjunction("=kernel & fast", &[])]
    #[case::nested_explicit_in_disjunction("!=kernel | !fast", &[])]
    fn lint_handles_single_root_required_groups_compositionally(
        #[case] query: &str,
        #[case] expected: &[ExprWarning],
    ) {
        let vocab = Vocabulary::new([EBPF, FAST, SLOW]).unwrap();
        let warnings = Expr::parse(&vocab, query).unwrap().lint(&vocab);
        assert_eq!(warnings, expected);
    }

    #[rstest]
    #[case::cross_group_parent_covers_required_group("unix", &[ExprWarning::Tautology(TautologyKind::RequiredGroup { group: &AREA })])]
    #[case::cross_group_parent_negated_excludes_required_group("!unix", &[ExprWarning::Contradiction(ContradictionKind::RequiredGroup { group: &AREA })])]
    fn lint_detects_required_group_exhaustion_through_cross_group_parent(
        #[case] query: &str,
        #[case] expected: &[ExprWarning],
    ) {
        const UNIX_KERNEL: Tag =
            Tag::new(&AREA, "unix-kernel", "Unix kernel.").with_implies(&[LINUX]);
        const UNIX_DRIVER: Tag =
            Tag::new(&AREA, "unix-driver", "Unix driver.").with_implies(&[UNIX]);
        let vocab = Vocabulary::new([UNIX_KERNEL, UNIX_DRIVER, WINDOWS, FAST, SLOW]).unwrap();
        let warnings = Expr::parse(&vocab, query).unwrap().lint(&vocab);
        assert_eq!(warnings, expected);
    }

    #[test]
    fn lint_detects_required_group_exhaustion_across_multiple_cross_group_parents() {
        const LINUX_MOD: Tag = Tag::new(&AREA, "linux-mod", "Linux module.").with_implies(&[LINUX]);
        const WIN_MOD: Tag = Tag::new(&AREA, "win-mod", "Windows module.").with_implies(&[WINDOWS]);
        let vocab = Vocabulary::new([LINUX_MOD, WIN_MOD, FAST, SLOW]).unwrap();

        assert_eq!(
            Expr::parse(&vocab, "!linux & !windows")
                .unwrap()
                .lint(&vocab),
            [ExprWarning::Contradiction(
                ContradictionKind::RequiredGroup { group: &AREA }
            )]
        );
        assert_eq!(Expr::parse(&vocab, "!linux").unwrap().lint(&vocab), []);
    }

    #[test]
    fn lint_deduplicates_single_root_required_group_warnings_in_clauses() {
        let vocab = Vocabulary::new([EBPF, FAST, SLOW]).unwrap();
        let kernel = vocab.id("kernel").unwrap();

        assert_eq!(
            Expr::parse(&vocab, "kernel & kernel").unwrap().lint(&vocab),
            [
                ExprWarning::Tautology(TautologyKind::RequiredGroup { group: &AREA }),
                ExprWarning::Redundant {
                    redundant: TagRef::effective(kernel),
                    covered_by: TagRef::effective(kernel),
                    negated: false,
                },
            ]
        );
        assert_eq!(
            Expr::parse(&vocab, "kernel & !kernel")
                .unwrap()
                .lint(&vocab),
            [
                ExprWarning::Contradiction(ContradictionKind::ImpliesNegated {
                    positive: TagRef::effective(kernel),
                    negated: TagRef::effective(kernel),
                }),
                ExprWarning::Contradiction(ContradictionKind::RequiredGroup { group: &AREA }),
            ]
        );
        assert_eq!(
            Expr::parse(&vocab, "kernel | !kernel")
                .unwrap()
                .lint(&vocab),
            [
                ExprWarning::Tautology(TautologyKind::ImpliesNegated {
                    positive: TagRef::effective(kernel),
                    negated: TagRef::effective(kernel),
                }),
                ExprWarning::Tautology(TautologyKind::RequiredGroup { group: &AREA }),
            ]
        );
    }

    #[rstest]
    #[case::empty_open_required_group_single_negation("!fast")]
    #[case::single_open_tag_positive("proj-a")]
    #[case::single_open_tag_negative("!proj-a")]
    #[case::single_open_tag_in_conjunction("proj-a & fast")]
    #[case::all_open_tags_excluded("!proj-b & !proj-c")]
    #[case::all_open_tags_covered("proj-b | proj-c")]
    #[case::sealed_tags_in_opened_required_group_excluded("!fast & !slow")]
    #[case::sealed_tags_in_opened_required_group_covered("fast | slow")]
    fn lint_skips_required_group_checks_on_open_groups_for_extend_monotonicity(
        #[case] query: &str,
    ) {
        use crate::vocabulary::{OpenTagSpec, VocabularyBuilder};

        const EMPTY_OPEN_REQ: TagGroup = TagGroup::new("EmptyProject", Cardinality::AtLeastOne);
        const ONE_OPEN_REQ: TagGroup = TagGroup::new("SingleProject", Cardinality::ExactlyOne);
        const TWO_OPEN_REQ: TagGroup = TagGroup::new("MultiProject", Cardinality::AtLeastOne);

        let vocab = VocabularyBuilder::from_sealed([EBPF, USERSPACE, FAST, SLOW])
            .open_group(&SPEED)
            .open_group(&EMPTY_OPEN_REQ)
            .open_group(&ONE_OPEN_REQ)
            .open_group(&TWO_OPEN_REQ)
            .add_tags([
                OpenTagSpec::new(&ONE_OPEN_REQ, "proj-a", "Project A."),
                OpenTagSpec::new(&TWO_OPEN_REQ, "proj-b", "Project B."),
                OpenTagSpec::new(&TWO_OPEN_REQ, "proj-c", "Project C."),
            ])
            .build()
            .unwrap();

        assert_eq!(Expr::parse(&vocab, query).unwrap().lint(&vocab), []);
    }

    #[rstest]
    #[case::contradiction("!fast & !slow", &[ExprWarning::Contradiction(ContradictionKind::RequiredGroup { group: &SPEED })])]
    #[case::tautology("fast | slow", &[ExprWarning::Tautology(TautologyKind::RequiredGroup { group: &SPEED })])]
    fn lint_sealed_required_group_warnings_are_invariant_under_extend(
        #[case] query: &str,
        #[case] expected: &[ExprWarning],
    ) {
        use crate::vocabulary::{OpenTagSpec, VocabularyBuilder};

        const OPEN_TOPIC: TagGroup = TagGroup::new("OpenTopic", Cardinality::Any);
        let base = VocabularyBuilder::from_sealed([EBPF, USERSPACE, FAST, SLOW])
            .open_group(&OPEN_TOPIC)
            .build()
            .unwrap();
        let extended = base
            .extend([
                OpenTagSpec::new(&OPEN_TOPIC, "custom-fast", "Custom fast.").with_implies(["fast"])
            ])
            .unwrap();

        assert_eq!(Expr::parse(&base, query).unwrap().lint(&base), expected);
        assert_eq!(
            Expr::parse(&extended, query).unwrap().lint(&extended),
            expected
        );
    }

    #[rstest]
    #[case::single_tag(|id| Expr::Tag(id))]
    #[case::negated_explicit(|id| !Expr::ExplicitTag(id))]
    #[case::under_absorbing_none(|id| Expr::And(vec![Expr::None, Expr::Tag(id)]))]
    #[should_panic(expected = "TagId belongs to a different Vocabulary")]
    fn lint_panics_on_foreign_tag_id(#[case] build: fn(TagId) -> Expr) {
        let first = vocabulary();
        let second = vocabulary();
        let foreign = second.id("linux").unwrap();
        let _ = build(foreign).lint(&first);
    }

    #[rstest]
    #[case::slug("ebpf", true)]
    #[case::path("arts/anime", true)]
    #[case::internal_equals("status=done", true)]
    #[case::unicode("日本語", true)]
    #[case::apostrophe("o'reilly", true)]
    #[case::angle_placeholder("<all>", true)]
    #[case::empty("", false)]
    #[case::space_only(" ", false)]
    #[case::internal_space("foo bar", false)]
    #[case::tab("a\tb", false)]
    #[case::leading_equals("=lead", false)]
    #[case::open_paren("a(b", false)]
    #[case::close_paren("a)b", false)]
    #[case::bang("K-ON!", false)]
    #[case::ampersand("R&B", false)]
    #[case::pipe("a|b", false)]
    #[case::double_quote("a\"b", false)]
    #[case::nul_control("a\0b", false)]
    #[case::c1_control("a\u{0080}b", false)]
    #[case::keyword_not("not", false)]
    #[case::keyword_and_upper("AND", false)]
    #[case::keyword_or_mixed("Or", false)]
    fn is_bare_label_matches_single_unquoted_ident_bijection(
        #[case] label: &str,
        #[case] expected: bool,
    ) {
        let is_bare = Expr::is_bare_label(label);
        let single_unquoted_ident = matches!(
            tokenize(label).as_deref(),
            Ok([Token {
                kind: TokenKind::Ident(parsed),
                text,
                ..
            }]) if parsed.as_ref() == label && *text == label
        );

        assert_eq!(is_bare, expected);
        assert_eq!(single_unquoted_ident, expected);
    }

    fn non_bare_vocabulary() -> Vocabulary {
        use crate::vocabulary::{OpenTagSpec, VocabularyBuilder};

        const OPEN: TagGroup = TagGroup::new("Build mode", Cardinality::AtMostOne);
        const SPACE_TAG: Tag = Tag::new(&AREA, "foo bar", "Has space.");
        const LEAD_EQ: Tag = Tag::new(&AREA, "=lead", "Leading equals.");

        VocabularyBuilder::from_sealed([SPACE_TAG, LEAD_EQ, FAST, SLOW])
            .open_group(&OPEN)
            .add_tags([
                OpenTagSpec::new(&OPEN, "R&B", "Ampersand."),
                OpenTagSpec::new(&OPEN, "K-ON!", "Bang."),
                OpenTagSpec::new(&OPEN, "a(b)", "Parens."),
                OpenTagSpec::new(&OPEN, "say \"hi\" \\ bye", "Quotes and slash."),
                OpenTagSpec::new(&OPEN, "a\nb\rc\td", "Line and tab escapes."),
                OpenTagSpec::new(&OPEN, "a\0b", "NUL control."),
                OpenTagSpec::new(&OPEN, "a\u{2028}b", "Line separator."),
                OpenTagSpec::new(&OPEN, "", "Empty label."),
                OpenTagSpec::new(&OPEN, "and", "Keyword and."),
                OpenTagSpec::new(&OPEN, "OR", "Keyword or."),
                OpenTagSpec::new(&OPEN, "not", "Keyword not."),
            ])
            .build()
            .unwrap()
    }

    #[rstest]
    #[case::spaces("foo bar", "\"foo bar\"")]
    #[case::leading_equals("=lead", "\"=lead\"")]
    #[case::ampersand("R&B", "\"R&B\"")]
    #[case::bang("K-ON!", "\"K-ON!\"")]
    #[case::parens("a(b)", "\"a(b)\"")]
    #[case::quotes_and_backslash("say \"hi\" \\ bye", "\"say \\\"hi\\\" \\\\ bye\"")]
    #[case::line_and_tab_escapes("a\nb\rc\td", "\"a\\nb\\rc\\td\"")]
    #[case::nul_control("a\0b", "\"a\0b\"")]
    #[case::unicode_line_separator("a\u{2028}b", "\"a\u{2028}b\"")]
    #[case::empty_label("", "\"\"")]
    #[case::keyword_and("and", "\"and\"")]
    #[case::keyword_or("OR", "\"OR\"")]
    #[case::keyword_not("not", "\"not\"")]
    fn quoted_labels_format_and_round_trip_in_effective_explicit_and_negated_forms(
        #[case] label: &str,
        #[case] formatted: &str,
    ) {
        let vocab = non_bare_vocabulary();
        let id = vocab.id(label).unwrap();
        let tag_expr = Expr::Tag(id);
        let negated_explicit = !Expr::ExplicitTag(id);

        assert_eq!(tag_expr.display(&vocab).to_string(), formatted);
        assert_eq!(Expr::parse(&vocab, formatted), Ok(tag_expr));
        assert_eq!(
            negated_explicit.display(&vocab).to_string(),
            format!("!={formatted}")
        );
        assert_eq!(
            Expr::parse(&vocab, &format!("!={formatted}")),
            Ok(negated_explicit)
        );
    }

    #[rstest]
    #[case::unclosed_at_start("\"foo", 0..1, ExprParseErrorKind::UnclosedString)]
    #[case::unclosed_at_offset("linux & \"foo", 8..9, ExprParseErrorKind::UnclosedString)]
    #[case::trailing_backslash("\"foo\\", 0..1, ExprParseErrorKind::UnclosedString)]
    #[case::escaped_quote_eof("\"foo\\\"", 0..1, ExprParseErrorKind::UnclosedString)]
    #[case::invalid_escape_ascii("\"\\q\"", 1..3, ExprParseErrorKind::InvalidEscape { escape: "\\q".to_owned() })]
    #[case::invalid_escape_multibyte("\"a\\é\"", 2..5, ExprParseErrorKind::InvalidEscape { escape: "\\é".to_owned() })]
    #[case::invalid_escape_reserved_u("\"\\u\"", 1..3, ExprParseErrorKind::InvalidEscape { escape: "\\u".to_owned() })]
    #[case::spaced_explicit_quote("= \"linux\"", 0..1, ExprParseErrorKind::UnexpectedToken { token: "=".to_owned() })]
    #[case::adjacent_bare_then_quoted("linux\"fast\"", 5..11, ExprParseErrorKind::UnexpectedToken { token: "\"fast\"".to_owned() })]
    #[case::adjacent_quoted_then_quoted("\"linux\"\"fast\"", 7..13, ExprParseErrorKind::UnexpectedToken { token: "\"fast\"".to_owned() })]
    #[case::unquoted_nul("\0", 0..1, ExprParseErrorKind::UnexpectedToken { token: "\0".to_owned() })]
    #[case::unquoted_c1_control_at_offset(" \u{0080}", 1..3, ExprParseErrorKind::UnexpectedToken { token: "\u{0080}".to_owned() })]
    #[case::whitespace_control_nel_is_empty("\u{0085}", 0..2, ExprParseErrorKind::Empty)]
    #[case::left_to_right_error_before_control("linux & & \0", 8..9, ExprParseErrorKind::UnexpectedToken { token: "&".to_owned() })]
    #[case::quoted_group_name("\"Operating system\"", 0..18, ExprParseErrorKind::Group { label: "Operating system".to_owned(), group: &OS })]
    #[case::explicit_quoted_group_name("=\"Operating system\"", 1..19, ExprParseErrorKind::Group { label: "Operating system".to_owned(), group: &OS })]
    #[case::quoted_unknown_tag("\"missing tag\"", 0..13, ExprParseErrorKind::UnknownTag { label: "missing tag".to_owned() })]
    #[case::empty_quoted_unknown("\"\"", 0..2, ExprParseErrorKind::UnknownTag { label: String::new() })]
    fn parse_reports_exact_spans_for_quoted_errors_and_control_characters(
        #[case] input: &str,
        #[case] expected_span: Range<usize>,
        #[case] expected_kind: ExprParseErrorKind,
    ) {
        let vocab = vocabulary();
        assert_eq!(
            Expr::parse(&vocab, input),
            Err(ExprParseError {
                span: expected_span,
                kind: expected_kind,
            })
        );
    }

    #[test]
    fn new_parse_error_kinds_format_clear_messages() {
        assert_eq!(
            ExprParseErrorKind::UnclosedString.to_string(),
            "unclosed `\"`"
        );
        assert_eq!(
            ExprParseErrorKind::InvalidEscape {
                escape: "\\q".to_owned()
            }
            .to_string(),
            "invalid escape `\\q`"
        );
    }

    #[rstest]
    #[case::antichain_contradiction(
        "\"foo bar\" & =\"=lead\"",
        "`\"foo bar\"` implies `\"=lead\"`, so `\"foo bar\"` and `=\"=lead\"` cannot both hold"
    )]
    #[case::antichain_tautology(
        "!\"foo bar\" | !=\"=lead\"",
        "`\"foo bar\"` implies `\"=lead\"`, so `!\"foo bar\"` or `!=\"=lead\"` always holds"
    )]
    #[case::exclusive_group_contradiction(
        "\"R&B\" & \"not\"",
        "`\"R&B\"` and `\"not\"` cannot both hold in exclusive group `Build mode`"
    )]
    #[case::exclusive_group_tautology(
        "!\"R&B\" | !\"not\"",
        "`!\"R&B\"` or `!\"not\"` always holds because exclusive group `Build mode` forbids both"
    )]
    fn warning_display_auto_quotes_non_bare_literals_and_keeps_group_names_unquoted(
        #[case] query: &str,
        #[case] expected: &str,
    ) {
        const MODE: TagGroup = TagGroup::new("Build mode", Cardinality::AtMostOne);
        const LEAD_EQ: Tag = Tag::new(&AREA, "=lead", "Leading equals.");
        const SPACE_CHILD: Tag = Tag::new(&AREA, "foo bar", "Has space.").with_implies(&[LEAD_EQ]);
        const OTHER_AREA: Tag = Tag::new(&AREA, "other", "Other area.");
        const RNB: Tag = Tag::new(&MODE, "R&B", "Ampersand.");
        const KW_NOT: Tag = Tag::new(&MODE, "not", "Keyword not.");

        let vocab = Vocabulary::new([SPACE_CHILD, OTHER_AREA, RNB, KW_NOT, FAST, SLOW]).unwrap();
        let warnings = Expr::parse(&vocab, query).unwrap().lint(&vocab);
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].display(&vocab).to_string(), expected);
    }

    #[test]
    fn tag_selection_to_expr_round_trips_non_bare_labels_through_display_and_parse() {
        use crate::tag_selection::{TagSelection, Verdict};

        const LEAD_EQ: Tag = Tag::new(&AREA, "=lead", "Leading equals.");
        const SPACE_CHILD: Tag = Tag::new(&AREA, "foo bar", "Has space.").with_implies(&[LEAD_EQ]);
        const RNB: Tag = Tag::new(&AREA, "R&B", "Ampersand.").with_implies(&[LEAD_EQ]);

        let vocab = Vocabulary::new([SPACE_CHILD, RNB, FAST, SLOW]).unwrap();
        let lead = vocab.id("=lead").unwrap();
        let space = vocab.id("foo bar").unwrap();
        let selection = TagSelection::new(
            &vocab,
            Verdict::Exclude,
            [(lead, Verdict::Include), (space, Verdict::Exclude)],
        )
        .unwrap();

        let expr = selection.to_expr(&vocab);
        let printed = expr.display(&vocab).to_string();
        assert_eq!(printed, "\"=lead\" & !\"foo bar\"");
        assert_eq!(Expr::parse(&vocab, &printed), Ok(expr));
    }

    #[rstest]
    #[case::ascii_tab_newlines("linux\t&\nfast\r")]
    #[case::unicode_nel("linux\u{0085}&\u{0085}fast")]
    fn whitespace_control_characters_act_as_separators(#[case] input: &str) {
        let vocab = vocabulary();
        let expected = Expr::all([
            Expr::Tag(vocab.id("linux").unwrap()),
            Expr::Tag(vocab.id("fast").unwrap()),
        ]);
        assert_eq!(Expr::parse(&vocab, input), Ok(expected));
    }
}
