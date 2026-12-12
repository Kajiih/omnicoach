//! Flags Python classes that implement every method of an in-scope `Protocol` without inheriting
//! from it.
//!
//! Uses `RuleTarget::All` because in-memory implementations and test doubles in test files lose
//! the same checks; bare `Fake*` classes are left to `fake-without-protocol`. Python-only because
//! Rust traits are nominal: a type satisfies a trait bound only through an `impl` block.

use crate::code_lint::ast::ParsedFile;
use crate::code_lint::ast::python::{
    PythonBaseClass, PythonClassInfo, PythonFunctionSignature, extract_classes,
};
use crate::code_lint::contract::{ProjectCodeRule, RuleTarget};
use crate::code_lint::policy::is_fake_class_name;
use crate::code_lint::project::{
    ProjectContext, ProtocolSummary, PythonClassId, PythonModuleContext,
};
use crate::diagnostic::{
    Diagnostic, Language, RuleName, SourceSpan, ViolationTemplate, violation_template,
};
use crate::rule_declaration::{
    Classification, Consensus, CountOption, Declaration, ImpactedQuality, LanguageDefaults,
    ProjectExample, Reference, RuleDoc, RuleOptions, Topic,
};
use std::collections::HashSet;
use std::path::Path;

const MIN_METHODS: CountOption = CountOption {
    key: "min-methods",
    doc: "Minimum public methods on a `Protocol` for explicit inheritance to be required.",
    default: LanguageDefaults::new(2, &[]),
};

const TEMPLATE: ViolationTemplate = violation_template! {
    summary: "Class `{class}` implements every method of `Protocol` `{name}` without inheriting from it.",
    rationale: "Without `{name}` in the base class list, the type checker only verifies `{class}` against `{name}` at typed call sites, misses omitted methods on instantiation, and rejects `@override` on its methods.",
    suggestion: "Add `{name}` to the base classes of `{class}`.",
};

/// The rule's declaration.
pub const RULE: ProjectCodeRule<CountOption> = ProjectCodeRule {
    declaration: Declaration {
        name: RuleName("uninherited-protocol"),
        template: &TEMPLATE,
        languages: &[Language::Python],
        options: RuleOptions::code_rule(MIN_METHODS),
        classification: Classification {
            topics: &[Topic::STATIC_TYPING],
            consensus: Consensus::Opinionated,
            impacted_quality: ImpactedQuality::Reliability,
        },
        doc: RuleDoc {
            summary: "Flags Python classes that implement every method of an in-scope Protocol without inheriting from it.",
            what_it_does: indoc::indoc! {r"
                Flags a class that defines every public method of a runtime `typing.Protocol`
                declared in the same file, imported from another project module (including under
                `if TYPE_CHECKING:`), or defined in an unimported module within the same top-level
                package (or anywhere under project source roots when linting a test file), when the
                `Protocol` has at least `min-methods` public methods (including those of the
                `Protocol`s it extends) and the class does not inherit from it, directly or through
                a project base class. When `[architecture]` is configured in `.omnicoach.toml`,
                cross-module `Protocol`s in components or isolated sibling submodules the production
                module is not permitted to import are skipped. When the class implements both a
                `Protocol` and a `Protocol` extending it, only the most derived one is reported.

                Private and dunder methods and `@property` getters are not counted as methods,
                on the `Protocol` or on the class. Not checked: `Protocol` and `ABC` classes,
                `Enum` and `NamedTuple` classes (whose metaclass conflicts with `Protocol`),
                `Fake*` classes without a base class (see `fake-without-protocol`), and classes
                with an explicit non-structural base class where every method matching the
                `Protocol` carries `@override`."},
            why_is_this_bad: indoc::indoc! {r"
                A `Protocol` lets external types you do not control satisfy an interface
                structurally. A project class written to implement a known `Protocol` gives up the
                checks that explicit inheritance provides at its definition:

                - `mypy` and `pyright` check its method signatures against the `Protocol` only
                  where an instance reaches a `Protocol`-typed parameter or variable;
                - a method later added to the `Protocol` does not make instantiating the class
                  an error;
                - `@typing.override` on its methods is rejected, since no base method exists;
                - `inspect.getdoc()` and docstring inheritance cannot reach the `Protocol`'s
                  method docstrings."},
            when_to_allow: None,
            known_problems: Some(indoc::indoc! {r"
                - Matching uses method names only: a class that shares `min-methods` method
                  names with an unrelated in-scope `Protocol` is flagged.
                - `Protocol`s in third-party libraries outside project source roots, or in other
                  top-level packages not imported into a production file, are not checked.
                - A `Protocol` made mostly of properties and attributes, with fewer than
                  `min-methods` methods, is not checked."}),
            references: &[
                Reference {
                    title: "PEP 544: Explicitly Declaring Implementation",
                    url: "https://peps.python.org/pep-0544/#explicitly-declaring-implementation",
                },
                Reference {
                    title: "Python Typing Specification: Protocols",
                    url: "https://typing.python.org/en/latest/spec/protocol.html",
                },
                Reference::NAME_RESOLUTION,
            ],
            examples: &[ProjectExample {
                language: Language::Python,
                context: &[(
                    "pkg/interfaces.py",
                    indoc::indoc! {r"
                        from typing import Protocol

                        class KeyValueStore(Protocol):
                            def get(self, key: str) -> bytes | None: ...
                            def put(self, key: str, value: bytes) -> None: ...
                    "},
                )],
                path: "pkg/service.py",
                flagged: indoc::indoc! {r"
                    from pkg.interfaces import KeyValueStore

                    class MemoryStore:
                        def get(self, key: str) -> bytes | None:
                            return None

                        def put(self, key: str, value: bytes) -> None:
                            pass
                "},
                flagged_span: "MemoryStore",
                fixed: indoc::indoc! {r"
                    from pkg.interfaces import KeyValueStore

                    class MemoryStore(KeyValueStore):
                        def get(self, key: str) -> bytes | None:
                            return None

                        def put(self, key: str, value: bytes) -> None:
                            pass
                "},
            }],
        },
    },
    target: RuleTarget::All,
    check: check_file,
};

fn check_file(
    rule: &ProjectCodeRule<CountOption>,
    path: &Path,
    file: &ParsedFile,
    project: &ProjectContext<'_>,
    min_methods: usize,
) -> Vec<Diagnostic> {
    let classes = extract_classes(file);
    let class_methods: Vec<HashSet<String>> = classes
        .iter()
        .map(PythonClassInfo::public_non_property_method_names)
        .collect();
    let has_candidate_class = classes.iter().enumerate().any(|(idx, class_info)| {
        is_checked_class(class_info) && class_methods[idx].len() >= min_methods
    });
    if !has_candidate_class {
        return Vec::new();
    }
    let python_project = project.python(path);
    let cross_module_protocols =
        collect_cross_module_protocols(path, project, &python_project, min_methods);
    let local_protocols: Vec<LocalProtocol> = (0..classes.len())
        .filter(|&protocol_index| classes[protocol_index].is_protocol())
        .map(|protocol_index| {
            build_local_protocol(&classes, &class_methods, protocol_index, &python_project)
        })
        .filter(|protocol| protocol.methods.len() >= min_methods)
        .collect();
    if local_protocols.is_empty() && cross_module_protocols.is_empty() {
        return Vec::new();
    }

    let mut diagnostics = Vec::new();
    for (index, class_info) in classes.iter().enumerate() {
        if !is_checked_class(class_info) || class_methods[index].len() < min_methods {
            continue;
        }
        for protocol_name in uninherited_protocol_names(
            &classes,
            &class_methods[index],
            &local_protocols,
            &cross_module_protocols,
            index,
            &python_project,
        ) {
            diagnostics.push(rule.diagnostic_at_node(
                path,
                &class_info.name_node,
                &[("class", &class_info.name), ("name", protocol_name)],
            ));
        }
    }
    diagnostics
}

/// Returns true if `class_info` is a concrete class that can inherit from a `Protocol`, and is not
/// a bare `Fake*` class left to `fake-without-protocol`.
fn is_checked_class(class_info: &PythonClassInfo<'_>) -> bool {
    let is_interface = class_info.is_protocol() || class_info.is_abc();
    let has_metaclass_conflict = class_info.is_enum() || class_info.is_named_tuple();
    let is_bare_fake = is_fake_class_name(&class_info.name)
        && class_info
            .bases
            .iter()
            .all(PythonBaseClass::is_structural_marker);
    !(is_interface || has_metaclass_conflict || is_bare_fake)
}

/// A cross-module `Protocol` selected by `uninherited-protocol`'s scoping policy, paired with its
/// diagnostic display name and optional local import binding name.
struct CrossModuleCandidate {
    display_name: String,
    imported_local_name: Option<String>,
    summary: ProtocolSummary,
}

fn collect_cross_module_protocols(
    path: &Path,
    project: &ProjectContext<'_>,
    python_project: &PythonModuleContext<'_>,
    min_methods: usize,
) -> Vec<CrossModuleCandidate> {
    let is_test_file = project.is_test_path(path);
    let architecture_spec = (!is_test_file)
        .then(|| project.configured_architecture_spec())
        .flatten();
    let mut imported_ids = HashSet::new();
    let mut candidates = Vec::new();

    for binding in python_project.imported_protocol_bindings() {
        if let Some(spec) = architecture_spec
            && !python_project.allows_import_dependency(
                &binding.import_module,
                Some(&binding.class_id.module),
                spec,
            )
        {
            continue;
        }
        imported_ids.insert(binding.class_id.clone());
        if let Some(summary) = python_project.protocol_summary(&binding.class_id)
            && summary.counted_methods.len() >= min_methods
        {
            candidates.push(CrossModuleCandidate {
                display_name: binding.local_name.clone(),
                imported_local_name: Some(binding.local_name),
                summary,
            });
        }
    }

    let allowed_package = if is_test_file {
        None
    } else {
        let Some(package) = python_project.source_root_package() else {
            return candidates;
        };
        Some(package)
    };
    let current_source_module = python_project.source_root_module();

    for class_id in python_project.workspace_protocol_ids() {
        if current_source_module == Some(class_id.module.as_str())
            || imported_ids.contains(class_id)
        {
            continue;
        }
        if let Some(expected_package) = allowed_package {
            if class_id.top_level_package() != Some(expected_package) {
                continue;
            }
            if let Some(spec) = architecture_spec
                && !python_project.allows_import_dependency(&class_id.module, None, spec)
            {
                continue;
            }
        }
        if let Some(summary) = python_project.protocol_summary(class_id)
            && summary.counted_methods.len() >= min_methods
        {
            candidates.push(CrossModuleCandidate {
                display_name: summary.qualified_name(),
                imported_local_name: None,
                summary,
            });
        }
    }

    candidates
}

/// A `Protocol` defined in the target file, with the methods an implementation must define.
struct LocalProtocol {
    /// Index of the `Protocol` in [`extract_classes`] order.
    index: usize,
    /// In-file ancestor class indexes in C3 MRO order.
    in_file_ancestors: Vec<usize>,
    /// Its counted methods and those of the in-file or imported classes it extends.
    methods: HashSet<String>,
    /// Imported `PythonClassId`s extended by this in-file `Protocol`.
    extended_imported_ids: HashSet<PythonClassId>,
}

fn build_local_protocol(
    classes: &[PythonClassInfo<'_>],
    class_methods: &[HashSet<String>],
    protocol_index: usize,
    python_project: &PythonModuleContext<'_>,
) -> LocalProtocol {
    let ancestors = python_project.resolve_class_ancestors(classes, protocol_index);
    let mut methods: HashSet<String> = std::iter::once(protocol_index)
        .chain(ancestors.in_file.iter().copied())
        .flat_map(|extended| class_methods[extended].iter().cloned())
        .collect();
    methods.extend(ancestors.cross_module_public_methods);
    LocalProtocol {
        index: protocol_index,
        in_file_ancestors: ancestors.in_file,
        methods,
        extended_imported_ids: ancestors.cross_module,
    }
}

/// Names of the in-file and cross-module `Protocol`s that `classes[index]` (`defined` methods)
/// implements without inheriting from, keeping only the most derived `Protocol`s.
fn uninherited_protocol_names<'p>(
    classes: &'p [PythonClassInfo<'_>],
    defined: &HashSet<String>,
    local_protocols: &'p [LocalProtocol],
    cross_module_protocols: &'p [CrossModuleCandidate],
    index: usize,
    python_project: &PythonModuleContext<'_>,
) -> Vec<&'p str> {
    let ancestors = python_project.resolve_class_ancestors(classes, index);
    let has_explicit_base = classes[index]
        .bases
        .iter()
        .any(|base| !base.is_structural_marker());
    let mut overridden_cache: Option<HashSet<String>> = None;
    let mut is_exempt_override = |protocol_methods: &HashSet<String>| -> bool {
        if !has_explicit_base {
            return false;
        }
        let overridden = overridden_cache.get_or_insert_with(|| {
            classes[index]
                .methods()
                .into_iter()
                .filter(PythonFunctionSignature::has_override_decorator)
                .map(|method| method.name)
                .collect()
        });
        protocol_methods.is_subset(overridden)
    };

    let mut matched_local: Vec<&LocalProtocol> = local_protocols
        .iter()
        .filter(|protocol| classes[protocol.index].is_visible_at(&classes[index]))
        .filter(|protocol| is_bound_protocol(classes, local_protocols, protocol, index))
        .filter(|protocol| protocol.methods.is_subset(defined))
        .filter(|protocol| !ancestors.in_file.contains(&protocol.index))
        .filter(|protocol| !is_exempt_override(&protocol.methods))
        .collect();

    let is_shadowed_locally = |name: &str| {
        classes[..index].iter().any(|earlier_class| {
            earlier_class.name == name && earlier_class.is_visible_at(&classes[index])
        }) || matched_local
            .iter()
            .any(|protocol| classes[protocol.index].name == name)
    };

    let mut seen_cross_module_ids = HashSet::new();
    let mut matched_cross_module: Vec<&CrossModuleCandidate> = cross_module_protocols
        .iter()
        .filter(|candidate| {
            candidate
                .imported_local_name
                .as_deref()
                .is_none_or(|local_name| !is_shadowed_locally(local_name))
        })
        .filter(|candidate| candidate.summary.counted_methods.is_subset(defined))
        .filter(|candidate| !ancestors.cross_module.contains(&candidate.summary.class_id))
        .filter(|candidate| !is_exempt_override(&candidate.summary.counted_methods))
        .filter(|candidate| seen_cross_module_ids.insert(candidate.summary.class_id.clone()))
        .collect();

    let extended_local: HashSet<usize> = matched_local
        .iter()
        .flat_map(|protocol| protocol.in_file_ancestors.iter().copied())
        .collect();
    let extended_local_spans: HashSet<SourceSpan> = matched_cross_module
        .iter()
        .flat_map(|candidate| candidate.summary.ancestor_ids.iter())
        .filter_map(|ancestor_id| python_project.local_class_name_span(ancestor_id))
        .collect();
    let mut extended_cross_module: HashSet<PythonClassId> = matched_local
        .iter()
        .flat_map(|protocol| protocol.extended_imported_ids.iter().cloned())
        .collect();
    extended_cross_module.extend(
        matched_cross_module
            .iter()
            .flat_map(|candidate| candidate.summary.ancestor_ids.iter().cloned()),
    );

    matched_local.retain(|protocol| {
        !extended_local.contains(&protocol.index)
            && !extended_local_spans.contains(&classes[protocol.index].name_node.span())
    });
    matched_cross_module
        .retain(|candidate| !extended_cross_module.contains(&candidate.summary.class_id));

    matched_local
        .into_iter()
        .map(|protocol| classes[protocol.index].name.as_str())
        .chain(
            matched_cross_module
                .into_iter()
                .map(|candidate| candidate.display_name.as_str()),
        )
        .collect()
}

/// Returns true if `protocol` is the `Protocol` its name refers to from `classes[index]`: the
/// last of that name defined before it, or else the first after it.
fn is_bound_protocol(
    classes: &[PythonClassInfo<'_>],
    protocols: &[LocalProtocol],
    protocol: &LocalProtocol,
    index: usize,
) -> bool {
    let name = &classes[protocol.index].name;
    let same_name = || {
        protocols.iter().filter(|other| {
            classes[other.index].name == *name
                && classes[other.index].is_visible_at(&classes[index])
        })
    };
    same_name()
        .rfind(|other| other.index < index)
        .or_else(|| same_name().find(|other| other.index > index))
        .is_some_and(|bound| bound.index == protocol.index)
}

#[cfg(test)]
crate::test_utils::rule_test!(
    RULE,
    {
        Python => {
            pass: [
                inherits_protocol => r#"
                    class Store(Protocol):
                        def read(self, key: str) -> bytes: ...
                        def write(self, key: str, data: bytes) -> None: ...

                    class MemoryStore(Store):
                        def read(self, key: str) -> bytes:
                            return b""

                        def write(self, key: str, data: bytes) -> None:
                            pass
                "#,
                inherits_generic_protocol => r#"
                    class Store(Protocol[T]):
                        def read(self, key: str) -> T: ...
                        def write(self, key: str, data: T) -> None: ...

                    class IntStore(Store[int]):
                        def read(self, key: str) -> int:
                            return 0

                        def write(self, key: str, data: int) -> None:
                            pass
                "#,
                inherits_protocol_through_local_base => r#"
                    class Store(Protocol):
                        def read(self, key: str) -> bytes: ...
                        def write(self, key: str, data: bytes) -> None: ...

                    class BaseStore(Store):
                        pass

                    class CachingStore(BaseStore):
                        def read(self, key: str) -> bytes:
                            return b""

                        def write(self, key: str, data: bytes) -> None:
                            pass
                "#,
                inherits_imported_protocol => {
                    "pkg/interfaces.py" => r#"
                        from typing import Protocol

                        class Store(Protocol):
                            def load(self, key: str) -> str: ...
                            def save(self, key: str, value: str) -> None: ...
                    "#,
                    "pkg/service.py" => r#"
                        from .interfaces import Store

                        class MemoryStore(Store):
                            def load(self, key: str) -> str:
                                return key

                            def save(self, key: str, value: str) -> None:
                                pass
                    "#,
                },
                inherits_imported_protocol_through_imported_base => {
                    "pkg/interfaces.py" => r#"
                        from typing import Protocol

                        class Store(Protocol):
                            def load(self, key: str) -> str: ...
                            def save(self, key: str, value: str) -> None: ...
                    "#,
                    "pkg/base.py" => r#"
                        from .interfaces import Store

                        class BaseStore(Store):
                            def load(self, key: str) -> str:
                                return key
                    "#,
                    "pkg/service.py" => r#"
                        from .base import BaseStore
                        from .interfaces import Store

                        class CachingStore(BaseStore):
                            def load(self, key: str) -> str:
                                return key

                            def save(self, key: str, value: str) -> None:
                                pass
                    "#,
                },
                ignores_unimported_protocol_in_other_top_level_package => {
                    "other_pkg/interfaces.py" => r#"
                        from typing import Protocol

                        def helper() -> int:
                            return 1

                        class Store(Protocol):
                            def load(self, key: str) -> str: ...
                            def save(self, key: str, value: str) -> None: ...
                    "#,
                    "pkg/service.py" => r#"
                        from other_pkg.interfaces import helper

                        class UnrelatedCache:
                            def load(self, key: str) -> str:
                                return str(helper())

                            def save(self, key: str, value: str) -> None:
                                pass
                    "#,
                },
                ignores_unimported_protocol_in_forbidden_architecture_component => {
                    ".omnicoach.toml" => r#"
                        [[architecture.components]]
                        name = "Core"
                        roots = ["pkg.core"]

                        [[architecture.components]]
                        name = "Api"
                        roots = ["pkg.api"]
                        depends-on = ["Core"]
                    "#,
                    "pkg/api/interfaces.py" => r#"
                        from typing import Protocol

                        class ApiStore(Protocol):
                            def load(self, key: str) -> str: ...
                            def save(self, key: str, value: str) -> None: ...
                    "#,
                    "pkg/core/service.py" => r#"
                        class CoreCache:
                            def load(self, key: str) -> str:
                                return key

                            def save(self, key: str, value: str) -> None:
                                pass
                    "#,
                },
                ignores_type_checking_imported_protocol_when_architecture_forbids_edge => {
                    ".omnicoach.toml" => r#"
                        [architecture]
                        ignore-type-checking-imports = true

                        [[architecture.components]]
                        name = "Core"
                        roots = ["pkg.core"]

                        [[architecture.components]]
                        name = "Api"
                        roots = ["pkg.api"]
                        depends-on = ["Core"]
                    "#,
                    "pkg/api/interfaces.py" => r#"
                        from typing import Protocol

                        class ApiStore(Protocol):
                            def load(self, key: str) -> str: ...
                            def save(self, key: str, value: str) -> None: ...
                    "#,
                    "pkg/core/service.py" => r#"
                        from typing import TYPE_CHECKING

                        if TYPE_CHECKING:
                            from pkg.api.interfaces import ApiStore

                        class CoreCache:
                            def load(self, key: str) -> str:
                                return key

                            def save(self, key: str, value: str) -> None:
                                pass
                    "#,
                },
                ignores_unimported_protocol_in_isolated_sibling_submodule => {
                    ".omnicoach.toml" => r#"
                        [[architecture.components]]
                        name = "App"
                        roots = ["pkg"]
                        submodules = [
                            { name = "alpha" },
                            { name = "beta" },
                        ]
                    "#,
                    "pkg/alpha/interfaces.py" => r#"
                        from typing import Protocol

                        class Store(Protocol):
                            def load(self, key: str) -> str: ...
                            def save(self, key: str, value: str) -> None: ...
                    "#,
                    "pkg/beta/service.py" => r#"
                        class BetaCache:
                            def load(self, key: str) -> str:
                                return key

                            def save(self, key: str, value: str) -> None:
                                pass
                    "#,
                },
                ignores_protocol_defined_only_in_other_test_file => {
                    "pkg/test_other.py" => r#"
                        from typing import Protocol

                        class TestOnlyStore(Protocol):
                            def load(self, key: str) -> str: ...
                            def save(self, key: str, value: str) -> None: ...
                    "#,
                    "pkg/service.py" => r#"
                        class ProductionCache:
                            def load(self, key: str) -> str:
                                return key

                            def save(self, key: str, value: str) -> None:
                                pass
                    "#,
                },
                ignores_type_checking_only_protocol_definition => {
                    "pkg/interfaces.py" => r#"
                        from typing import TYPE_CHECKING, Protocol

                        if TYPE_CHECKING:
                            class TypingOnlyStore(Protocol):
                                def load(self, key: str) -> str: ...
                                def save(self, key: str, value: str) -> None: ...
                    "#,
                    "pkg/service.py" => r#"
                        class MemoryStore:
                            def load(self, key: str) -> str:
                                return key

                            def save(self, key: str, value: str) -> None:
                                pass
                    "#,
                },
                ignores_protocol_in_nested_subproject => {
                    "pyproject.toml" => "[project]\nname = \"outer\"\n",
                    "nested/pyproject.toml" => "[project]\nname = \"nested\"\n",
                    "nested/interfaces.py" => r#"
                        from typing import Protocol

                        class NestedStore(Protocol):
                            def load(self, key: str) -> str: ...
                            def save(self, key: str, value: str) -> None: ...
                    "#,
                    "tests/test_outer.py" => r#"
                        class OuterStub:
                            def load(self, key: str) -> str:
                                return key

                            def save(self, key: str, value: str) -> None:
                                pass
                    "#,
                },
                inherits_unimported_protocol_through_imported_base => {
                    "pkg/interfaces.py" => r#"
                        from typing import Protocol

                        class Store(Protocol):
                            def load(self, key: str) -> str: ...
                            def save(self, key: str, value: str) -> None: ...
                    "#,
                    "pkg/base.py" => r#"
                        from .interfaces import Store

                        class BaseStore(Store):
                            def load(self, key: str) -> str:
                                return key
                    "#,
                    "pkg/service.py" => r#"
                        from .base import BaseStore

                        class CachingStore(BaseStore):
                            def load(self, key: str) -> str:
                                return key

                            def save(self, key: str, value: str) -> None:
                                pass
                    "#,
                },
                inherits_runtime_protocol_redefined_under_not_type_checking => {
                    "pkg/interfaces.py" => r#"
                        from typing import TYPE_CHECKING, Protocol

                        if not TYPE_CHECKING:
                            class Store(Protocol):
                                def load(self, key: str) -> str: ...
                                def save(self, key: str, value: str) -> None: ...
                        else:
                            class Store(Protocol):
                                def load(self, key: str) -> str: ...
                                def save(self, key: str, value: str) -> None: ...
                    "#,
                    "pkg/service.py" => r#"
                        from .interfaces import Store

                        class MemoryStore(Store):
                            def load(self, key: str) -> str:
                                return key

                            def save(self, key: str, value: str) -> None:
                                pass
                    "#,
                },
                exempts_external_base_when_all_protocol_methods_override => r#"
                    from typing import Protocol, override

                    class Store(Protocol):
                        def read(self, key: str) -> bytes: ...
                        def write(self, key: str, data: bytes) -> None: ...

                    class CustomStep(ExternalBase):
                        @override
                        def read(self, key: str) -> bytes:
                            return b""

                        @override
                        def write(self, key: str, data: bytes) -> None:
                            pass
                "#,
                exempts_external_base_with_overloaded_override => r#"
                    from typing import Protocol, overload, override

                    class Store(Protocol):
                        def read(self, key: str) -> bytes: ...
                        def write(self, key: str, data: bytes) -> None: ...

                    class CustomStep(ExternalBase):
                        @overload
                        def read(self, key: str) -> bytes: ...
                        @overload
                        def read(self, key: int) -> bytes: ...
                        @override
                        def read(self, key: str | int) -> bytes:
                            return b""

                        @override
                        def write(self, key: str, data: bytes) -> None:
                            pass
                "#,
                exempts_external_base_when_all_cross_module_protocol_methods_override => {
                    "pkg/interfaces.py" => r#"
                        from typing import Protocol

                        class Store(Protocol):
                            def read(self, key: str) -> bytes: ...
                            def write(self, key: str, data: bytes) -> None: ...
                    "#,
                    "pkg/service.py" => r#"
                        from typing import override

                        class CustomStep(ExternalBase):
                            @override
                            def read(self, key: str) -> bytes:
                                return b""

                            @override
                            def write(self, key: str, data: bytes) -> None:
                                pass
                    "#,
                },
                ignores_unimported_protocol_from_production_fallback_script => {
                    "pyproject.toml" => r#"
                        [project]
                        name = "demo"
                    "#,
                    "src/pkg/__init__.py" => "",
                    "src/pkg/interfaces.py" => r#"
                        from typing import Protocol

                        class Store(Protocol):
                            def load(self, key: str) -> str: ...
                            def save(self, key: str, value: str) -> None: ...
                    "#,
                    "scripts/tool.py" => r#"
                        class CliStore:
                            def load(self, key: str) -> str:
                                return key

                            def save(self, key: str, value: str) -> None:
                                pass
                    "#,
                },
                resolves_base_in_colliding_fallback_test_file => {
                    "pyproject.toml" => r#"
                        [project]
                        name = "demo"
                    "#,
                    "src/pkg/__init__.py" => "",
                    "src/pkg/interfaces.py" => r#"
                        from typing import Protocol

                        class Store(Protocol):
                            def load(self, key: str) -> str: ...
                            def save(self, key: str, value: str) -> None: ...
                    "#,
                    "src/test_store.py" => "X = 1\n",
                    "test_store.py" => r#"
                        from pkg.interfaces import Store

                        class StubStore(Store):
                            def load(self, key: str) -> str:
                                return key

                            def save(self, key: str, value: str) -> None:
                                pass
                    "#,
                },
                resolves_same_named_source_root_protocol_from_colliding_fallback_test => {
                    ".omnicoach.toml" => r#"
                        [context]
                        source-roots = ["src"]
                        test-patterns = ["tests/**"]
                    "#,
                    "src/tests/__init__.py" => "",
                    "src/tests/store.py" => r#"
                        from typing import Protocol

                        class Store(Protocol):
                            def load(self, key: str) -> str: ...
                            def save(self, key: str, value: str) -> None: ...
                    "#,
                    "tests/store.py" => r#"
                        from tests.store import Store

                        class StubStore(Store):
                            def load(self, key: str) -> str:
                                return key

                            def save(self, key: str, value: str) -> None:
                                pass
                    "#,
                },
                resolves_base_in_implementation_shadowed_by_stub => {
                    "pkg/__init__.py" => "",
                    "pkg/interfaces.py" => r#"
                        from typing import Protocol

                        class Store(Protocol):
                            def load(self, key: str) -> str: ...
                            def save(self, key: str, value: str) -> None: ...
                    "#,
                    "pkg/service.pyi" => r#"
                        class MemoryStore:
                            def load(self, key: str) -> str: ...
                            def save(self, key: str, value: str) -> None: ...
                    "#,
                    "pkg/service.py" => r#"
                        from .interfaces import Store

                        class MemoryStore(Store):
                            def load(self, key: str) -> str:
                                return key

                            def save(self, key: str, value: str) -> None:
                                pass
                    "#,
                },
                resolves_runtime_reexport_over_type_checking_class => {
                    "pkg/__init__.py" => "",
                    "pkg/internal.py" => r#"
                        from typing import Protocol

                        class Store(Protocol):
                            def load(self, key: str) -> str: ...
                            def save(self, key: str, value: str) -> None: ...
                    "#,
                    "pkg/api.py" => r#"
                        from typing import TYPE_CHECKING, Protocol

                        if TYPE_CHECKING:
                            class Store(Protocol):
                                def load(self, key: str) -> str: ...
                                def save(self, key: str, value: str) -> None: ...
                        else:
                            from .internal import Store
                    "#,
                    "pkg/service.py" => r#"
                        from pkg.api import Store

                        class MemoryStore(Store):
                            def load(self, key: str) -> str:
                                return key

                            def save(self, key: str, value: str) -> None:
                                pass
                    "#,
                },
                resolves_function_scoped_imported_protocol_base => {
                    "pkg/__init__.py" => "",
                    "pkg/interfaces.py" => r#"
                        from typing import Protocol

                        class Store(Protocol):
                            def load(self, key: str) -> str: ...
                            def save(self, key: str, value: str) -> None: ...
                    "#,
                    "pkg/service.py" => r#"
                        def build_store() -> object:
                            from .interfaces import Store as LocalStore

                            class InlineStore(LocalStore):
                                def load(self, key: str) -> str:
                                    return key

                                def save(self, key: str, value: str) -> None:
                                    pass

                            return InlineStore
                    "#,
                },
                shadowed_imported_protocol_does_not_duplicate_as_workspace => {
                    "pkg/interfaces.py" => r#"
                        from typing import Protocol

                        class Store(Protocol):
                            def load(self, key: str) -> str: ...
                            def save(self, key: str, value: str) -> None: ...
                    "#,
                    "pkg/service.py" => r#"
                        from .interfaces import Store

                        class Store:
                            pass

                        class MemoryStore:
                            def load(self, key: str) -> str:
                                return key

                            def save(self, key: str, value: str) -> None:
                                pass
                    "#,
                },
                protocol_redeclaring_methods => r#"
                    class Store(Protocol):
                        def read(self, key: str) -> bytes: ...
                        def write(self, key: str, data: bytes) -> None: ...

                    class AsyncStore(Protocol):
                        async def read(self, key: str) -> bytes: ...
                        async def write(self, key: str, data: bytes) -> None: ...
                "#,
                abc_declaring_methods => r#"
                    class Store(Protocol):
                        def read(self, key: str) -> bytes: ...
                        def write(self, key: str, data: bytes) -> None: ...

                    class AbstractStore(ABC):
                        @abstractmethod
                        def read(self, key: str) -> bytes: ...

                        @abstractmethod
                        def write(self, key: str, data: bytes) -> None: ...
                "#,
                enum_defining_methods => r#"
                    class Store(Protocol):
                        def read(self, key: str) -> bytes: ...
                        def write(self, key: str, data: bytes) -> None: ...

                    class NullStore(Enum):
                        INSTANCE = 0

                        def read(self, key: str) -> bytes:
                            return b""

                        def write(self, key: str, data: bytes) -> None:
                            pass
                "#,
                named_tuple_defining_methods => r#"
                    class Store(Protocol):
                        def read(self, key: str) -> bytes: ...
                        def write(self, key: str, data: bytes) -> None: ...

                    class StoreEntry(NamedTuple):
                        data: bytes

                        def read(self, key: str) -> bytes:
                            return self.data

                        def write(self, key: str, data: bytes) -> None:
                            pass
                "#,
                protocol_below_min_methods => r#"
                    class Closable(Protocol):
                        def close(self) -> None: ...

                    class Resource:
                        def close(self) -> None:
                            pass
                "#,
                underscore_prefixed_methods_not_counted => r#"
                    class Managed(Protocol):
                        def open(self) -> None: ...
                        def __enter__(self) -> Self: ...
                        def _reset(self) -> None: ...

                    class Session:
                        def open(self) -> None:
                            pass

                        def __enter__(self) -> Self:
                            return self

                        def _reset(self) -> None:
                            pass
                "#,
                protocol_property_not_counted => r#"
                    class NamedReader(Protocol):
                        def read(self) -> bytes: ...

                        @property
                        def name(self) -> str: ...

                    class FileReader:
                        def read(self) -> bytes:
                            return b""

                        @property
                        def name(self) -> str:
                            return "file"
                "#,
                property_not_counted_as_implementation => r#"
                    class Reader(Protocol):
                        def read(self) -> bytes: ...
                        def close(self) -> None: ...

                    class CachedReader:
                        @property
                        def read(self) -> bytes:
                            return b""

                        def close(self) -> None:
                            pass
                "#,
                non_typing_protocol_base => r#"
                    from asyncio import Protocol

                    class FramingProtocol(Protocol):
                        def data_received(self, data: bytes) -> None: ...
                        def connection_lost(self, exc: Exception | None) -> None: ...

                    class Framer:
                        def data_received(self, data: bytes) -> None:
                            pass

                        def connection_lost(self, exc: Exception | None) -> None:
                            pass
                "#,
                bare_fake_left_to_fake_without_protocol => r#"
                    class Store(Protocol):
                        def read(self, key: str) -> bytes: ...
                        def write(self, key: str, data: bytes) -> None: ...

                    class FakeStore:
                        def read(self, key: str) -> bytes:
                            return b""

                        def write(self, key: str, data: bytes) -> None:
                            pass
                "#,
                missing_protocol_method => r#"
                    class Store(Protocol):
                        def read(self, key: str) -> bytes: ...
                        def write(self, key: str, data: bytes) -> None: ...

                    class ReadOnlyStore:
                        def read(self, key: str) -> bytes:
                            return b""
                "#,
                protocol_inside_other_function_not_in_scope => r#"
                    def define_fixture() -> None:
                        class LocalStore(Protocol):
                            def read(self, key: str) -> bytes: ...
                            def write(self, key: str, data: bytes) -> None: ...

                    class MemoryStore:
                        def read(self, key: str) -> bytes:
                            return b""

                        def write(self, key: str, data: bytes) -> None:
                            pass
                "#,
                protocol_inside_class_body_not_visible_in_method => r#"
                    class Namespace:
                        class ScopedStore(Protocol):
                            def read(self, key: str) -> bytes: ...
                            def write(self, key: str, data: bytes) -> None: ...

                        def make_store(self) -> object:
                            class LocalStore:
                                def read(self, key: str) -> bytes:
                                    return b""

                                def write(self, key: str, data: bytes) -> None:
                                    pass

                            return LocalStore()
                "#,
            ],
            fail: [
                uninherited_implementation => r#"
                    class Store(Protocol):
                        def read(self, key: str) -> bytes: ...
                        def write(self, key: str, data: bytes) -> None: ...

                    class MemoryStore:
                        def read(self, key: str) -> bytes:
                            return b""

                        def write(self, key: str, data: bytes) -> None:
                            pass
                "# => "MemoryStore",
                uninherited_imported_protocol => {
                    "pkg/interfaces.py" => r#"
                        from typing import Protocol

                        class Store(Protocol):
                            def load(self, key: str) -> str: ...
                            def save(self, key: str, value: str) -> None: ...
                    "#,
                    "pkg/service.py" => r#"
                        from .interfaces import Store

                        class MemoryStore:
                            def load(self, key: str) -> str:
                                return key

                            def save(self, key: str, value: str) -> None:
                                pass
                    "#,
                } => ("pkg/service.py", "MemoryStore"),
                uninherited_reexported_protocol_via_init => {
                    "pkg/__init__.py" => r#"
                        from .interfaces import Store
                    "#,
                    "pkg/interfaces.py" => r#"
                        from typing import Protocol

                        class Store(Protocol):
                            def load(self, key: str) -> str: ...
                            def save(self, key: str, value: str) -> None: ...
                    "#,
                    "pkg/service.py" => r#"
                        from pkg import Store as KVStore

                        class MemoryStore:
                            def load(self, key: str) -> str:
                                return key

                            def save(self, key: str, value: str) -> None:
                                pass
                    "#,
                } => ("pkg/service.py", "MemoryStore"),
                most_derived_imported_protocol_reported => {
                    "pkg/interfaces.py" => r#"
                        from typing import Protocol

                        class Reader(Protocol):
                            def read(self, key: str) -> str: ...
                            def exists(self, key: str) -> bool: ...

                        class ReadWriter(Reader, Protocol):
                            def write(self, key: str, value: str) -> None: ...
                    "#,
                    "pkg/service.py" => r#"
                        from .interfaces import Reader, ReadWriter

                        class FileBuffer:
                            def read(self, key: str) -> str:
                                return key

                            def exists(self, key: str) -> bool:
                                return True

                            def write(self, key: str, value: str) -> None:
                                pass
                    "#,
                } => ("pkg/service.py", "FileBuffer"),
                same_named_classes_in_different_functions => {
                    "pkg/interfaces.py" => r#"
                        from typing import Protocol

                        class Store(Protocol):
                            def load(self, key: str) -> str: ...
                            def save(self, key: str, value: str) -> None: ...
                    "#,
                    "pkg/test_service.py" => r#"
                        from .interfaces import Store

                        def test_valid() -> None:
                            class LocalStore(Store):
                                def load(self, key: str) -> str:
                                    return key

                                def save(self, key: str, value: str) -> None:
                                    pass

                        def test_uninherited() -> None:
                            class LocalStore:
                                def load(self, key: str) -> str:
                                    return key

                                def save(self, key: str, value: str) -> None:
                                    pass
                    "#,
                } => ("pkg/test_service.py", "LocalStore"),
                implementation_defined_before_protocol => r#"
                    class MemoryStore:
                        def read(self, key: str) -> bytes:
                            return b""

                        def write(self, key: str, data: bytes) -> None:
                            pass

                    class Store(Protocol):
                        def read(self, key: str) -> bytes: ...
                        def write(self, key: str, data: bytes) -> None: ...
                "# => "MemoryStore",
                async_methods => r#"
                    class Store(Protocol):
                        async def read(self, key: str) -> bytes: ...
                        async def write(self, key: str, data: bytes) -> None: ...

                    class MemoryStore:
                        async def read(self, key: str) -> bytes:
                            return b""

                        async def write(self, key: str, data: bytes) -> None:
                            pass
                "# => "MemoryStore",
                extra_methods_on_implementation => r#"
                    class Store(Protocol):
                        def read(self, key: str) -> bytes: ...
                        def write(self, key: str, data: bytes) -> None: ...

                    class MemoryStore:
                        def read(self, key: str) -> bytes:
                            return b""

                        def write(self, key: str, data: bytes) -> None:
                            pass

                        def clear(self) -> None:
                            pass
                "# => "MemoryStore",
                generic_typing_extensions_protocol => r#"
                    from typing_extensions import Protocol

                    class Store(Protocol[T]):
                        def read(self, key: str) -> T: ...
                        def write(self, key: str, data: T) -> None: ...

                    class IntStore:
                        def read(self, key: str) -> int:
                            return 0

                        def write(self, key: str, data: int) -> None:
                            pass
                "# => "IntStore",
                qualified_typing_protocol => r#"
                    import typing

                    class Store(typing.Protocol):
                        def read(self, key: str) -> bytes: ...
                        def write(self, key: str, data: bytes) -> None: ...

                    class MemoryStore:
                        def read(self, key: str) -> bytes:
                            return b""

                        def write(self, key: str, data: bytes) -> None:
                            pass
                "# => "MemoryStore",
                implementation_with_unrelated_base => r#"
                    class Store(Protocol):
                        def read(self, key: str) -> bytes: ...
                        def write(self, key: str, data: bytes) -> None: ...

                    class CachedStore(LoggingMixin):
                        def read(self, key: str) -> bytes:
                            return b""

                        def write(self, key: str, data: bytes) -> None:
                            pass
                "# => "CachedStore",
                fake_with_helper_base => r#"
                    class Store(Protocol):
                        def read(self, key: str) -> bytes: ...
                        def write(self, key: str, data: bytes) -> None: ...

                    class FakeStore(BaseFake):
                        def read(self, key: str) -> bytes:
                            return b""

                        def write(self, key: str, data: bytes) -> None:
                            pass
                "# => "FakeStore",
                methods_of_extended_protocol_counted => r#"
                    class Reader(Protocol):
                        def read(self) -> bytes: ...

                    class ReadWriter(Reader, Protocol):
                        def write(self, data: bytes) -> None: ...

                    class Buffer:
                        def read(self) -> bytes:
                            return b""

                        def write(self, data: bytes) -> None:
                            pass
                "# => "Buffer",
                most_derived_protocol_reported => r#"
                    class Reader(Protocol):
                        def read(self) -> bytes: ...
                        def seek(self, offset: int) -> None: ...

                    class ReadWriter(Reader, Protocol):
                        def write(self, data: bytes) -> None: ...

                    class Buffer:
                        def read(self) -> bytes:
                            return b""

                        def seek(self, offset: int) -> None:
                            pass

                        def write(self, data: bytes) -> None:
                            pass
                "# => "Buffer",
                uninherited_unimported_same_package_protocol => {
                    "pkg/interfaces.py" => r#"
                        from typing import Protocol

                        class Store(Protocol):
                            def load(self, key: str) -> str: ...
                            def save(self, key: str, value: str) -> None: ...
                    "#,
                    "pkg/service.py" => r#"
                        class MemoryStore:
                            def load(self, key: str) -> str:
                                return key

                            def save(self, key: str, value: str) -> None:
                                pass
                    "#,
                } => ("pkg/service.py", "MemoryStore"),
                uninherited_unimported_protocol_in_test_file_outside_src => {
                    "pyproject.toml" => "[project]\nname = \"demo\"\n",
                    "src/pkg/__init__.py" => "",
                    "src/pkg/interfaces.py" => r#"
                        from typing import Protocol

                        class Store(Protocol):
                            def load(self, key: str) -> str: ...
                            def save(self, key: str, value: str) -> None: ...
                    "#,
                    "tests/test_service.py" => r#"
                        class StubStore:
                            def load(self, key: str) -> str:
                                return key

                            def save(self, key: str, value: str) -> None:
                                pass
                    "#,
                } => ("tests/test_service.py", "StubStore"),
                uninherited_type_checking_imported_protocol => {
                    "pkg/interfaces.py" => r#"
                        from typing import Protocol

                        class Store(Protocol):
                            def load(self, key: str) -> str: ...
                            def save(self, key: str, value: str) -> None: ...
                    "#,
                    "pkg/service.py" => r#"
                        from typing import TYPE_CHECKING

                        if TYPE_CHECKING:
                            from .interfaces import Store

                        class MemoryStore:
                            def load(self, key: str) -> str:
                                return key

                            def save(self, key: str, value: str) -> None:
                                pass
                    "#,
                } => ("pkg/service.py", "MemoryStore"),
                uninherited_cross_package_type_checking_imported_protocol => {
                    "other_pkg/interfaces.py" => r#"
                        from typing import Protocol

                        class Store(Protocol):
                            def load(self, key: str) -> str: ...
                            def save(self, key: str, value: str) -> None: ...
                    "#,
                    "pkg/service.py" => r#"
                        from typing import TYPE_CHECKING

                        if TYPE_CHECKING:
                            from other_pkg.interfaces import Store

                        class MemoryStore:
                            def load(self, key: str) -> str:
                                return key

                            def save(self, key: str, value: str) -> None:
                                pass
                    "#,
                } => ("pkg/service.py", "MemoryStore"),
                uninherited_unimported_protocol_in_allowed_architecture_component => {
                    ".omnicoach.toml" => r#"
                        [[architecture.components]]
                        name = "Core"
                        roots = ["pkg.core"]

                        [[architecture.components]]
                        name = "Api"
                        roots = ["pkg.api"]
                        depends-on = ["Core"]
                    "#,
                    "pkg/core/interfaces.py" => r#"
                        from typing import Protocol

                        class Store(Protocol):
                            def load(self, key: str) -> str: ...
                            def save(self, key: str, value: str) -> None: ...
                    "#,
                    "pkg/api/service.py" => r#"
                        class ApiStore:
                            def load(self, key: str) -> str:
                                return key

                            def save(self, key: str, value: str) -> None:
                                pass
                    "#,
                } => ("pkg/api/service.py", "ApiStore"),
                uninherited_facade_reexported_protocol_with_nontransitive_architecture => {
                    ".omnicoach.toml" => r#"
                        [architecture]
                        transitive-dependencies = false

                        [[architecture.components]]
                        name = "Internal"
                        roots = ["pkg.internal"]

                        [[architecture.components]]
                        name = "PublicApi"
                        roots = ["pkg.api"]
                        depends-on = ["Internal"]

                        [[architecture.components]]
                        name = "App"
                        roots = ["pkg.app"]
                        depends-on = ["PublicApi"]
                    "#,
                    "pkg/internal/store.py" => r#"
                        from typing import Protocol

                        class Store(Protocol):
                            def load(self, key: str) -> str: ...
                            def save(self, key: str, value: str) -> None: ...
                    "#,
                    "pkg/api/__init__.py" => r#"
                        from pkg.internal.store import Store
                    "#,
                    "pkg/app/service.py" => r#"
                        from pkg.api import Store

                        class MemoryStore:
                            def load(self, key: str) -> str:
                                return key

                            def save(self, key: str, value: str) -> None:
                                pass
                    "#,
                } => ("pkg/app/service.py", "MemoryStore"),
                most_derived_unimported_subprotocol_supersedes_imported_base_protocol => {
                    "pkg/base.py" => r#"
                        from typing import Protocol

                        class Reader(Protocol):
                            def read(self, key: str) -> str: ...
                            def exists(self, key: str) -> bool: ...
                    "#,
                    "pkg/extended.py" => r#"
                        from typing import Protocol
                        from .base import Reader

                        class ReadWriter(Reader, Protocol):
                            def write(self, key: str, value: str) -> None: ...
                    "#,
                    "pkg/service.py" => r#"
                        from .base import Reader

                        class FileBuffer:
                            def read(self, key: str) -> str:
                                return key

                            def exists(self, key: str) -> bool:
                                return True

                            def write(self, key: str, value: str) -> None:
                                pass
                    "#,
                } => ("pkg/service.py", "FileBuffer"),
                flags_external_base_when_only_subset_of_methods_override => r#"
                    from typing import Protocol, override

                    class Store(Protocol):
                        def read(self, key: str) -> bytes: ...
                        def write(self, key: str, data: bytes) -> None: ...

                    class PartialStep(ExternalBase):
                        @override
                        def read(self, key: str) -> bytes:
                            return b""

                        def write(self, key: str, data: bytes) -> None:
                            pass
                "# => "PartialStep",
                flags_generic_only_base_even_when_all_methods_override => r#"
                    from typing import Generic, Protocol, TypeVar, override

                    T = TypeVar("T")

                    class Store(Protocol):
                        def read(self, key: str) -> bytes: ...
                        def write(self, key: str, data: bytes) -> None: ...

                    class GenericStore(Generic[T]):
                        @override
                        def read(self, key: str) -> bytes:
                            return b""

                        @override
                        def write(self, key: str, data: bytes) -> None:
                            pass
                "# => "GenericStore",
                flags_no_base_class_even_when_all_methods_override => r#"
                    from typing import Protocol, override

                    class Store(Protocol):
                        def read(self, key: str) -> bytes: ...
                        def write(self, key: str, data: bytes) -> None: ...

                    class StandaloneStore:
                        @override
                        def read(self, key: str) -> bytes:
                            return b""

                        @override
                        def write(self, key: str, data: bytes) -> None:
                            pass
                "# => "StandaloneStore",
                local_protocol_exempted_by_override_does_not_shadow_imported_protocol => {
                    "other_pkg/interfaces.py" => r#"
                        from typing import Protocol

                        class Store(Protocol):
                            def read(self, key: str) -> bytes: ...
                            def write(self, key: str, data: bytes) -> None: ...
                            def flush(self) -> None: ...
                    "#,
                    "pkg/service.py" => r#"
                        from typing import Protocol, override
                        from other_pkg.interfaces import Store

                        def build() -> object:
                            class HybridStore(ExternalBase):
                                @override
                                def read(self, key: str) -> bytes:
                                    return b""

                                @override
                                def write(self, key: str, data: bytes) -> None:
                                    pass

                                def flush(self) -> None:
                                    pass

                            class Store(Protocol):
                                def read(self, key: str) -> bytes: ...
                                def write(self, key: str, data: bytes) -> None: ...

                            return HybridStore
                    "#,
                } => ("pkg/service.py", "HybridStore"),
                flags_other_package_importing_type_checking_shadowed_reexport => {
                    "pkg/__init__.py" => "",
                    "pkg/internal.py" => r#"
                        from typing import Protocol

                        class Store(Protocol):
                            def load(self, key: str) -> str: ...
                            def save(self, key: str, value: str) -> None: ...
                    "#,
                    "pkg/api.py" => r#"
                        from typing import TYPE_CHECKING, Protocol

                        if TYPE_CHECKING:
                            class Store(Protocol):
                                def load(self, key: str) -> str: ...
                                def save(self, key: str, value: str) -> None: ...
                        else:
                            from .internal import Store
                    "#,
                    "other_pkg/service.py" => r#"
                        from pkg.api import Store

                        class MemoryStore:
                            def load(self, key: str) -> str:
                                return key

                            def save(self, key: str, value: str) -> None:
                                pass
                    "#,
                } => ("other_pkg/service.py", "MemoryStore"),
                flags_in_root_test_file_across_forbidden_architecture_components => {
                    ".omnicoach.toml" => r#"
                        [[architecture.components]]
                        name = "Core"
                        roots = ["pkg.core"]

                        [[architecture.components]]
                        name = "Api"
                        roots = ["pkg.api"]
                        depends-on = ["Core"]
                    "#,
                    "pkg/api/interfaces.py" => r#"
                        from typing import Protocol

                        class ApiStore(Protocol):
                            def load(self, key: str) -> str: ...
                            def save(self, key: str, value: str) -> None: ...
                    "#,
                    "pkg/core/test_service.py" => r#"
                        class StubApiStore:
                            def load(self, key: str) -> str:
                                return key

                            def save(self, key: str, value: str) -> None:
                                pass
                    "#,
                } => ("pkg/core/test_service.py", "StubApiStore"),
                falls_back_to_legal_workspace_protocol_after_rejected_forbidden_import => {
                    ".omnicoach.toml" => r#"
                        [[architecture.components]]
                        name = "Core"
                        roots = ["pkg.core"]

                        [[architecture.components]]
                        name = "Forbidden"
                        roots = ["pkg.forbidden"]
                        depends-on = ["Core"]

                        [[architecture.components]]
                        name = "App"
                        roots = ["pkg.app"]
                        depends-on = ["Core"]
                    "#,
                    "pkg/core/store.py" => r#"
                        from typing import Protocol

                        class Store(Protocol):
                            def load(self, key: str) -> str: ...
                            def save(self, key: str, value: str) -> None: ...
                    "#,
                    "pkg/forbidden/reexport.py" => "from pkg.core.store import Store\n",
                    "pkg/app/service.py" => r#"
                        from typing import TYPE_CHECKING

                        if TYPE_CHECKING:
                            from pkg.forbidden.reexport import Store

                        class MemoryStore:
                            def load(self, key: str) -> str:
                                return key

                            def save(self, key: str, value: str) -> None:
                                pass
                    "#,
                } => ("pkg/app/service.py", "MemoryStore"),
                flags_production_fallback_script_when_explicitly_imported => {
                    "pyproject.toml" => r#"
                        [project]
                        name = "demo"
                    "#,
                    "src/pkg/__init__.py" => "",
                    "src/pkg/interfaces.py" => r#"
                        from typing import Protocol

                        class Store(Protocol):
                            def load(self, key: str) -> str: ...
                            def save(self, key: str, value: str) -> None: ...
                    "#,
                    "scripts/tool.py" => r#"
                        from pkg.interfaces import Store

                        class CliStore:
                            def load(self, key: str) -> str:
                                return key

                            def save(self, key: str, value: str) -> None:
                                pass
                    "#,
                } => ("scripts/tool.py", "CliStore"),
                flags_when_function_local_external_import_shadows_module_protocol => {
                    "pkg/__init__.py" => "",
                    "pkg/interfaces.py" => r#"
                        from typing import Protocol

                        class Store(Protocol):
                            def load(self, key: str) -> str: ...
                            def save(self, key: str, value: str) -> None: ...
                    "#,
                    "pkg/service.py" => r#"
                        from pkg.interfaces import Store

                        def build() -> object:
                            from external_lib import Store

                            class ExternalImpl(Store):
                                def load(self, key: str) -> str:
                                    return key

                                def save(self, key: str, value: str) -> None:
                                    pass

                            return ExternalImpl
                    "#,
                } => ("pkg/service.py", "ExternalImpl"),
                flags_when_else_branch_does_not_inherit_type_checking_branch_import => {
                    "pkg/__init__.py" => "",
                    "pkg/interfaces.py" => r#"
                        from typing import Protocol

                        class Store(Protocol):
                            def load(self, key: str) -> str: ...
                            def save(self, key: str, value: str) -> None: ...
                    "#,
                    "pkg/service.py" => r#"
                        from typing import TYPE_CHECKING
                        from external_lib import Store

                        def build() -> object:
                            if TYPE_CHECKING:
                                from pkg.interfaces import Store
                            else:
                                class ExternalImpl(Store):
                                    def load(self, key: str) -> str:
                                        return key

                                    def save(self, key: str, value: str) -> None:
                                        pass

                                return ExternalImpl
                    "#,
                } => ("pkg/service.py", "ExternalImpl"),
            ],
        },
    }
);
