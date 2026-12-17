# omnicoach-arch

Declarative Rust component DAG macros (and an opt-in parser for the same DSL) paired with [`omnicoach`](https://github.com/Kajiih/omnicoach).

> **What this crate enforces vs. `omnicoach`:** `omnicoach-arch` checks **declaration order** (rejecting forward or cyclic edges with `E0080`), **duplicate module markers** (`E0428`), and **unknown component variant names** (`E0599`) at compile time via `rustc`. Actual import-boundary, sibling-isolation, re-export, and `owns_external` enforcement runs via `omnicoach code` (or `omnicoach hook`). To run only the 8 architecture rules without the remaining code rules, set `select = ["architecture"]` in `.omnicoach.toml`.

## Features

- **Default (`default = []`, `#![no_std]`, 0 dependencies):** exports `define_architecture!` and `architecture_component!`. Safe for runtime `[dependencies]` on native, `musl`, and `wasm32-unknown-unknown` targets.
- **`parse` (opt-in):** exports `parse_define_architecture`, `parse_component_arg`, `DefinedComponent`, `DefinedSubmodule`, `ComponentRef`, and `ParseError` backed by `syn` (`parsing` only) and `thiserror`. Intended for tooling such as `omnicoach` itself; macro-only consumers do not need it.

## Usage

### 1. Define the component DAG in `src/architecture.rs`

```rust
omnicoach_arch::architecture_component!(Architecture);

omnicoach_arch::define_architecture! {
    /// Component catalog and dependency graph.
    Architecture => [],
    /// Core domain logic; the only component allowed to import `thiserror`.
    Domain => [] (owns_external: ["thiserror"]) (modules: {
        error => [],
        model => [error],
    }),
    /// Application wiring and CLI dispatch.
    Cli => [Domain],
    /// Binary entrypoint (`src/bin/*`).
    Bin => [Cli],
}
```

`define_architecture!` generates `pub enum ArchitectureComponent` deriving `Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash`, along with `pub const fn all() -> &'static [Self]` (in declaration order), `pub const fn as_str(self) -> &'static str`, `AsRef<str>`, and `Display`.

### 2. Expose `architecture` in `src/lib.rs`

```rust
#[doc(hidden)]
pub mod architecture;
pub mod cli;
pub mod domain;
```

Rust compiles each `src/bin/<name>.rs`, `src/main.rs` (when paired with `src/lib.rs`), and `tests/<name>.rs` file as a separate crate, so `pub mod architecture;` is required when any of those targets references `ArchitectureComponent`. Pure-library crates without external binary or test references can use `pub(crate) mod architecture;`. No `#[macro_export]` is needed in `src/lib.rs`.

### 3. Tag each component root module

Inside the library crate (`src/domain.rs`, `src/cli.rs`, or a single-binary `src/main.rs`):

```rust
omnicoach_arch::architecture_component!(Domain);
```

Inside a separate binary target (`src/bin/my_pkg.rs`, or `src/main.rs` when paired with `src/lib.rs`):

```rust
omnicoach_arch::architecture_component!(my_pkg::Bin);
```

## Parsing the DSL (`feature = "parse"`)

Enable `features = ["parse"]` to parse the delimiter-stripped body of `define_architecture!` or argument of `architecture_component!`:

```rust
#[cfg(feature = "parse")]
{
    let components = omnicoach_arch::parse_define_architecture(
        r#"Domain => [] (owns_external: ["thiserror"]) (modules: { model => [] }),"#,
    )?;
    let marker = omnicoach_arch::parse_component_arg("my_pkg::Bin")?;
    assert_eq!(components[0].name, "Domain");
    assert_eq!(marker.component(), "Bin");
}
```

Unknown, duplicate, or out-of-order parenthesized clauses fail closed with a structured `ParseError`.
