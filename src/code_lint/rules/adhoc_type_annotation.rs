//! Flags type annotations matching project-configured composite type patterns.
//!
//! Design: `docs/dev/banned_type_annotations/03_design.md`.

use crate::code_lint::ast::ParsedFile;
use crate::code_lint::contract::{CodeRule, RuleTarget};
use crate::code_lint::semantic::find_banned_type_annotations;
use crate::diagnostic::{Diagnostic, Language, RuleName, ViolationTemplate, violation_template};
use crate::rule_declaration::{
    Classification, Consensus, Declaration, Example, FilterListDefaults, ImpactedQuality, ListKind,
    ListOption, Reference, RuleDoc, RuleOptions, Topic,
};
use std::collections::HashSet;
use std::path::Path;

const BANNED: ListOption = ListOption {
    kind: ListKind::Deny,
    doc: "Type annotation patterns flagged when used, optionally followed by `=> <replacement>`.",
    default: FilterListDefaults {
        base: &[],
        extend: &[],
        remove: &[],
    },
};

const TEMPLATE: ViolationTemplate = violation_template! {
    summary: "Type annotation `{expression}` uses `{token}`.",
    rationale: "An ad-hoc composite type annotation couples signatures and fields to a raw representation instead of the domain type or protocol meant for that contract.",
    suggestion: "Replace `{token}` in `{expression}` with {replacement}.",
};

/// The rule's declaration.
pub const RULE: CodeRule<ListOption> = CodeRule {
    declaration: Declaration {
        name: RuleName("adhoc-type-annotation"),
        template: &TEMPLATE,
        languages: &[Language::Python, Language::Rust],
        options: RuleOptions::code_rule(BANNED),
        classification: Classification {
            topics: &[Topic::STATIC_TYPING],
            consensus: Consensus::Opinionated,
            impacted_quality: ImpactedQuality::Maintainability,
        },
        doc: RuleDoc {
            summary: "Flags type annotations matching project-configured composite type patterns.",
            what_it_does: indoc::indoc! {r#"
                Flags parameter, return, class/struct/enum field, and explicit type-alias
                (`TypeAlias`, PEP 695 `type`, Rust `type`) annotations (and their nested type
                arguments) that match any configured pattern in `banned` or `extend-banned`.

                Each entry has the form `"<pattern>"` or `"<pattern> => <replacement>"`, such as
                `"tuple[Width, Height] => Dimensions"`,
                `"Generator[_, None, None] => collections.abc.Iterator"`, or
                `"(Width, Height) => Dimensions"`. Patterns are matched structurally: `_` matches
                any single type argument, `...` matches a literal ellipsis in variadic
                `tuple[T, ...]` or `Callable[..., R]` annotations, unions (`A | B`, `Optional[A]`,
                `Union[A, B]`) match regardless of branch order, and type constructors are resolved
                through the file's imports.

                Signatures imposed from outside are skipped: Python `@override`, `@overload`,
                fixtures, `@register`, property setters, data-model dunders other than `__init__`,
                `__new__` and `__call__`, and Rust trait-implementation methods and associated
                types."#},
            why_is_this_bad: indoc::indoc! {r"
                Recurring composite annotations such as `tuple[Width, Height]` or
                `Generator[T, None, None]` encode a domain concept or protocol by repeating its
                raw structural pieces across signatures. Naming the domain record (`Dimensions`) or
                narrower protocol (`Iterator[T]`) in one place makes signatures self-documenting
                and lets the representation evolve without updating every annotation."},
            when_to_allow: Some(indoc::indoc! {r"
                Prefer a nominal type (`struct`, `NamedTuple`, frozen dataclass, or `Protocol`)
                over a type alias for a banned composite shape. When the intended replacement is
                genuinely a single centralized type alias (such as
                `type ResponseFactory = Callable[..., httpx.Response]` or
                `pub type AppResult<T> = Result<T, AppError>;`), suppress that single definition
                with `omni:ignore[adhoc-type-annotation] -- <reason>`."}),
            known_problems: Some(indoc::indoc! {r"
                Type aliases are not expanded at use sites, and unannotated Python alias
                assignments (`Pair = tuple[Width, Height]`) are not recognized as type aliases."}),
            references: &[Reference::NAME_RESOLUTION],
            examples: &[
                Example {
                    language: Language::Python,
                    flagged: indoc::indoc! {r"
                        def resize(canvas: Canvas, target: tuple[Width, Height]) -> None:
                            canvas.apply(target)
                    "},
                    flagged_span: "tuple[Width, Height]",
                    fixed: indoc::indoc! {r"
                        def resize(canvas: Canvas, target: Dimensions) -> None:
                            canvas.apply(target)
                    "},
                },
                Example {
                    language: Language::Rust,
                    flagged: indoc::indoc! {r"
                        fn resize(canvas: &mut Canvas, target: (Width, Height)) {
                            canvas.apply(target);
                        }
                    "},
                    flagged_span: "(Width, Height)",
                    fixed: indoc::indoc! {r"
                        fn resize(canvas: &mut Canvas, target: Dimensions) {
                            canvas.apply(target);
                        }
                    "},
                },
            ],
        },
    },
    target: RuleTarget::SourceOnly,
    check: check_file,
};

const EXPRESSION: &str = "expression";
const TOKEN: &str = "token";
const REPLACEMENT: &str = "replacement";

fn check_file(
    rule: &CodeRule<ListOption>,
    path: &Path,
    file: &ParsedFile,
    banned: &HashSet<String>,
) -> Vec<Diagnostic> {
    find_banned_type_annotations(file, banned)
        .into_iter()
        .map(|matched| {
            rule.diagnostic_at_node(
                path,
                &matched.node,
                &[
                    (EXPRESSION, &matched.expression),
                    (TOKEN, &matched.token),
                    (REPLACEMENT, &matched.replacement),
                ],
            )
        })
        .collect()
}

#[cfg(test)]
crate::test_utils::rule_test!(
    RULE,
    banned: &[
        "tuple[Width, Height] => Dimensions",
        "tuple[Bound | None, Bound | None] => ValueRange",
        "tuple[Segment, ...] => RoutePath",
        "dict[str, object] => TypedDict",
        "Callable[..., httpx.Response] => ResponseFactory",
        "Callable[[int, str], bool] => Predicate",
        "Callable[[], None] => Thunk",
        "tuple[()] => EmptyRecord",
        "Generator[_, None, None] => collections.abc.Iterator",
        "(Width, Height) => Dimensions",
        "(Option<Bound>, Option<Bound>) => ValueRange",
        "Result<_, String> => AppError",
    ],
    {
        Python => {
            pass: [
                domain_types_used => r"
                    from collections.abc import Iterator

                    def resize(canvas: Canvas, target: Dimensions) -> Iterator[int]:
                        return canvas.apply(target)
                ",
                different_tuple_element_types => r"
                    def scale(factors: tuple[float, float]) -> None:
                        pass
                ",
                fixed_length_segment_tuple_exempt => r"
                    def pair_segments(pair: tuple[Segment, Segment]) -> None:
                        pass
                ",
                unbanned_generator_send_type => r"
                    from collections.abc import Generator

                    def stream() -> Generator[int, str, bool]:
                        raise NotImplementedError
                ",
                override_method_exempt => r"
                    from typing import override

                    class SubCanvas(Canvas):
                        @override
                        def resize(self, target: tuple[Width, Height]) -> None:
                            pass
                ",
                local_variable_annotation_exempt => r"
                    def compute() -> None:
                        target: tuple[Width, Height] = (Width(1), Height(2))
                ",
                annotated_metadata_ignored => r"
                    from typing import Annotated

                    def resize(width: Annotated[int, tuple[Width, Height]]) -> None:
                        pass
                ",
                local_class_shadowing_stdlib_generator_exempt => r"
                    class Generator:
                        pass

                    def run(stream: Generator[int, None, None]) -> None:
                        pass
                ",
                unrelated_response_module_exempt => r"
                    from collections.abc import Callable
                    import urllib.response

                    class Client:
                        factory: Callable[..., urllib.response.Response]
                ",
                callable_different_param_arity_exempt => r"
                    from collections.abc import Callable

                    def apply(check: Callable[[int], bool]) -> None:
                        pass
                ",
                non_empty_tuple_exempt_from_empty_tuple_pattern => r"
                    def single_flag() -> tuple[bool]:
                        return (True,)
                ",
                unannotated_alias_assignment_exempt => r"
                    Size = tuple[Width, Height]
                ",
                local_shadowed_type_alias_exempt => r"
                    class TypeAlias:
                        pass

                    Size: TypeAlias = tuple[Width, Height]
                ",
            ],
            fail: [
                dimensions_tuple_parameter => r"
                    def resize(canvas: Canvas, target: tuple[Width, Height]) -> None:
                        canvas.apply(target)
                " => "tuple[Width, Height]",
                typing_tuple_dimensions_return => r"
                    from typing import Tuple

                    def measure() -> Tuple[Width, Height]:
                        return Width(1), Height(2)
                " => "Tuple[Width, Height]",
                value_range_reversed_union_order_attribute => r"
                    class Axis:
                        bounds: tuple[None | Bound, Bound | None]
                " => "tuple[None | Bound, Bound | None]",
                value_range_typing_optional_return => r"
                    from typing import Optional, Tuple

                    def axis_bounds() -> Tuple[Optional[Bound], Optional[Bound]]:
                        return None, None
                " => "Tuple[Optional[Bound], Optional[Bound]]",
                variadic_segment_tuple_return => r"
                    def split_route() -> tuple[Segment, ...]:
                        raise NotImplementedError
                " => "tuple[Segment, ...]",
                untyped_string_dict_parameter => r"
                    def configure(settings: dict[str, object]) -> None:
                        pass
                " => "dict[str, object]",
                callable_ellipsis_qualified_return_attribute => r"
                    from collections.abc import Callable
                    from httpx import Response

                    class Client:
                        factory: Callable[..., Response]
                " => "Callable[..., Response]",
                generator_yield_only_wildcard_return => r"
                    from collections.abc import Generator

                    def iter_chunks() -> Generator[bytes, None, None]:
                        raise NotImplementedError
                " => "Generator[bytes, None, None]",
                qualified_collections_abc_generator_parameter => r"
                    import collections.abc

                    def consume(stream: collections.abc.Generator[int, None, None]) -> None:
                        pass
                " => "collections.abc.Generator[int, None, None]",
                nested_inside_list_parameter => r"
                    def batch_resize(targets: list[tuple[Width, Height]]) -> None:
                        pass
                " => "tuple[Width, Height]",
                instance_attribute_in_method => r"
                    class Window:
                        def __init__(self, width: Width, height: Height) -> None:
                            self.size: tuple[Width, Height] = (width, height)
                " => "tuple[Width, Height]",
                annotated_wrapped_tuple_parameter => r#"
                    from typing import Annotated

                    def resize(target: Annotated[tuple[Width, Height], "px"]) -> None:
                        pass
                "# => "tuple[Width, Height]",
                callable_bracketed_params_parameter => r"
                    from collections.abc import Callable

                    def filter_rows(predicate: Callable[[int, str], bool]) -> None:
                        pass
                " => "Callable[[int, str], bool]",
                callable_empty_params_attribute => r"
                    from collections.abc import Callable

                    class Worker:
                        on_stop: Callable[[], None]
                " => "Callable[[], None]",
                empty_tuple_return => r"
                    def empty_record() -> tuple[()]:
                        return ()
                " => "tuple[()]",
                pep613_type_alias => r"
                    from typing import TypeAlias

                    Dimensions: TypeAlias = tuple[Width, Height]
                " => "tuple[Width, Height]",
                pep695_type_alias => r"
                    type Dimensions = tuple[Width, Height]
                " => "tuple[Width, Height]",
                pep695_generic_type_alias => r"
                    type Sized[T] = tuple[Width, Height]
                " => "tuple[Width, Height]",
                annotated_type_alias => r#"
                    from typing import Annotated, TypeAlias

                    Dimensions: TypeAlias = Annotated[tuple[Width, Height], "px"]
                "# => "tuple[Width, Height]",
                class_scoped_type_alias => r"
                    from typing import TypeAlias

                    class Window:
                        Size: TypeAlias = tuple[Width, Height]
                " => "tuple[Width, Height]",
                type_checking_block_type_alias => r"
                    from typing import TYPE_CHECKING, TypeAlias

                    if TYPE_CHECKING:
                        Size: TypeAlias = tuple[Width, Height]
                " => "tuple[Width, Height]",
                nested_banned_tuple_inside_type_alias => r"
                    from typing import TypeAlias

                    Dimensions: TypeAlias = list[tuple[Width, Height]]
                " => "tuple[Width, Height]",
                protocol_class_attribute => r"
                    from typing import Protocol

                    class Resizable(Protocol):
                        size: tuple[Width, Height]
                " => "tuple[Width, Height]",
                protocol_method_parameter => r"
                    from typing import Protocol

                    class Resizable(Protocol):
                        def resize(self, target: tuple[Width, Height]) -> None: ...
                " => "tuple[Width, Height]",
                abc_method_return => r"
                    from abc import ABC

                    class BaseCanvas(ABC):
                        def measure(self) -> tuple[Width, Height]:
                            raise NotImplementedError
                " => "tuple[Width, Height]",
                abstractmethod_parameter => r"
                    from abc import abstractmethod

                    class BaseCanvas:
                        @abstractmethod
                        def resize(self, target: tuple[Width, Height]) -> None: ...
                " => "tuple[Width, Height]",
            ],
        },
        Rust => {
            pass: [
                domain_structs_used => r"
                    fn resize(canvas: &mut Canvas, target: Dimensions) {
                        canvas.apply(target);
                    }
                ",
                different_tuple_types => r"
                    fn scale(factors: (f64, f64)) -> f64 {
                        factors.0 * factors.1
                    }
                ",
                typed_error_result_exempt => r"
                    fn load() -> Result<Config, AppError> {
                        todo!()
                    }
                ",
                trait_impl_exempt => r"
                    impl Resizable for Canvas {
                        fn resize(&mut self, target: (Width, Height)) {}
                    }
                ",
                inline_test_exempt => r"
                    #[cfg(test)]
                    mod inline_tests {
                        fn helper(target: (Width, Height)) {}
                    }
                ",
                local_let_binding_exempt => r"
                    fn compute(w: Width, h: Height) {
                        let target: (Width, Height) = (w, h);
                    }
                ",
                trait_impl_associated_type_exempt => r"
                    impl Sizable for Window {
                        type Size = (Width, Height);
                    }
                ",
                inline_test_type_alias_exempt => r"
                    #[cfg(test)]
                    mod inline_tests {
                        type Size = (Width, Height);
                    }
                ",
            ],
            fail: [
                dimensions_tuple_parameter => r"
                    fn resize(canvas: &mut Canvas, target: (Width, Height)) {
                        canvas.apply(target);
                    }
                " => "(Width, Height)",
                dimensions_tuple_return => r"
                    fn measure() -> (Width, Height) {
                        (Width(1), Height(2))
                    }
                " => "(Width, Height)",
                dimensions_tuple_struct_field => r"
                    struct Window {
                        size: (Width, Height),
                    }
                " => "(Width, Height)",
                value_range_option_tuple_return => r"
                    fn axis_bounds() -> (Option<Bound>, Option<Bound>) {
                        (None, None)
                    }
                " => "(Option<Bound>, Option<Bound>)",
                string_error_result_return => r"
                    fn load() -> Result<Config, String> {
                        todo!()
                    }
                " => "Result<Config, String>",
                nested_vec_of_dimensions_parameter => r"
                    fn batch_resize(targets: Vec<(Width, Height)>) {
                        let _ = targets;
                    }
                " => "(Width, Height)",
                enum_variant_dimensions_field => r"
                    enum Event {
                        Resized { size: (Width, Height) },
                    }
                " => "(Width, Height)",
                type_alias => r"
                    type Dimensions = (Width, Height);
                " => "(Width, Height)",
                generic_type_alias => r"
                    type AppResult<T> = Result<T, String>;
                " => "Result<T, String>",
                nested_banned_tuple_inside_type_alias => r"
                    type Dimensions = Vec<(Width, Height)>;
                " => "(Width, Height)",
                nested_banned_tuple_inside_local_generic_struct => r"
                    struct Envelope<T>(T);

                    type BoxSize = Envelope<(Width, Height)>;
                " => "(Width, Height)",
                nested_banned_tuple_inside_qualifier_segment => r"
                    type BoxSize = Outer<(Width, Height)>::Assoc;
                " => "(Width, Height)",
                trait_default_associated_type => r"
                    trait Sizable {
                        type Size = (Width, Height);
                    }
                " => "(Width, Height)",
                trait_method_parameter => r"
                    trait Resizable {
                        fn resize(&mut self, target: (Width, Height));
                    }
                " => "(Width, Height)",
                trait_method_return => r"
                    trait Resizable {
                        fn measure(&self) -> (Width, Height);
                    }
                " => "(Width, Height)",
            ],
        },
    }
);
