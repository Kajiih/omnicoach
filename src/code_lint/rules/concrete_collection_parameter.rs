//! Flags Python function parameters annotated with concrete collection types.
//!
//! Python-only because Rust's `clippy::ptr_arg` (`&Vec<T>`, `&String`, `&PathBuf`) and borrow
//! checker already enforce the Rust equivalent with compiler type resolution. Note that
//! `collections.abc.Set` (`AbstractSet`) provides set operators (`|`, `&`, `-`, `^`, `<=`) and
//! `isdisjoint`, rather than named methods like `.union()` or `.intersection()`.

use crate::code_lint::ast::ParsedFile;
use crate::code_lint::ast::python::{
    AnnotationTraversalDepth, CollectionAbstraction, PythonCollectionType, PythonParameterKind,
    collect_collection_types, extract_function_signatures,
};
use crate::code_lint::contract::{CodeRule, RuleTarget};
use crate::code_lint::policy::read_only_collection_replacements;
use crate::diagnostic::{Diagnostic, Language, RuleName, ViolationTemplate, violation_template};
use crate::rule_declaration::{
    Classification, Consensus, Declaration, Example, ImpactedQuality, Reference, RuleDoc,
    RuleOptions, Topic,
};
use std::path::Path;

const TEMPLATE: ViolationTemplate = violation_template! {
    summary: "Parameter `{name}` of `{function}` has annotation `{expression}`, which contains concrete collection type `{token}`.",
    rationale: "Concrete collection types such as `list`, `dict`, `set`, `tuple`, and `frozenset` require that exact container at call sites—and mutable containers are invariant in their type arguments—rejecting compatible `Sequence`, `Mapping`, or `Set` inputs.",
    suggestion: "Replace `{token}` in `{name}` with the most general `collections.abc` type that supports every operation `{function}` performs on `{name}`, such as `{replacement}` for read-only access or its `Mutable` counterpart for in-place mutation.",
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
                their `Mutable` counterparts for in-place mutation. The message names the read-only
                counterpart of the flagged type as a starting point; it does not inspect how the
                parameter is used."},
            when_to_allow: Some(indoc::indoc! {r"
                Functions that mutate a concrete container in place using methods not on
                `MutableSequence`, `MutableMapping`, or `MutableSet` (such as `list.sort`), or public
                APIs whose callers or runtime type-hint inspections require an exact concrete type
                (`list[str]`); suppress that parameter with
                `# omni:ignore[concrete-collection-parameter]` and a reason."}),
            known_problems: Some(indoc::indoc! {r"
                Type aliases such as `Names: TypeAlias = list[str]` are not expanded, so annotations
                that use them are not checked."}),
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
        for param in &signature.parameters {
            if param.is_variadic() || param.kind == PythonParameterKind::Receiver {
                continue;
            }
            let Some(ref type_node) = param.type_node else {
                continue;
            };
            let matched: Vec<_> =
                collect_collection_types(type_node, AnnotationTraversalDepth::CovariantPositions)
                    .into_iter()
                    .filter(|collection_type| {
                        collection_type.abstraction == CollectionAbstraction::Concrete
                    })
                    .collect();
            if matched.is_empty() {
                continue;
            }
            let token = PythonCollectionType::joined_paths(&matched);
            let replacement = read_only_collection_replacements(&matched);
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
                "# => "Mapping[str, list[int]]",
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
            ],
        },
    }
);
