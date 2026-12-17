//! Flags Rust components declared in `define_architecture!` that have no tagged root module.

use crate::code_lint::ast::ParsedFile;
use crate::code_lint::contract::ArchitectureRule;
use crate::code_lint::project::ProjectContext;
use crate::diagnostic::{Diagnostic, Language, RuleName, ViolationTemplate, violation_template};
use crate::rule_declaration::{DeclaredCheck, ProjectExample, RuleDoc};
use std::path::Path;

const TEMPLATE: ViolationTemplate = violation_template! {
    summary: "Component `{component}` is declared in `define_architecture!` with no `architecture_component!` root module.",
    rationale: "A declared component with no tagged root module describes dead architecture and leaves the intended module subtree unmapped.",
    suggestion: "Add `architecture_component!({component})` at the top of its root module (or `architecture_component!(<crate>::{component})` in a binary target), or remove `{component}` from `define_architecture!`.",
};

/// The check's declaration.
pub const RULE: ArchitectureRule = ArchitectureRule {
    declaration: DeclaredCheck {
        name: RuleName("missing-architecture-root"),
        template: &TEMPLATE,
        languages: &[Language::Rust],
        doc: RuleDoc {
            summary: "Flags Rust components declared in `define_architecture!` that have no tagged root module.",
            what_it_does: indoc::indoc! {r"
                Checks every component listed in `define_architecture!` inside a Rust crate's
                `architecture` module (`src/architecture.rs` or `src/architecture/mod.rs`) and
                flags any component that is not claimed by at least one top-level
                `architecture_component!(...)` declaration in the crate's library or binary
                targets. Components declared via `[[architecture.components]]` in `.omnicoach.toml`
                are not checked here because TOML permits `roots = []` for virtual
                external-dependency-owning components."},
            why_is_this_bad: indoc::indoc! {r"
                A stale component entry left behind after removing or renaming a module hides the
                actual component layout from readers and lets callers depend on an empty placeholder
                name. Conversely, forgetting the `architecture_component!` marker on a new module
                means its intended component enforces no boundaries."},
            when_to_allow: None,
            known_problems: None,
            references: &[],
            examples: &[ProjectExample {
                language: Language::Rust,
                context: &[
                    (
                        "src/lib.rs",
                        indoc::indoc! {r"
                            mod architecture;
                            pub mod domain;
                        "},
                    ),
                    ("src/domain.rs", "architecture_component!(Domain);\n"),
                ],
                path: "src/architecture.rs",
                flagged: indoc::indoc! {r"
                    architecture_component!(Architecture);
                    define_architecture! {
                        Architecture => [],
                        Domain => [],
                        Ghost => [Domain],
                    }
                "},
                flagged_span: "Ghost",
                fixed: indoc::indoc! {r"
                    architecture_component!(Architecture);
                    define_architecture! {
                        Architecture => [],
                        Domain => [],
                    }
                "},
            }],
        },
    },
    check: check_file,
};

fn check_file(
    rule: &ArchitectureRule,
    path: &Path,
    file: &ParsedFile,
    project: &ProjectContext<'_>,
) -> Vec<Diagnostic> {
    let Some(findings) = project.file_architecture_findings(file, path) else {
        return Vec::new();
    };
    findings
        .missing_architecture_roots
        .iter()
        .map(|finding| {
            rule.diagnostic_at_span(
                path,
                file,
                finding.span,
                &[("component", &finding.component)],
            )
        })
        .collect()
}

#[cfg(test)]
crate::test_utils::rule_test!(
    RULE,
    repeat: Skip,
    {
        Rust => {
            pass: [
                all_declared_components_have_roots => {
                    "src/lib.rs" => "
                        mod architecture;
                        pub mod domain;
                    ",
                    "src/architecture.rs" => "
                        architecture_component!(Architecture);
                        define_architecture! {
                            Architecture => [],
                            Domain => [],
                        }
                    ",
                    "src/domain.rs" => "architecture_component!(Domain);",
                },
                binary_target_claims_declared_component => {
                    "Cargo.toml" => "[package]\nname = \"demo\"\n",
                    "src/lib.rs" => "pub mod architecture;",
                    "src/architecture.rs" => "
                        omnicoach_arch::architecture_component!(Architecture);
                        omnicoach_arch::define_architecture! {
                            Architecture => [],
                            Bin => [Architecture],
                        }
                    ",
                    "src/bin/demo.rs" => "
                        omnicoach_arch::architecture_component!(demo::Bin);
                        fn main() {}
                    ",
                },
                toml_empty_roots_allowed => {
                    ".omnicoach.toml" => r#"
                        [[architecture.components]]
                        name = "ExternalOnly"
                        roots = []
                        owns-external = ["serde"]
                    "#,
                    "src/lib.rs" => "pub fn run() {}",
                },
            ],
            fail: [
                declared_component_without_root => {
                    "src/lib.rs" => "
                        mod architecture;
                        pub mod domain;
                    ",
                    "src/architecture.rs" => "
                        architecture_component!(Architecture);
                        define_architecture! {
                            Architecture => [],
                            Domain => [],
                            Ghost => [Domain],
                        }
                    ",
                    "src/domain.rs" => "architecture_component!(Domain);",
                } => ("src/architecture.rs", {
                    span: "Ghost",
                    summary: "Ghost",
                    suggestion: "architecture_component!(Ghost)",
                }),
                architecture_mod_rs_without_root => {
                    "src/lib.rs" => "
                        mod architecture;
                        pub mod domain;
                    ",
                    "src/architecture/mod.rs" => "
                        architecture_component!(Architecture);
                        define_architecture! {
                            Architecture => [],
                            Domain => [],
                            Phantom => [Domain],
                        }
                    ",
                    "src/domain.rs" => "architecture_component!(Domain);",
                } => ("src/architecture/mod.rs", "Phantom"),
                cfg_test_only_marker_does_not_claim_root => {
                    "src/lib.rs" => "
                        mod architecture;
                        pub mod domain;
                    ",
                    "src/architecture.rs" => "
                        architecture_component!(Architecture);
                        define_architecture! {
                            Architecture => [],
                            Domain => [],
                        }
                    ",
                    "src/domain.rs" => "
                        #[cfg(test)]
                        mod unit_checks {
                            architecture_component!(Domain);
                        }
                    ",
                } => ("src/architecture.rs", "Domain"),
            ],
        },
    }
);

#[cfg(test)]
fn check_missing_roots(files: &[(&str, &str)], target_path: &str) -> Vec<Diagnostic> {
    use crate::code_lint::project::{MemoryFileSource, ProjectConfig, ProjectIndex};

    let root = Path::new(MemoryFileSource::VIRTUAL_ROOT);
    let memory = MemoryFileSource::from_relative_files(root, files);
    let index = ProjectIndex::discover_with_config(root, &memory, &ProjectConfig::default())
        .expect("discover virtual project");
    let (_, source) = files
        .iter()
        .find(|&&(path, _)| path == target_path)
        .expect("target file must exist in fixture");
    let parsed = ParsedFile::new(source, Language::Rust);
    RULE.check_file(
        &root.join(target_path),
        &parsed,
        &ProjectContext::new(&index),
    )
}

#[cfg(test)]
#[test]
fn reports_every_missing_root_in_declaration() {
    let source = indoc::indoc! {r"
        architecture_component!(Architecture);
        define_architecture! {
            Architecture => [],
            GhostOne => [Architecture],
            GhostTwo => [GhostOne],
        }
    "};
    let diagnostics = check_missing_roots(
        &[
            ("src/lib.rs", "mod architecture;\n"),
            ("src/architecture.rs", source),
        ],
        "src/architecture.rs",
    );
    let slices: Vec<&str> = diagnostics
        .iter()
        .map(|diagnostic| &source[diagnostic.location.span.start..diagnostic.location.span.end])
        .collect();
    assert_eq!(slices, vec!["GhostOne", "GhostTwo"]);
}

#[cfg(test)]
#[test]
fn ignores_define_architecture_outside_architecture_module() {
    let architecture_source = indoc::indoc! {r"
        architecture_component!(Architecture);
        define_architecture! {
            Architecture => [],
            Domain => [],
            Ghost => [Domain],
        }
    "};
    let domain_source = indoc::indoc! {r"
        architecture_component!(Domain);
        define_architecture! {
            Ghost => [],
        }
    "};
    let diagnostics = check_missing_roots(
        &[
            ("src/lib.rs", "mod architecture;\npub mod domain;\n"),
            ("src/architecture.rs", architecture_source),
            ("src/domain.rs", domain_source),
        ],
        "src/domain.rs",
    );
    assert_eq!(diagnostics, Vec::new());
}
