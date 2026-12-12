# Type-Annotation & Collection Signature Rules: 06 Follow-ups Design (`B1-adhoc` + `B2`)

> **Status: VALIDATED (user, 2026-12-12).** Covers the two validated type-annotation and interface-declaration follow-ups from [04_followups_validation.md](04_followups_validation.md): explicit type-alias RHS inspection in `adhoc-type-annotation` (`B1-adhoc`), and in-repo `Protocol`, `ABC`, `@abstractmethod`, and Rust `trait` declaration coverage across signature, return, and attribute rules (`B2`), plus the two rules (`non-boolean-predicate` and `identical-positional-types`) aligned by unifying `ast::collect_function_returns` and `PythonFunctionSignature::has_imposed_signature`.

## 1. Scope, Goals, and Non-Goals

### Goals

1. **Inspect explicit type-alias definitions in `adhoc-type-annotation` (`B1-adhoc`):** Collect right-hand side type expressions of explicit Python type aliases (PEP 613 `Name: TypeAlias = <rhs>` and PEP 695 `type Name[...] = <rhs>`) and Rust non-trait-impl `type Name<...> = <rhs>;` definitions (excluding `impl Trait for Type` associated types and inline tests) in `ast::collect_type_annotation_candidates`, and fix `collect_rust_candidates_type` so generic type arguments across all path segments of same-file `struct`/`enum`/`type` definitions and qualifier segments (`Outer<(Width, Height)>::Assoc`) are traversed rather than skipped.
2. **Preserve the nominal-type pit of success (`B1-adhoc`):** Flag explicit type aliases matching a banned pattern uniformly—including when an alias shares the name of `=> <replacement>`—so nominal types (`struct`, `NamedTuple`, frozen dataclass, `Protocol`) remain the default replacement rather than thin aliases, and document single-site `omni:ignore[adhoc-type-annotation] -- <reason>` in `RuleDoc::when_to_allow` for projects whose intended replacement is genuinely one centralized type alias.
3. **Inspect in-repo interface declarations while keeping imposed implementations exempt (`B2`):** Stop treating interface **declarations** (Python `Protocol`, `ABC`, `@abstractmethod`; Rust `trait` methods) as externally imposed signatures across signature, return, and attribute rules, while keeping genuinely imposed signatures (`@override`, `@overload`, `@pytest.fixture`, `@<fn>.register`, `@<prop>.setter`, data-model dunders other than `__init__`/`__new__`/`__call__`, and Rust `impl Trait for Type` blocks) exempt.
4. **Preserve soundness on body-dependent rules and body-fallback inference (`B2`):** Keep body-inspecting rules (`mutable-collection-parameter`, `specific-collection-parameter`, `mutable-collection-attribute`) and unannotated return-shape inference sound where a declaration's body does not govern all implementations: exempt stubs, `@abstractmethod` (including PEP 3119 non-stub `super()` hooks), and `Protocol` members from body-usage parameter rules, return `ReturnShape::Unknown` for unannotated `@abstractmethod` bodies, and keep `Protocol` and `TypedDict` exempt from `mutable-collection-attribute` while checking concrete non-stub `ABC` methods and `ABC` attributes (which share regular base classes' `RequireExplanation` boundary for subclass-only mutation).
5. **Simplify abstractions as part of the change:** Delete newly obsolete wrappers (`PythonClassInfo::is_interface`, `is_interface_method`, `policy::is_exempt_from_signature_rules`, `is_trait_or_trait_impl_function`) and unify Rust's trait-impl associated-item check into one CST helper in `ast::rust::tree`, breaking the hidden `ast::rust::returns` ↔ `ast::rust::annotations` dependency cycle ([ADR 012](../decisions/012_module_placement_by_abstraction.md) P3, P6, P7).

### Non-Goals

- **Positional tuples on type aliases (`B1-tuple`):** Dropped at G4 (`57%` stdlib-imposed FPs in Python; private `HashMap`-key aliases in Rust; see [not_pursued_rules.md](../not_pursued_rules.md)).
- **Unannotated Python alias assignments (`Pair = tuple[Width, Height]`):** Syntactically indistinguishable from runtime subscript expressions without type inference; only explicit PEP 613 `TypeAlias` and PEP 695 `type` aliases are collected.
- **Type-alias expansion at use sites:** `adhoc-type-annotation`, `positional-tuple-*`, and collection rules do not expand alias references inside function or attribute annotations.
- **Generic parameter bounds / `where` clauses:** Neither Python PEP 695 `TypeParams` bounds (`type Boxed[T: ...] = ...`) nor Rust `where` clauses / associated-type bounds (`trait T { type Item: ...; }`) are inspected, matching existing signature rules.
- **Docstring follow-ups (`unordered-docstring-parameter`):** Handled in a separate design and commit series (see [03_validation.md](../unordered_docstring_parameter/03_validation.md)).

---

## 2. Abstraction Layers and Module Placement

Per [ADR 006](../decisions/006_architectural_dag_and_conformance.md) and [ADR 012](../decisions/012_module_placement_by_abstraction.md), `CodeLintAst` owns pure language facts (imposed signatures, `@abstractmethod`, `Protocol`/`ABC`, Rust `impl Trait` associated items, type-alias RHS roots), `CodeLintSemantic` continues matching configured patterns uniformly against `ast::collect_type_annotation_candidates` without special-casing alias syntax or replacement text, `CodeLintPolicy` owns the multi-fact body-usage exemption shared by body-inspecting parameter rules, and `CodeLintRules` stays thin.

### Figure 1: Pure facts live in `CodeLintAst`; `CodeLintSemantic` matches uniformly; body-usage policy stays in `CodeLintPolicy`

```mermaid
flowchart TD
    RulesSig["Signature & Return Rules (8 rules)<br/>concrete-collection-{param,ret}, mutable-collection-ret,<br/>positional-tuple-{param,ret}, nullable-collection-ret,<br/>non-boolean-predicate, identical-positional-types"]
    RulesAttr["Attribute Rules (3 rules)<br/>concrete-collection-attr, positional-tuple-attr,<br/>mutable-collection-attr (skips is_protocol / is_typed_dict)"]
    RulesBody["Body-Usage Parameter Rules (2 rules)<br/>mutable-collection-param, specific-collection-param"]
    RuleAdhoc["rules::adhoc_type_annotation (1 rule)"]

    Policy["code_lint::policy<br/>is_exempt_from_body_usage_rules<br/>(imposed || stub || abstractmethod || Protocol)"]
    Semantic["semantic::type_annotations<br/>find_banned_type_annotations<br/>(uniform candidate matching)"]

    AstFacade["ast::{type_annotations,returns}<br/>collect_parameter_annotations, collect_attribute_annotations,<br/>collect_function_returns, collect_type_annotation_candidates"]
    AstPy["ast::python::{functions,classes,annotations,returns}<br/>has_imposed_signature (no abstractmethod), is_abstract_method,<br/>is_protocol, collect_type_alias_annotations"]
    AstRs["ast::rust::{tree,annotations,returns,bindings}<br/>tree::is_trait_impl_assoc_item (sole derivation),<br/>collect_type_alias_annotations"]

    RulesSig --> AstFacade
    RulesSig --> AstPy
    RulesAttr --> AstFacade
    RulesAttr --> AstPy
    RulesBody --> Policy
    RuleAdhoc --> Semantic
    Policy --> AstPy
    Semantic --> AstFacade
    AstFacade --> AstPy
    AstFacade --> AstRs
```

### Module Placement Table

| Item | One-sentence contract | Owner | Why not elsewhere |
| :--- | :--- | :--- | :--- |
| `is_trait_impl_assoc_item(node: &SyntaxNode) -> bool` | Reports whether a Rust syntax node is an associated item (`Fn`, `TypeAlias`, `Const`) directly inside an `impl Trait for Type` block. | `ast::rust::tree` | Pure Rust CST navigation shared by `returns`, `annotations`, and `bindings`; eliminates duplicate CST walks and breaks the `returns` ↔ `annotations` cycle (ADR 012 P3, P6). |
| `PythonFunctionSignature::is_abstract_method(&self) -> bool` (`pub(in crate::code_lint)`) | Reports whether the function carries `@abstractmethod` or `@abc.abstractmethod` (import-resolved). | `ast::python::functions` | Pure Python function decorator fact; separated from `has_imposed_signature()` because `@abstractmethod` declares an author-chosen contract rather than an externally imposed signature (ADR 012 P7). |
| `collect_type_alias_annotations` & `collect_type_annotation_candidates` (`pub(in crate::code_lint::ast)`) | Extracts explicit type-alias RHS `AstNode` roots (Python PEP 613 `TypeAlias` & PEP 695 `type`; Rust non-trait-impl `type` with RHS outside inline tests) and lowers all root `AstNode`s to `TypeAnnotationCandidate`s. | `ast::type_annotations` + `ast::{python,rust}::annotations` | Parser-backed syntax fact returning the same `Vec<AstNode<'_>>` root type as parameter, return, and attribute collectors; `pub(in crate::code_lint::ast)` matches `collect_declaration_scopes` with no speculative public export. |
| `policy::is_exempt_from_body_usage_rules` | Exempts imposed signatures, stub bodies, `@abstractmethod`, and `Protocol` methods from body-inspecting parameter rules (`mutable-collection-parameter`, `specific-collection-parameter`). | `code_lint::policy` | Combines four independent AST facts into policy shared by two rules; replaces `is_exempt_from_signature_rules` (deleted as redundant with `has_imposed_signature()`). |

No changes to `src/architecture.rs` are required; all dependencies stay within the existing component DAG (`CodeLintAst` ← `CodeLintSemantic`, `CodeLintPolicy` ← `CodeLintRules`).

---

## 3. Design Decisions (`D1`–`D7`)

### `D1` — Explicit Type-Alias RHS Collection and Local Generic Recursion (`B1-adhoc`, `CodeLintAst`)

Declare both `collect_type_alias_annotations(file: &ParsedFile) -> Vec<AstNode<'_>>` and `collect_type_annotation_candidates(file, roots: &[AstNode<'_>])` as `pub(in crate::code_lint::ast) fn` in `ast/{python,rust}/annotations.rs` (re-exported via `pub(super) use` in `ast/{python,rust}.rs`, matching `collect_declaration_scopes`). In [src/code_lint/ast/type_annotations.rs](../../../src/code_lint/ast/type_annotations.rs), `collect_type_annotation_candidates(file)` chains `collect_type_alias_annotations(file)` onto the existing `Vec<AstNode<'_>>` roots from parameter, return, and attribute collectors, sorts by `AstNode::span`, and dispatches to the language-specific candidate collector.

#### Python extraction (`ast::python::annotations::collect_type_alias_annotations`)

Walk statements with `ruff_python_ast::statement_visitor::StatementVisitor` (`walk_body` / `walk_stmt`), capturing module-level, `if TYPE_CHECKING:` / conditional-block, class-scoped, and nested explicit aliases in source order without walking expression subtrees:

1. **PEP 695 `Stmt::TypeAlias(type_alias)`:** Emit `AstNode::from_span(file, span_from_ruff_range(type_alias.value.range()))`.
2. **PEP 613 `Stmt::AnnAssign(annotated)`:** When `matches!(annotated.target.as_ref(), Expr::Name(_))`, `has_type_alias_annotation_expr(&annotated.annotation, file)` is `true`, and `annotated.value` is `Some(value)`, emit `AstNode::from_span(file, span_from_ruff_range(value.range()))`.
   - Tighten existing `has_type_alias_annotation_expr` (`src/code_lint/ast/python/annotations.rs:212-217`) to check `TYPE_ALIAS_PATHS = &["TypeAlias", "typing.TypeAlias", "typing_extensions.TypeAlias"]` (matching sibling `FINAL_PATHS`, `CLASS_VAR_PATHS`, `INIT_VAR_PATHS` and its own doc comment instead of accepting `dataclasses.TypeAlias` / `collections.abc.TypeAlias` / `builtins.TypeAlias`). It still resolves import aliases and `Annotated[TypeAlias, ...]` while rejecting locally shadowed `class TypeAlias` or third-party `mylib.TypeAlias`.
   - Simple `Expr::Name` target ignores attribute targets (`self.size: TypeAlias = ...`) and subscript targets; `AnnAssign` without a value (`X: TypeAlias`) is skipped.
   - Stringified forward-reference RHS values (`X: TypeAlias = "tuple[Width, Height]"`) produce `TypeShape::Other`, matching existing string-annotation behavior.
   - Class-body `TypeAlias` (`class Box: Size: TypeAlias = tuple[Width, Height]`) has its `annotation` span (`TypeAlias`) collected by `collect_attribute_annotations` and its distinct `value` span (`tuple[Width, Height]`) collected here, with zero span collision.

#### Rust extraction (`ast::rust::annotations::collect_type_alias_annotations` and local generic recursion)

1. Iterate `parsed.tree().syntax().descendants().filter_map(ast::TypeAlias::cast)`:
   - Skip when `is_trait_impl_assoc_item(type_alias.syntax())` is `true` (exempting `impl Trait for Type { type Output = ...; }`).
   - Skip when `node.is_in_rust_inline_test()` is `true` (exempting `#[cfg(test)]` modules and `#[test]` functions).
   - Require `type_alias.ty()` (abstract trait associated types `trait T { type Output; }` and bound-only `trait T { type Output: Display; }` have `ty() == None` and are skipped; default trait associated types `trait T { type Output = ...; }` and inherent `impl S { type Output = ...; }` are inspected).
   - Emit `AstNode::from_span(file, span_from_rowan_range(rhs_type.syntax().text_range()))`.
2. **Fix local-generic and multi-segment traversal in `collect_rust_candidates_type`:** Currently `collect_rust_candidates_type` (`src/code_lint/ast/rust/annotations.rs:361-369`) recurses into `ast::Type::PathType` arguments via `extract_path_type_generics`, which calls `normalized.resolve(file)?` (returning `None` for any same-file `struct`, `enum`, or `type` alias because it is `ResolvedName::Local`) and inspects only the terminal segment. That silently skips nested banned shapes such as `struct Envelope<T>(T); type BoxSize = Envelope<(Width, Height)>;`, `type Wrapper<T> = Option<T>; type Dimensions = Wrapper<(Width, Height)>;`, and `Outer<(Width, Height)>::Assoc`. Extract a private helper `generic_type_args(generic_args: &ast::GenericArgList) -> Vec<ast::Type>` in `ast/rust/annotations.rs` shared by `collect_rust_candidates_type`, `build_path_type_shape`, and `extract_path_type_generics` (preserving `extract_path_type_generics`'s `segment.generic_arg_list()?;` guard so unparameterized `PathType`s still return `None` for `nullable_return_collection_type`). In `collect_rust_candidates_type`, iterate `for segment in path.segments()` and recurse into every `segment.generic_arg_list()`'s `generic_type_args`, regardless of import resolution (matching Python's `collect_python_candidates_expr`).

### `D2` — Uniform Alias Flagging and Single-Site Suppression (`B1-adhoc`, `RuleDoc`)

`adhoc-type-annotation` flags all explicit type-alias RHS definitions matching a configured pattern—even when the alias's identifier happens to match the `=> <replacement>` suggestion text—and does **not** add an automatic name-matching exemption:

1. **Nominal domain types are the pit of success:** When a project configures `"(Width, Height) => Dimensions"` or `"tuple[Width, Height] => Dimensions"`, the intended abstraction is a nominal type (`struct Dimensions { width: Width, height: Height }`, `NamedTuple`, frozen dataclass, or `Protocol`), not a transparent alias (`type Dimensions = (Width, Height);`). Automatically exempting an alias whose name matches `<replacement>` would let a thin alias silence the rule without adding field names, invariants, or type distinction.
2. **Keep diagnostic text decoupled from matching semantics:** The `=> <replacement>` clause is free-form human guidance rendered into the suggestion message (`"a dedicated domain type"`, `"collections.abc.Iterator"`, `"Dimensions"`). Parsing it into an exemption predicate would overload suggestion text into rule semantics, require ad-hoc prose/stdlib rejection heuristics, and leak alias-origin metadata onto `TypeAnnotationCandidate`.
3. **Explicit single-site escape hatch for intentional centralized aliases:** When a project's intended replacement is genuinely one centralized type alias (such as `type ResponseFactory = Callable[..., httpx.Response]` or `pub type AppResult<T> = Result<T, AppError>;`), the single definition site is suppressed explicitly with `omni:ignore[adhoc-type-annotation] -- <reason>`, documented in `RuleDoc::when_to_allow`. This makes the alias decision auditable at the one line where it is defined rather than hiding behind an implicit name match.

### `D3` — Separating Imposed Signatures from Interface Declarations (`B2`, `CodeLintAst`)

#### Python (`ast::python::functions`, `classes`, `annotations`, `returns`)

1. **Remove `@abstractmethod` from `has_imposed_signature()`:**
   - Remove `"abstractmethod"` and `"abc.abstractmethod"` from `IMPOSED_SIGNATURE_DECORATOR_PATHS` in [src/code_lint/ast/python/functions.rs](../../../src/code_lint/ast/python/functions.rs) and update `has_imposed_signature()`'s doc comment accordingly.
   - Add `pub(in crate::code_lint) fn is_abstract_method(&self) -> bool` checking `ABSTRACTMETHOD_DECORATOR_PATHS = &["abstractmethod", "abc.abstractmethod"]`.
   - `has_imposed_signature()` now accurately names only externally imposed signatures: `@override`, `@overload`, `@pytest.fixture` / `@pytest_asyncio.fixture`, `@<fn>.register`, `@<prop>.setter`, and data-model dunders other than `__init__`, `__new__`, and `__call__`.
   - A sub-`Protocol` or subclass method carrying `@override` (even alongside `@abstractmethod`) still has `has_imposed_signature() == true` and remains exempt.
2. **Stop skipping `Protocol` and `ABC` in AST contract collectors:**
   - [src/code_lint/ast/python/annotations.rs](../../../src/code_lint/ast/python/annotations.rs): `collect_parameter_annotations` filters only `signature.has_imposed_signature()`; `collect_attribute_annotations` no longer skips `class.is_interface()`.
   - [src/code_lint/ast/python/returns.rs](../../../src/code_lint/ast/python/returns.rs): `collect_function_returns` filters only `!signature.has_imposed_signature()`, removing `returns.rs`'s sole dependency on `classes.rs` and updating its doc comment to remove the `[`is_interface_method`]` intra-doc link (avoiding `broken_intra_doc_links = "deny"` failure). Also guard `unannotated_return_shape()` with `self.has_stub_body() || self.is_abstract_method()` so an unannotated `@abstractmethod` carrying a PEP 3119 non-stub `super()` hook returns `ReturnShape::Unknown` rather than being inferred as `ReturnShape::Unit` or `PositionalTuple` (annotated `@abstractmethod` declarations still take the annotated branch).
3. **Delete dead interface helpers:**
   - Remove `is_interface_method` from `ast/python/classes.rs` and `ast/python.rs` (zero remaining callers).
   - Remove `PythonClassInfo::is_interface` from `ast/python/classes.rs` (zero remaining production callers; `uninherited_protocol.rs` already calls `class_info.is_protocol() || class_info.is_abc()` directly, and `Protocol` and `ABC` now diverge on body-dependent rules). Update `test_annotated_attributes` (`classes.rs:1539`) from `class.is_interface()` to `class.is_protocol()` and keep `is_protocol()` and `is_abc()` directly unit-tested in `classes.rs`.

#### Rust (`ast::rust::tree`, `returns`, `annotations`, `bindings`)

1. Add `pub(super) fn is_trait_impl_assoc_item(node: &SyntaxNode) -> bool` in [src/code_lint/ast/rust/tree.rs](../../../src/code_lint/ast/rust/tree.rs) and update `tree.rs`'s module doc comment per ADR 012 §4 to include associated-item enclosing-container queries:

   ```rust
   /// Returns true if `node` is an associated item (`fn`, `type`, `const`) directly inside an
   /// `impl Trait for Type` block.
   pub(super) fn is_trait_impl_assoc_item(node: &SyntaxNode) -> bool {
       matches!(
           node.kind(),
           SyntaxKind::FN | SyntaxKind::TYPE_ALIAS | SyntaxKind::CONST
       ) && node
           .parent()
           .filter(|assoc_items| ast::AssocItemList::can_cast(assoc_items.kind()))
           .and_then(|assoc_items| assoc_items.parent())
           .and_then(ast::Impl::cast)
           .is_some_and(|impl_item| impl_item.trait_().is_some())
   }
   ```

   Guarding `node.kind()` keeps the implementation faithful to its contract and to `bindings.rs:245-253` so inner attributes (`#![allow(...)]`) and `MacroCall` direct children of `AssocItemList` return `false`.
2. Remove `is_trait_or_trait_impl_function` from `ast/rust/returns.rs` and its import from `ast/rust/annotations.rs` (breaking the hidden `returns` ↔ `annotations` cycle), and update `ast/rust/returns.rs`'s `collect_function_returns` doc comment.
3. Call `is_trait_impl_assoc_item` in all three places:
   - `ast/rust/returns.rs::collect_function_returns` (`function.syntax()`) — collects `trait` required and default methods; skips `impl Trait for Type`.
   - `ast/rust/annotations.rs::collect_parameter_annotations` (`function.syntax()`) and `collect_type_alias_annotations` (`type_alias.syntax()`).
   - `ast/rust/bindings.rs::named_item_binding_kind` (`item`) — simplifies directly to `if is_trait_impl_assoc_item(item)`.

### `D4` — Complete Rule Impact Matrix (`B2`, 14 Rules)

Every rule consuming these shared helpers has an explicit behavior under `B2`. The first 12 rules were directly validated in [04_followups_validation.md](04_followups_validation.md) §4.2; the final 2 (`non-boolean-predicate` and `identical-positional-types`) were not separately tabulated in that validation pass and are aligned as direct consistency consequences of unifying `ast::collect_function_returns` and `PythonFunctionSignature::has_imposed_signature` (`0` violations on `omnicoach`'s `src/`):

| Rule | Languages | `Protocol` | `ABC` | `@abstractmethod` | Rust `trait` | `@override` / `@overload` / `impl Trait` / dunders | Notes |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| `concrete-collection-parameter` | Py | Checked | Checked | Checked | n/a | Exempt | Calls `signature.has_imposed_signature()` directly. |
| `concrete-collection-return` | Py | Checked | Checked | Checked | n/a | Exempt | Calls `signature.has_imposed_signature()` directly. |
| `concrete-collection-attribute` | Py | Checked | Checked | n/a | n/a | n/a | Removes `class.is_interface()`; Pydantic & `_private` stay exempt. |
| `mutable-collection-return` | Py | Checked | Checked | Checked | n/a | Exempt | Default `RequireExplanation`; calls `signature.has_imposed_signature()`. |
| `mutable-collection-attribute` | Py | **Exempt** | Checked | n/a | n/a | n/a | Default `RequireExplanation`; changes `class.is_interface()` → `class.is_protocol()`; `TypedDict` & `_private` stay exempt. Subclass-only mutation on an `ABC` shares regular base classes' `RequireExplanation` boundary (documented in `known_problems`; `0` hits in G4). |
| `mutable-collection-parameter` | Py | **Exempt** | Non-stub concrete checked; stub exempt | **Exempt** (even non-stub) | n/a | Exempt | Uses `policy::is_exempt_from_body_usage_rules` (`D5`). |
| `specific-collection-parameter` | Py | **Exempt** | Non-stub concrete checked; stub exempt | **Exempt** (even non-stub) | n/a | Exempt | Uses `policy::is_exempt_from_body_usage_rules` (`D5`). |
| `nullable-collection-return` | Py, Rs | Checked | Checked | Checked | Checked | Exempt | Default `RequireExplanation`. Note on `omnicoach` self-lint: unlike [04_followups_validation.md](04_followups_validation.md) §4.2's assumption, `CommentIndex::from_file` (`src/code_lint/semantic/comments.rs:25-28`) excludes `///` Rust doc comments, so `AnyCodeRule::check_file_in_project` (`src/code_lint/contract.rs:256-264`) requires a non-doc `//` explanation comment (matching `format_strings.rs:478-485` and `semantic/type_annotations.rs:316-318`) in Commit 3; the other four production traits in `src/` produce `0` hits. |
| `positional-tuple-parameter` | Py, Rs | Checked | Checked | Checked | Checked | Exempt | Via `collect_parameter_annotations`. |
| `positional-tuple-return` | Py, Rs | Checked | Checked | Checked (annotated; unannotated hooks `Unknown`) | Checked | Exempt | Via `collect_function_returns`. |
| `positional-tuple-attribute` | Py, Rs | Checked | Checked | n/a | n/a | n/a | Via `collect_attribute_annotations`. |
| `adhoc-type-annotation` | Py, Rs | Checked | Checked | Checked | Checked | Exempt | Via `collect_type_annotation_candidates` (+ explicit type aliases via `B1-adhoc`). |
| `non-boolean-predicate` | Py, Rs | Checked (annotated; unannotated stubs `Unknown`) | Checked | Checked (annotated; unannotated hooks `Unknown`) | Checked | Exempt | *Scope alignment via `collect_function_returns` (not separately tabulated in `04_followups_validation.md`)*: closes the `trait`/`Protocol` + `@override`/`impl` blind spot while keeping unannotated `@abstractmethod` hooks `Unknown`; `0` violations on `omnicoach`. |
| `identical-positional-types` | Py | Checked (already) | Checked (already) | Checked (now consistent) | n/a | Exempt | *Scope alignment via `has_imposed_signature` (not separately tabulated in `04_followups_validation.md`)*: already checked `Protocol` and `ABC` methods; removing `@abstractmethod` makes all three interface forms uniform. |

### `D5` — Policy Simplification and Body-Usage Boundary (`CodeLintPolicy`)

In [src/code_lint/policy.rs](../../../src/code_lint/policy.rs):

1. **Delete `is_exempt_from_signature_rules`:** Currently three rules (`concrete-collection-parameter`, `concrete-collection-return`, `mutable-collection-return`) call `policy::is_exempt_from_signature_rules`, while `identical-positional-types` and the two Python AST collectors (`ast::python::{annotations,returns}`) call `signature.has_imposed_signature()` directly. Once interface declarations are checked, `is_exempt_from_signature_rules` collapses to a trivial pass-through to `signature.has_imposed_signature()` and is removed so all signature rules share the same single fact directly.
2. **Tighten `is_exempt_from_body_usage_rules` to the exact unsound-body boundary:**

   ```rust
   /// Returns true if the function of `signature` is exempt from body-usage parameter rules.
   ///
   /// Its signature is imposed ([`PythonFunctionSignature::has_imposed_signature`]), its body is a
   /// stub ([`PythonFunctionSignature::has_stub_body`]), it is an `@abstractmethod`
   /// ([`PythonFunctionSignature::is_abstract_method`]), or it is a method of a `Protocol` class
   /// ([`PythonClassInfo::is_protocol`]), so its body does not determine how all implementations
   /// use the parameter.
   #[must_use]
   pub(super) fn is_exempt_from_body_usage_rules(
       signature: &PythonFunctionSignature<'_>,
   ) -> bool {
       signature.has_imposed_signature()
           || signature.has_stub_body()
           || signature.is_abstract_method()
           || enclosing_class(signature).is_some_and(|class| class.is_protocol())
   }
   ```

   Update `policy.rs`'s module doc comment (`lines 10-18`) to remove the stale `is_interface_method` reference and cite signature rules (`has_imposed_signature`) vs. body-usage parameter rules (`has_stub_body`, `is_abstract_method`, `Protocol`) as the *Rule disagreement* example.

   **Why `@abstractmethod` and `Protocol` methods stay exempt even with non-stub bodies:**
   - Per [PEP 3119](https://peps.python.org/pep-3119/), an `@abstractmethod` may provide a non-stub `super()` base hook (such as logging or precondition checks), while concrete subclasses are *required* to override it and may mutate or index the parameter.
   - Per [PEP 544](https://peps.python.org/pep-0544/), a `Protocol` is a structural interface whose implementations do not need to inherit its class body; even when a `Protocol` includes a non-stub default method, structural implementors supply independent bodies.
   - By contrast, a non-`@abstractmethod`, non-stub concrete method on an `ABC` (such as a template or mixin method) is an inherited concrete implementation, matching regular Python classes and [04_followups_validation.md](04_followups_validation.md) §4.2 (`0` FPs across `1,119` Python files).

### `D6` — `RuleDoc`, Doc-Comment, and Existing Test Updates

Update `RuleDoc::what_it_does` (and `when_to_allow` / `known_problems` on `adhoc-type-annotation`) in every affected rule so documentation matches actual behavior:

- **`adhoc-type-annotation`:** Document explicit Python (`TypeAlias`, PEP 695 `type`) and Rust (`type`) alias RHS inspection in `what_it_does`, document the nominal-type preference and single-site `omni:ignore[adhoc-type-annotation] -- <reason>` escape hatch for intentional centralized aliases in `when_to_allow`, and keep `known_problems` (no use-site expansion; unannotated Python alias assignments not recognized).
- **Signature / return rules** (`concrete-collection-parameter`, `concrete-collection-return`, `mutable-collection-return`, `nullable-collection-return`, `positional-tuple-parameter`, `positional-tuple-return`, `non-boolean-predicate`): Remove `Protocol` / `ABC` members, `@abstractmethod`, and Rust trait items from the skipped list; keep `@override`, `@overload`, data-model dunders, fixtures, `@register`, property setters, and Rust trait implementations listed as skipped.
- **Attribute rules:**
  - `concrete-collection-attribute`, `positional-tuple-attribute`: remove "`Protocol` and `ABC` classes" from the skipped list.
  - `mutable-collection-attribute`: state "Attributes of `Protocol` and `TypedDict` classes are skipped."
- **Body-usage rules** (`mutable-collection-parameter`, `specific-collection-parameter`): state that imposed signatures (`@override`, `@overload`, most dunders), stub bodies, `@abstractmethod` declarations, and `Protocol` methods are skipped.

Update rustdoc comments across all modified internal modules (`ast/returns.rs`, `ast/type_annotations.rs`, `ast/python/functions.rs`, `ast/python/returns.rs`, `ast/rust/tree.rs`, `ast/rust/returns.rs`, `semantic/type_annotations.rs`, `policy.rs`) so `cargo doc` / `rustdoc` passes under `broken_intra_doc_links = "deny"`.

Update the existing `pass` tests that previously asserted `Protocol`, `ABC`, `@abstractmethod`, or Rust `trait` exemption: move those cases to `fail` (splitting combined `trait` + `impl Trait`, `@override` + `Protocol`, and `nullable_collection_return.rs`'s two-method `trait_declaration_exempt` fixtures into separate single-diagnostic cases), while keeping `@override`, `@overload`, `impl Trait for Type`, stub bodies, `@abstractmethod` non-stub body-usage tests, and `Protocol` body-rule tests in `pass`.

### `D7` — Deferred Options and Triggers

| Deferred item | Why deferred now | Trigger to build |
| :--- | :--- | :--- |
| Type-alias expansion at call/signature use sites | Checking explicit alias definitions catches the banned shape once at the definition site without needing cross-file type-alias resolution and cycle breaking. | A project bans a shape defined in a third-party alias imported across first-party signatures. |
| Dedicated config syntax for intentional centralized aliases | Almost all banned composite shapes should be replaced by a nominal type (`struct`, `NamedTuple`, frozen dataclass, `Protocol`); the rare intentional centralized alias (`ResponseFactory`, `AppResult`) is clearly documented at its single definition with `omni:ignore[adhoc-type-annotation] -- <reason>`. | A repository maintains enough intentional banned-shape centralized aliases across modules that single-site `omni:ignore` directives become burdensome. |

---

## 4. Test Matrix and Acceptance Criteria

### Acceptance Criteria

1. `adhoc-type-annotation` inspects explicit Python PEP 613 `TypeAlias` (bare, `typing`, `typing_extensions`, aliased, `Annotated[TypeAlias, ...]`, module-level, `TYPE_CHECKING`, class-scoped), PEP 695 `type Name[...] = ...`, and Rust non-trait-impl `type Name<...> = ...;` RHS annotations (including shapes nested inside same-file generic `struct`/`enum`/`type` definitions and qualifier segments `Outer<(Width, Height)>::Assoc`), while exempting Rust `impl Trait for Type` associated types, Rust inline tests, shadowed local `TypeAlias`, non-typing `dataclasses.TypeAlias`, attribute targets (`self.size: TypeAlias = ...`), and unannotated Python assignments.
2. Explicit type aliases matching a banned pattern are flagged uniformly—including when the alias name matches `=> <replacement>`—and `RuleDoc::when_to_allow` guides users toward nominal types or single-site `omni:ignore[adhoc-type-annotation] -- <reason>` for intentional centralized aliases.
3. All 14 rules match the `D4` impact matrix: Python `Protocol`, `ABC`, `@abstractmethod` and Rust `trait` declarations are checked on signature/return/attribute rules; `@override`, `@overload`, fixtures, `@register`, property setters, data-model dunders, and Rust `impl Trait for Type` stay exempt; `Protocol` and `@abstractmethod` stay exempt on body-usage parameter rules; `Protocol` and `TypedDict` stay exempt on `mutable-collection-attribute`.
4. `omnicoach` self-lint (`cargo run -- code .`), `cargo test --lib`, `cargo test --test architecture_conformance --test registry`, `cargo clippy --all-targets`, `cargo fmt --check`, `cargo doc --no-deps`, diff-scoped mutation testing (`cargo mutants --cap-lints=true --in-diff -- --lib`), and branch coverage (`cargo +nightly llvm-cov --lib --branch`) pass cleanly with `0` self-lint violations.

### Planned Unit & Rule Tests

- **`ast::rust::tree` / `ast::rust::returns` / `ast::rust::annotations`:**
  - `test_collect_function_returns_rust` verifies `trait T` methods ARE collected while `impl T for S` methods are skipped.
  - Unit tests for `is_trait_impl_assoc_item`: `trait` item → `false`, inherent `impl S` item → `false`, `impl T for S` `fn` / `type` / `const` → `true`, nested `fn` inside `impl T for S` method body → `false`, inner attribute (`#![allow(...)]`) and `MacroCall` inside `impl T for S` → `false` (kills mutating the `node.kind()` guard).
  - Unit tests for `collect_type_alias_annotations`: module alias, default trait associated type collected; abstract/bound-only trait associated type and `impl Trait for Type` associated type skipped.
- **`ast::python::functions`, `ast::python::annotations`, `ast::python::returns`, & `ast::python::classes`:**
  - `has_imposed_signature()` returns `false` for `@abstractmethod` / `@abc.abstractmethod` and `true` for `@override` + `@abstractmethod`; `is_abstract_method()` returns `true` for `@abstractmethod` / `@abc.abstractmethod` (and aliased import) and `false` for shadowed local `abstractmethod`.
  - `return_shape_reads_annotation_then_body` verifies an unannotated `@abstractmethod` with a non-stub body returns `ReturnShape::Unknown` while an annotated `@abstractmethod` still reads its return annotation.
  - `has_type_alias_annotation_expr` accepts `TypeAlias`, `typing.TypeAlias`, `typing_extensions.TypeAlias`, `Annotated[TypeAlias, ...]`, and rejects `dataclasses.TypeAlias` and locally shadowed `class TypeAlias`; `collect_type_alias_annotations` extracts PEP 613 / PEP 695 RHS nodes and skips value-less `X: TypeAlias` and attribute targets (`self.size: TypeAlias = ...`).
  - Update `classes.rs::test_annotated_attributes` (`line 1539`) to `class.is_protocol()` and add direct unit tests for `PythonClassInfo::is_protocol()` and `PythonClassInfo::is_abc()` replacing the deleted `is_interface_method` test.
- **`code_lint::policy`:**
  - Unit tests for `is_exempt_from_body_usage_rules`: `true` for `@override` with non-stub body (so `has_stub_body()` does not mask mutating `has_imposed_signature()`), stub body, `@abstractmethod` with non-stub body, `Protocol` method with non-stub body; `false` for concrete non-stub `ABC` method and plain method.
- **`semantic::type_annotations`:**
  - Unit tests (`explicit_type_aliases_match_banned_patterns`) verifying explicit aliases match end-to-end across Python PEP 613, PEP 695 generic, `Annotated`, union, `Callable` parameter list (`Expr::List`), Rust parenthesized alias, Rust outer tuple (`TupleType`), and Rust same-file generic `struct` + multi-segment qualifier `Outer<(Width, Height)>::Assoc`.
- **`rules::adhoc_type_annotation` (`rule_test!`):**
  - **Python pass:** `unannotated_alias_assignment_exempt`, `local_shadowed_type_alias_exempt`, `override_method_exempt` (keep), `local_variable_annotation_exempt` (keep).
  - **Python fail:** `pep613_type_alias`, `pep695_type_alias`, `pep695_generic_type_alias`, `annotated_type_alias`, `class_scoped_type_alias`, `type_checking_block_type_alias`, `nested_banned_tuple_inside_type_alias`, `protocol_class_attribute`, `protocol_method_parameter`, `abc_method_return`, `abstractmethod_parameter`.
  - **Rust pass:** `trait_impl_associated_type_exempt`, `trait_impl_exempt` (keep), `inline_test_type_alias_exempt`.
  - **Rust fail:** `type_alias`, `generic_type_alias`, `nested_banned_tuple_inside_type_alias`, `nested_banned_tuple_inside_local_generic_struct`, `nested_banned_tuple_inside_qualifier_segment`, `trait_default_associated_type`, `trait_method_parameter`, `trait_method_return`.
- **Remaining 13 `B2` rule files (`rule_test!`):**
  - Move former `protocol_*`, `abc_*`, `abstractmethod_*`, and Rust `trait_declaration_*` `pass` cases to `fail` according to the `D4` matrix (splitting `nullable_collection_return.rs::trait_declaration_exempt` into `trait_required_method_option_vec` and `trait_default_method_option_vec`, and splitting combined `trait` + `impl Trait` / `@override` + `Protocol` fixtures), retaining all `@override`, `@overload`, `impl Trait for Type`, stub, `Protocol` body-rule, and `@abstractmethod` body-rule `pass` cases and adding positive/negative boundary tests (`abc_mutated_mutable_attribute`, `abc_unmutated_mutable_attribute`, `abstractmethod_non_stub_body_exempt`, `abstractmethod_non_stub_hook_unannotated_exempt`, `abc_concrete_default_method_flagged`, `abc_stub_method_exempt`, `protocol_unannotated_stub_exempt`).

---

## 5. Atomic Commit Plan

1. **Commit 1 — `docs(banned-type-annotations): add design for type-alias inspection and interface declarations`:**
   - `docs/dev/banned_type_annotations/06_followups_design.md`.
2. **Commit 2 — `feat(adhoc-type-annotation): inspect explicit type-alias definitions`:**
   - `src/code_lint/ast/rust/tree.rs` (`is_trait_impl_assoc_item` + module doc + unit tests) and `src/code_lint/ast/rust/bindings.rs` (reuse).
   - `src/code_lint/ast/type_annotations.rs` (chain `collect_type_alias_annotations` onto `roots: Vec<AstNode<'_>>`).
   - `src/code_lint/ast/{python,rust}/annotations.rs` (`collect_type_alias_annotations` with `StatementVisitor`, tightened `TYPE_ALIAS_PATHS`, `generic_type_args` + `path.segments()` local/qualifier-generic fix, `pub(in crate::code_lint::ast)` visibility, unit tests).
   - `src/code_lint/ast/{python,rust}.rs` (`pub(super) use self::annotations::collect_type_alias_annotations`).
   - `src/code_lint/semantic/type_annotations.rs` (doc comment update + type-alias matching unit tests).
   - `src/code_lint/rules/adhoc_type_annotation.rs` (`B1-adhoc` `RuleDoc` including `when_to_allow`, and `B1-adhoc` tests).
3. **Commit 3 — `feat(code-lint): check in-repo Protocol, ABC, abstractmethod, and Rust trait declarations`:**
   - `src/code_lint/ast/python/{functions,classes,annotations,returns}.rs` and `src/code_lint/ast/python.rs` (remove `@abstractmethod` from `has_imposed_signature`, add `is_abstract_method`, delete `is_interface` / `is_interface_method` and interface skips, update doc comments and tests).
   - `src/code_lint/ast/rust/{returns,annotations}.rs` (replace `is_trait_or_trait_impl_function` with `is_trait_impl_assoc_item`, update doc comments and tests).
   - `src/code_lint/ast/{returns,type_annotations}.rs` (doc comments).
   - `src/code_lint/policy.rs` (delete `is_exempt_from_signature_rules`, update `is_exempt_from_body_usage_rules`, module doc comment, and unit tests).
   - `src/code_lint/contract.rs` (add non-doc `//` explanation comment on `AnyCodeRule::check_file_in_project` for `nullable-collection-return`'s `RequireExplanation` mode).
   - Production `check_file` updates in `concrete_collection_{parameter,return,attribute}.rs` and `mutable_collection_{return,attribute}.rs` (call `signature.has_imposed_signature()` directly; remove `class.is_interface()`; narrow `mutable-collection-attribute` to `class.is_protocol()`), plus updated `RuleDoc` and tests across all 14 affected rule files in `src/code_lint/rules/`.

### Verification Gate

- `cargo test --lib`
- `cargo test --test architecture_conformance --test registry`
- `cargo clippy --all-targets`
- `cargo fmt --check`
- `cargo doc --no-deps`
- `cargo run -- code .`
- `cargo mutants --cap-lints=true --in-diff -- --lib`
- `cargo +nightly llvm-cov --lib --branch`

## References

- [PEP 613 — Explicit Type Aliases](https://peps.python.org/pep-0613/): `typing.TypeAlias` annotation semantics and scope rules.
- [PEP 695 — Type Parameter Syntax](https://peps.python.org/pep-0695/): `type Name[T] = ...` statement syntax and scoping.
- [PEP 544 — Protocols: Structural subtyping (static duck typing)](https://peps.python.org/pep-0544/): structural interface contracts and default methods on `Protocol` classes.
- [PEP 3119 — Introducing Abstract Base Classes](https://peps.python.org/pep-3119/): `@abstractmethod` contract semantics, including non-stub `super()` base hooks.
- [ADR 006: Architectural DAG Specification and Conformance Checking](../decisions/006_architectural_dag_and_conformance.md) and [ADR 012: Module Placement by Abstraction](../decisions/012_module_placement_by_abstraction.md).
- [03_design.md](03_design.md) and [04_followups_validation.md](04_followups_validation.md): base rule specifications and pre-registered G2–G4 corpus validation for `B1-adhoc`, `B1-tuple` (dropped), and `B2`.
