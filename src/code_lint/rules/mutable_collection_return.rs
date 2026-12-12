//! Flags Python function return annotations that use abstract mutable collection types no caller in the file mutates.

use crate::code_lint::ast::ParsedFile;
use crate::code_lint::ast::python::{
    AnnotationTraversalDepth, CollectionAbstraction, CollectionMutability, PythonCollectionType,
    collect_collection_types, collect_locally_mutated_return_functions,
    extract_function_signatures,
};
use crate::code_lint::contract::{CodeRule, RuleTarget};
use crate::code_lint::policy::read_only_collection_replacements;
use crate::diagnostic::{Diagnostic, Language, RuleName, ViolationTemplate, violation_template};
use crate::rule_declaration::{
    Classification, Consensus, Declaration, EnforcementMode, Example, ImpactedQuality,
    LanguageDefaults, Reference, RuleDoc, RuleOptions, Topic,
};
use std::path::Path;

const TEMPLATE: ViolationTemplate = violation_template! {
    summary: "Return annotation `{expression}` of `{function}` contains mutable collection type `{token}`, but no caller in this file mutates the result.",
    rationale: "Returning `MutableSequence`, `MutableMapping`, or `MutableSet` exposes mutability across the boundary and prevents returning immutable collections (`tuple`, `MappingProxyType`) or read-only parameter views directly.",
    suggestion: "Replace `{token}` in the return annotation of `{function}` with `{replacement}` if callers outside this file are not meant to mutate the result either.",
};

/// The rule's declaration.
pub const RULE: CodeRule = CodeRule {
    declaration: Declaration {
        name: RuleName("mutable-collection-return"),
        template: &TEMPLATE,
        languages: &[Language::Python],
        options: RuleOptions {
            enforcement_mode: Some(LanguageDefaults::new(
                EnforcementMode::RequireExplanation,
                &[],
            )),
            options: (),
        },
        classification: Classification {
            topics: &[Topic::STATIC_TYPING],
            consensus: Consensus::Opinionated,
            impacted_quality: ImpactedQuality::Maintainability,
        },
        doc: RuleDoc {
            summary: "Flags Python function return annotations using `MutableSequence`, `MutableMapping`, or `MutableSet` when no caller in the file mutates the result.",
            what_it_does: indoc::indoc! {r"
                Flags functions and methods whose return annotation is an abstract mutable
                collection type (`MutableSequence`, `MutableMapping` or `MutableSet`) when no caller
                in the same file mutates the result in place, as in `make_buffer().append(x)`.
                Methods whose signature is imposed from outside, such as `@override` and
                `@overload` methods and most dunder methods, are skipped."},
            why_is_this_bad: indoc::indoc! {r"
                Returning `MutableSequence`, `MutableMapping`, or `MutableSet` invites callers to
                mutate the returned collection in place and forces the implementation to allocate or
                return a mutable container, preventing zero-copy returns of `tuple`, `frozenset`, or
                read-only `Sequence` / `Mapping` inputs.

                A mutable return type is a contract that callers may mutate the result, so it is a
                deliberate choice; otherwise use `Sequence`, `Mapping`, or `Set` (imported as
                `AbstractSet`)."},
            when_to_allow: Some(indoc::indoc! {r"
                Factory or builder functions whose contract is to return a fresh `MutableSequence`,
                `MutableMapping`, or `MutableSet` that callers in other modules enrich or mutate in
                place."}),
            known_problems: Some(indoc::indoc! {r"
                - Callers are matched by function name only, so mutating the result of
                  `config.get(...)` also exempts an unrelated function named `get`.
                - Only callers in the same file are seen, so a result mutated only elsewhere is
                  flagged.
                - A mutable type nested in another, such as `Awaitable[MutableSet[str]]`, is not
                  checked.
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
                    from collections.abc import MutableSequence

                    def active_tags(self) -> MutableSequence[str]:
                        return self._tags
                "},
                flagged_span: "MutableSequence[str]",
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
    let locally_mutated = collect_locally_mutated_return_functions(file);
    let mut diagnostics = Vec::new();

    for signature in extract_function_signatures(file) {
        if signature.has_imposed_signature() || locally_mutated.contains(signature.name.as_str()) {
            continue;
        }
        let Some(ref return_type_node) = signature.return_type_node else {
            continue;
        };
        let matched: Vec<_> = collect_collection_types(
            return_type_node,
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
                readonly_abstract_return_types => r#"
                    from collections.abc import Mapping, Sequence, Set as AbstractSet

                    def get_items() -> Sequence[str]:
                        return ["a"]

                    def get_counts() -> Mapping[str, int]:
                        return {"a": 1}

                    def get_tags() -> AbstractSet[str]:
                        return {"v1"}
                "#,
                locally_mutated_via_chained_call => r#"
                    from collections.abc import MutableSequence

                    def make_buffer() -> MutableSequence[str]:
                        return []

                    def build() -> None:
                        make_buffer().append("ready")
                "#,
                locally_mutated_via_assigned_variable => r#"
                    from collections.abc import MutableMapping, MutableSequence

                    class Builder:
                        def create_items(self) -> MutableSequence[int]:
                            return []

                        def create_map(self) -> MutableMapping[str, int]:
                            return {}

                        def run(self) -> None:
                            items = self.create_items()
                            items.extend([1, 2])
                            mapping = self.create_map()
                            mapping["count"] = 2
                "#,
                override_exempt => r#"
                    from collections.abc import MutableSequence
                    from typing import override

                    class Impl(Base):
                        @override
                        def items(self) -> MutableSequence[str]:
                            return []
                "#,
                overload_exempt => r#"
                    from collections.abc import MutableSequence
                    from typing import overload

                    @overload
                    def fetch(x: int) -> MutableSequence[int]: ...
                "#,
                locally_mutated_via_walrus_binding => r#"
                    from collections.abc import MutableSequence

                    def make_buffer() -> MutableSequence[str]:
                        return []

                    def build() -> None:
                        if (buffer := make_buffer()) is not None:
                            buffer.append("ready")
                "#,
                nested_mutable_type_not_checked => r#"
                    from collections.abc import Awaitable, MutableSet

                    def async_tags() -> Awaitable[MutableSet[str]]:
                        raise NotImplementedError
                "#,
                known_gap_same_named_callee_exempts_function => r#"
                    from collections.abc import MutableSequence

                    def get() -> MutableSequence[str]:
                        return []

                    def configure(config) -> None:
                        config.get("plugins").append("core")
                "#,
            ],
            fail: [
                unexplained_mutable_sequence_return => r#"
                    from collections.abc import MutableSequence

                    def get_users() -> MutableSequence[str]:
                        return ["alice"]
                "# => "MutableSequence[str]",
                readonly_local_caller_still_flags_mutable_return => r#"
                    from collections.abc import MutableMapping

                    def get_counts() -> MutableMapping[str, int]:
                        return {"a": 1}

                    def total() -> int:
                        counts = get_counts()
                        return counts.get("a", 0)
                "# => "MutableMapping[str, int]",
                binding_in_another_function_does_not_exempt_callee => r#"
                    from collections.abc import MutableMapping, MutableSequence

                    def make_a() -> MutableSequence[int]:
                        return []

                    def make_b() -> MutableMapping[str, int]:
                        return {}

                    def fill() -> None:
                        buffer = make_a()
                        buffer.append(1)

                    def read() -> int:
                        buffer = make_b()
                        return len(buffer)
                "# => "MutableMapping[str, int]",
                optional_mutable_set_return => r#"
                    from collections.abc import MutableSet
                    from typing import Optional

                    def maybe_tags() -> Optional[MutableSet[str]]:
                        return None
                "# => "Optional[MutableSet[str]]",
                protocol_method_mutable_return => r#"
                    from collections.abc import MutableSequence
                    from typing import Protocol

                    class Sink(Protocol):
                        def buffer(self) -> MutableSequence[str]: ...
                "# => "MutableSequence[str]",
                abc_method_mutable_return => r#"
                    import abc
                    from collections.abc import MutableSequence

                    class BaseSink(abc.ABC):
                        def buffer(self) -> MutableSequence[str]:
                            return []
                "# => "MutableSequence[str]",
                abstractmethod_mutable_return => r#"
                    import abc
                    from collections.abc import MutableSequence

                    class Base:
                        @abc.abstractmethod
                        def items(self) -> MutableSequence[str]:
                            pass
                "# => "MutableSequence[str]",
            ],
        },
    }
);
