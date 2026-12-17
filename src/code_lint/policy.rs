//! Lint policy shared across rules and the test harness (`CodeLintPolicy`).
//!
//! Boundary: `code_lint::ast` (`CodeLintAst`) and `code_lint::project`
//! (`CodeLintProject`) expose only rule-agnostic language and project facts (including
//! standard-library collection taxonomy, cross-module class MROs, and syntax positions where the
//! language or API requires a literal);
//! single-rule policy lives in that rule's file (`CodeLintRules`); policy shared by two or more
//! rules or by a rule and `TestUtils` lives here (`CodeLintPolicy`).
//!
//! Two tests separate a fact from policy:
//! 1. **Vocabulary**: a fact is stated and named in terms of the language or standard library
//!    (`has_imposed_signature`, `is_abstract_method`, `has_stub_body`, `is_protocol`,
//!    `is_documented_elsewhere`), never in terms of rules ("exempt", "skip", "allowed").
//! 2. **Rule disagreement**: when two rules can reasonably want different answers (for example,
//!    signature rules skip only `has_imposed_signature()`, while body-usage parameter rules also
//!    skip stubs, `@abstractmethod`, and `Protocol` methods whose bodies do not govern all
//!    implementations), the grouping is policy and the pieces underneath are facts.

omnicoach_arch::architecture_component!(CodeLintPolicy);

use crate::code_lint::ast::LiteralValue;
use crate::code_lint::ast::python::{
    CollectionShape, ParameterCollectionCapability, PythonClassInfo, PythonCollectionType,
    PythonFunctionSignature, enclosing_class,
};
use crate::code_lint::project::PythonModuleContext;
use crate::rule_declaration::{CountOption, LanguageDefaults, rule_options};

const MIN_STATEMENTS_KEY: &str = "min-statements";
const DEFAULT_MIN_STATEMENTS: usize = 12;
const MIN_COGNITIVE_COMPLEXITY_KEY: &str = "min-cognitive-complexity";
const DEFAULT_MIN_COGNITIVE_COMPLEXITY: usize = 6;
const STATEMENT_COUNT_METRIC: &str = "statement count";
const COGNITIVE_COMPLEXITY_METRIC: &str = "cognitive complexity";
const PYDANTIC_BASE_MODEL_PATHS: &[&str] =
    &["BaseModel", "pydantic.BaseModel", "pydantic.main.BaseModel"];
const BACKTICKED_SEQUENCE_CAPABILITY_LADDER: &str = "`collections.abc.Iterable` (single pass), `collections.abc.Collection` (`len`/`in`/multi-pass), or `collections.abc.Sequence` (indexing)";

rule_options! {
    /// Statement-count and cognitive-complexity thresholds for the Python function-complexity
    /// gate shared by docstring rules (`min-statements` and `min-cognitive-complexity`).
    pub struct ComplexityGate<T = usize> {
        /// Minimum statement count; `0` disables this trigger.
        pub(super) min_statements: T,
        /// Minimum cognitive complexity; `0` disables this trigger.
        pub(super) min_cognitive_complexity: T,
    }
}

impl ComplexityGate {
    /// Declares the `min-statements` [`CountOption`] (default `12`) with `doc`.
    #[must_use]
    pub(super) const fn min_statements(doc: &'static str) -> CountOption {
        CountOption {
            key: MIN_STATEMENTS_KEY,
            doc,
            default: LanguageDefaults::new(DEFAULT_MIN_STATEMENTS, &[]),
        }
    }

    /// Declares the `min-cognitive-complexity` [`CountOption`] (default `6`) with `doc`.
    #[must_use]
    pub(super) const fn min_cognitive_complexity(doc: &'static str) -> CountOption {
        CountOption {
            key: MIN_COGNITIVE_COMPLEXITY_KEY,
            doc,
            default: LanguageDefaults::new(DEFAULT_MIN_COGNITIVE_COMPLEXITY, &[]),
        }
    }

    /// Returns the first complexity threshold reached by `signature` (statement count first, then
    /// cognitive complexity), or `None` if neither threshold is reached. A threshold of `0`
    /// disables that trigger.
    #[must_use]
    pub(super) fn triggered_metric(
        self,
        signature: &PythonFunctionSignature<'_>,
    ) -> Option<ComplexityMetric> {
        let statements = signature.statement_count();
        if self.min_statements > 0 && statements >= self.min_statements {
            return Some(ComplexityMetric::StatementCount(statements));
        }
        let complexity = signature.cognitive_complexity();
        (self.min_cognitive_complexity > 0 && complexity >= self.min_cognitive_complexity)
            .then_some(ComplexityMetric::CognitiveComplexity(complexity))
    }

    /// Returns true if `signature` reaches `min_statements` or `min_cognitive_complexity` (`0`
    /// disables a trigger).
    #[must_use]
    pub(super) fn is_nontrivial(self, signature: &PythonFunctionSignature<'_>) -> bool {
        self.triggered_metric(signature).is_some()
    }
}

/// A complexity threshold reached by a Python function, paired with the function's measured value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ComplexityMetric {
    /// The function's statement count ([`PythonFunctionSignature::statement_count`]).
    StatementCount(usize),
    /// The function's cognitive complexity ([`PythonFunctionSignature::cognitive_complexity`]).
    CognitiveComplexity(usize),
}

impl ComplexityMetric {
    /// The metric's display name (`"statement count"` or `"cognitive complexity"`).
    #[must_use]
    pub(super) const fn name(self) -> &'static str {
        match self {
            Self::StatementCount(_) => STATEMENT_COUNT_METRIC,
            Self::CognitiveComplexity(_) => COGNITIVE_COMPLEXITY_METRIC,
        }
    }

    /// The function's measured value for the metric.
    #[must_use]
    pub(super) const fn value(self) -> usize {
        match self {
            Self::StatementCount(value) | Self::CognitiveComplexity(value) => value,
        }
    }
}

/// Returns true if the function of `signature` is exempt from body-usage parameter rules.
///
/// Its signature is imposed ([`PythonFunctionSignature::has_imposed_signature`]), its body is a
/// stub ([`PythonFunctionSignature::has_stub_body`]), it is an `@abstractmethod`
/// ([`PythonFunctionSignature::is_abstract_method`]), or it is a method of a `Protocol` class
/// ([`PythonClassInfo::is_protocol`]), so its body does not determine how all implementations use
/// the parameter.
#[must_use]
pub(super) fn is_exempt_from_body_usage_rules(signature: &PythonFunctionSignature<'_>) -> bool {
    signature.has_imposed_signature()
        || signature.has_stub_body()
        || signature.is_abstract_method()
        || enclosing_class(signature).is_some_and(|class| class.is_protocol())
}

/// Returns true if `classes[index]` or any of its C3 MRO ancestors (in-file or imported across
/// project modules) directly inherits from `pydantic.BaseModel`.
#[must_use]
pub(super) fn is_pydantic_model(
    classes: &[PythonClassInfo<'_>],
    index: usize,
    python_project: &PythonModuleContext<'_>,
) -> bool {
    python_project.class_mro_has_base_in(classes, index, PYDANTIC_BASE_MODEL_PATHS)
}

/// Returns true if `name` starts with the word `Fake` after any leading `_`: `Fake` alone or
/// followed by anything but a lowercase letter, so `Faker` and `Fakeable` do not match.
#[must_use]
pub(super) fn is_fake_class_name(name: &str) -> bool {
    name.trim_start_matches('_')
        .strip_prefix("Fake")
        .is_some_and(|rest| !rest.starts_with(|character: char| character.is_ascii_lowercase()))
}

/// True for literal values that a name cannot make clearer.
///
/// These are:
/// - strings and byte strings without an alphanumeric character (a `\` and the character after
///   it count as one non-alphanumeric character);
/// - strings and byte strings made only of identifier characters and `-`, which name themselves
///   (keys, tags and flags such as `batch_size` or `--dry-run`);
/// - integers -1, 0, 1, 2 and floats -1.0, 0.0, 1.0, 2.0.
#[must_use]
pub fn is_self_explanatory_literal(value: &LiteralValue) -> bool {
    match value {
        LiteralValue::Str(content) | LiteralValue::Bytes(content) => {
            let mut has_alphanumeric = false;
            let mut characters = content.chars();
            while let Some(character) = characters.next() {
                if character == '\\' {
                    characters.next();
                } else if character.is_alphanumeric() {
                    has_alphanumeric = true;
                }
            }
            !has_alphanumeric || is_identifier_like(content)
        }
        LiteralValue::Int(value) => (-1..=2).contains(value),
        LiteralValue::Float(bits) => [-1.0, 0.0, 1.0, 2.0].contains(&f64::from_bits(*bits)),
    }
}

/// Returns true if every character of `content` is `-` or has the Unicode `XID_Continue`
/// property, from which Python and Rust build identifiers: mainly letters, the combining marks
/// that spell them, digits and `_`.
fn is_identifier_like(content: &str) -> bool {
    content
        .chars()
        .all(|character| character == '-' || unicode_ident::is_xid_continue(character))
}

/// The read-only `collections.abc` counterparts of `collection_types`, deduplicated in order and
/// joined with `", "`.
#[must_use]
pub(super) fn read_only_collection_replacements(
    collection_types: &[PythonCollectionType],
) -> String {
    replacements_by_shape(collection_types, |shape| match shape {
        CollectionShape::Mapping => "collections.abc.Mapping",
        CollectionShape::Set => "collections.abc.Set",
        CollectionShape::Sequence | CollectionShape::Iterable => "collections.abc.Sequence",
    })
}

/// Formatted read-only `collections.abc` replacements for `collection_types` scoped to a
/// parameter's observed [`ParameterCollectionCapability`], carrying their own backticks so rule
/// templates interpolate `{replacement}` bare.
#[must_use]
pub(super) fn read_only_parameter_replacements(
    collection_types: &[PythonCollectionType],
    capability: ParameterCollectionCapability,
) -> String {
    let all_sequence_like = collection_types.iter().all(|collection_type| {
        matches!(
            collection_type.shape,
            CollectionShape::Sequence | CollectionShape::Iterable
        )
    });
    replacements_by_shape(collection_types, |shape| match shape {
        CollectionShape::Sequence | CollectionShape::Iterable => match capability {
            ParameterCollectionCapability::Iterable => "`collections.abc.Iterable`",
            ParameterCollectionCapability::Collection => "`collections.abc.Collection`",
            ParameterCollectionCapability::Unused if all_sequence_like => {
                BACKTICKED_SEQUENCE_CAPABILITY_LADDER
            }
            ParameterCollectionCapability::Sequence | ParameterCollectionCapability::Unused => {
                backticked_read_only_abc(shape)
            }
        },
        CollectionShape::Mapping | CollectionShape::Set => backticked_read_only_abc(shape),
    })
}

/// The backticked read-only `collections.abc` interface for `shape`.
#[must_use]
pub(super) const fn backticked_read_only_abc(shape: CollectionShape) -> &'static str {
    match shape {
        CollectionShape::Mapping => "`collections.abc.Mapping`",
        CollectionShape::Set => "`collections.abc.Set`",
        CollectionShape::Sequence | CollectionShape::Iterable => "`collections.abc.Sequence`",
    }
}

/// The `replacement` of each shape in `collection_types`, deduplicated in order and joined with
/// `", "`.
#[must_use]
pub(super) fn replacements_by_shape(
    collection_types: &[PythonCollectionType],
    replacement: impl Fn(CollectionShape) -> &'static str,
) -> String {
    joined_unique_replacements(
        collection_types
            .iter()
            .map(|collection_type| replacement(collection_type.shape)),
    )
}

/// Deduplicates `replacements` in iteration order and joins them with `", "`.
#[must_use]
pub(super) fn joined_unique_replacements<'a>(
    replacements: impl IntoIterator<Item = &'a str>,
) -> String {
    let mut unique: Vec<&str> = Vec::new();
    for replacement in replacements {
        if !unique.contains(&replacement) {
            unique.push(replacement);
        }
    }
    unique.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::code_lint::ast::ParsedFile;
    use crate::code_lint::ast::python::{
        CollectionAbstraction, CollectionMutability, extract_function_signatures,
    };
    use crate::diagnostic::Language;

    fn collection_type(path: &str, shape: CollectionShape) -> PythonCollectionType {
        PythonCollectionType {
            path: path.to_owned(),
            name: path.rsplit('.').next().unwrap_or(path).to_owned(),
            abstraction: CollectionAbstraction::Concrete,
            mutability: CollectionMutability::Mutable,
            shape,
        }
    }

    #[rstest::rstest]
    #[case::statements_first(
        ComplexityGate { min_statements: 2, min_cognitive_complexity: 1 },
        Some(("statement count", 3))
    )]
    #[case::statements_exact_boundary(
        ComplexityGate { min_statements: 3, min_cognitive_complexity: 5 },
        Some(("statement count", 3))
    )]
    #[case::complexity_when_statements_below(
        ComplexityGate { min_statements: 10, min_cognitive_complexity: 1 },
        Some(("cognitive complexity", 1))
    )]
    #[case::zero_disables_trigger(
        ComplexityGate { min_statements: 0, min_cognitive_complexity: 0 },
        None
    )]
    #[case::below_both(
        ComplexityGate { min_statements: 10, min_cognitive_complexity: 5 },
        None
    )]
    fn complexity_gate_orders_thresholds(
        #[case] gate: ComplexityGate,
        #[case] expected: Option<(&str, usize)>,
    ) {
        let source = indoc::indoc! {"
            def f(x):
                if x:
                    return 1
                return 0
        "};
        let file = ParsedFile::new(source, Language::Python);
        let signature = &extract_function_signatures(&file)[0];
        assert_eq!(
            gate.triggered_metric(signature)
                .map(|metric| (metric.name(), metric.value())),
            expected
        );
        assert_eq!(gate.is_nontrivial(signature), expected.is_some());
    }

    #[rstest::rstest]
    #[case::list(
        vec![collection_type("list", CollectionShape::Sequence)],
        "collections.abc.Sequence"
    )]
    #[case::deque(
        vec![collection_type("collections.deque", CollectionShape::Sequence)],
        "collections.abc.Sequence"
    )]
    #[case::typing_dict(
        vec![collection_type("typing.Dict", CollectionShape::Mapping)],
        "collections.abc.Mapping"
    )]
    #[case::counter(
        vec![collection_type("collections.Counter", CollectionShape::Mapping)],
        "collections.abc.Mapping"
    )]
    #[case::mutable_set(
        vec![collection_type("MutableSet", CollectionShape::Set)],
        "collections.abc.Set"
    )]
    #[case::dedup_and_order(
        vec![
            collection_type("dict", CollectionShape::Mapping),
            collection_type("list", CollectionShape::Sequence),
            collection_type("OrderedDict", CollectionShape::Mapping),
        ],
        "collections.abc.Mapping, collections.abc.Sequence"
    )]
    fn test_read_only_collection_replacements(
        #[case] collection_types: Vec<PythonCollectionType>,
        #[case] expected: &str,
    ) {
        assert_eq!(
            read_only_collection_replacements(&collection_types),
            expected,
            "{collection_types:?}"
        );
    }

    #[rstest::rstest]
    #[case::sequence_iterable(
        vec![collection_type("list", CollectionShape::Sequence)],
        ParameterCollectionCapability::Iterable,
        "`collections.abc.Iterable`"
    )]
    #[case::sequence_collection(
        vec![collection_type("list", CollectionShape::Sequence)],
        ParameterCollectionCapability::Collection,
        "`collections.abc.Collection`"
    )]
    #[case::sequence_sequence(
        vec![collection_type("list", CollectionShape::Sequence)],
        ParameterCollectionCapability::Sequence,
        "`collections.abc.Sequence`"
    )]
    #[case::sequence_unused_ladder(
        vec![collection_type("list", CollectionShape::Sequence)],
        ParameterCollectionCapability::Unused,
        BACKTICKED_SEQUENCE_CAPABILITY_LADDER
    )]
    #[case::iterable_shape_iterable(
        vec![collection_type("Collection", CollectionShape::Iterable)],
        ParameterCollectionCapability::Iterable,
        "`collections.abc.Iterable`"
    )]
    #[case::iterable_shape_unused_ladder(
        vec![collection_type("Collection", CollectionShape::Iterable)],
        ParameterCollectionCapability::Unused,
        BACKTICKED_SEQUENCE_CAPABILITY_LADDER
    )]
    #[case::mapping_ignores_capability(
        vec![collection_type("dict", CollectionShape::Mapping)],
        ParameterCollectionCapability::Iterable,
        "`collections.abc.Mapping`"
    )]
    #[case::set_ignores_capability(
        vec![collection_type("set", CollectionShape::Set)],
        ParameterCollectionCapability::Unused,
        "`collections.abc.Set`"
    )]
    #[case::mixed_union_unused_avoids_ladder(
        vec![
            collection_type("list", CollectionShape::Sequence),
            collection_type("dict", CollectionShape::Mapping),
        ],
        ParameterCollectionCapability::Unused,
        "`collections.abc.Sequence`, `collections.abc.Mapping`"
    )]
    #[case::mixed_union_deduplicates_and_preserves_order(
        vec![
            collection_type("list", CollectionShape::Sequence),
            collection_type("dict", CollectionShape::Mapping),
            collection_type("Collection", CollectionShape::Iterable),
        ],
        ParameterCollectionCapability::Iterable,
        "`collections.abc.Iterable`, `collections.abc.Mapping`"
    )]
    fn test_read_only_parameter_replacements(
        #[case] collection_types: Vec<PythonCollectionType>,
        #[case] capability: ParameterCollectionCapability,
        #[case] expected: &str,
    ) {
        assert_eq!(
            read_only_parameter_replacements(&collection_types, capability),
            expected,
            "{collection_types:?} ({capability:?})"
        );
    }

    #[rstest::rstest]
    #[case::override_with_non_stub_body(
        indoc::indoc! {"
            from typing import override

            class Sub(Base):
                @override
                def run(self, items) -> int:
                    return len(items)
        "},
        true
    )]
    #[case::stub_body("def run(items) -> int: ...", true)]
    #[case::abstractmethod_with_non_stub_body(
        indoc::indoc! {"
            from abc import abstractmethod

            class Base:
                @abstractmethod
                def run(self, items) -> int:
                    return len(items)
        "},
        true
    )]
    #[case::protocol_method_with_non_stub_body(
        indoc::indoc! {"
            from typing import Protocol

            class Runner(Protocol):
                def run(self, items) -> int:
                    return len(items)
        "},
        true
    )]
    #[case::abc_concrete_default_method(
        indoc::indoc! {"
            from abc import ABC

            class BaseRunner(ABC):
                def run(self, items) -> int:
                    return len(items)
        "},
        false
    )]
    #[case::plain_method(
        indoc::indoc! {"
            class Runner:
                def run(self, items) -> int:
                    return len(items)
        "},
        false
    )]
    fn is_exempt_from_body_usage_rules_classifies_methods(
        #[case] source: &str,
        #[case] expected: bool,
    ) {
        let file = ParsedFile::new(source, Language::Python);
        let signatures = extract_function_signatures(&file);
        assert_eq!(is_exempt_from_body_usage_rules(&signatures[0]), expected);
    }

    #[rstest::rstest]
    #[case::single_char(LiteralValue::Str("a".to_string()), true)]
    #[case::delimiter(LiteralValue::Str(", ".to_string()), true)]
    #[case::escaped_newline(LiteralValue::Str("\\n".to_string()), true)]
    #[case::escaped_crlf(LiteralValue::Bytes("\\r\\n".to_string()), true)]
    #[case::short_word(LiteralValue::Str("jj".to_string()), true)]
    #[case::word_with_escape(LiteralValue::Str("a\\n".to_string()), false)]
    #[case::snake_case_key(LiteralValue::Str("batch_size".to_string()), true)]
    #[case::hyphenated_flag(LiteralValue::Str("--dry-run".to_string()), true)]
    #[case::non_ascii_word(LiteralValue::Str("größe".to_string()), true)]
    #[case::word_with_combining_marks(LiteralValue::Str("ศูนย์".to_string()), true)]
    #[case::decomposed_accent(LiteralValue::Str("cafe\u{301}".to_string()), true)]
    #[case::superscript_digits(LiteralValue::Str("²¹".to_string()), false)]
    #[case::digit_string(LiteralValue::Str("500".to_string()), true)]
    #[case::byte_word(LiteralValue::Bytes("GET".to_string()), true)]
    #[case::words_with_space(LiteralValue::Str("a b".to_string()), false)]
    #[case::dotted_name(LiteralValue::Str("a.b".to_string()), false)]
    #[case::path(LiteralValue::Str("a/b".to_string()), false)]
    #[case::prefix_with_colon(LiteralValue::Str("title: ".to_string()), false)]
    #[case::small_integer(LiteralValue::Int(-1), true)]
    #[case::integer_two(LiteralValue::Int(2), true)]
    #[case::integer_minus_two(LiteralValue::Int(-2), false)]
    #[case::integer_three(LiteralValue::Int(3), false)]
    #[case::unit_float(LiteralValue::Float((-1.0_f64).to_bits()), true)]
    #[case::float_two(LiteralValue::Float(2.0_f64.to_bits()), true)]
    #[case::half_float(LiteralValue::Float(0.5_f64.to_bits()), false)]
    #[case::raw_regex_class(LiteralValue::Str("\\\\s+".to_string()), false)]
    fn test_is_self_explanatory_literal(#[case] value: LiteralValue, #[case] expected: bool) {
        assert_eq!(is_self_explanatory_literal(&value), expected);
    }
}
