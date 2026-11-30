//! Bans dynamic runtime attribute reflection (`getattr`, `hasattr`, `setattr`, `delattr`).

use crate::code_lint::ast::ParsedFile;
use crate::code_lint::ast::python::collect_frozen_dataclass_field_init_spans;
use crate::code_lint::contract::{CodeRule, RuleTarget};
use crate::diagnostic::{
    Diagnostic, Language, RuleName, SourceSpan, ViolationTemplate, violation_template,
};
use crate::rule_declaration::{
    Classification, Consensus, Declaration, Example, FilterListDefaults, ImpactedQuality, ListKind,
    ListOption, Reference, RuleDoc, RuleOptions, Topic,
};
use std::cell::LazyCell;
use std::collections::HashSet;
use std::path::Path;

const BANNED: ListOption = ListOption {
    kind: ListKind::Deny,
    doc: "Reflection functions flagged when called.",
    default: FilterListDefaults {
        base: &[
            "getattr",
            "hasattr",
            "setattr",
            "delattr",
            "vars",
            "builtins.getattr",
            "builtins.hasattr",
            "builtins.setattr",
            "builtins.delattr",
            "builtins.vars",
            "object.__setattr__",
            "object.__getattribute__",
            "object.__delattr__",
            "type.__setattr__",
            "builtins.object.__setattr__",
            "builtins.object.__getattribute__",
            "builtins.object.__delattr__",
            "builtins.type.__setattr__",
        ],
        extend: &[],
        remove: &[],
    },
};

const TEMPLATE: ViolationTemplate = violation_template! {
    summary: "An attribute is accessed dynamically with `{callee}()`.",
    rationale: "Runtime reflection erases the attribute's static type to `Any`, hides the reference from refactoring tools, and `hasattr` can swallow exceptions raised by properties.",
    suggestion: "Access the attribute directly on a typed object, use a `Mapping` lookup (`dict.get`), or define a structural `Protocol`.",
};

/// The rule's declaration.
pub const RULE: CodeRule<ListOption> = CodeRule {
    declaration: Declaration {
        name: RuleName("dynamic-attribute-access"),
        template: &TEMPLATE,
        languages: &[Language::Python],
        options: RuleOptions::code_rule(BANNED),
        classification: Classification {
            topics: &[Topic::TYPE_CHECKER_BYPASS],
            consensus: Consensus::Opinionated,
            impacted_quality: ImpactedQuality::Reliability,
        },
        doc: RuleDoc {
            summary: "Flags `getattr`, `hasattr`, `setattr` and `delattr` calls in Python.",
            what_it_does: indoc::indoc! {r#"
                Flags calls to the built-in reflection functions and dunder equivalents, such as
                `getattr(service, "timeout")`, `hasattr(record, field_name)`, `vars(service)`, or
                `object.__setattr__(self, "replies", [])`.

                `object.__setattr__(self, "<field>", value)` directly inside `__post_init__` or
                `__init__` of a `@dataclass(frozen=True)` (or an undecorated in-file subclass that
                inherits frozen assignment) targeting a declared field of that class or an in-file
                ancestor dataclass is skipped, because normal attribute assignment raises
                `FrozenInstanceError`."#},
            why_is_this_bad: indoc::indoc! {r#"
                These functions take the attribute name as a runtime string. The type checker cannot
                verify that the attribute exists and usually types the result as `Any`; renaming
                tools and "find references" miss the access; a typo fails only at runtime. `hasattr`
                also returns `False` when a property raises `AttributeError` internally, which hides
                the real bug.

                Access attributes directly on a typed object. For data keyed by runtime strings, use
                a `dict` or `Mapping`; to accept several types that share attributes, declare a
                `Protocol`."#},
            when_to_allow: Some(indoc::indoc! {r"
                Dynamic plugin, RPC, or command dispatch where the attribute or method name comes
                from a runtime string and the target object cannot be represented by a static
                `Protocol` or `Mapping`."}),
            known_problems: Some(indoc::indoc! {r"
                Fields inherited from a `@dataclass(frozen=True)` defined in another module are not
                resolved in single-file analysis, so `object.__setattr__` targeting an imported base
                field inside a subclass's `__post_init__` or `__init__` is still flagged."}),
            references: &[
                Reference {
                    title: "Python docs: built-in getattr",
                    url: "https://docs.python.org/3/library/functions.html#getattr",
                },
                Reference {
                    title: "Python docs: dataclasses — Frozen instances",
                    url: "https://docs.python.org/3/library/dataclasses.html#frozen-instances",
                },
                Reference::NAME_RESOLUTION,
            ],
            examples: &[Example {
                language: Language::Python,
                flagged: indoc::indoc! {r"
                    def is_feature_enabled(flags: FeatureFlags, feature: str) -> bool:
                        return getattr(flags, feature, False)
                "},
                flagged_span: "getattr(flags, feature, False)",
                fixed: indoc::indoc! {r"
                    def is_feature_enabled(flags: Mapping[str, bool], feature: str) -> bool:
                        return flags.get(feature, False)
                "},
            }],
        },
    },
    target: RuleTarget::All,
    check: check_file,
};

fn check_file(
    rule: &CodeRule<ListOption>,
    path: &Path,
    file: &ParsedFile,
    banned_functions: &HashSet<String>,
) -> Vec<Diagnostic> {
    let frozen_field_inits = LazyCell::new(|| {
        collect_frozen_dataclass_field_init_spans(file)
            .into_iter()
            .collect::<HashSet<SourceSpan>>()
    });
    rule.check_banned_calls_where(path, file, banned_functions, |matched| {
        if !matched.callee.ends_with(".__setattr__") {
            return true;
        }
        !frozen_field_inits.contains(&matched.node.span())
    })
}

#[cfg(test)]
crate::test_utils::rule_test!(
    RULE,
    {
        Python => {
            pass: [
                direct_attribute_access => r#"
                    value = service.timeout
                "#,
                dict_lookup => r#"
                    email = data.get("email")
                "#,
                custom_receiver_getattr => r#"
                    registry.getattr("key")
                "#,
                custom_receiver_setattr => r#"
                    registry.setattr("key", 1)
                "#,
                custom_receiver_hasattr => r#"
                    registry.hasattr("key")
                "#,
                custom_receiver_delattr => r#"
                    registry.delattr("key")
                "#,
                frozen_dataclass_post_init_defensive_collection_freeze => r#"
                    from collections.abc import Mapping, Sequence
                    from dataclasses import dataclass
                    from types import MappingProxyType

                    @dataclass(frozen=True, slots=True)
                    class OrderBasket:
                        legs: Sequence[str]
                        quantities_by_contract: Mapping[str, float]

                        def __post_init__(self) -> None:
                            object.__setattr__(self, "legs", tuple(self.legs))
                            object.__setattr__(
                                self,
                                "quantities_by_contract",
                                MappingProxyType(dict(self.quantities_by_contract)),
                            )
                "#,
                frozen_dataclass_post_init_derived_field => r#"
                    from dataclasses import dataclass, field

                    @dataclass(frozen=True, slots=True)
                    class Rectangle:
                        width: float
                        height: float
                        area: float = field(init=False)

                        def __post_init__(self) -> None:
                            object.__setattr__(self, "area", self.width * self.height)
                "#,
                frozen_dataclass_post_init_conditional_init_var => r#"
                    from dataclasses import InitVar, dataclass, field

                    @dataclass(frozen=True, slots=True)
                    class NormalizedEmail:
                        address: str = field(init=False)
                        raw_address: InitVar[str]

                        def __post_init__(self, raw_address: str) -> None:
                            if raw_address:
                                object.__setattr__(self, "address", raw_address.strip().lower())
                "#,
                frozen_dataclass_custom_init => r#"
                    from dataclasses import dataclass as dc

                    @dc(frozen=True, init=False)
                    class Pair:
                        left: int
                        right: int

                        def __init__(self, left: int, right: int) -> None:
                            object.__setattr__(self, "left", left)
                            object.__setattr__(self, "right", right)
                "#,
                frozen_dataclass_inherited_field_in_post_init => r#"
                    from collections.abc import Sequence
                    from dataclasses import dataclass

                    @dataclass(frozen=True)
                    class BaseOrder:
                        legs: Sequence[str]

                    @dataclass(frozen=True)
                    class ExtendedOrder(BaseOrder):
                        label: str

                        def __post_init__(self) -> None:
                            object.__setattr__(self, "legs", tuple(self.legs))
                            object.__setattr__(self, "label", self.label.strip())
                "#,
                frozen_dataclass_nested_inside_function => r#"
                    from dataclasses import dataclass

                    def make_record() -> type:
                        @dataclass(frozen=True)
                        class LocalRecord:
                            value: str

                            def __post_init__(self) -> None:
                                object.__setattr__(self, "value", self.value.strip())

                        return LocalRecord
                "#,
                frozen_dataclass_builtins_object_setattr => r#"
                    import builtins
                    from collections.abc import Sequence
                    from dataclasses import dataclass

                    @dataclass(frozen=True, slots=True)
                    class Order:
                        legs: Sequence[str]

                        def __post_init__(self) -> None:
                            builtins.object.__setattr__(self, "legs", tuple(self.legs))
                "#,
                undecorated_subclass_of_frozen_dataclass_in_post_init => r#"
                    from dataclasses import dataclass

                    @dataclass(frozen=True)
                    class BaseConfig:
                        name: str

                        def __post_init__(self) -> None:
                            pass

                    class NormalizedConfig(BaseConfig):
                        def __repr__(self) -> str:
                            return self.name

                        def __post_init__(self) -> None:
                            object.__setattr__(self, "name", self.name.strip())
                "#,
            ],
            fail: [
                unqualified_getattr => r#"
                    val = getattr(service, "timeout", 10)
                "# => r#"getattr(service, "timeout", 10)"#,
                unqualified_hasattr => r#"
                    if hasattr(record, field_name):
                        pass
                "# => r#"hasattr(record, field_name)"#,
                unqualified_setattr => r#"
                    setattr(record, field_name, 42)
                "# => r#"setattr(record, field_name, 42)"#,
                unqualified_delattr => r#"
                    delattr(record, "deprecated_key")
                "# => r#"delattr(record, "deprecated_key")"#,
                builtins_qualified_getattr => r#"
                    builtins.getattr(service, "name")
                "# => r#"builtins.getattr(service, "name")"#,
                builtins_qualified_hasattr => r#"
                    builtins.hasattr(service, "name")
                "# => r#"builtins.hasattr(service, "name")"#,
                builtins_qualified_setattr => r#"
                    builtins.setattr(service, "name", "new_name")
                "# => r#"builtins.setattr(service, "name", "new_name")"#,
                builtins_qualified_delattr => r#"
                    builtins.delattr(service, "name")
                "# => r#"builtins.delattr(service, "name")"#,
                object_dunder_setattr => r#"
                    object.__setattr__(self, "replies", [])
                "# => r#"object.__setattr__(self, "replies", [])"#,
                vars_call => r#"
                    fields = vars(service)
                "# => r#"vars(service)"#,
                mutable_dataclass_post_init_object_setattr => r#"
                    from dataclasses import dataclass

                    @dataclass
                    class Order:
                        legs: tuple[str, ...]

                        def __post_init__(self) -> None:
                            object.__setattr__(self, "legs", tuple(self.legs))
                "# => r#"object.__setattr__(self, "legs", tuple(self.legs))"#,
                explicit_unfrozen_dataclass_post_init_object_setattr => r#"
                    from dataclasses import dataclass

                    @dataclass(frozen=False)
                    class Order:
                        legs: tuple[str, ...]

                        def __post_init__(self) -> None:
                            object.__setattr__(self, "legs", tuple(self.legs))
                "# => r#"object.__setattr__(self, "legs", tuple(self.legs))"#,
                non_dataclass_post_init_object_setattr => r#"
                    class Order:
                        legs: tuple[str, ...]

                        def __post_init__(self) -> None:
                            object.__setattr__(self, "legs", tuple(self.legs))
                "# => r#"object.__setattr__(self, "legs", tuple(self.legs))"#,
                frozen_dataclass_regular_method_object_setattr => r#"
                    from dataclasses import dataclass

                    @dataclass(frozen=True)
                    class Order:
                        legs: tuple[str, ...]

                        def reset(self) -> None:
                            object.__setattr__(self, "legs", ())
                "# => r#"object.__setattr__(self, "legs", ())"#,
                frozen_dataclass_post_init_undeclared_field => r#"
                    from dataclasses import dataclass

                    @dataclass(frozen=True)
                    class Order:
                        legs: tuple[str, ...]

                        def __post_init__(self) -> None:
                            object.__setattr__(self, "unknown_field", ())
                "# => r#"object.__setattr__(self, "unknown_field", ())"#,
                frozen_dataclass_post_init_class_var_rejected => r#"
                    from dataclasses import dataclass
                    from typing import ClassVar

                    @dataclass(frozen=True)
                    class Order:
                        default_legs: ClassVar[tuple[str, ...]] = ()

                        def __post_init__(self) -> None:
                            object.__setattr__(self, "default_legs", ())
                "# => r#"object.__setattr__(self, "default_legs", ())"#,
                frozen_dataclass_post_init_init_var_rejected => r#"
                    from dataclasses import InitVar, dataclass

                    @dataclass(frozen=True)
                    class Order:
                        raw_legs: InitVar[list[str]]

                        def __post_init__(self, raw_legs: list[str]) -> None:
                            object.__setattr__(self, "raw_legs", tuple(raw_legs))
                "# => r#"object.__setattr__(self, "raw_legs", tuple(raw_legs))"#,
                frozen_dataclass_post_init_dynamic_field_name => r#"
                    from dataclasses import dataclass

                    @dataclass(frozen=True)
                    class Order:
                        legs: tuple[str, ...]

                        def __post_init__(self) -> None:
                            field_name = "legs"
                            object.__setattr__(self, field_name, tuple(self.legs))
                "# => r#"object.__setattr__(self, field_name, tuple(self.legs))"#,
                frozen_dataclass_post_init_other_receiver => r#"
                    from dataclasses import dataclass

                    @dataclass(frozen=True)
                    class Order:
                        legs: tuple[str, ...]

                        def __post_init__(self) -> None:
                            object.__setattr__(other, "legs", ())
                "# => r#"object.__setattr__(other, "legs", ())"#,
                frozen_dataclass_post_init_nested_function => r#"
                    from dataclasses import dataclass

                    @dataclass(frozen=True)
                    class Order:
                        legs: tuple[str, ...]

                        def __post_init__(self) -> None:
                            def helper() -> None:
                                object.__setattr__(self, "legs", ())
                "# => r#"object.__setattr__(self, "legs", ())"#,
                frozen_dataclass_post_init_lambda => r#"
                    from dataclasses import dataclass

                    @dataclass(frozen=True)
                    class Order:
                        legs: tuple[str, ...]

                        def __post_init__(self) -> None:
                            mutate = lambda: object.__setattr__(self, "legs", ())
                "# => r#"object.__setattr__(self, "legs", ())"#,
                frozen_dataclass_post_init_nested_class => r#"
                    from dataclasses import dataclass

                    @dataclass(frozen=True)
                    class Order:
                        legs: tuple[str, ...]

                        def __post_init__(self) -> None:
                            class Helper:
                                object.__setattr__(self, "legs", ())
                "# => r#"object.__setattr__(self, "legs", ())"#,
                frozen_dataclass_post_init_generator => r#"
                    from dataclasses import dataclass

                    @dataclass(frozen=True)
                    class Order:
                        legs: tuple[str, ...]

                        def __post_init__(self) -> None:
                            mutator = (object.__setattr__(self, "legs", ()) for _ in range(1))
                "# => r#"object.__setattr__(self, "legs", ())"#,
                builtins_object_setattr_undeclared_field => r#"
                    import builtins
                    from dataclasses import dataclass

                    @dataclass(frozen=True)
                    class Order:
                        legs: tuple[str, ...]

                        def __post_init__(self) -> None:
                            builtins.object.__setattr__(self, "unknown", ())
                "# => r#"builtins.object.__setattr__(self, "unknown", ())"#,
                undecorated_subclass_of_mutable_dataclass_rejected => r#"
                    from dataclasses import dataclass

                    @dataclass
                    class BaseConfig:
                        name: str

                    class NormalizedConfig(BaseConfig):
                        def __post_init__(self) -> None:
                            object.__setattr__(self, "name", self.name.strip())
                "# => r#"object.__setattr__(self, "name", self.name.strip())"#,
                undecorated_subclass_of_frozen_dataclass_overriding_setattr_rejected => r#"
                    from dataclasses import dataclass

                    @dataclass(frozen=True)
                    class BaseConfig:
                        name: str

                    class MutableConfig(BaseConfig):
                        def __setattr__(self, key: str, value: object) -> None:
                            super().__setattr__(key, value)

                        def __post_init__(self) -> None:
                            object.__setattr__(self, "name", self.name.strip())
                "# => r#"object.__setattr__(self, "name", self.name.strip())"#,
                undecorated_subclass_of_frozen_dataclass_own_attribute_rejected => r#"
                    from dataclasses import dataclass

                    @dataclass(frozen=True)
                    class BaseConfig:
                        name: str

                    class ExtendedConfig(BaseConfig):
                        extra: int

                        def __post_init__(self) -> None:
                            object.__setattr__(self, "extra", 1)
                "# => r#"object.__setattr__(self, "extra", 1)"#,
                non_frozen_dataclass_subclass_of_frozen_dataclass_rejected => r#"
                    from dataclasses import dataclass

                    @dataclass(frozen=True)
                    class BaseConfig:
                        name: str

                    @dataclass(frozen=False)
                    class UnfrozenSub(BaseConfig):
                        extra: str = ""

                        def __post_init__(self) -> None:
                            object.__setattr__(self, "name", self.name.strip())
                "# => r#"object.__setattr__(self, "name", self.name.strip())"#,
                frozen_dataclass_inherited_field_shadowed_by_class_var_rejected => r#"
                    from dataclasses import dataclass
                    from typing import ClassVar

                    @dataclass(frozen=True)
                    class BaseConfig:
                        name: str

                    @dataclass(frozen=True)
                    class ShadowedConfig(BaseConfig):
                        name: ClassVar[str] = "fixed"

                        def __post_init__(self) -> None:
                            object.__setattr__(self, "name", "other")
                "# => r#"object.__setattr__(self, "name", "other")"#,
                frozen_dataclass_inherited_field_shadowed_by_init_var_rejected => r#"
                    from dataclasses import InitVar, dataclass

                    @dataclass(frozen=True)
                    class BaseConfig:
                        name: str

                    @dataclass(frozen=True)
                    class ShadowedConfig(BaseConfig):
                        name: InitVar[str] = "fixed"

                        def __post_init__(self, name: str) -> None:
                            object.__setattr__(self, "name", name)
                "# => r#"object.__setattr__(self, "name", name)"#,
                frozen_dataclass_post_init_builtin_setattr_rejected => r#"
                    from dataclasses import dataclass

                    @dataclass(frozen=True)
                    class Order:
                        legs: tuple[str, ...]

                        def __post_init__(self) -> None:
                            setattr(self, "legs", tuple(self.legs))
                "# => r#"setattr(self, "legs", tuple(self.legs))"#,
                frozen_dataclass_post_init_nested_getattr_still_flagged => r#"
                    from dataclasses import dataclass

                    @dataclass(frozen=True)
                    class Order:
                        legs: tuple[str, ...]

                        def __post_init__(self) -> None:
                            object.__setattr__(self, "legs", getattr(source, "legs"))
                "# => r#"getattr(source, "legs")"#,
                frozen_dataclass_post_init_object_delattr_rejected => r#"
                    from dataclasses import dataclass

                    @dataclass(frozen=True)
                    class Order:
                        legs: tuple[str, ...]

                        def __post_init__(self) -> None:
                            object.__delattr__(self, "legs")
                "# => r#"object.__delattr__(self, "legs")"#,
                frozen_dataclass_async_post_init_rejected => r#"
                    from dataclasses import dataclass

                    @dataclass(frozen=True)
                    class Order:
                        legs: tuple[str, ...]

                        async def __post_init__(self) -> None:
                            object.__setattr__(self, "legs", tuple(self.legs))
                "# => r#"object.__setattr__(self, "legs", tuple(self.legs))"#,
                frozen_dataclass_staticmethod_post_init_rejected => r#"
                    from dataclasses import dataclass

                    @dataclass(frozen=True)
                    class Order:
                        legs: tuple[str, ...]

                        @staticmethod
                        def __post_init__(self: object) -> None:
                            object.__setattr__(self, "legs", ())
                "# => r#"object.__setattr__(self, "legs", ())"#,
            ],
        },
    }
);
