//! Flags Python function parameters annotated with abstract mutable collection types that are never mutated.

use crate::code_lint::ast::ParsedFile;
use crate::code_lint::ast::python::{
    AnnotationTraversalDepth, CollectionAbstraction, CollectionMutability, PythonCollectionType,
    PythonParameterKind, collect_collection_types, extract_function_signatures,
    summarize_parameter_usages,
};
use crate::code_lint::contract::{CodeRule, RuleTarget};
use crate::code_lint::policy::{is_exempt_from_body_usage_rules, read_only_parameter_replacements};
use crate::diagnostic::{Diagnostic, Language, RuleName, ViolationTemplate, violation_template};
use crate::rule_declaration::{
    Classification, Consensus, Declaration, Example, ImpactedQuality, Reference, RuleDoc,
    RuleOptions, Topic,
};
use std::cell::LazyCell;
use std::path::Path;

const TEMPLATE: ViolationTemplate = violation_template! {
    summary: "Parameter `{name}` of `{function}` has annotation `{expression}`, which contains mutable collection type `{token}`, but `{function}` does not appear to mutate `{name}`.",
    rationale: "Annotating a read-only parameter as `MutableSequence`, `MutableMapping`, or `MutableSet` makes its type invariant and prevents callers from passing immutable collections such as `tuple` or `MappingProxyType`.",
    suggestion: "Replace `{token}` in `{name}` with {replacement} if `{function}` is not meant to mutate `{name}`.",
};

/// The rule's declaration.
pub const RULE: CodeRule = CodeRule {
    declaration: Declaration {
        name: RuleName("mutable-collection-parameter"),
        template: &TEMPLATE,
        languages: &[Language::Python],
        options: RuleOptions::code_rule(()),
        classification: Classification {
            topics: &[Topic::STATIC_TYPING],
            consensus: Consensus::Opinionated,
            impacted_quality: ImpactedQuality::Maintainability,
        },
        doc: RuleDoc {
            summary: "Flags Python function parameters annotated with `MutableSequence`, `MutableMapping`, or `MutableSet` when the function never mutates them.",
            what_it_does: indoc::indoc! {r"
                Flags parameters annotated with an abstract mutable collection type
                (`MutableSequence`, `MutableMapping` or `MutableSet`) that the function only reads,
                never mutating, aliasing, returning or passing them to an unknown function.
                Imposed signatures (`@override`, `@overload`, most dunder methods), stub bodies,
                `@abstractmethod` declarations and `Protocol` methods are skipped. Suggests
                `Iterable`, `Collection`, or `Sequence` directly for read-only `MutableSequence`
                parameters based on body usage, and `Mapping` or `Set` for `MutableMapping` and
                `MutableSet`."},
            why_is_this_bad: indoc::indoc! {r"
                `MutableSequence`, `MutableMapping`, and `MutableSet` are invariant in their type
                arguments and require a mutable container at call sites. Requiring
                `MutableSequence[int]` when the function only iterates or indexes the parameter
                rejects `tuple[int, ...]`, `Sequence[int]`, and covariant subtypes (`list[bool]`),
                and misleads callers into expecting in-place mutation.

                Whether a function may mutate its argument is part of its contract: use `Iterable`,
                `Collection`, `Sequence`, `Mapping`, or `Set` (imported as `AbstractSet`) unless
                mutating the argument is the point of the function. The mutation check is syntactic,
                so confirm that intent before applying the suggested read-only type."},
            when_to_allow: None,
            known_problems: Some(indoc::indoc! {r"
                - A mutable type nested in another, such as `Sequence[MutableMapping[K, V]]`, is not
                  checked, because mutation of the elements is not tracked.
                - Type aliases such as `Tags: TypeAlias = MutableSet[str]` are not expanded, so
                  annotations that use them are not checked."}),
            references: &[
                Reference {
                    title: "Python collections.abc — Collections Abstract Base Classes",
                    url: "https://docs.python.org/3/library/collections.abc.html",
                },
                Reference::NAME_RESOLUTION,
            ],
            examples: &[Example {
                language: Language::Python,
                flagged: indoc::indoc! {r"
                    from collections.abc import MutableMapping

                    def summarize(counts: MutableMapping[str, int]) -> int:
                        return sum(counts.values())
                "},
                flagged_span: "MutableMapping[str, int]",
                fixed: indoc::indoc! {r"
                    from collections.abc import Mapping

                    def summarize(counts: Mapping[str, int]) -> int:
                        return sum(counts.values())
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
        if is_exempt_from_body_usage_rules(&signature) {
            continue;
        }
        let usages = LazyCell::new(|| summarize_parameter_usages(&signature));
        for parameter in &signature.parameters {
            if parameter.is_variadic() || parameter.kind == PythonParameterKind::Receiver {
                continue;
            }
            let Some(ref type_node) = parameter.type_node else {
                continue;
            };
            let matched: Vec<_> = collect_collection_types(
                type_node,
                AnnotationTraversalDepth::TransparentWrappersOnly,
            )
            .into_iter()
            .filter(|collection_type| {
                collection_type.abstraction == CollectionAbstraction::Abstract
                    && collection_type.mutability == CollectionMutability::Mutable
            })
            .collect();
            if matched.is_empty() {
                continue;
            }
            let usage = usages
                .get(parameter.name.as_str())
                .copied()
                .unwrap_or_default();
            if usage.is_mutated_or_escaping() {
                continue;
            }
            let token = PythonCollectionType::joined_paths(&matched);
            let replacement =
                read_only_parameter_replacements(&matched, usage.collection_capability());
            let expression = type_node.text();
            diagnostics.push(rule.diagnostic_at_node(
                path,
                type_node,
                &[
                    ("name", &parameter.name),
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
                mutating_sequence_methods => r#"
                    from collections.abc import MutableSequence

                    def append_item(items: MutableSequence[int]) -> None:
                        items.append(1)

                    def sort_items(items: MutableSequence[int]) -> None:
                        items.sort()
                "#,

                mutating_mapping_methods => r#"
                    from collections.abc import MutableMapping

                    def update_map(counts: MutableMapping[str, int]) -> None:
                        counts.setdefault("total", 0)
                "#,

                mutating_set_methods => r#"
                    from collections.abc import MutableSet

                    def update_tags(tags: MutableSet[str]) -> None:
                        tags.discard("draft")
                "#,

                subscript_write => r"
                    from collections.abc import MutableSequence

                    def overwrite(items: MutableSequence[int]) -> None:
                        items[0] = 1
                ",

                slice_write => r"
                    from collections.abc import MutableSequence

                    def overwrite_slice(items: MutableSequence[int]) -> None:
                        items[1:3] = [2, 3]
                ",

                subscript_augmented_write => r"
                    from collections.abc import MutableMapping

                    def increment(counts: MutableMapping[str, int]) -> None:
                        counts['hits'] += 1
                ",

                subscript_deletion => r"
                    from collections.abc import MutableSequence

                    def drop_first(items: MutableSequence[int]) -> None:
                        del items[0]
                ",

                augmented_assignment_on_parameter => r"
                    from collections.abc import MutableSequence

                    def extend_in_place(items: MutableSequence[int]) -> None:
                        items += [1]
                ",

                passed_to_unknown_function => r"
                    from collections.abc import MutableSequence

                    def delegate(items: MutableSequence[int]) -> None:
                        helper(items)
                ",

                passed_to_method_argument => r"
                    from collections.abc import MutableSequence

                    def delegate(items: MutableSequence[int]) -> None:
                        registry.register(items)
                ",

                stored_in_attribute => r"
                    from collections.abc import MutableSequence

                    class Holder:
                        def save(self, items: MutableSequence[int]) -> None:
                            self.items = items
                ",

                aliased_to_local_variable => r"
                    from collections.abc import MutableSequence

                    def fill(items: MutableSequence[int]) -> None:
                        buffer = items
                        buffer.append(1)
                ",

                stored_in_container => r"
                    from collections.abc import MutableSequence

                    def bundle(items: MutableSequence[int]) -> None:
                        batches = [items]
                        consume(batches)
                ",

                returned => r"
                    from collections.abc import MutableSequence

                    def passthrough(items: MutableSequence[int]) -> MutableSequence[int]:
                        return items
                ",

                yielded => r"
                    from collections.abc import Iterator, MutableSequence

                    def emit(items: MutableSequence[int]) -> Iterator[MutableSequence[int]]:
                        yield items
                ",

                mutated_inside_nested_closure => r"
                    from collections.abc import MutableSequence

                    def outer(items: MutableSequence[int]) -> None:
                        def inner() -> None:
                            items.append(1)
                        inner()
                ",

                shadowing_nested_def_default_captures_parameter => r"
                    from collections.abc import MutableSequence

                    def outer(items: MutableSequence[int]):
                        def inner(items=items) -> None:
                            items.append(1)
                        return inner
                ",

                ellipsis_stub_body_exempt => r#"
                    from collections.abc import MutableSequence

                    def stub_ellipsis(items: MutableSequence[int]) -> None: ...
                "#,

                pass_stub_body_exempt => r#"
                    from collections.abc import MutableSequence

                    def stub_pass(items: MutableSequence[int]) -> None:
                        """Docstring."""
                        pass
                "#,

                raise_not_implemented_stub_body_exempt => r#"
                    from collections.abc import MutableSequence

                    def stub_not_implemented(items: MutableSequence[int]) -> None:
                        raise NotImplementedError("subclass must implement")
                "#,

                protocol_class_exempt => r"
                    from typing import Protocol
                    from collections.abc import MutableSequence

                    class Sink(Protocol):
                        def handle(self, items: MutableSequence[int]) -> None:
                            print(len(items))
                ",

                override_exempt => r"
                    from typing import override
                    from collections.abc import MutableSequence

                    class Impl(Base):
                        @override
                        def handle(self, items: MutableSequence[int]) -> None:
                            print(len(items))
                ",

                abstractmethod_non_stub_body_exempt => r"
                    from abc import abstractmethod
                    from collections.abc import MutableSequence

                    class BaseSink:
                        @abstractmethod
                        def handle(self, items: MutableSequence[int]) -> None:
                            print(len(items))
                ",
            ],
            fail: [
                readonly_iteration_and_indexing => r"
                    from collections.abc import MutableSequence

                    def first_plus_sum(items: MutableSequence[int]) -> int:
                        return sum(value for value in items) + items[0]
                " => {
                    span: "MutableSequence[int]",
                    suggestion: "with `collections.abc.Sequence` if",
                },

                readonly_sequence_methods => r"
                    from collections.abc import MutableSequence

                    def inspect_sequence(items: MutableSequence[int]) -> int:
                        return items.count(1) + items.index(2)
                " => "MutableSequence[int]",

                readonly_mapping_methods => r#"
                    from collections.abc import MutableMapping

                    def inspect_mapping(counts: MutableMapping[str, int]) -> int:
                        return counts.get("a", 0) + len(counts.keys())
                "# => {
                    span: "MutableMapping[str, int]",
                    suggestion: "with `collections.abc.Mapping` if",
                },

                readonly_set_methods => r#"
                    from collections.abc import MutableSet

                    def inspect_set(tags: MutableSet[str]) -> bool:
                        return tags.isdisjoint({"skip"})
                "# => {
                    span: "MutableSet[str]",
                    suggestion: "with `collections.abc.Set` if",
                },

                single_pass_mutable_sequence_suggests_iterable => r"
                    from collections.abc import MutableSequence

                    def total(items: MutableSequence[int]) -> int:
                        return sum(items)
                " => {
                    span: "MutableSequence[int]",
                    suggestion: "with `collections.abc.Iterable` if",
                },

                sized_mutable_sequence_suggests_collection => r"
                    from collections.abc import MutableSequence

                    def count_items(items: MutableSequence[int]) -> int:
                        return len(items)
                " => {
                    span: "MutableSequence[int]",
                    suggestion: "with `collections.abc.Collection` if",
                },

                non_stub_unused_mutable_sequence_suggests_ladder => r"
                    from collections.abc import MutableSequence

                    def ignore(items: MutableSequence[int]) -> int:
                        return 0
                " => {
                    span: "MutableSequence[int]",
                    suggestion: "with `collections.abc.Iterable` (single pass), `collections.abc.Collection` (`len`/`in`/multi-pass), or `collections.abc.Sequence` (indexing) if",
                },

                safe_readonly_builtins => r"
                    from collections.abc import MutableSequence

                    def stats(items: MutableSequence[int]) -> int:
                        return (
                            len(items)
                            + max(items)
                            + min(items)
                            + sum(items)
                            + len(sorted(items))
                            + len(list(items))
                            + len(tuple(items))
                            + int(bool(items))
                            + int(any(items))
                            + int(all(items))
                        )
                " => "MutableSequence[int]",

                readonly_iteration_wrappers => r"
                    from collections.abc import MutableSequence

                    def weighted_total(items: MutableSequence[int]) -> int:
                        total = 0
                        for index, value in enumerate(reversed(items)):
                            total += index * value
                        return total
                " => "MutableSequence[int]",

                readonly_builtins_with_keyword_arguments => r"
                    from collections.abc import MutableSequence

                    def stats(items: MutableSequence[int]) -> int:
                        return (
                            sum(items, start=0)
                            + len(sorted(items, reverse=True))
                            + len(list(enumerate(items, start=1)))
                        )
                " => "MutableSequence[int]",

                readonly_mapping_and_filtering_builtins => r"
                    from collections.abc import MutableSequence

                    def index(pairs: MutableSequence[tuple[str, int]]) -> int:
                        return len(dict(pairs)) + len(list(map(str, pairs))) + len(list(filter(None, pairs)))
                " => "MutableSequence[tuple[str, int]]",

                equality_comparison_is_readonly => r"
                    from collections.abc import MutableSequence

                    def same(items: MutableSequence[int], other: object) -> bool:
                        return items == other or items != other
                " => "MutableSequence[int]",

                // Mutating `rows[0]` mutates an element, not the outer container.
                nested_element_mutation_flags_outer => r"
                    from collections.abc import MutableSequence

                    def append_to_first_row(rows: MutableSequence[list[int]]) -> None:
                        rows[0].append(1)
                " => "MutableSequence[list[int]]",

                shadowed_inner_parameter_still_flags_outer => r"
                    from collections.abc import MutableSequence

                    def outer(items: MutableSequence[int]) -> int:
                        def inner(items: MutableSequence[int]) -> None:
                            items.append(1)
                        return len(items)
                " => "MutableSequence[int]",

                abc_concrete_default_method_flagged => r"
                    import abc
                    from collections.abc import MutableSequence

                    class BaseSink(abc.ABC):
                        def summarize(self, items: MutableSequence[int]) -> int:
                            return len(items)
                " => "MutableSequence[int]",
            ]
        }
    }
);
