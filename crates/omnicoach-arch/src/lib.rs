//! Declarative Rust component DAG macros (and an opt-in DSL parser) paired with `omnicoach`.
//!
//! # What this crate enforces vs. `omnicoach`
//!
//! `omnicoach-arch` checks **declaration order** (rejecting forward or cyclic dependencies with
//! `E0080`), **duplicate module markers** (`E0428`), and **unknown component names** (`E0599`) at
//! compile time via `rustc`. Actual import-boundary, sibling-isolation, missing-root, and
//! `owns_external` enforcement runs via `omnicoach arch` (and non-blocking `omnicoach hook`
//! coaching during edits).
//!
//! # Crate features
//!
//! - **Default (`default = []`, `#![no_std]`, zero dependencies):** [`define_architecture!`] and
//!   [`architecture_component!`].
//! - **`parse` (opt-in):** exposes `parse_define_architecture`, `parse_component_arg`,
//!   `DefinedComponent`, `DefinedSubmodule`, `ComponentRef`, and `ParseError`, failing closed on
//!   empty declarations and unknown, duplicate, or out-of-order clauses.
//!
//! # Example
//!
//! ```rust
//! pub mod architecture {
//!     omnicoach_arch::architecture_component!(Architecture);
//!
//!     omnicoach_arch::define_architecture! {
//!         /// Component catalog.
//!         Architecture => [],
//!         /// Core domain model.
//!         Domain => [] (owns_external: ["thiserror"]) (modules: {
//!             error => [],
//!             model => [error],
//!         }),
//!         /// Command-line interface.
//!         Cli => [Domain],
//!     }
//! }
//!
//! mod domain {
//!     omnicoach_arch::architecture_component!(Domain);
//! }
//!
//! fn main() {
//!     use architecture::ArchitectureComponent;
//!
//!     assert_eq!(
//!         ArchitectureComponent::all(),
//!         &[
//!             ArchitectureComponent::Architecture,
//!             ArchitectureComponent::Domain,
//!             ArchitectureComponent::Cli,
//!         ]
//!     );
//!     assert_eq!(ArchitectureComponent::Domain.as_str(), "Domain");
//!     assert_eq!(ArchitectureComponent::Domain.as_ref(), "Domain");
//!     assert_eq!(ArchitectureComponent::Cli.to_string(), "Cli");
//! }
//! ```

#![cfg_attr(not(feature = "parse"), no_std)]

#[cfg(feature = "parse")]
mod parse;

#[cfg(feature = "parse")]
pub use self::parse::{
    ComponentRef, DefinedComponent, DefinedSubmodule, ParseError, parse_component_arg,
    parse_define_architecture,
};

/// Internal recursive helper invoked by [`define_architecture!`] via `$crate::__define_submodules!`.
#[doc(hidden)]
#[macro_export]
macro_rules! __define_submodules {
    () => {};
    ($(
        $sub:ident => [ $( $( $sub_dep:ident ),+ $(,)? )? ] $( (modules: { $($nested:tt)* }) )?
    ),+ $(,)?) => {
        const _: () = {
            struct _SubmoduleOrder {
                $( $sub: usize, )+
            }
            let mut _index = 0usize;
            let _order = _SubmoduleOrder {
                $(
                    $sub: {
                        let current = _index;
                        _index += 1;
                        current
                    },
                )+
            };
            let _ = ( $( _order.$sub, )+ );
            $(
                $( $(
                    ::core::assert!(
                        _order.$sub_dep < _order.$sub,
                        ::core::concat!(
                            "submodule `",
                            ::core::stringify!($sub),
                            "` cannot depend on sibling `",
                            ::core::stringify!($sub_dep),
                            "`: dependencies must be declared before their dependents in `modules: {{ ... }}` to guarantee acyclicity",
                        ),
                    );
                )+ )?
                $crate::__define_submodules!($( $($nested)* )?);
            )+
        };
    };
}

/// Defines `pub enum ArchitectureComponent` and compile-time `const` assertions requiring every
/// component and submodule dependency to be declared before its dependent (acyclic by construction).
///
/// Generated `ArchitectureComponent` implements `Debug`, `Clone`, `Copy`, `PartialEq`, `Eq`,
/// `PartialOrd`, `Ord`, `Hash`, `AsRef<str>`, and `Display`, plus
/// `pub const fn all() -> &'static [Self]` and `pub const fn as_str(self) -> &'static str`.
///
/// Invoke this macro inside `src/architecture.rs` (or `src/architecture/mod.rs`) so `omnicoach`
/// recognizes it.
///
/// # Compile-time checks
///
/// Forward or cyclic component dependencies fail to compile:
///
/// ```compile_fail,E0080
/// omnicoach_arch::define_architecture! {
///     Cli => [Domain],
///     Domain => [],
/// }
/// ```
///
/// Forward or cyclic dependencies inside nested `modules: { ... }` fail to compile:
///
/// ```compile_fail,E0080
/// omnicoach_arch::define_architecture! {
///     Project => [] (modules: {
///         foundation => [] (modules: {
///             consumer => [core],
///             core => [],
///         }),
///     }),
/// }
/// ```
/// Non-string literals in `owns_external` fail to compile:
///
/// ```compile_fail,E0308
/// omnicoach_arch::define_architecture! {
///     Domain => [] (owns_external: [123]),
/// }
/// ```
///
/// Empty `define_architecture! {}` declarations fail to compile:
///
/// ```compile_fail
/// omnicoach_arch::define_architecture! {}
/// ```
///
/// Lone commas in empty lists fail to compile:
///
/// ```compile_fail
/// omnicoach_arch::define_architecture! {
///     Domain => [,],
/// }
/// ```
#[macro_export]
macro_rules! define_architecture {
    ($(
        $(#[$meta:meta])*
        $node:ident => [ $( $( $dep:ident ),+ $(,)? )? ]
            $( (owns_external: [ $( $( $ext:literal ),+ $(,)? )? ]) )?
            $( (modules: { $($mods:tt)* }) )?
    ),+ $(,)?) => {
        /// Architectural components representing bounded functional units across the codebase.
        #[derive(
            ::core::fmt::Debug,
            ::core::clone::Clone,
            ::core::marker::Copy,
            ::core::cmp::PartialEq,
            ::core::cmp::Eq,
            ::core::cmp::PartialOrd,
            ::core::cmp::Ord,
            ::core::hash::Hash,
        )]
        pub enum ArchitectureComponent {
            $(
                $(#[$meta])*
                $node,
            )+
        }

        impl ArchitectureComponent {
            /// All declared components in topological declaration order.
            #[must_use]
            pub const fn all() -> &'static [Self] {
                &[ $( Self::$node, )+ ]
            }

            /// The component's declared identifier as a static string slice.
            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self {
                    $( Self::$node => ::core::stringify!($node), )+
                }
            }
        }

        impl ::core::convert::AsRef<str> for ArchitectureComponent {
            fn as_ref(&self) -> &str {
                self.as_str()
            }
        }

        impl ::core::fmt::Display for ArchitectureComponent {
            fn fmt(&self, formatter: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                formatter.write_str(self.as_str())
            }
        }

        const _: () = {
            $(
                let _: &[&::core::primitive::str] = &[ $( $( $( $ext, )+ )? )? ];
                $( $(
                    ::core::assert!(
                        (ArchitectureComponent::$dep as usize) < (ArchitectureComponent::$node as usize),
                        ::core::concat!(
                            "ArchitectureComponent::",
                            ::core::stringify!($node),
                            " cannot depend on ArchitectureComponent::",
                            ::core::stringify!($dep),
                            ": dependencies must be declared before their dependents in define_architecture! to guarantee acyclicity",
                        ),
                    );
                )+ )?
                $crate::__define_submodules!($( $($mods)* )?);
            )+
        };
    };
}

/// Declares the `ArchitectureComponent` that the enclosing root module belongs to.
///
/// Inside the library crate (or a single-binary `src/main.rs`), pass the variant name directly
/// (`architecture_component!(Domain)`). Inside a separate binary target (`src/bin/<pkg>.rs`, or
/// `src/main.rs` when paired with `src/lib.rs`), qualify it with the library crate identifier
/// (`architecture_component!(my_pkg::Bin)`).
///
/// # Compile-time checks
///
/// Unknown component names fail to compile:
///
/// ```compile_fail,E0599
/// pub mod architecture {
///     omnicoach_arch::define_architecture! {
///         Domain => [],
///     }
/// }
/// mod billing {
///     omnicoach_arch::architecture_component!(Billing);
/// }
/// fn main() {}
/// ```
///
/// Duplicate declarations in the same module fail to compile:
///
/// ```compile_fail,E0428
/// pub mod architecture {
///     omnicoach_arch::define_architecture! {
///         Domain => [],
///         Cli => [Domain],
///     }
/// }
/// mod domain {
///     omnicoach_arch::architecture_component!(Domain);
///     omnicoach_arch::architecture_component!(Cli);
/// }
/// fn main() {}
/// ```
#[expect(
    clippy::crate_in_macro_def,
    reason = "intentionally resolves `crate::architecture::ArchitectureComponent` in the invoking crate"
)]
#[macro_export]
macro_rules! architecture_component {
    ($component:ident) => {
        const _ARCHITECTURE_COMPONENT: crate::architecture::ArchitectureComponent =
            crate::architecture::ArchitectureComponent::$component;
    };
    ($krate:ident :: $component:ident) => {
        const _ARCHITECTURE_COMPONENT: ::$krate::architecture::ArchitectureComponent =
            ::$krate::architecture::ArchitectureComponent::$component;
    };
}
