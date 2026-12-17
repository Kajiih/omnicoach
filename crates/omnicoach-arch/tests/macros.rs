//! Integration tests exercising [`omnicoach_arch`] macros under strict lints.

#![deny(
    dead_code,
    missing_docs,
    rust_2018_idioms,
    unsafe_code,
    unused,
    unused_qualifications
)]
#![deny(clippy::all, clippy::pedantic, clippy::nursery)]

extern crate self as demo_pkg;

/// Simulated `src/architecture.rs` module.
pub mod architecture {
    omnicoach_arch::architecture_component!(Architecture);

    omnicoach_arch::define_architecture! {
        /// Component catalog.
        Architecture => [],
        /// Domain logic owning an external crate and nested submodule DAG.
        Domain => [] (owns_external: ["thiserror"]) (modules: {
            foundation => [] (modules: {
                error => [],
                model => [error],
            }),
            service => [foundation],
        }),
        /// Application layer.
        App => [Domain],
        /// Binary entrypoint in a separate compilation unit.
        Bin => [App]
    }
}

mod domain {
    omnicoach_arch::architecture_component!(Domain);
}

mod bin_entrypoint {
    omnicoach_arch::architecture_component!(demo_pkg::Bin);
}

#[expect(
    clippy::empty_enums,
    reason = "exercises an empty `define_architecture! {}` expansion under strict lints"
)]
mod empty_architecture {
    omnicoach_arch::define_architecture! {}
}

#[test]
fn generated_enum_lists_variants_in_declaration_order() {
    use architecture::ArchitectureComponent;

    assert_eq!(
        ArchitectureComponent::all(),
        &[
            ArchitectureComponent::Architecture,
            ArchitectureComponent::Domain,
            ArchitectureComponent::App,
            ArchitectureComponent::Bin,
        ]
    );
    assert!(ArchitectureComponent::Domain < ArchitectureComponent::App);
    assert_eq!(empty_architecture::ArchitectureComponent::all(), []);
}

#[test]
fn generated_enum_formats_and_hashes_variants() {
    use architecture::ArchitectureComponent;
    use std::collections::HashSet;

    let set: HashSet<ArchitectureComponent> =
        ArchitectureComponent::all().iter().copied().collect();

    assert_eq!(ArchitectureComponent::Domain.as_str(), "Domain");
    assert_eq!(ArchitectureComponent::App.as_ref(), "App");
    assert_eq!(format!("{}", ArchitectureComponent::Bin), "Bin");
    assert_eq!(set.len(), 4);
}

#[cfg(feature = "parse")]
#[test]
fn macro_and_parser_accept_the_same_full_clause_grammar() {
    use omnicoach_arch::{DefinedComponent, DefinedSubmodule, parse_define_architecture};

    macro_rules! capture_and_define {
        ($($body:tt)*) => {{
            mod contract_arch {
                omnicoach_arch::define_architecture! { $($body)* }
            }
            let _ = contract_arch::ArchitectureComponent::all();
            stringify!($($body)*)
        }};
    }

    let source = capture_and_define! {
        /// Core foundation.
        Core => [],
        /// Adapter owning an external crate and nested modules.
        Adapter => [Core] (owns_external: ["thiserror"]) (modules: {
            wire => [],
            codec => [wire] (modules: {
                v1 => [],
            }),
        }),
        /// Component with explicit empty clauses.
        EmptyClauses => [Core] (owns_external: []) (modules: {}),
        /// Top-level app.
        App => [Adapter],
    };

    let parsed = parse_define_architecture(source).expect("stringify! body must parse");
    let spans: Vec<core::ops::Range<usize>> = parsed
        .iter()
        .map(|component| {
            assert_eq!(&source[component.name_span.clone()], component.name);
            component.name_span.clone()
        })
        .collect();
    assert!(spans.windows(2).all(|pair| pair[0].end < pair[1].start));

    assert_eq!(
        parsed,
        vec![
            DefinedComponent {
                name: "Core".to_owned(),
                name_span: spans[0].clone(),
                depends_on: Vec::new(),
                owns_external: Vec::new(),
                submodules: Vec::new(),
            },
            DefinedComponent {
                name: "Adapter".to_owned(),
                name_span: spans[1].clone(),
                depends_on: vec!["Core".to_owned()],
                owns_external: vec!["thiserror".to_owned()],
                submodules: vec![
                    DefinedSubmodule {
                        name: "wire".to_owned(),
                        depends_on: Vec::new(),
                        submodules: Vec::new(),
                    },
                    DefinedSubmodule {
                        name: "codec".to_owned(),
                        depends_on: vec!["wire".to_owned()],
                        submodules: vec![DefinedSubmodule {
                            name: "v1".to_owned(),
                            depends_on: Vec::new(),
                            submodules: Vec::new(),
                        }],
                    },
                ],
            },
            DefinedComponent {
                name: "EmptyClauses".to_owned(),
                name_span: spans[2].clone(),
                depends_on: vec!["Core".to_owned()],
                owns_external: Vec::new(),
                submodules: Vec::new(),
            },
            DefinedComponent {
                name: "App".to_owned(),
                name_span: spans[3].clone(),
                depends_on: vec!["Adapter".to_owned()],
                owns_external: Vec::new(),
                submodules: Vec::new(),
            },
        ]
    );
}
