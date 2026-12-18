//! Architectural component catalog and Directed Acyclic Graph (DAG) specification.
//!
//! Defines [`ArchitectureComponent`] and compile-time topological acyclicity assertions for
//! [`omnicoach_arch::architecture_component!`] declarations and intra-component `modules` DAGs across
//! the codebase.
//!
//! The `define_architecture!` block at the end of this file is the single list of components
//! and their allowed dependencies; design rationale is in
//! `docs/dev/decisions/006_architectural_dag_and_conformance.md`. `omnicoach arch` (and
//! `tests/architecture_conformance.rs` for repository-specific invariants such as `PascalCase`
//! naming, language isolation, and workspace export liveness) enforces:
//! - **Naming & completeness**: a component is named after its module path (`code_lint::ast` →
//!   `CodeLintAst`), every declared component has at least one `architecture_component!` root
//!   (`missing-architecture-root`), and every source file declares its component.
//! - **Reachability**: a module only imports from components its component depends on.
//! - **Sibling isolation**: rule files inherit their parent's component and never import
//!   from sibling rules; shared logic moves down to `code_lint::semantic` or `code_lint::ast`.
//! - **Single public path**: every item has one canonical path. Cross-component imports use
//!   `crate::`; `super::` / `self::` stay within a component subtree. A visible re-export
//!   (`reexported-public-item`, enforced by `omnicoach code`) is allowed only from a private direct
//!   child (`mod child; pub use self::child::Item;`), and a `macro_rules!` macro declares its path
//!   with `pub(crate) use name;` next to its definition (`#[macro_export]` only in `src/lib.rs`).
//! - **Encapsulation**: only `paths`, `diagnostic`, `rule_declaration`, `rule_selection`,
//!   `code_lint::ast`, `code_lint::project`, and `command_lint::command` use component-owned
//!   external crates (`owns_external`).
//! - **Scoped suppressions**: `omnicoach arch` rejects file-level `omni:disable-file` directives
//!   targeting architecture checks (`file-level-architecture-suppression`); exceptions require a
//!   reasoned inline or declaration-level `omni:ignore`.

omnicoach_arch::architecture_component!(Architecture);

omnicoach_arch::define_architecture! {
    // --- Shared Foundations ---
    /// The component catalog and its dependency graph (`architecture`).
    Architecture        => [],
    /// Rule names, source spans, violation templates and diagnostic output (`diagnostic`).
    Diagnostic          => [] (owns_external: ["line_index"]),
    /// VCS detection and the changed lines of a working copy (`diff`).
    Diff                => [],
    /// Host-independent lexical path math (`paths::lexical`) and OS-boundary canonicalization (`paths::os`).
    Paths               => [] (owns_external: ["path_clean"]) (modules: {
        lexical => [],
        os => [lexical],
    }),
    /// What every rule states about itself: name, template, languages, options, classification and doc (`rule_declaration`).
    RuleDeclaration     => [Diagnostic] (owns_external: ["tagonomy"]) (modules: {
        documentation => [],
        options => [],
        taxonomy => [],
    }),

    // --- Static Code Analysis Domain (`code_lint`) ---
    /// Parsed files and the syntax queries rules share, with parser crates encapsulated behind them (`code_lint::ast`).
    CodeLintAst         => [Diagnostic] (owns_external: ["ra_ap_syntax", "ruff_python_ast", "ruff_python_parser", "ruff_text_size"]),
    /// Cross-language facts computed over the AST: bindings, calls, comments (`code_lint::semantic`).
    CodeLintSemantic    => [CodeLintAst] (modules: {
        bindings => [],
        calls => [],
        comments => [],
        type_annotations => [],
    }),
    /// Multi-file project layout, symbol indexing, fact extraction, and architectural conformance (`code_lint::project`).
    CodeLintProject     => [CodeLintAst, Diagnostic, Paths] (owns_external: ["ignore"]) (modules: {
        foundation => [] (modules: {
            config => [],
            architecture => [config],
            source => [config],
            facts => [architecture],
        }),
        python => [foundation] (modules: {
            paths => [],
            layout => [paths],
            architecture => [layout, paths],
            index => [architecture, layout, paths],
            facts => [architecture, index, layout, paths],
            query => [architecture, index, layout, paths],
        }),
        rust => [foundation] (modules: {
            paths => [],
            layout => [paths],
            architecture => [layout, paths],
            index => [architecture, layout, paths],
            facts => [index, layout, paths],
            query => [layout, paths],
        }),
        context => [foundation, python, rust] (modules: {
            layout => [],
            index => [layout],
            discovery => [index, layout],
            query => [index],
        }),
    }),
    /// The code rule contract: a declaration, a file target and a check function (`code_lint::contract`).
    CodeLintContract    => [CodeLintProject, CodeLintSemantic, CodeLintAst, RuleDeclaration],
    /// Rule-selection, per-rule override, and user-global `[hook]` approval configuration resolved from `.omnicoach.toml` or global config (`config`).
    Config              => [CodeLintProject, Diagnostic, RuleDeclaration],
    /// Inline comment suppression tracker and directive policies (`code_lint::suppression`).
    CodeLintSuppression => [CodeLintContract, CodeLintSemantic, RuleDeclaration, Config],
    /// Policy shared by several code rules or by a rule and the test harness, built from AST and project facts (`code_lint::policy`).
    CodeLintPolicy      => [CodeLintProject, CodeLintAst, RuleDeclaration],
    /// Concrete static analysis linter rules (`code_lint::rules`).
    CodeLintRules       => [CodeLintProject, CodeLintContract, CodeLintPolicy, RuleDeclaration],
    /// Static code linting multi-file orchestration runner (`code_lint::runner`).
    CodeLintRunner      => [CodeLintProject, CodeLintRules, CodeLintSuppression, Diff, Paths],
    /// Alpha / experimental multi-level abstraction graph model, builder, and text renderers (`code_lint::graph`).
    CodeLintGraph       => [CodeLintProject, CodeLintAst, Diagnostic] (modules: {
        model => [],
        builder => [model],
        index => [model],
        query => [builder, index, model],
        render => [index, model],
    }),

    // --- Command Coaching Domain (`command_lint`) ---
    /// The intercepted command parser: shell input to commands and their arguments (`command_lint::command`).
    CommandLintCommand  => [Diagnostic, Paths] (owns_external: ["brush_parser"]) (modules: {
        model => [],
        cli_args => [model],
        wrappers => [model, cli_args],
        shell => [model, wrappers] (modules: {
            span_projection => [],
            ast_spans => [span_projection],
            lowering => [ast_spans],
        }),
    }),
    /// Jujutsu CLI parsing, revset boundedness, and repository state queries (`command_lint::vcs`).
    CommandLintVcs      => [CommandLintCommand] (modules: {
        revset => [],
        cli => [revset],
        client => [],
    }),
    /// The command rule contract: a declaration and a check over a parsed command (`command_lint::contract`).
    CommandLintContract => [CommandLintCommand, CommandLintVcs, RuleDeclaration],
    /// Concrete command coaching lint rules (`command_lint::rules`).
    CommandLintRules    => [CommandLintContract, RuleDeclaration],
    /// Command linting orchestration and interception runner (`command_lint::runner`).
    CommandLintRunner   => [CommandLintRules, Config],

    // --- Rule Selection ---
    /// Taxonomy queries, config selector resolution and rule option validation (`rule_selection`).
    RuleSelection       => [Diff, Paths, RuleDeclaration, CodeLintRules, CodeLintSuppression, CommandLintRules, Config] (owns_external: ["tagonomy"]),
    /// Rule list and single-rule Markdown rendering for discovery commands (`rule_catalog`).
    RuleCatalog         => [RuleSelection, RuleDeclaration],

    // --- Agent Lifecycle Hooks (`hook`) ---
    /// Agent-neutral tool-call evaluation, opt-in approval automation, per-agent protocol adapters, deferred warning queue, and in-memory virtual file patching (`hook`).
    Hook                => [CodeLintRunner, CommandLintCommand, CommandLintVcs, CommandLintRunner, RuleSelection, RuleCatalog, Diagnostic, Paths] (modules: {
        event => [],
        approval => [event],
        escalation => [event],
        warning_queue => [],
        virtual_edit => [event],
        runner => [approval, escalation, event, virtual_edit, warning_queue],
        antigravity => [event, runner, warning_queue],
    }),

    // --- Test Harness & Entrypoints ---
    /// The `rule_test!` harness and snapshot fixtures (`test_utils`).
    TestUtils           => [CodeLintContract, CodeLintProject, CodeLintPolicy, CommandLintContract],
    /// Command-line argument parsing, dispatch, and BrokenPipe-safe output (`cli`).
    Cli                 => [CodeLintRunner, CodeLintGraph, CommandLintRunner, Config, Diagnostic, Hook, RuleSelection, RuleCatalog],
    /// CLI entrypoints (`bin::*`).
    Bin                 => [Cli],
}
