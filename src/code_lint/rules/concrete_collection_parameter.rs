//! Flags Python function parameters annotated with concrete collection types.
//!
//! Python-only because Rust's `clippy::ptr_arg` (`&Vec<T>`, `&String`, `&PathBuf`) and borrow
//! checker already enforce the Rust equivalent with compiler type resolution. Note that
//! `collections.abc.Set` (`AbstractSet`) provides set operators (`|`, `&`, `-`, `^`, `<=`) and
//! `isdisjoint`, rather than named methods like `.union()` or `.intersection()`.

use crate::code_lint::ast::ParsedFile;
use crate::code_lint::ast::python::{
    CollectionAbstraction, CollectionMutability, CollectionShape, ParameterCollectionCapability,
    ParameterUsage, PythonCollectionType, PythonParameterKind, collect_covariant_collection_types,
    extract_function_signatures, summarize_parameter_usages,
};
use crate::code_lint::contract::{CodeRule, RuleTarget};
use crate::code_lint::policy::{
    backticked_read_only_abc, is_exempt_from_body_usage_rules, joined_unique_replacements,
    read_only_parameter_replacements,
};
use crate::diagnostic::{Diagnostic, Language, RuleName, ViolationTemplate, violation_template};
use crate::rule_declaration::{
    Classification, Consensus, Declaration, Example, ImpactedQuality, Reference, RuleDoc,
    RuleOptions, Topic,
};
use std::cell::LazyCell;
use std::path::Path;

const FOR_READ_ONLY_ACCESS: &str = "for read-only access";
const FOR_IN_PLACE_MUTATION: &str = "for in-place mutation";
const CONCRETE_ONLY_IGNORE_DIRECTIVE: &str = "# omni:ignore[concrete-collection-parameter]";

const TEMPLATE: ViolationTemplate = violation_template! {
    summary: "Parameter `{name}` of `{function}` has annotation `{expression}`, which contains concrete collection type `{token}`.",
    rationale: "Concrete collection types such as `list`, `dict`, `set`, `tuple`, and `frozenset` require that exact container at call sites—and mutable containers are invariant in their type arguments—rejecting compatible `Sequence`, `Mapping`, or `Set` inputs.",
    suggestion: "Replace `{token}` in `{name}` with {replacement}.",
};

/// The rule's declaration.
pub const RULE: CodeRule = CodeRule {
    declaration: Declaration {
        name: RuleName("concrete-collection-parameter"),
        template: &TEMPLATE,
        languages: &[Language::Python],
        options: RuleOptions::code_rule(()),
        classification: Classification {
            topics: &[Topic::STATIC_TYPING],
            consensus: Consensus::Opinionated,
            impacted_quality: ImpactedQuality::Maintainability,
        },
        doc: RuleDoc {
            summary: "Flags Python function parameters annotated with concrete collection types such as `list`, `dict`, `set`, `tuple`, or `frozenset`.",
            what_it_does: indoc::indoc! {r"
                Flags function and method parameters whose annotation uses a concrete collection
                type, such as `items: list[str]`, `items: tuple[str, ...]`, or
                `tags: frozenset[str]`, including inside covariant wrappers such as
                `Sequence[list[str]]` (but not `Callable` argument types or invariant outer
                containers such as `MutableSequence[list[str]]`). Fixed-length tuple annotations
                (`tuple[str, int]`, `tuple[int]`, `tuple[()]`; see `positional-tuple-parameter`)
                and variadic class-object tuples (`tuple[type[Exception], ...]`) are not flagged
                here. Methods whose signature is imposed from outside, such as `@override` and
                `@overload` methods and most dunder methods, are skipped."},
            why_is_this_bad: indoc::indoc! {r"
                In Python's type system, concrete collection types require that exact container at
                call sites, and `list`, `dict`, and `set` are also invariant in their type
                parameters. Annotating a parameter with `items: list[str]` rejects callers holding a
                `tuple[str, ...]`, a `Sequence[str]`, or a `list[SubStr]`, while
                `items: tuple[str, ...]` rejects callers holding a `list[str]` or `Sequence[str]`,
                forcing defensive `list(...)` or `tuple(...)` copies.

                Choose the annotation from what the function does with the parameter: `Iterable` for
                a single pass, `Collection` for `len()`, `in`, or several passes, `Sequence`,
                `Mapping`, or `Set` (imported as `AbstractSet`) for indexed or keyed reads, and
                their `Mutable` counterparts for in-place mutation. For top-level parameters of
                concrete bodies, the message inspects body usage to suggest the matching
                `collections.abc` type directly, falling back to read-only or mutable counterparts
                for nested covariant wrappers and to the capability ladder for stubs,
                `@abstractmethod` declarations, `Protocol` methods, and unused parameters."},
            when_to_allow: Some(indoc::indoc! {r"
                Functions that mutate a concrete container in place using methods not on
                `MutableSequence`, `MutableMapping`, or `MutableSet` (such as `list.sort`), or public
                APIs whose callers or runtime type-hint inspections require an exact concrete type
                (`list[str]`); suppress that parameter with
                `# omni:ignore[concrete-collection-parameter]` and a reason."}),
            known_problems: Some(indoc::indoc! {r"
                - Type aliases such as `Names: TypeAlias = list[str]` are not expanded, so
                  annotations that use them are not checked.
                - Neither `Sequence[str]` nor `Iterable[str]` rejects a bare `str` (`str` subclasses
                  `Sequence[str]`, and `bytes` subclasses `Sequence[int]`); rather than keeping
                  concrete `list[str]`, use a structural `Protocol` excluding `str` (such as
                  `SequenceNotStr`) or guard with `isinstance(..., str)` at runtime.
                - `collections.defaultdict.__getitem__` mutates on missing keys even though
                  subscript reads look read-only syntactically (`index[key].append(value)`); verify
                  whether a `defaultdict` parameter relies on missing-key insertion before switching
                  it to `Mapping`."}),
            references: &[
                Reference {
                    title: "PEP 585: Type Hinting Generics In Standard Collections",
                    url: "https://peps.python.org/pep-0585/",
                },
                Reference::NAME_RESOLUTION,
            ],
            examples: &[Example {
                language: Language::Python,
                flagged: indoc::indoc! {r"
                    def first_price_cents(prices: list[int]) -> int:
                        return prices[0]
                "},
                flagged_span: "list[int]",
                fixed: indoc::indoc! {r"
                    from collections.abc import Sequence

                    def first_price_cents(prices: Sequence[int]) -> int:
                        return prices[0]
                "},
            }],
        },
    },
    target: RuleTarget::SourceOnly,
    check: check_file,
};

fn check_file(rule: &CodeRule, path: &Path, file: &ParsedFile, (): ()) -> Vec<Diagnostic> {
    let mut diagnostics = Vec::new();
    for signature in extract_function_signatures(file) {
        if signature.has_imposed_signature() {
            continue;
        }
        let body_exempt = is_exempt_from_body_usage_rules(&signature);
        let usages = LazyCell::new(|| summarize_parameter_usages(&signature));
        for param in &signature.parameters {
            if param.is_variadic() || param.kind == PythonParameterKind::Receiver {
                continue;
            }
            let Some(ref type_node) = param.type_node else {
                continue;
            };
            let mut matched = Vec::new();
            let mut has_nested_concrete = false;
            for entry in collect_covariant_collection_types(type_node) {
                if entry.collection.abstraction == CollectionAbstraction::Concrete {
                    has_nested_concrete |= entry.in_nested_covariant;
                    matched.push(entry.collection);
                }
            }
            if matched.is_empty() {
                continue;
            }
            let usage = if has_nested_concrete {
                None
            } else if body_exempt {
                Some(ParameterUsage::default())
            } else {
                Some(usages.get(param.name.as_str()).copied().unwrap_or_default())
            };
            let token = PythonCollectionType::joined_paths(&matched);
            let replacement = parameter_replacement(&matched, usage);
            let expression = type_node.text();
            diagnostics.push(rule.diagnostic_at_node(
                path,
                type_node,
                &[
                    ("name", &param.name),
                    ("function", &signature.name),
                    ("expression", expression.as_ref()),
                    ("token", &token),
                    ("replacement", &replacement),
                ],
            ));
        }
    }
    diagnostics
}

fn parameter_replacement(
    matched: &[PythonCollectionType],
    usage: Option<ParameterUsage>,
) -> String {
    let Some(usage) = usage else {
        return read_only_or_mutable(matched, FOR_IN_PLACE_MUTATION);
    };
    if usage.is_mutated_in_place()
        && matched
            .iter()
            .any(|collection_type| collection_type.mutability == CollectionMutability::Mutable)
    {
        let replacements = joined_unique_replacements(matched.iter().map(|collection_type| {
            if collection_type.mutability == CollectionMutability::Mutable {
                mutable_abc_for_shape(collection_type.shape)
            } else {
                backticked_read_only_abc(collection_type.shape)
            }
        }));
        let note = concrete_only_mutation_note(matched);
        return format!("{replacements} {FOR_IN_PLACE_MUTATION} {note}");
    }
    if usage.is_mutated_or_escaping() {
        return read_only_or_mutable(matched, "if mutated downstream");
    }
    let capability = usage.collection_capability();
    let target = read_only_parameter_replacements(matched, capability);
    let sequence_reason = match capability {
        ParameterCollectionCapability::Unused => {
            let mutable = mutable_counterparts(matched);
            if mutable.is_empty() {
                return format!(
                    "the most general `collections.abc` type for its contract: {target}"
                );
            }
            return format!(
                "the most general `collections.abc` type for its contract: {target} \
                 {FOR_READ_ONLY_ACCESS}, or {mutable} {FOR_IN_PLACE_MUTATION}"
            );
        }
        ParameterCollectionCapability::Iterable => "single-pass read",
        ParameterCollectionCapability::Collection => "`len`, `in`, truthiness, or multi-pass read",
        ParameterCollectionCapability::Sequence => "indexed or reversible read-only access",
    };
    let only_sequences = matched
        .iter()
        .all(|collection_type| collection_type.shape == CollectionShape::Sequence);
    let reason = if only_sequences {
        sequence_reason
    } else {
        "read-only access"
    };
    format!("{target} ({reason})")
}

fn read_only_or_mutable(matched: &[PythonCollectionType], mutable_clause: &str) -> String {
    let read_only =
        read_only_parameter_replacements(matched, ParameterCollectionCapability::Sequence);
    let mutable = mutable_counterparts(matched);
    if mutable.is_empty() {
        format!("{read_only} {FOR_READ_ONLY_ACCESS}")
    } else {
        format!("{read_only} {FOR_READ_ONLY_ACCESS}, or {mutable} {mutable_clause}")
    }
}

fn concrete_only_mutation_note(matched: &[PythonCollectionType]) -> String {
    let example = if matched
        .iter()
        .all(|collection_type| collection_type.shape == CollectionShape::Sequence)
    {
        " such as `list.sort`"
    } else if matched
        .iter()
        .all(|collection_type| collection_type.shape == CollectionShape::Set)
    {
        " such as `set.update`"
    } else {
        ""
    };
    format!(
        "(or suppress with `{CONCRETE_ONLY_IGNORE_DIRECTIVE}` for concrete-only methods{example})"
    )
}

fn mutable_counterparts(matched: &[PythonCollectionType]) -> String {
    joined_unique_replacements(
        matched
            .iter()
            .filter(|collection_type| collection_type.mutability == CollectionMutability::Mutable)
            .map(|collection_type| mutable_abc_for_shape(collection_type.shape)),
    )
}

const fn mutable_abc_for_shape(shape: CollectionShape) -> &'static str {
    match shape {
        CollectionShape::Mapping => "`collections.abc.MutableMapping`",
        CollectionShape::Set => "`collections.abc.MutableSet`",
        CollectionShape::Sequence | CollectionShape::Iterable => {
            "`collections.abc.MutableSequence`"
        }
    }
}

#[cfg(test)]
crate::test_utils::rule_test!(
    RULE,
    {
        Python => {
            pass: [
                abstract_collections => r#"
                    from collections.abc import Mapping, Sequence, Set as AbstractSet

                    def process(
                        items: Sequence[int],
                        lookup: Mapping[str, int],
                        tags: AbstractSet[str],
                    ) -> None:
                        pass
                "#,
                unaliased_collections_abc_set_detected => r#"
                    from collections.abc import Set

                    def process(tags: Set[str]) -> None:
                        pass
                "#,
                fixed_length_tuples_exempt => r#"
                    from typing import Tuple

                    def process(
                        pair: tuple[int, str],
                        typing_pair: Tuple[int, str],
                        single: tuple[int],
                    ) -> None:
                        pass
                "#,
                empty_tuple_exempt => r#"
                    def process(empty: tuple[()]) -> None:
                        pass
                "#,
                non_collection_builtin_types => r#"
                    def process(
                        payload: bytes,
                        name: str,
                    ) -> None:
                        pass
                "#,
                annotated_metadata_with_list_ignored => r#"
                    from collections.abc import Sequence
                    from typing import Annotated

                    def process(items: Annotated[Sequence[int], list]) -> None:
                        pass
                "#,
                callable_contravariant_parameter_ignored => r#"
                    from collections.abc import Callable

                    def register(callback: Callable[[list[int]], None]) -> None:
                        pass
                "#,
                invariant_mutable_outer_container_ignored => r#"
                    from collections.abc import MutableMapping, MutableSequence

                    def mutate(
                        mapping: MutableMapping[str, list[int]],
                        seq: MutableSequence[list[int]],
                    ) -> None:
                        pass
                "#,
                unknown_custom_generic_ignored => r#"
                    def process(box: CustomBox[list[int]]) -> None:
                        pass
                "#,
                variadic_args_exempt => r#"
                    def process(*args: list[int]) -> None:
                        pass
                "#,
                variadic_kwargs_exempt => r#"
                    def process(**kwargs: dict[str, int]) -> None:
                        pass
                "#,
                receiver_parameter_exempt => r#"
                    class CustomList:
                        def clear_all(self: list[int]) -> None:
                            pass
                "#,
                override_exempt => r#"
                    from typing import override

                    class Service(Base):
                        @override
                        def handle(self, items: list[int]) -> None:
                            pass
                "#,
                property_setter_exempt => r#"
                    class Basket:
                        @property
                        def items(self):
                            return self._items

                        @items.setter
                        def items(self, value: list[int]) -> None:
                            self._items = value
                "#,
                overload_exempt => r#"
                    from typing import overload

                    @overload
                    def parse(raw: list[str]) -> int: ...
                "#,
                pytest_fixture_exempt => r#"
                    import pytest

                    @pytest.fixture
                    def sample_data(seed: list[int]) -> None:
                        pass
                "#,
                data_model_dunders_exempt => r#"
                    class Group:
                        def __eq__(self, other: list[int]) -> bool:
                            return False

                        def __contains__(self, item: set[str]) -> bool:
                            return False
                "#,
                singledispatch_register_exempt => r#"
                    from functools import singledispatch

                    @singledispatch
                    def render(value: object) -> str:
                        return str(value)

                    @render.register
                    def _(value: list) -> str:
                        return ", ".join(value)
                "#,
                known_gap_string_annotation_not_parsed => r#"
                    def process(items: "list[int]") -> None:
                        pass
                "#,
                local_class_shadows_typing_name => r#"
                    class List:
                        pass

                    def process(items: List[int]) -> None:
                        pass
                "#,
                class_info_type_tuple_parameters_exempt => r#"
                    from typing import Type, Tuple

                    def catch_errors(
                        exc_types: tuple[type[Exception], ...],
                        specific: tuple[type[ValueError] | type[KeyError], ...],
                        legacy: Tuple[Type[Exception], ...],
                    ) -> None:
                        pass
                "#,
            ],
            fail: [
                bare_concrete_list => r#"
                    def process(items: list) -> None:
                        pass
                "# => "list",
                typing_module_alias_resolved => r#"
                    import typing as t

                    def process(items: t.List[int]) -> None:
                        pass
                "# => "t.List[int]",
                typing_from_import_alias_resolved => r#"
                    from typing import List as L

                    def process(items: L[int]) -> None:
                        pass
                "# => "L[int]",
                collections_defaultdict => r#"
                    from collections import defaultdict

                    def group(index: defaultdict[str, list[int]]) -> None:
                        pass
                "# => "defaultdict[str, list[int]]",
                qualified_collections_counter => r#"
                    import collections

                    def tally(counts: collections.Counter[str]) -> None:
                        pass
                "# => "collections.Counter[str]",
                typing_deque_alias => r#"
                    from typing import Deque

                    def drain(queue: Deque[int]) -> None:
                        pass
                "# => "Deque[int]",
                pep585_generic_dict => r#"
                    def process(*, mapping: dict[str, int]) -> None:
                        pass
                "# => "dict[str, int]",
                pep484_qualified_typing_set => r#"
                    import typing

                    def process(tags: typing.Set[str]) -> None:
                        pass
                "# => "typing.Set[str]",
                pep484_unqualified_typing_set => r#"
                    from typing import Set

                    def process(extra: Set[int]) -> None:
                        pass
                "# => "Set[int]",
                pep604_union_consolidates_multiple_concrete_types => r#"
                    def process(items: list[int] | set[str] | None = None) -> None:
                        pass
                "# => "list[int] | set[str] | None",
                optional_and_annotated_wrappers => r#"
                    from typing import Annotated, Optional

                    def process(items: Annotated[Optional[list[int]], "meta"]) -> None:
                        pass
                "# => "Annotated[Optional[list[int]], \"meta\"]",
                covariant_nested_mapping_value => r#"
                    from collections.abc import Mapping

                    def process(index: Mapping[str, list[int]]) -> None:
                        pass
                "# => {
                    span: "Mapping[str, list[int]]",
                    suggestion: "with `collections.abc.Sequence` for read-only access, or `collections.abc.MutableSequence` for in-place mutation.",
                },
                covariant_callable_return_type => r#"
                    from collections.abc import Callable

                    def process(factory: Callable[[int], list[str]]) -> None:
                        pass
                "# => "Callable[[int], list[str]]",
                init_constructor_is_checked => r#"
                    class Order:
                        def __init__(self, items: list[str]) -> None:
                            self._items = items
                "# => "list[str]",
                call_dunder_is_checked => r#"
                    class Pipeline:
                        def __call__(self, items: list[int]) -> None:
                            pass
                "# => "list[int]",
                new_constructor_is_checked => r#"
                    class Order:
                        def __new__(cls, items: list[str]) -> "Order":
                            return super().__new__(cls)
                "# => "list[str]",
                aliased_collections_abc_set_import_still_flags_typing_set => r#"
                    from collections.abc import Set as AbstractSet
                    from typing import Set

                    def process(tags: Set[str]) -> None:
                        pass
                "# => "Set[str]",
                variable_length_tuple_parameter => r#"
                    def process(items: tuple[int, ...]) -> None:
                        pass
                "# => "tuple[int, ...]",
                bare_tuple_parameter => r#"
                    def process(items: tuple) -> None:
                        pass
                "# => "tuple",
                frozenset_parameter => r#"
                    def process(tags: frozenset[str]) -> None:
                        pass
                "# => "frozenset[str]",
                protocol_method_parameter => r#"
                    from typing import Protocol

                    class Repository(Protocol):
                        def save_all(self, records: list[str]) -> None: ...
                "# => "list[str]",
                abc_method_parameter => r#"
                    import abc

                    class BaseWorker(abc.ABC):
                        def enqueue(self, tasks: list[str]) -> None:
                            pass
                "# => "list[str]",
                abstractmethod_parameter => r#"
                    from abc import abstractmethod

                    class Service:
                        @abstractmethod
                        def compute(self, table: dict[str, int]) -> None:
                            pass
                "# => "dict[str, int]",
                single_pass_list_suggests_iterable => r#"
                    def total(items: list[int]) -> int:
                        return sum(items)
                "# => {
                    span: "list[int]",
                    suggestion: "with `collections.abc.Iterable` (single-pass read).",
                },
                sized_list_suggests_collection => r#"
                    def count_items(items: list[int]) -> int:
                        return len(items)
                "# => {
                    span: "list[int]",
                    suggestion: "with `collections.abc.Collection` (`len`, `in`, truthiness, or multi-pass read).",
                },
                indexed_list_suggests_sequence => r#"
                    def first(items: list[int]) -> int:
                        return items[0]
                "# => {
                    span: "list[int]",
                    suggestion: "with `collections.abc.Sequence` (indexed or reversible read-only access).",
                },
                non_stub_unused_list_suggests_ladder_and_mutable_sequence => r#"
                    def ignore(items: list[int]) -> int:
                        return 0
                "# => {
                    span: "list[int]",
                    suggestion: "for its contract: `collections.abc.Iterable` (single pass), `collections.abc.Collection` (`len`/`in`/multi-pass), or `collections.abc.Sequence` (indexing) for read-only access, or `collections.abc.MutableSequence` for in-place mutation.",
                },
                non_stub_unused_dict_suggests_mapping_and_mutable_mapping => r#"
                    def ignore(mapping: dict[str, int]) -> int:
                        return 0
                "# => {
                    span: "dict[str, int]",
                    suggestion: "for its contract: `collections.abc.Mapping` for read-only access, or `collections.abc.MutableMapping` for in-place mutation.",
                },
                non_stub_unused_set_suggests_set_and_mutable_set => r#"
                    def ignore(tags: set[str]) -> int:
                        return 0
                "# => {
                    span: "set[str]",
                    suggestion: "for its contract: `collections.abc.Set` for read-only access, or `collections.abc.MutableSet` for in-place mutation.",
                },
                non_stub_unused_immutable_tuple_omits_mutable => r#"
                    def ignore(items: tuple[int, ...]) -> int:
                        return 0
                "# => {
                    span: "tuple[int, ...]",
                    suggestion: "for its contract: `collections.abc.Iterable` (single pass), `collections.abc.Collection` (`len`/`in`/multi-pass), or `collections.abc.Sequence` (indexing).",
                },
                escaping_mixed_mutable_and_immutable_filters_mutable_counterparts => r#"
                    def forward(items: list[int] | frozenset[str]) -> object:
                        return helper(items)
                "# => {
                    span: "list[int] | frozenset[str]",
                    suggestion: "with `collections.abc.Sequence`, `collections.abc.Set` for read-only access, or `collections.abc.MutableSequence` if mutated downstream.",
                },
                non_stub_protocol_method_uses_contract_ladder => r#"
                    from typing import Protocol

                    class Summer(Protocol):
                        def total(self, records: list[int]) -> int:
                            return sum(records)
                "# => {
                    span: "list[int]",
                    suggestion: "for its contract: `collections.abc.Iterable` (single pass), `collections.abc.Collection` (`len`/`in`/multi-pass), or `collections.abc.Sequence` (indexing) for read-only access, or `collections.abc.MutableSequence` for in-place mutation.",
                },
                nested_mutable_in_mapping_uses_nested_covariant_fallback => r#"
                    from collections.abc import Mapping

                    def count_keys(index: Mapping[str, list[int]]) -> int:
                        return sum(1 for _ in index)
                "# => {
                    span: "Mapping[str, list[int]]",
                    suggestion: "with `collections.abc.Sequence` for read-only access, or `collections.abc.MutableSequence` for in-place mutation.",
                },
                nested_immutable_in_mapping_omits_mutable => r#"
                    from collections.abc import Mapping

                    def count_keys(index: Mapping[str, tuple[int, ...]]) -> int:
                        return sum(1 for _ in index)
                "# => {
                    span: "Mapping[str, tuple[int, ...]]",
                    suggestion: "with `collections.abc.Sequence` for read-only access.",
                },
                deduplicated_top_and_nested_list_uses_nested_fallback => r#"
                    from collections.abc import Mapping

                    def count_entries(items: list[int] | Mapping[str, list[int]]) -> int:
                        return sum(1 for _ in items)
                "# => {
                    span: "list[int] | Mapping[str, list[int]]",
                    suggestion: "with `collections.abc.Sequence` for read-only access, or `collections.abc.MutableSequence` for in-place mutation.",
                },
                nested_same_path_tuple_uses_nested_fallback => r#"
                    def count_rows(matrix: tuple[tuple[int, ...], ...]) -> int:
                        return sum(1 for _ in matrix)
                "# => {
                    span: "tuple[tuple[int, ...], ...]",
                    suggestion: "with `collections.abc.Sequence` for read-only access.",
                },
                top_and_nested_distinct_concrete_uses_nested_fallback => r#"
                    def count_rows(rows: tuple[list[int], ...]) -> int:
                        return sum(1 for _ in rows)
                "# => {
                    span: "tuple[list[int], ...]",
                    suggestion: "with `collections.abc.Sequence` for read-only access, or `collections.abc.MutableSequence` for in-place mutation.",
                },
                mutated_list_suggests_mutable_sequence_with_sort_note => r#"
                    def sort_values(items: list[int]) -> None:
                        items.sort()
                "# => {
                    span: "list[int]",
                    suggestion: "with `collections.abc.MutableSequence` for in-place mutation (or suppress with `# omni:ignore[concrete-collection-parameter]` for concrete-only methods such as `list.sort`).",
                },
                mutated_same_shape_union_deduplicates_mutable_sequence => r#"
                    from collections import deque

                    def reset(items: list[int] | deque[int]) -> None:
                        items.clear()
                "# => {
                    span: "list[int] | deque[int]",
                    suggestion: "with `collections.abc.MutableSequence` for in-place mutation (or suppress with `# omni:ignore[concrete-collection-parameter]` for concrete-only methods such as `list.sort`).",
                },
                mutated_set_suggests_mutable_set_with_update_note => r#"
                    def record_tag(tags: set[str]) -> None:
                        tags.add("ready")
                "# => {
                    span: "set[str]",
                    suggestion: "with `collections.abc.MutableSet` for in-place mutation (or suppress with `# omni:ignore[concrete-collection-parameter]` for concrete-only methods such as `set.update`).",
                },
                mutated_dict_suggests_mutable_mapping_with_generic_note => r#"
                    def ensure_key(mapping: dict[str, int]) -> int:
                        return mapping.setdefault("count", 0)
                "# => {
                    span: "dict[str, int]",
                    suggestion: "with `collections.abc.MutableMapping` for in-place mutation (or suppress with `# omni:ignore[concrete-collection-parameter]` for concrete-only methods).",
                },
                mutated_mixed_union_suggests_both_mutable_abcs => r#"
                    def reset(items: list[int] | set[str]) -> None:
                        items.clear()
                "# => {
                    span: "list[int] | set[str]",
                    suggestion: "with `collections.abc.MutableSequence`, `collections.abc.MutableSet` for in-place mutation (or suppress with `# omni:ignore[concrete-collection-parameter]` for concrete-only methods).",
                },
                mutated_mixed_mutable_and_immutable_preserves_readonly_set => r#"
                    def maybe_append(items: list[int] | frozenset[str]) -> None:
                        if isinstance(items, list):
                            items.append(1)
                "# => {
                    span: "list[int] | frozenset[str]",
                    suggestion: "with `collections.abc.MutableSequence`, `collections.abc.Set` for in-place mutation (or suppress with `# omni:ignore[concrete-collection-parameter]` for concrete-only methods).",
                },
                mutated_mixed_dict_and_tuple_preserves_readonly_sequence => r#"
                    def maybe_insert(items: dict[str, int] | tuple[int, ...]) -> None:
                        if isinstance(items, dict):
                            items["k"] = 1
                "# => {
                    span: "dict[str, int] | tuple[int, ...]",
                    suggestion: "with `collections.abc.MutableMapping`, `collections.abc.Sequence` for in-place mutation (or suppress with `# omni:ignore[concrete-collection-parameter]` for concrete-only methods).",
                },
                escaping_list_suggests_sequence_or_downstream_mutable => r#"
                    def passthrough(items: list[int]) -> list[int]:
                        return items
                "# => {
                    span: "list[int]",
                    suggestion: "with `collections.abc.Sequence` for read-only access, or `collections.abc.MutableSequence` if mutated downstream.",
                },
                escaping_immutable_tuple_omits_mutable => r#"
                    def passthrough(items: tuple[int, ...]) -> tuple[int, ...]:
                        return items
                "# => {
                    span: "tuple[int, ...]",
                    suggestion: "with `collections.abc.Sequence` for read-only access.",
                },
                augmented_immutable_tuple_omits_mutable => r#"
                    def append_one(items: tuple[int, ...]) -> int:
                        items += (1,)
                        return len(items)
                "# => {
                    span: "tuple[int, ...]",
                    suggestion: "with `collections.abc.Sequence` for read-only access.",
                },
                isinstance_guarded_single_pass_list_suggests_iterable => r#"
                    def normalize(labels: list[str]) -> frozenset[str]:
                        if isinstance(labels, str):
                            raise TypeError("labels must be a collection")
                        return frozenset(label.lower() for label in labels)
                "# => {
                    span: "list[str]",
                    suggestion: "with `collections.abc.Iterable` (single-pass read).",
                },
                readonly_dict_suggests_mapping => r#"
                    def count_keys(mapping: dict[str, int]) -> int:
                        return len(mapping)
                "# => {
                    span: "dict[str, int]",
                    suggestion: "with `collections.abc.Mapping` (read-only access).",
                },
                readonly_mixed_list_and_set_suggests_collection_and_set => r#"
                    def count_entries(items: list[int] | set[str]) -> int:
                        return len(items)
                "# => {
                    span: "list[int] | set[str]",
                    suggestion: "with `collections.abc.Collection`, `collections.abc.Set` (read-only access).",
                },
            ],
        },
    }
);
