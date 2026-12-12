//! Flags Python function return annotations that use concrete collection types.

use crate::code_lint::ast::ParsedFile;
use crate::code_lint::ast::python::{
    AnnotationTraversalDepth, CollectionAbstraction, PythonCollectionType,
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
    summary: "Return annotation `{expression}` of `{function}` contains concrete collection type `{token}`.",
    rationale: "Returning a concrete collection type such as `list`, `dict`, `set`, `tuple`, or `frozenset` couples the signature to a specific container representation, exposes mutability for mutable containers, and forces a copy when the implementation holds another `Sequence`, `Mapping`, or `Set`.",
    suggestion: "Replace `{token}` in the return annotation of `{function}` with the `collections.abc` type that states what callers may do with the result, such as `{replacement}` for a read-only result or its `Mutable` counterpart for a result callers mutate.",
};

/// The rule's declaration.
pub const RULE: CodeRule = CodeRule {
    declaration: Declaration {
        name: RuleName("concrete-collection-return"),
        template: &TEMPLATE,
        languages: &[Language::Python],
        options: RuleOptions::code_rule(()),
        classification: Classification {
            topics: &[Topic::STATIC_TYPING],
            consensus: Consensus::Opinionated,
            impacted_quality: ImpactedQuality::Maintainability,
        },
        doc: RuleDoc {
            summary: "Flags Python function return annotations using concrete collection types such as `list`, `dict`, `set`, `tuple`, or `frozenset`.",
            what_it_does: indoc::indoc! {r"
                Flags functions and methods whose return annotation uses a concrete collection type,
                such as `-> list[str]`, `-> tuple[str, ...]`, or `-> frozenset[str]`, including
                inside covariant wrappers such as `Sequence[list[str]]`. Fixed-length tuple
                annotations (`tuple[str, int]`, `tuple[int]`, `tuple[()]`; see
                `positional-tuple-return`) and variadic class-object tuples
                (`tuple[type[Exception], ...]`) are not flagged here. Methods whose signature is
                imposed from outside, such as `@override` and `@overload` methods and most dunder
                methods, are skipped."},
            why_is_this_bad: indoc::indoc! {r"
                Returning a concrete `list`, `dict`, `set`, `tuple[T, ...]`, or `frozenset` couples
                the signature to a specific container representation—and, for `list`, `dict`, and
                `set`, exposes internal state to in-place caller mutation—locking the implementation
                into allocating that exact container even when it could otherwise return a cached
                `tuple`, a `list`, a `Sequence` view, or a parameter directly without copying.

                Choose the return type as a contract: `Sequence`, `Mapping`, or `Set` (imported as
                `AbstractSet`) for read-only results, and their `Mutable` counterparts for results
                callers are meant to mutate. The message names the read-only counterpart of the
                flagged type; it does not know how callers use the result."},
            when_to_allow: Some(indoc::indoc! {r"
                Functions that return a newly allocated mutable container for callers to mutate in
                place (such as sorting a returned `list[str]`), return a `tuple` or `frozenset`
                for hashability, or expose a public API whose runtime type-hint contract requires
                `list`, `dict`, or `set`; suppress that return annotation with
                `# omni:ignore[concrete-collection-return]` and a reason."}),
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
                    def active_tags(self) -> list[str]:
                        return self._tags
                "},
                flagged_span: "list[str]",
                fixed: indoc::indoc! {r"
                    from collections.abc import Sequence

                    def active_tags(self) -> Sequence[str]:
                        return self._tags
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
        let Some(ref return_type_node) = signature.return_type_node else {
            continue;
        };
        let matched: Vec<_> = collect_collection_types(
            return_type_node,
            AnnotationTraversalDepth::CovariantPositions,
        )
        .into_iter()
        .filter(|collection_type| collection_type.abstraction == CollectionAbstraction::Concrete)
        .collect();
        if matched.is_empty() {
            continue;
        }
        let token = PythonCollectionType::joined_paths(&matched);
        let replacement = read_only_collection_replacements(&matched);
        let expression = return_type_node.text();
        diagnostics.push(rule.diagnostic_at_node(
            path,
            return_type_node,
            &[
                ("function", &signature.name),
                ("expression", expression.as_ref()),
                ("token", &token),
                ("replacement", &replacement),
            ],
        ));
    }

    diagnostics
}

#[cfg(test)]
crate::test_utils::rule_test!(
    RULE,
    {
        Python => {
            pass: [
                abstract_return_types => r#"
                    from collections.abc import Iterable, Mapping, Sequence, Set as AbstractSet

                    def get_users() -> Sequence[str]:
                        return ["alice"]

                    def get_counts() -> Mapping[str, int]:
                        return {"a": 1}

                    def get_tags() -> AbstractSet[str]:
                        return {"v1"}

                    def stream_ids() -> Iterable[int]:
                        return [1, 2]
                "#,
                unaliased_collections_abc_set_detected => r#"
                    from collections.abc import Set

                    def get_tags() -> Set[str]:
                        return {"v1"}
                "#,
                fixed_length_tuple_return_types_exempt => r#"
                    from typing import Tuple

                    def get_pair() -> tuple[int, str]:
                        return (1, "a")

                    def get_typing_pair() -> Tuple[int, str]:
                        return (1, "a")

                    def get_single() -> tuple[int]:
                        return (1,)
                "#,
                empty_tuple_return_type_exempt => r#"
                    def get_empty() -> tuple[()]:
                        return ()
                "#,
                class_info_type_tuple_return_types_exempt => r#"
                    from typing import Type, Tuple

                    def retryable_errors() -> tuple[type[Exception], ...]:
                        return (ValueError, KeyError)

                    def legacy_errors() -> Tuple[Type[Exception], ...]:
                        return (ValueError,)
                "#,
                override_exempt => r#"
                    from typing import override

                    class Impl(Base):
                        @override
                        def keys(self) -> set[str]:
                            return set()
                "#,
                data_model_dunder_exempt => r#"
                    class Impl:
                        def __dir__(self) -> list[str]:
                            return []
                "#,
                overload_exempt => r#"
                    from typing import overload

                    @overload
                    def fetch(x: int) -> list[int]: ...
                "#,
            ],
            fail: [
                unexplained_concrete_list_return => r#"
                    def get_users() -> list[str]:
                        return ["alice"]
                "# => "list[str]",
                variable_length_tuple_return => r#"
                    def get_coords() -> tuple[int, ...]:
                        return (1, 2)
                "# => "tuple[int, ...]",
                bare_tuple_return => r#"
                    def get_coords() -> tuple:
                        return (1, 2)
                "# => "tuple",
                frozenset_return => r#"
                    def get_flags() -> frozenset[str]:
                        return frozenset()
                "# => "frozenset[str]",
                ordered_dict_return => r#"
                    from collections import OrderedDict

                    def ranking() -> OrderedDict[str, int]:
                        return OrderedDict()
                "# => "OrderedDict[str, int]",
                unqualified_typing_set_return => r#"
                    from typing import Set

                    def get_tags() -> Set[str]:
                        return {"a"}
                "# => "Set[str]",
                union_and_optional_concrete_return => r#"
                    from typing import Optional

                    def get_config() -> Optional[dict[str, int]]:
                        return None
                "# => "Optional[dict[str, int]]",
                covariant_nested_awaitable_return => r#"
                    from collections.abc import Awaitable

                    def fetch_tags() -> Awaitable[set[str]]:
                        raise NotImplementedError
                "# => "Awaitable[set[str]]",
                protocol_method_return => r#"
                    from typing import Protocol

                    class Store(Protocol):
                        def items(self) -> list[str]: ...
                "# => "list[str]",
                abc_method_return => r#"
                    import abc

                    class BaseStore(abc.ABC):
                        def items(self) -> list[str]:
                            return []
                "# => "list[str]",
                abstractmethod_return => r#"
                    import abc

                    class Base:
                        @abc.abstractmethod
                        def keys(self) -> set[str]:
                            pass
                "# => "set[str]",
            ],
        },
    }
);
