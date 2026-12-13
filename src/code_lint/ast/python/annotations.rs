//! Python type annotation unwrapping, constructor resolution, union flattening, and collection type vocabularies.

use super::classes::extract_classes;
use super::functions::{PythonParameterKind, extract_function_signatures};
use super::names::written_name;
use super::tree::find_expr;
use crate::code_lint::ast::imports::QualifiedName;
use crate::code_lint::ast::tree::{AstNode, ParsedFile, span_from_ruff_range};
use crate::code_lint::ast::type_annotations::{
    AttributeAnnotation, ParameterAnnotation, TypeAnnotationCandidate, TypeShape,
};
use ruff_python_ast::statement_visitor::{StatementVisitor, walk_body, walk_stmt};
use ruff_python_ast::{Expr, Operator, Stmt};
use ruff_text_size::Ranged as _;

/// Controls how deeply [`collect_collection_types`] traverses a Python type annotation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnnotationTraversalDepth {
    /// Unwraps only transparent wrappers (`|`, `Optional`, `Union`, `Annotated[T, ...]`,
    /// `ClassVar[T]`, `Final[T]`, `Required[T]`, `NotRequired[T]`, `ReadOnly[T]`).
    TransparentWrappersOnly,
    /// Unwraps transparent wrappers and recurses into covariant type parameter positions of
    /// read-only containers (`Sequence[T]`, `Mapping[K, V]` value `V`, `tuple[...]`,
    /// `Awaitable[T]`, `Callable[[...], Ret]` return `Ret`, `Generator`/`Coroutine` yield and
    /// return). Invariant containers (`list`, `dict`, `set`, `Mutable*`) are not entered.
    CovariantPositions,
}

const TYPING_PREFIX: &str = "typing.";
const TYPING_EXTENSIONS_PREFIX: &str = "typing_extensions.";
const TYPE_ANNOTATED: &str = "Annotated";
const TYPE_FINAL: &str = "Final";
const TYPE_ALIAS_PATHS: &[&str] = &[
    "TypeAlias",
    "typing.TypeAlias",
    "typing_extensions.TypeAlias",
];
const FINAL_PATHS: &[&str] = &["Final", "typing.Final", "typing_extensions.Final"];
const CLASS_VAR_PATHS: &[&str] = &["ClassVar", "typing.ClassVar", "typing_extensions.ClassVar"];
const INIT_VAR_PATHS: &[&str] = &["InitVar", "dataclasses.InitVar"];
const TYPE_COROUTINE: &str = "Coroutine";
const TYPE_MAPPING: &str = "Mapping";
const LIST_CONSTRUCTOR: &str = "list";
const SET_CONSTRUCTOR: &str = "set";
const TYPING_SET_CONSTRUCTOR: &str = "Set";
const DICT_CONSTRUCTOR: &str = "dict";
const TYPING_DICT_CONSTRUCTOR: &str = "Dict";
const TYPE_DEFAULTDICT: &str = "defaultdict";
const TYPE_TYPING_DEFAULTDICT: &str = "DefaultDict";
const TYPE_DEQUE: &str = "deque";
const TYPE_COUNTER: &str = "Counter";
const ORDERED_DICT_CONSTRUCTOR: &str = "OrderedDict";
const TUPLE_CONSTRUCTOR: &str = "tuple";
const TYPING_TUPLE_CONSTRUCTOR: &str = "Tuple";
const TYPE_CALLABLE: &str = "Callable";
const BOOL_CONSTRUCTOR: &str = "bool";
const TYPE_OPTIONAL: &str = "Optional";
const TYPE_UNION: &str = "Union";

/// Transparent type wrappers whose all type arguments preserve the enclosing variance.
const TRANSPARENT_UNION_WRAPPERS: &[&str] = &[TYPE_OPTIONAL, TYPE_UNION];

/// Transparent type qualifiers whose first type argument (`arg 0`) preserves the enclosing variance.
const TRANSPARENT_FIRST_ARG_WRAPPERS: &[&str] = &[
    TYPE_ANNOTATED,
    "ClassVar",
    TYPE_FINAL,
    "InitVar",
    "Required",
    "NotRequired",
    "ReadOnly",
];

/// Single-parameter generic containers that are covariant in their element type (`arg 0`).
const SINGLE_ARG_COVARIANT_CONTAINERS: &[&str] = &[
    "Sequence",
    "Collection",
    "Iterable",
    "Iterator",
    "Reversible",
    "Container",
    "AsyncIterable",
    "AsyncIterator",
    "Awaitable",
    "AbstractSet",
    TYPING_SET_CONSTRUCTOR,
    "frozenset",
    "FrozenSet",
];

/// Abstract mutable collection constructors in `collections.abc` and `typing`.
const MUTABLE_COLLECTION_ABCS: &[&str] = &["MutableSequence", "MutableMapping", "MutableSet"];

/// Abstract read-only collection constructors in `collections.abc` and `typing`.
const READ_ONLY_COLLECTION_ABCS: &[&str] = &[
    "Sequence",
    TYPE_MAPPING,
    TYPING_SET_CONSTRUCTOR,
    "AbstractSet",
    "Collection",
    "Iterable",
    "Iterator",
    "Reversible",
];

/// Immutable collection constructors in `builtins` and `typing`.
const IMMUTABLE_COLLECTIONS: &[&str] = &[
    TUPLE_CONSTRUCTOR,
    TYPING_TUPLE_CONSTRUCTOR,
    "frozenset",
    "FrozenSet",
];

/// Whether a standard-library collection type is a concrete container or an abstract interface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CollectionAbstraction {
    /// A concrete container: `list`, `dict`, `set`, `tuple`, `frozenset`, the `collections`
    /// containers (`defaultdict`, `deque`, `Counter`, `OrderedDict`), and their `typing` aliases.
    Concrete,
    /// An abstract `collections.abc` or `typing` interface: `Sequence`, `MutableSequence`,
    /// `Mapping`, `MutableMapping`, `collections.abc.Set`, `AbstractSet`, `MutableSet`,
    /// `Collection`, `Iterable`, `Iterator`, `Reversible`.
    Abstract,
}

/// Whether a standard-library collection type exposes in-place mutation operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CollectionMutability {
    /// Exposes in-place mutation: `list`, `dict`, `set`, `defaultdict`, `deque`, `Counter`,
    /// `OrderedDict`, `MutableSequence`, `MutableMapping`, `MutableSet`, and their `typing`
    /// aliases.
    Mutable,
    /// Exposes only read-only access: `Sequence`, `Mapping`, `collections.abc.Set`, `AbstractSet`,
    /// `Collection`, `Iterable`, `Iterator`, `Reversible`, `tuple`, `frozenset`, and their
    /// `typing` aliases.
    ReadOnly,
}

/// How a standard-library collection type gives access to its elements.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CollectionShape {
    /// By key: `dict`, `Mapping`, `MutableMapping`, `defaultdict`, `Counter`, `OrderedDict`.
    Mapping,
    /// By membership: `set`, `frozenset`, `AbstractSet`, `MutableSet`.
    Set,
    /// By position: `list`, `tuple`, `deque`, `Sequence`, `MutableSequence`.
    Sequence,
    /// By iteration only: `Collection`, `Iterable`, `Iterator`, `Reversible`.
    Iterable,
}

/// A standard-library collection type, as named in source or built by a display.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PythonCollectionType {
    /// The type as written (`list`, `typing.Dict`, `collections.abc.Sequence`).
    pub path: String,
    /// The constructor's unqualified name, resolved through the file's imports (`list`, `Dict`,
    /// `Sequence`; `Set` for `ReadOnlySet` after `from collections.abc import Set as ReadOnlySet`).
    pub name: String,
    /// Whether the type is a concrete container or an abstract `collections.abc` interface.
    pub abstraction: CollectionAbstraction,
    /// Whether the type exposes in-place mutation operations.
    pub mutability: CollectionMutability,
    /// How the type gives access to its elements.
    pub shape: CollectionShape,
}

impl PythonCollectionType {
    /// The paths of `collection_types`, joined with `", "`.
    #[must_use]
    pub fn joined_paths(collection_types: &[Self]) -> String {
        collection_types
            .iter()
            .map(|collection_type| collection_type.path.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Returns true if the collection constructor is called at runtime to build a mutable
    /// collection (`list`, `dict`, `set`, `defaultdict`, `deque`, `Counter`, `OrderedDict`),
    /// excluding `typing` aliases (`List`, `Dict`, `Set`, `DefaultDict`, `Deque`).
    #[must_use]
    pub fn is_runtime_mutable_constructor(&self) -> bool {
        matches!(
            self.name.as_str(),
            LIST_CONSTRUCTOR
                | DICT_CONSTRUCTOR
                | SET_CONSTRUCTOR
                | TYPE_DEFAULTDICT
                | TYPE_DEQUE
                | TYPE_COUNTER
                | ORDERED_DICT_CONSTRUCTOR
        )
    }
}

/// A standard-library collection type extracted from a type annotation, paired with whether
/// any occurrence appeared inside a covariant generic argument.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnnotationCollectionType {
    /// The resolved standard-library collection type.
    pub collection: PythonCollectionType,
    /// True if at least one occurrence of this path sat inside a covariant generic position
    /// (such as `Mapping[str, list[int]]`, `tuple[tuple[int, ...], ...]`, or
    /// `list[int] | Sequence[list[int]]`) rather than solely at top level or under transparent
    /// wrappers (`|`, `Optional`, `Union`, `Annotated`, `Final`, `ClassVar`, `InitVar`,
    /// `Required`, `NotRequired`, `ReadOnly`).
    pub in_nested_covariant: bool,
}

/// True if `type_expr` is `Final` or `Final[T]` from `typing` / `typing_extensions` (or bare
/// `Final`, optionally wrapped in `Annotated`).
pub(super) fn has_final_annotation_expr(type_expr: &Expr, file: &ParsedFile) -> bool {
    has_annotation_qualifier_in(type_expr, file, FINAL_PATHS)
}

/// True if `type_expr` is `ClassVar` or `ClassVar[T]` from `typing` / `typing_extensions` (or
/// bare `ClassVar`, optionally wrapped in `Annotated`).
pub(super) fn has_class_var_annotation_expr(type_expr: &Expr, file: &ParsedFile) -> bool {
    has_annotation_qualifier_in(type_expr, file, CLASS_VAR_PATHS)
}

/// True if `type_expr` is `InitVar` or `InitVar[T]` from `dataclasses` (or bare `InitVar`,
/// optionally wrapped in `Annotated`).
pub(super) fn has_init_var_annotation_expr(type_expr: &Expr, file: &ParsedFile) -> bool {
    has_annotation_qualifier_in(type_expr, file, INIT_VAR_PATHS)
}

/// True if `type_expr` resolves to `TypeAlias` (`typing.TypeAlias`, `typing_extensions.TypeAlias`,
/// or bare `TypeAlias`, optionally wrapped in `Annotated`).
pub(super) fn has_type_alias_annotation_expr(type_expr: &Expr, file: &ParsedFile) -> bool {
    let unwrapped = unwrap_annotated_expr(type_expr, file);
    written_name(unwrapped, &file.source)
        .resolve(file)
        .is_some_and(|name| TYPE_ALIAS_PATHS.contains(&name.path.as_str()))
}

/// Returns true if `type_expr` is an unparameterized `Final` qualifier (`Final`, `typing.Final`,
/// or `typing_extensions.Final`, optionally wrapped in `Annotated[Final, ...]`), which PEP 591
/// forbids in a class body without an initializer (`x: Final` is invalid; `x: Final[T]` is valid).
pub(super) fn is_bare_final_annotation_expr(type_expr: &Expr, file: &ParsedFile) -> bool {
    let unwrapped = unwrap_annotated_expr(type_expr, file);
    if matches!(unwrapped, Expr::Subscript(_)) {
        return false;
    }
    written_name(unwrapped, &file.source)
        .resolve(file)
        .is_some_and(|name| FINAL_PATHS.contains(&name.path.as_str()))
}

/// Returns the runtime value expressions embedded as metadata (`args[1..]`) inside any
/// `typing.Annotated[T, ...]` or `typing_extensions.Annotated[T, ...]` subscript in
/// `annotation`, in source order.
///
/// Per PEP 593, the first argument `T` of `Annotated[T, x, ...]` is a type expression (which
/// may itself contain nested `Annotated` subscripts), whereas `x, ...` are value expressions.
pub(super) fn annotated_metadata_exprs<'a>(
    annotation: &'a Expr,
    file: &ParsedFile,
) -> Vec<&'a Expr> {
    let mut out = Vec::new();
    collect_annotated_metadata_exprs(annotation, file, &mut out);
    out
}

/// Collects the standard-library collection types in `type_node` according to `depth`, in
/// source order and deduplicated by path.
///
/// Fixed-length and empty tuple annotations (`tuple[int, str]`, `tuple[int]`, `tuple[()]`) are
/// record types rather than variable-length sequence collections and are not collected as `tuple`
/// (though their element types are still traversed under
/// [`AnnotationTraversalDepth::CovariantPositions`]). Variadic class-object tuples
/// (`tuple[type[Exception], ...]`, `tuple[type, ...]`) are `_ClassInfo` type-union specifications
/// required at runtime by `isinstance`, `issubclass`, and `except`, and are likewise not collected
/// as `tuple`.
///
/// Names are resolved through the file's imports (see [`crate::code_lint::ast::resolve_name`]), so
/// `from collections.abc import Set` makes `Set` the abstract `collections.abc.Set` rather than
/// the concrete `typing.Set`, and a locally defined `class Set` is not a collection type.
#[must_use]
pub fn collect_collection_types(
    type_node: &AstNode<'_>,
    depth: AnnotationTraversalDepth,
) -> Vec<PythonCollectionType> {
    collect_collection_types_in_node(type_node, depth)
        .into_iter()
        .map(|entry| entry.collection)
        .collect()
}

/// Collects the standard-library collection types in `type_node` across transparent wrappers and
/// covariant generic positions, in source order and deduplicated by path, recording whether any
/// occurrence appeared inside a covariant generic argument.
///
/// When the same collection path appears both at top level and inside a covariant generic argument
/// (for example `list[int] | Mapping[str, list[int]]` or `tuple[tuple[int, ...], ...]`), the
/// deduplicated entry sets [`AnnotationCollectionType::in_nested_covariant`] to `true`.
#[must_use]
pub fn collect_covariant_collection_types(
    type_node: &AstNode<'_>,
) -> Vec<AnnotationCollectionType> {
    collect_collection_types_in_node(type_node, AnnotationTraversalDepth::CovariantPositions)
}

/// The standard-library collection type that `expression` (an identifier or a dotted attribute,
/// such as the callee of `deque()` or `collections.Counter()`) names.
///
/// Names are resolved through the file's imports as in [`collect_collection_types`].
#[must_use]
pub fn collection_type(expression: &AstNode<'_>) -> Option<PythonCollectionType> {
    let expr = find_expr(expression)?;
    collection_type_expr(expr, expression.file)
}

/// The builtin collection that `expression` builds if it is a list, set or dictionary display
/// (`[...]`, `{a, b}`, `{k: v}`) or comprehension.
#[must_use]
pub fn collection_display(expression: &AstNode<'_>) -> Option<PythonCollectionType> {
    let expr = find_expr(expression)?;
    let (name, shape) = match expr {
        Expr::List(_) | Expr::ListComp(_) => (LIST_CONSTRUCTOR, CollectionShape::Sequence),
        Expr::Set(_) | Expr::SetComp(_) => (SET_CONSTRUCTOR, CollectionShape::Set),
        Expr::Dict(_) | Expr::DictComp(_) => (DICT_CONSTRUCTOR, CollectionShape::Mapping),
        _ => return None,
    };
    Some(PythonCollectionType {
        path: name.to_owned(),
        name: name.to_owned(),
        abstraction: CollectionAbstraction::Concrete,
        mutability: CollectionMutability::Mutable,
        shape,
    })
}

/// A Python return type flattened across union constructs (`|`, `Union[...]`, `Optional[...]`),
/// with async envelopes (`Awaitable`, `Coroutine`) and metadata wrappers (`Annotated`) unwrapped.
#[derive(Clone)]
pub struct PythonReturnTypeUnion<'a> {
    /// True if `None` (`none`) or an `Optional[...]` wrapper is part of the union.
    pub has_none: bool,
    /// The non-`None` alternative branches in source order.
    pub branches: Vec<PythonReturnTypeBranch<'a>>,
}

impl PythonReturnTypeUnion<'_> {
    /// Returns true if the union admits `None` and at least one other type (`int | None`,
    /// `Optional[str]`).
    #[must_use]
    pub const fn is_nullable(&self) -> bool {
        self.has_none && !self.branches.is_empty()
    }

    /// Returns true if the type is exactly a boolean: `bool`, `TypeGuard[T]` or `TypeIs[T]`,
    /// without `None`.
    #[must_use]
    pub fn is_boolean(&self) -> bool {
        self.single_branch()
            .is_some_and(|branch| branch.is_std_type(BOOLEAN_TYPES))
    }

    /// Returns true if the type is exactly `Any` or `object`, which says nothing about the value.
    #[must_use]
    pub fn is_opaque(&self) -> bool {
        self.single_branch()
            .is_some_and(|branch| branch.is_std_type(OPAQUE_TYPES))
    }

    /// The largest element count among the non-empty fixed-length tuple branches (`tuple[int]`,
    /// `tuple[str, int]`, `Tuple[a, b, c]`; not `tuple[int, ...]`, `tuple[()]`, or unsubscripted
    /// `tuple`).
    #[must_use]
    pub fn positional_tuple_arity(&self) -> Option<usize> {
        self.branches
            .iter()
            .filter_map(PythonReturnTypeBranch::positional_tuple_arity)
            .max()
    }

    /// The only branch, when the type is a single type without `None`.
    const fn single_branch(&self) -> Option<&PythonReturnTypeBranch<'_>> {
        match self.branches.as_slice() {
            [branch] if !self.has_none => Some(branch),
            _ => None,
        }
    }
}

/// Types that are booleans to their callers.
const BOOLEAN_TYPES: &[&str] = &[BOOL_CONSTRUCTOR, "TypeGuard", "TypeIs"];

/// Types that say nothing about the value.
const OPAQUE_TYPES: &[&str] = &["Any", "object"];

/// A non-`None` alternative of a [`PythonReturnTypeUnion`].
#[derive(Clone)]
pub struct PythonReturnTypeBranch<'a> {
    /// The branch type expression.
    #[cfg(test)]
    node: AstNode<'a>,
    /// The variable-length collection type the branch names, directly (`list`, `tuple`) or as a
    /// subscript (`list[int]`, `tuple[int, ...]`); fixed-length, empty, and variadic class-object
    /// tuples (`tuple[int, str]`, `tuple[int]`, `tuple[()]`, `tuple[type[Exception], ...]`) are
    /// `None`.
    collection: Option<PythonCollectionType>,
    /// The element count if the branch is a non-empty fixed-length tuple (`tuple[int]`,
    /// `tuple[str, int]`, `Tuple[a, b, c]`; not `tuple[int, ...]`, `tuple[()]`, or unsubscripted
    /// `tuple`).
    positional_tuple_arity: Option<usize>,
    /// The type arguments if the branch is a subscript (`int` and `...` in `tuple[int, ...]`).
    #[cfg(test)]
    type_arguments: Option<Vec<AstNode<'a>>>,
    /// Retains the lifetime parameter `'a` when test-only AST node fields are compiled out.
    #[cfg(not(test))]
    _marker: std::marker::PhantomData<&'a ()>,
    /// The constructor (the branch, or the base of its subscript) resolved through the file's
    /// imports, as a path and its terminal name.
    constructor: Option<QualifiedName>,
}

impl PythonReturnTypeBranch<'_> {
    /// The element count if the branch is a non-empty fixed-length tuple (`tuple[int]`,
    /// `tuple[str, int]`, `Tuple[a, b, c]`; not `tuple[int, ...]`, `tuple[()]`, or unsubscripted
    /// `tuple`).
    #[must_use]
    pub const fn positional_tuple_arity(&self) -> Option<usize> {
        self.positional_tuple_arity
    }

    /// Returns the collection type if this branch is a variable-length collection (any collection
    /// other than a fixed-length, empty, or variadic class-object subscripted `tuple`/`Tuple`).
    #[must_use]
    pub const fn variable_length_collection(&self) -> Option<&PythonCollectionType> {
        self.collection.as_ref()
    }

    /// Returns true if the branch's constructor is one of the standard-library types `names`.
    fn is_std_type(&self, names: &[&str]) -> bool {
        self.constructor.as_ref().is_some_and(|constructor| {
            is_std_type_constructor(&constructor.path, &constructor.terminal, names)
        })
    }
}

/// Flattens `return_type_node` across union constructs (`|`, `Union[...]`, `Optional[...]`)
/// after unwrapping outer async and metadata envelopes (`Awaitable`, `Coroutine`, `Annotated`).
#[must_use]
pub fn return_type_union<'a>(return_type_node: &AstNode<'a>) -> PythonReturnTypeUnion<'a> {
    let Some(expr) = find_expr(return_type_node) else {
        return PythonReturnTypeUnion {
            has_none: false,
            branches: Vec::new(),
        };
    };
    let file = return_type_node.file;
    let unwrapped = unwrap_return_envelope_expr(expr, file);
    let mut has_none = false;
    let mut branches = Vec::new();
    collect_union_branches_expr(unwrapped, file, &mut has_none, &mut branches);
    PythonReturnTypeUnion {
        has_none,
        branches: branches
            .into_iter()
            .map(|branch| build_return_type_branch(branch, file))
            .collect(),
    }
}

/// Iterator and generator types whose first type argument is the yielded item type.
const GENERATOR_TYPES: &[&str] = &[
    "Iterator",
    "Iterable",
    "Generator",
    "AsyncIterator",
    "AsyncIterable",
    "AsyncGenerator",
];

/// The yielded item type of iterator or generator annotation `return_type_node`.
///
/// It is the first type argument of `Iterator[...]`, `Iterable[...]`, `Generator[...]` or their
/// `Async` forms from `typing`, `typing_extensions` or `collections.abc`, resolved through the
/// file's imports.
#[must_use]
pub fn generator_yield_type<'a>(return_type_node: &AstNode<'a>) -> Option<AstNode<'a>> {
    let file = return_type_node.file;
    let expr = find_expr(return_type_node)?;
    let GenericType {
        base: base_node,
        arguments: type_args,
    } = extract_generic_base_and_args(expr)?;
    let QualifiedName {
        path: base_path,
        terminal: base_terminal,
    } = written_name(base_node, &file.source).resolve(file)?;
    if !is_std_type_constructor(&base_path, &base_terminal, GENERATOR_TYPES) {
        return None;
    }
    let item_type = type_args.first()?;
    Some(AstNode::from_span(
        file,
        span_from_ruff_range(item_type.range()),
    ))
}

/// Returns true if `type_node` (flattened across `|`, `Union[...]`, `Optional[...]` and
/// `Annotated[T, ...]`) includes `None`, `bool` or `Callable`.
#[must_use]
pub fn includes_none_bool_or_callable(type_node: &AstNode<'_>) -> bool {
    let file = type_node.file;
    let Some(expr) = find_expr(type_node) else {
        return false;
    };
    let mut has_none = false;
    let mut branches = Vec::new();
    collect_union_branches_expr(expr, file, &mut has_none, &mut branches);
    has_none
        || branches
            .into_iter()
            .any(|branch| is_bool_or_callable_type_expr(branch, file))
}

/// The element count of the positional tuple that `return_type_node` returns or, for a generator
/// or iterator annotation, yields (see [`PythonReturnTypeUnion::positional_tuple_arity`]).
#[must_use]
pub fn positional_tuple_return_arity(return_type_node: &AstNode<'_>) -> Option<usize> {
    let target = generator_yield_type(return_type_node).unwrap_or(*return_type_node);
    return_type_union(&target).positional_tuple_arity()
}

/// See [`crate::code_lint::ast::collect_parameter_annotations`].
pub fn collect_parameter_annotations(file: &ParsedFile) -> Vec<ParameterAnnotation<'_>> {
    let mut out = Vec::new();
    for signature in extract_function_signatures(file) {
        if signature.has_imposed_signature() {
            continue;
        }
        for parameter in signature.parameters {
            if parameter.is_variadic() || parameter.kind == PythonParameterKind::Receiver {
                continue;
            }
            let Some(type_node) = parameter.type_node else {
                continue;
            };
            let positional_tuple_arity = positional_tuple_type_arity(&type_node);
            out.push(ParameterAnnotation {
                name: parameter.name,
                function: signature.name.clone(),
                type_node,
                positional_tuple_arity,
            });
        }
    }
    out
}

/// See [`crate::code_lint::ast::collect_attribute_annotations`].
pub fn collect_attribute_annotations(file: &ParsedFile) -> Vec<AttributeAnnotation<'_>> {
    let mut out = Vec::new();
    for class in extract_classes(file) {
        for (name, type_node) in class.class_body_attribute_annotations() {
            let positional_tuple_arity = positional_tuple_type_arity(&type_node);
            out.push(AttributeAnnotation {
                name,
                class: class.name.clone(),
                type_node,
                positional_tuple_arity,
            });
        }
        for instance_attr in class.instance_attribute_annotations() {
            let positional_tuple_arity = positional_tuple_type_arity(&instance_attr.annotation);
            out.push(AttributeAnnotation {
                name: instance_attr.name,
                class: class.name.clone(),
                type_node: instance_attr.annotation,
                positional_tuple_arity,
            });
        }
    }
    out.sort_by_key(|attribute| attribute.type_node.span());
    out
}

/// Collects explicit Python type-alias RHS expressions (PEP 613 `Name: TypeAlias = <rhs>` and
/// PEP 695 `type Name[...] = <rhs>`) in source order.
pub(in crate::code_lint::ast) fn collect_type_alias_annotations(
    file: &ParsedFile,
) -> Vec<AstNode<'_>> {
    struct TypeAliasVisitor<'a> {
        file: &'a ParsedFile,
        roots: Vec<AstNode<'a>>,
    }

    impl<'a> StatementVisitor<'a> for TypeAliasVisitor<'a> {
        fn visit_stmt(&mut self, stmt: &'a Stmt) {
            match stmt {
                Stmt::TypeAlias(type_alias) => {
                    self.roots.push(AstNode::from_span(
                        self.file,
                        span_from_ruff_range(type_alias.value.range()),
                    ));
                }
                Stmt::AnnAssign(annotated) => {
                    if matches!(annotated.target.as_ref(), Expr::Name(_))
                        && has_type_alias_annotation_expr(&annotated.annotation, self.file)
                        && let Some(value) = annotated.value.as_deref()
                    {
                        self.roots.push(AstNode::from_span(
                            self.file,
                            span_from_ruff_range(value.range()),
                        ));
                    }
                }
                _ => walk_stmt(self, stmt),
            }
        }
    }

    let Some(parsed) = file.py_module() else {
        return Vec::new();
    };
    let mut visitor = TypeAliasVisitor {
        file,
        roots: Vec::new(),
    };
    walk_body(&mut visitor, &parsed.syntax().body);
    visitor.roots
}

/// See [`crate::code_lint::ast::collect_type_annotation_candidates`].
pub(in crate::code_lint::ast) fn collect_type_annotation_candidates<'a>(
    file: &'a ParsedFile,
    roots: &[AstNode<'a>],
) -> Vec<TypeAnnotationCandidate<'a>> {
    let mut candidates = Vec::new();
    for root in roots {
        let Some(expr) = find_expr(root) else {
            continue;
        };
        let expression = root.text().into_owned();
        collect_python_candidates_expr(expr, file, &expression, &mut candidates);
    }
    candidates
}

fn collect_collection_types_in_node(
    type_node: &AstNode<'_>,
    depth: AnnotationTraversalDepth,
) -> Vec<AnnotationCollectionType> {
    let Some(expr) = find_expr(type_node) else {
        return Vec::new();
    };
    let mut collection_types = Vec::new();
    collect_collection_types_expr(expr, type_node.file, depth, false, &mut collection_types);
    collection_types
}

/// Recursively collects the collection types named in `expr` according to `depth`, deduplicated
/// by path and merging `in_nested_covariant` across repeated occurrences.
fn collect_collection_types_expr(
    expr: &Expr,
    file: &ParsedFile,
    depth: AnnotationTraversalDepth,
    in_nested_covariant: bool,
    out: &mut Vec<AnnotationCollectionType>,
) {
    match expr {
        Expr::BinOp(bin_op) if bin_op.op == Operator::BitOr => {
            collect_collection_types_expr(&bin_op.left, file, depth, in_nested_covariant, out);
            collect_collection_types_expr(&bin_op.right, file, depth, in_nested_covariant, out);
        }
        Expr::Name(_) | Expr::Attribute(_) => {
            push_collection_type(expr, file, in_nested_covariant, out);
        }
        Expr::Subscript(_) => {
            let Some(GenericType {
                base: base_node,
                arguments: type_args,
            }) = extract_generic_base_and_args(expr)
            else {
                return;
            };
            let Some(QualifiedName {
                path: base_path,
                terminal: base_terminal,
            }) = written_name(base_node, &file.source).resolve(file)
            else {
                return;
            };

            if is_std_type_constructor(&base_path, &base_terminal, TRANSPARENT_UNION_WRAPPERS) {
                for arg in &type_args {
                    collect_collection_types_expr(arg, file, depth, in_nested_covariant, out);
                }
                return;
            }

            if is_std_type_constructor(&base_path, &base_terminal, TRANSPARENT_FIRST_ARG_WRAPPERS) {
                if let Some(first_arg) = type_args.first() {
                    collect_collection_types_expr(first_arg, file, depth, in_nested_covariant, out);
                }
                return;
            }

            push_collection_type(expr, file, in_nested_covariant, out);

            if depth == AnnotationTraversalDepth::CovariantPositions
                && is_std_type_constructor_prefix(&base_path, &base_terminal)
                && !is_concrete_mutable_collection_constructor(&base_path, &base_terminal)
            {
                match base_terminal.as_str() {
                    terminal_name if SINGLE_ARG_COVARIANT_CONTAINERS.contains(&terminal_name) => {
                        if let Some(first_arg) = type_args.first() {
                            collect_collection_types_expr(first_arg, file, depth, true, out);
                        }
                    }
                    TUPLE_CONSTRUCTOR | TYPING_TUPLE_CONSTRUCTOR => {
                        for arg in &type_args {
                            collect_collection_types_expr(arg, file, depth, true, out);
                        }
                    }
                    TYPE_MAPPING | TYPE_CALLABLE => {
                        if let Some(second_arg) = type_args.get(1) {
                            collect_collection_types_expr(second_arg, file, depth, true, out);
                        }
                    }
                    "Generator" | TYPE_COROUTINE => {
                        if let Some(yield_arg) = type_args.first() {
                            collect_collection_types_expr(yield_arg, file, depth, true, out);
                        }
                        if let Some(return_arg) = type_args.get(2) {
                            collect_collection_types_expr(return_arg, file, depth, true, out);
                        }
                    }
                    "AsyncGenerator" => {
                        if let Some(yield_arg) = type_args.first() {
                            collect_collection_types_expr(yield_arg, file, depth, true, out);
                        }
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
}

/// Appends the collection type that `expr` names to `out`, or merges `in_nested_covariant` into
/// an existing entry with the same path.
fn push_collection_type(
    expr: &Expr,
    file: &ParsedFile,
    in_nested_covariant: bool,
    out: &mut Vec<AnnotationCollectionType>,
) {
    if let Some(collection) = collection_type_expr(expr, file) {
        if let Some(seen) = out
            .iter_mut()
            .find(|seen| seen.collection.path == collection.path)
        {
            seen.in_nested_covariant |= in_nested_covariant;
        } else {
            out.push(AnnotationCollectionType {
                collection,
                in_nested_covariant,
            });
        }
    }
}

/// The largest element count among the fixed-length tuple branches (`tuple[A, B]`, `Tuple[A, B]`)
/// of at least two elements after unwrapping `|`, `Optional`, `Union`, `Annotated`, `ClassVar`,
/// `Final`, `InitVar`, `Required`, `NotRequired`, and `ReadOnly`.
fn positional_tuple_type_arity(type_node: &AstNode<'_>) -> Option<usize> {
    let expr = find_expr(type_node)?;
    let file = type_node.file;
    let mut has_none = false;
    let mut branches = Vec::new();
    collect_union_branches_expr(expr, file, &mut has_none, &mut branches);
    branches
        .into_iter()
        .filter_map(|branch| build_return_type_branch(branch, file).positional_tuple_arity())
        .max()
}

/// Builds a [`PythonReturnTypeBranch`] for a single non-`None` union branch expression `branch`.
fn build_return_type_branch<'a>(branch: &Expr, file: &'a ParsedFile) -> PythonReturnTypeBranch<'a> {
    #[cfg(test)]
    let node_of = |expr: &Expr| AstNode::from_span(file, span_from_ruff_range(expr.range()));
    let generic = extract_generic_base_and_args(branch);
    let constructor_expr = generic.as_ref().map_or(branch, |generic| generic.base);
    let constructor = written_name(constructor_expr, &file.source).resolve(file);
    let is_tuple_constructor = constructor.as_ref().is_some_and(|name| {
        is_std_type_constructor(
            &name.path,
            &name.terminal,
            &[TUPLE_CONSTRUCTOR, TYPING_TUPLE_CONSTRUCTOR],
        )
    });
    let positional_tuple_arity = if is_tuple_constructor {
        generic
            .as_ref()
            .and_then(|generic| tuple_arity_from_args(&generic.arguments))
    } else {
        None
    };
    PythonReturnTypeBranch {
        #[cfg(test)]
        node: node_of(branch),
        collection: collection_type_expr(branch, file),
        positional_tuple_arity,
        #[cfg(test)]
        type_arguments: generic.map(|generic| generic.arguments.into_iter().map(node_of).collect()),
        #[cfg(not(test))]
        _marker: std::marker::PhantomData,
        constructor,
    }
}

/// Returns the arity of a subscripted tuple's type arguments if it is a non-empty fixed-length
/// tuple (`tuple[int]`, `tuple[int, str]`), or `None` for `tuple[()]` and `tuple[T, ...]`.
fn tuple_arity_from_args(arguments: &[&Expr]) -> Option<usize> {
    let is_empty_tuple = matches!(arguments, [Expr::Tuple(tuple)] if tuple.elts.is_empty());
    let has_ellipsis = arguments
        .iter()
        .any(|arg| matches!(arg, Expr::EllipsisLiteral(_)));
    (!is_empty_tuple && !has_ellipsis).then_some(arguments.len())
}

/// Recursively emits [`TypeAnnotationCandidate`]s in pre-order for `expr` and its nested type
/// arguments, skipping transparent first-arg wrappers (`Annotated`, `ClassVar`, `Final`,
/// `InitVar`, `Required`, `NotRequired`, `ReadOnly`) and `Annotated` metadata arguments.
fn collect_python_candidates_expr<'a>(
    expr: &Expr,
    file: &'a ParsedFile,
    expression: &str,
    out: &mut Vec<TypeAnnotationCandidate<'a>>,
) {
    match expr {
        Expr::List(list) => {
            for element in &list.elts {
                collect_python_candidates_expr(element, file, expression, out);
            }
            return;
        }
        Expr::Tuple(tuple) => {
            for element in &tuple.elts {
                collect_python_candidates_expr(element, file, expression, out);
            }
            return;
        }
        Expr::Subscript(_) => {
            if let Some(GenericType { base, arguments }) = extract_generic_base_and_args(expr)
                && is_transparent_first_arg_wrapper(base, file)
            {
                if let Some(&first_arg) = arguments.first() {
                    collect_python_candidates_expr(first_arg, file, expression, out);
                }
                return;
            }
        }
        _ => {}
    }

    let shape = build_python_type_shape(expr, file);
    let is_union = matches!(shape, TypeShape::Union(_));
    let node = AstNode::from_span(file, span_from_ruff_range(expr.range()));
    out.push(TypeAnnotationCandidate {
        node,
        expression: expression.to_owned(),
        shape,
    });

    if is_union {
        let mut has_none = false;
        let mut branches = Vec::new();
        collect_union_branches_expr(expr, file, &mut has_none, &mut branches);
        for branch in branches {
            collect_python_candidates_expr(branch, file, expression, out);
        }
    } else if let Some(GenericType { arguments, .. }) = extract_generic_base_and_args(expr) {
        for argument in arguments {
            collect_python_candidates_expr(argument, file, expression, out);
        }
    }
}

/// Builds the structural [`TypeShape`] of a Python type expression `expr`.
fn build_python_type_shape(expr: &Expr, file: &ParsedFile) -> TypeShape {
    match expr {
        Expr::NoneLiteral(_) => TypeShape::None,
        Expr::EllipsisLiteral(_) => TypeShape::Ellipsis,
        Expr::List(list) => TypeShape::ParamList(
            list.elts
                .iter()
                .map(|element| build_python_type_shape(element, file))
                .collect(),
        ),
        Expr::Tuple(tuple) if tuple.elts.is_empty() => TypeShape::Tuple(Vec::new()),
        Expr::BinOp(bin_op) if bin_op.op == Operator::BitOr => build_union_python_shape(expr, file),
        Expr::Name(_) | Expr::Attribute(_) => {
            TypeShape::named(written_name(expr, &file.source), Vec::new(), file)
        }
        Expr::Subscript(_) => {
            let Some(GenericType { base, arguments }) = extract_generic_base_and_args(expr) else {
                return TypeShape::Other;
            };
            if is_transparent_first_arg_wrapper(base, file)
                && let Some(&first_arg) = arguments.first()
            {
                return build_python_type_shape(first_arg, file);
            }
            if let Some(QualifiedName { path, terminal }) =
                written_name(base, &file.source).resolve(file)
            {
                if is_std_type_constructor(&path, &terminal, TRANSPARENT_UNION_WRAPPERS) {
                    return build_union_python_shape(expr, file);
                }
                if is_std_type_constructor(
                    &path,
                    &terminal,
                    &[TUPLE_CONSTRUCTOR, TYPING_TUPLE_CONSTRUCTOR],
                ) {
                    if matches!(arguments.as_slice(), [Expr::Tuple(tuple)] if tuple.elts.is_empty())
                    {
                        return TypeShape::Tuple(Vec::new());
                    }
                    let arg_shapes = arguments
                        .into_iter()
                        .map(|arg| build_python_type_shape(arg, file))
                        .collect();
                    return TypeShape::Tuple(arg_shapes);
                }
            }
            let arg_shapes = arguments
                .into_iter()
                .map(|arg| build_python_type_shape(arg, file))
                .collect();
            TypeShape::named(written_name(base, &file.source), arg_shapes, file)
        }
        _ => TypeShape::Other,
    }
}

/// Flattens `|`, `Optional[...]`, `Union[...]`, and transparent qualifiers into a
/// [`TypeShape::Union`], preserving `TypeShape::None` once when `None` or `Optional` is present.
fn build_union_python_shape(expr: &Expr, file: &ParsedFile) -> TypeShape {
    let mut has_none = false;
    let mut branch_exprs = Vec::new();
    collect_union_branches_expr(expr, file, &mut has_none, &mut branch_exprs);
    let mut branches = Vec::new();
    for branch_expr in branch_exprs {
        push_unique_shape(&mut branches, build_python_type_shape(branch_expr, file));
    }
    if has_none {
        push_unique_shape(&mut branches, TypeShape::None);
    }
    TypeShape::Union(branches)
}

/// Pushes `shape` into `out` if `out` does not already contain an equal [`TypeShape`].
fn push_unique_shape(out: &mut Vec<TypeShape>, shape: TypeShape) {
    if !out.contains(&shape) {
        out.push(shape);
    }
}

/// Returns true if `base` resolves to a transparent first-arg wrapper (`Annotated`, `ClassVar`,
/// `Final`, `InitVar`, `Required`, `NotRequired`, `ReadOnly`).
fn is_transparent_first_arg_wrapper(base: &Expr, file: &ParsedFile) -> bool {
    written_name(base, &file.source)
        .resolve(file)
        .is_some_and(|name| {
            is_std_type_constructor(&name.path, &name.terminal, TRANSPARENT_FIRST_ARG_WRAPPERS)
        })
}

/// Unwraps outer return-annotation envelopes (`Annotated[T, ...]`, `Awaitable[T]`, and
/// `Coroutine[YieldT, SendT, ReturnT]`).
fn unwrap_return_envelope_expr<'a>(mut current: &'a Expr, file: &ParsedFile) -> &'a Expr {
    while let Some(GenericType {
        base: base_node,
        arguments: type_args,
    }) = extract_generic_base_and_args(current)
        && let Some(QualifiedName {
            path: base_path,
            terminal: base_terminal,
        }) = written_name(base_node, &file.source).resolve(file)
    {
        if is_std_type_constructor(&base_path, &base_terminal, &[TYPE_ANNOTATED, "Awaitable"])
            && let Some(&first_arg) = type_args.first()
        {
            current = first_arg;
            continue;
        }
        if is_std_type_constructor(&base_path, &base_terminal, &[TYPE_COROUTINE])
            && let Some(&return_arg) = type_args.get(2)
        {
            current = return_arg;
            continue;
        }
        break;
    }
    current
}

/// Returns true if `expr` is the `bool` builtin or a `Callable` constructor (optionally
/// subscripted), resolved through the file's imports.
fn is_bool_or_callable_type_expr(expr: &Expr, file: &ParsedFile) -> bool {
    let base = extract_generic_base_and_args(expr).map_or(expr, |generic| generic.base);
    written_name(base, &file.source)
        .resolve(file)
        .is_some_and(|name| {
            is_std_type_constructor(
                &name.path,
                &name.terminal,
                &[BOOL_CONSTRUCTOR, TYPE_CALLABLE],
            )
        })
}

/// True if `type_expr` (after unwrapping `Annotated` and any generic subscript) resolves to a path
/// in `allowed_paths`.
fn has_annotation_qualifier_in(
    type_expr: &Expr,
    file: &ParsedFile,
    allowed_paths: &[&str],
) -> bool {
    let unwrapped = unwrap_annotated_expr(type_expr, file);
    let candidate =
        extract_generic_base_and_args(unwrapped).map_or(unwrapped, |generic| generic.base);
    written_name(candidate, &file.source)
        .resolve(file)
        .is_some_and(|name| allowed_paths.contains(&name.path.as_str()))
}

/// Unwraps outer `Annotated[T, ...]` wrappers from `type_expr`.
fn unwrap_annotated_expr<'a>(mut current: &'a Expr, file: &ParsedFile) -> &'a Expr {
    while let Some(GenericType {
        base: base_node,
        arguments: type_args,
    }) = extract_generic_base_and_args(current)
        && let Some(QualifiedName {
            path: base_path,
            terminal: base_terminal,
        }) = written_name(base_node, &file.source).resolve(file)
        && is_std_type_constructor(&base_path, &base_terminal, &[TYPE_ANNOTATED])
        && let Some(&first_arg) = type_args.first()
    {
        current = first_arg;
    }
    current
}

/// Recursively collects the runtime metadata value expressions (`args[1..]`) of all `Annotated`
/// subscripts in `expr`.
fn collect_annotated_metadata_exprs<'a>(
    expr: &'a Expr,
    file: &ParsedFile,
    out: &mut Vec<&'a Expr>,
) {
    match expr {
        Expr::Subscript(_) => {
            let Some(GenericType { base, arguments }) = extract_generic_base_and_args(expr) else {
                return;
            };
            if let Some(QualifiedName { path, terminal }) =
                written_name(base, &file.source).resolve(file)
                && is_std_type_constructor(&path, &terminal, &[TYPE_ANNOTATED])
            {
                if let Some(&first_arg) = arguments.first() {
                    collect_annotated_metadata_exprs(first_arg, file, out);
                }
                out.extend(arguments.into_iter().skip(1));
            } else {
                collect_annotated_metadata_exprs(base, file, out);
                for argument in arguments {
                    collect_annotated_metadata_exprs(argument, file, out);
                }
            }
        }
        Expr::BinOp(bin_op) if bin_op.op == Operator::BitOr => {
            collect_annotated_metadata_exprs(&bin_op.left, file, out);
            collect_annotated_metadata_exprs(&bin_op.right, file, out);
        }
        Expr::Tuple(tuple) => {
            for element in &tuple.elts {
                collect_annotated_metadata_exprs(element, file, out);
            }
        }
        Expr::List(list) => {
            for element in &list.elts {
                collect_annotated_metadata_exprs(element, file, out);
            }
        }
        _ => {}
    }
}

/// See [`collection_type`].
///
/// When `expr` is a subscript (`list[int]`, `tuple[int, ...]`), resolves its base constructor;
/// fixed-length and empty tuple subscripts (`tuple[int, str]`, `tuple[int]`, `tuple[()]`) are
/// record types rather than variable-length sequence collections and return `None`, and variadic
/// class-object tuples (`tuple[type[Exception], ...]`, `tuple[type, ...]`) are `_ClassInfo`
/// type-union specifications rather than sequence containers and also return `None`.
fn collection_type_expr(expr: &Expr, file: &ParsedFile) -> Option<PythonCollectionType> {
    let generic = extract_generic_base_and_args(expr);
    let base = generic.as_ref().map_or(expr, |generic| generic.base);
    if !matches!(base, Expr::Name(_) | Expr::Attribute(_)) {
        return None;
    }
    let QualifiedName {
        path: resolved_path,
        terminal: name,
    } = written_name(base, &file.source).resolve(file)?;
    if let Some(generic) = &generic
        && matches!(name.as_str(), TUPLE_CONSTRUCTOR | TYPING_TUPLE_CONSTRUCTOR)
        && !is_variadic_data_tuple(&generic.arguments, file)
    {
        return None;
    }
    let CollectionTaxonomy {
        abstraction,
        mutability,
    } = collection_taxonomy(&resolved_path, &name)?;
    let shape = collection_shape(&name);
    let span = span_from_ruff_range(base.range());
    Some(PythonCollectionType {
        path: file.source[span.start..span.end].to_owned(),
        name,
        abstraction,
        mutability,
        shape,
    })
}

/// The abstraction level and mutability of a standard-library collection constructor.
struct CollectionTaxonomy {
    abstraction: CollectionAbstraction,
    mutability: CollectionMutability,
}

/// Returns true if `arguments` of a subscripted `tuple[...]` / `Tuple[...]` has the variadic
/// sequence shape `[element, ...]` where `element` is not a `_ClassInfo` class-object type
/// (`type`, `builtins.type`, `typing.Type`, `typing_extensions.Type`, subscripted or bare, or a
/// union thereof).
fn is_variadic_data_tuple(arguments: &[&Expr], file: &ParsedFile) -> bool {
    let [element, Expr::EllipsisLiteral(_)] = arguments else {
        return false;
    };
    let mut has_none = false;
    let mut branches = Vec::new();
    collect_union_branches_expr(element, file, &mut has_none, &mut branches);
    has_none
        || !branches
            .into_iter()
            .all(|branch| is_class_object_type_expr(branch, file))
}

/// Flattens top-level union constructs (`|`, `Optional[...]`, `Union[...]`, and transparent
/// qualifiers `Annotated`, `ClassVar`, `Final`, `InitVar`, `Required`, `NotRequired`, `ReadOnly`)
/// into `branches` and sets `*has_none = true` if `None` (`none`) or `Optional[...]` is part of
/// the union.
fn collect_union_branches_expr<'a>(
    expr: &'a Expr,
    file: &ParsedFile,
    has_none: &mut bool,
    branches: &mut Vec<&'a Expr>,
) {
    match expr {
        Expr::BinOp(bin_op) if bin_op.op == Operator::BitOr => {
            collect_union_branches_expr(&bin_op.left, file, has_none, branches);
            collect_union_branches_expr(&bin_op.right, file, has_none, branches);
        }
        Expr::NoneLiteral(_) => {
            *has_none = true;
        }
        Expr::Subscript(_) => {
            let Some(GenericType {
                base: base_node,
                arguments: type_args,
            }) = extract_generic_base_and_args(expr)
            else {
                branches.push(expr);
                return;
            };
            let Some(QualifiedName {
                path: base_path,
                terminal: base_terminal,
            }) = written_name(base_node, &file.source).resolve(file)
            else {
                branches.push(expr);
                return;
            };
            if is_std_type_constructor(&base_path, &base_terminal, &[TYPE_OPTIONAL]) {
                *has_none = true;
                for argument in type_args {
                    collect_union_branches_expr(argument, file, has_none, branches);
                }
                return;
            }
            if is_std_type_constructor(&base_path, &base_terminal, &[TYPE_UNION]) {
                for argument in type_args {
                    collect_union_branches_expr(argument, file, has_none, branches);
                }
                return;
            }
            if is_std_type_constructor(&base_path, &base_terminal, TRANSPARENT_FIRST_ARG_WRAPPERS) {
                if let Some(&first_arg) = type_args.first() {
                    collect_union_branches_expr(first_arg, file, has_none, branches);
                }
                return;
            }
            branches.push(expr);
        }
        _ => {
            branches.push(expr);
        }
    }
}

/// Returns true if `expr` is the `type` builtin or `typing.Type` / `typing_extensions.Type`
/// constructor (optionally subscripted, as in `type[Exception]`), resolved through the file's
/// imports.
fn is_class_object_type_expr(expr: &Expr, file: &ParsedFile) -> bool {
    let base = extract_generic_base_and_args(expr).map_or(expr, |generic| generic.base);
    written_name(base, &file.source)
        .resolve(file)
        .is_some_and(|name| is_std_type_constructor(&name.path, &name.terminal, &["type", "Type"]))
}

/// Classifies the import-resolved `(path, terminal)` as a standard-library collection type
/// constructor along the abstraction and mutability axes.
fn collection_taxonomy(path: &str, terminal: &str) -> Option<CollectionTaxonomy> {
    if is_concrete_mutable_collection_constructor(path, terminal) {
        Some(CollectionTaxonomy {
            abstraction: CollectionAbstraction::Concrete,
            mutability: CollectionMutability::Mutable,
        })
    } else if is_std_type_constructor(path, terminal, MUTABLE_COLLECTION_ABCS) {
        Some(CollectionTaxonomy {
            abstraction: CollectionAbstraction::Abstract,
            mutability: CollectionMutability::Mutable,
        })
    } else if is_std_type_constructor(path, terminal, READ_ONLY_COLLECTION_ABCS) {
        Some(CollectionTaxonomy {
            abstraction: CollectionAbstraction::Abstract,
            mutability: CollectionMutability::ReadOnly,
        })
    } else if is_std_type_constructor(path, terminal, IMMUTABLE_COLLECTIONS) {
        Some(CollectionTaxonomy {
            abstraction: CollectionAbstraction::Concrete,
            mutability: CollectionMutability::ReadOnly,
        })
    } else {
        None
    }
}

/// The element access shape of the collection type constructor named `terminal`.
fn collection_shape(terminal: &str) -> CollectionShape {
    match terminal {
        DICT_CONSTRUCTOR
        | TYPING_DICT_CONSTRUCTOR
        | TYPE_DEFAULTDICT
        | TYPE_TYPING_DEFAULTDICT
        | TYPE_COUNTER
        | ORDERED_DICT_CONSTRUCTOR
        | "MutableMapping"
        | TYPE_MAPPING => CollectionShape::Mapping,
        SET_CONSTRUCTOR
        | TYPING_SET_CONSTRUCTOR
        | "MutableSet"
        | "AbstractSet"
        | "frozenset"
        | "FrozenSet" => CollectionShape::Set,
        "Collection" | "Iterable" | "Iterator" | "Reversible" => CollectionShape::Iterable,
        _ => CollectionShape::Sequence,
    }
}

/// A subscripted type annotation (`dict[str, int]`).
struct GenericType<'a> {
    /// The subscripted base expression (`dict`).
    base: &'a Expr,
    /// The type argument expressions, in source order (`str` and `int`).
    arguments: Vec<&'a Expr>,
}

/// Extracts the base and type arguments from a Python `Expr::Subscript` node inside a type
/// annotation.
fn extract_generic_base_and_args(expr: &Expr) -> Option<GenericType<'_>> {
    let Expr::Subscript(subscript) = expr else {
        return None;
    };
    let type_args = if let Expr::Tuple(tuple) = subscript.slice.as_ref()
        && !tuple.elts.is_empty()
    {
        tuple.elts.iter().collect()
    } else {
        vec![subscript.slice.as_ref()]
    };
    Some(GenericType {
        base: subscript.value.as_ref(),
        arguments: type_args,
    })
}

/// Returns true if `(path, terminal)` matches one of `targets` in the standard typing namespaces.
fn is_std_type_constructor(path: &str, terminal: &str, targets: &[&str]) -> bool {
    targets.contains(&terminal) && is_std_type_constructor_prefix(path, terminal)
}

/// Returns true if `(path, terminal)` is a concrete mutable collection constructor (`list`, `dict`,
/// `set`, `List`, `Dict`, `Set`, `typing.List`, `typing.Dict`, `typing.Set`, etc.), or a
/// `collections` container (`defaultdict`, `deque`, `Counter`, `OrderedDict`) or its `typing`
/// alias (`DefaultDict`, `Deque`).
///
/// Qualified `collections.abc.Set` is excluded because it is the abstract set ABC, whereas
/// unqualified `Set` and `typing.Set` are flagged as concrete (per Ruff `PYI025`, `collections.abc.Set`
/// should be imported `as AbstractSet`).
fn is_concrete_mutable_collection_constructor(path: &str, terminal: &str) -> bool {
    match terminal {
        LIST_CONSTRUCTOR
        | "List"
        | DICT_CONSTRUCTOR
        | TYPING_DICT_CONSTRUCTOR
        | SET_CONSTRUCTOR => is_std_type_constructor_prefix(path, terminal),
        TYPING_SET_CONSTRUCTOR => {
            matches!(
                path,
                TYPING_SET_CONSTRUCTOR | "typing.Set" | "typing_extensions.Set"
            )
        }
        TYPE_DEFAULTDICT
        | TYPE_TYPING_DEFAULTDICT
        | TYPE_DEQUE
        | "Deque"
        | TYPE_COUNTER
        | ORDERED_DICT_CONSTRUCTOR => {
            path == terminal
                || path.strip_suffix(terminal).is_some_and(|prefix| {
                    matches!(
                        prefix,
                        "collections." | TYPING_PREFIX | TYPING_EXTENSIONS_PREFIX
                    )
                })
        }
        _ => false,
    }
}

/// Returns true if `(path, terminal)` refers to an unqualified or standard-library (`typing`,
/// `typing_extensions`, `collections.abc`, `dataclasses`, `builtins`) type constructor.
fn is_std_type_constructor_prefix(path: &str, terminal: &str) -> bool {
    path == terminal
        || path.strip_suffix(terminal).is_some_and(|prefix| {
            matches!(
                prefix,
                TYPING_PREFIX
                    | TYPING_EXTENSIONS_PREFIX
                    | "collections.abc."
                    | "dataclasses."
                    | "builtins."
            )
        })
}

#[cfg(test)]
mod tests {
    use super::super::bindings::collect_module_assignments;
    use super::super::calls::call_callee;
    use super::super::functions::extract_function_signatures;
    use super::*;
    use crate::diagnostic::Language;
    use rstest::rstest;
    use ruff_python_ast::Stmt;

    #[rstest]
    #[case::iterator(
        "from typing import Iterator\ndef f() -> Iterator[str]: pass",
        Some("str")
    )]
    #[case::abc_alias(
        "import collections.abc as abc\ndef f() -> abc.AsyncGenerator[bytes, None]: pass",
        Some("bytes")
    )]
    #[case::generator(
        "def f() -> Generator[tuple[int, str], None, None]: pass",
        Some("tuple[int, str]")
    )]
    #[case::not_a_generator("def f() -> list[str]: pass", None)]
    #[case::unsubscripted("def f() -> Iterator: pass", None)]
    #[case::local_class("class Iterator: pass\ndef f() -> Iterator[str]: pass", None)]
    fn generator_yield_type_is_the_first_type_argument(
        #[case] source: &str,
        #[case] expected: Option<&str>,
    ) {
        let file = ParsedFile::new(source, Language::Python);
        let signatures = extract_function_signatures(&file);
        let return_type_node = signatures[0].return_type_node.as_ref().expect("annotation");
        let yield_type = generator_yield_type(return_type_node);
        assert_eq!(
            yield_type
                .as_ref()
                .map(|node| node.text().into_owned())
                .as_deref(),
            expected
        );
    }

    #[rstest]
    #[case::a1_bare_concrete("def f(x: list, y: dict, z: typing.List) -> None: pass", &[&["list"][..], &["dict"][..], &["typing.List"][..]])]
    #[case::a2_pep585_generic("def f(x: list[int], y: dict[str, int], z: set[str]) -> None: pass", &[&["list"][..], &["dict"][..], &["set"][..]])]
    #[case::a3_pep484_qualified_and_unqualified("def f(x: typing.List[int], y: typing.Dict[str, int], z: typing.Set[str], w: Set[str]) -> None: pass", &[&["typing.List"][..], &["typing.Dict"][..], &["typing.Set"][..], &["Set"][..]])]
    #[case::a4_pep604_union("def f(x: list[int] | None, y: int | list[str] | set[int]) -> None: pass", &[&["list"][..], &["list", "set"][..]])]
    #[case::a5_qualified_pep604_union("def f(x: typing.List[int] | None) -> None: pass", &[&["typing.List"][..]])]
    #[case::a6_optional_and_union("def f(x: Optional[list[int]], y: Union[list[int], str, None]) -> None: pass", &[&["list"][..], &["list"][..]])]
    #[case::a7_qualified_optional_and_union("def f(x: typing.Optional[typing.Dict[str, int]], y: typing.Union[list[int], None]) -> None: pass", &[&["typing.Dict"][..], &["list"][..]])]
    #[case::a8_annotated_unwraps_first_arg("def f(x: Annotated[list[int], 'meta'], y: typing.Annotated[set[str], Doc('x')]) -> None: pass", &[&["list"][..], &["set"][..]])]
    #[case::a9_annotated_ignores_metadata("def f(x: Annotated[Sequence[int], list]) -> None: pass", &[&[][..]])]
    #[case::a10_qualifiers("def f(x: ClassVar[list[str]], y: Final[dict[str, int]], z: Required[set[str]]) -> None: pass", &[&["list"][..], &["dict"][..], &["set"][..]])]
    #[case::a11_covariant_single_and_tuple_containers("def f(a: Sequence[list[int]], b: Collection[set[str]], c: Awaitable[list[int]], d: tuple[str, dict[str, int]], e: tuple[list[int], ...]) -> None: pass", &[&["list"][..], &["set"][..], &["list"][..], &["dict"][..], &["tuple", "list"][..]])]
    #[case::a12_mapping_covariant_value("def f(x: Mapping[str, list[int]]) -> None: pass", &[&["list"][..]])]
    #[case::a13_callable_covariant_return("def f(cb: Callable[[int], list[str]]) -> None: pass", &[&["list"][..]])]
    #[case::a14_callable_contravariant_param_ignored("def f(cb: Callable[[list[int]], None]) -> None: pass", &[&[][..]])]
    #[case::a15_invariant_mutable_outer_ignored("def f(x: MutableMapping[str, list[int]], y: MutableSequence[list[int]]) -> None: pass", &[&[][..], &[][..]])]
    #[case::a16_unknown_generic_ignored("def f(x: CustomBox[list[int]]) -> None: pass", &[&[][..]])]
    #[case::a17_abstract_collections_pass("def f(a: Sequence[int], b: Mapping[str, int], c: AbstractSet[str], d: collections.abc.Set[str]) -> None: pass", &[&[][..], &[][..], &[][..], &[][..]])]
    #[case::a17b_unaliased_collections_abc_set_import("from collections.abc import Set\ndef f(a: Set[str], b: typing.Set[str]) -> None: pass", &[&[][..], &["typing.Set"][..]])]
    #[case::a18_immutable_and_non_collection_builtins("def f(a: tuple[int, ...], b: frozenset[str], c: bytes, d: str, e: tuple[int, str], g: Tuple[int, str], h: tuple[()]) -> None: pass", &[&["tuple"][..], &["frozenset"][..], &[][..], &[][..], &[][..], &[][..], &[][..]])]
    #[case::a19_invariant_concrete_outer_not_recursed("def f(x: list[set[str]], y: dict[str, list[int]]) -> None: pass", &[&["list"][..], &["dict"][..]])]
    #[case::a20_typed_dict_qualifiers("def f(x: NotRequired[list[int]], y: ReadOnly[dict[str, int]]) -> None: pass", &[&["list"][..], &["dict"][..]])]
    #[case::a21_generator_yield_and_return_positions("def f(a: Generator[list[int], set[str], dict[str, int]], b: Coroutine[None, set[str], list[int]], c: AsyncGenerator[list[int], set[str]]) -> None: pass", &[&["list", "dict"][..], &["list"][..], &["list"][..]])]
    #[case::a22_iterator_and_abstract_set_covariant("def f(a: Iterable[list[int]], b: Iterator[dict[str, int]], c: AbstractSet[frozenset[int]]) -> None: pass", &[&["list"][..], &["dict"][..], &["frozenset"][..]])]
    #[case::a23_qualified_covariant_outer("def f(x: collections.abc.Sequence[list[int]], y: typing.Mapping[str, set[str]]) -> None: pass", &[&["list"][..], &["set"][..]])]
    fn test_collect_collection_types_concrete_matrix_a(
        #[case] source: &str,
        #[case] expected_per_param: &[&[&str]],
    ) {
        let file = ParsedFile::new(source, Language::Python);
        let sigs = extract_function_signatures(&file);
        let actual: Vec<Vec<String>> = sigs[0]
            .parameters
            .iter()
            .map(|parameter| {
                let type_node = parameter.type_node.as_ref().expect("param should be typed");
                collect_collection_types(type_node, AnnotationTraversalDepth::CovariantPositions)
                    .into_iter()
                    .filter(|collection_type| {
                        collection_type.abstraction == CollectionAbstraction::Concrete
                    })
                    .map(|collection_type| collection_type.path)
                    .collect()
            })
            .collect();
        let expected: Vec<Vec<String>> = expected_per_param
            .iter()
            .map(|slice| {
                slice
                    .iter()
                    .map(|expected_name| (*expected_name).to_string())
                    .collect()
            })
            .collect();
        assert_eq!(sigs.len(), 1);
        assert_eq!(actual, expected);
    }

    #[rstest]
    #[case::top_level_bare_list("def f(x: list): pass", &[("list", false)])]
    #[case::top_level_list("def f(x: list[int]): pass", &[("list", false)])]
    #[case::transparent_wrappers(
        "def f(x: Annotated[Optional[list[int]], 'meta']): pass",
        &[("list", false)]
    )]
    #[case::invariant_outer_not_recursed("def f(x: list[set[str]]): pass", &[("list", false)])]
    #[case::nested_mapping_value(
        "def f(x: Mapping[str, list[int]]): pass",
        &[("Mapping", false), ("list", true)]
    )]
    #[case::nested_transparent_wrappers(
        "def f(x: Mapping[str, Annotated[Optional[list[int]], 'meta'] | None]): pass",
        &[("Mapping", false), ("list", true)]
    )]
    #[case::nested_union_right_branch(
        "def f(x: Mapping[str, None | list[int]]): pass",
        &[("Mapping", false), ("list", true)]
    )]
    #[case::nested_unsubscripted_name(
        "def f(x: Mapping[str, list]): pass",
        &[("Mapping", false), ("list", true)]
    )]
    #[case::dedup_top_level_twice_stays_false(
        "def f(x: list[int] | list[str]): pass",
        &[("list", false)]
    )]
    #[case::nested_callable_return(
        "def f(x: Callable[[int], list[str]]): pass",
        &[("list", true)]
    )]
    #[case::nested_generator_yield_and_return(
        "def f(x: Generator[list[int], set[str], dict[str, int]]): pass",
        &[("list", true), ("dict", true)]
    )]
    #[case::nested_async_generator_yield(
        "def f(x: AsyncGenerator[list[int], set[str]]): pass",
        &[("list", true)]
    )]
    #[case::dedup_top_then_nested(
        "def f(x: list[int] | Mapping[str, list[int]]): pass",
        &[("list", true), ("Mapping", false)]
    )]
    #[case::dedup_nested_then_top(
        "def f(x: Mapping[str, list[int]] | list[int]): pass",
        &[("Mapping", false), ("list", true)]
    )]
    #[case::dedup_nested_twice(
        "def f(x: Mapping[str, list[int]] | Sequence[list[int]]): pass",
        &[("Mapping", false), ("list", true), ("Sequence", false)]
    )]
    #[case::nested_same_path_tuple(
        "def f(x: tuple[tuple[int, ...], ...]): pass",
        &[("tuple", true)]
    )]
    #[case::nested_same_path_frozenset(
        "def f(x: frozenset[frozenset[str]]): pass",
        &[("frozenset", true)]
    )]
    #[case::top_level_tuple_holding_nested_list(
        "def f(x: tuple[list[int], ...]): pass",
        &[("tuple", false), ("list", true)]
    )]
    #[case::non_union_binop_ignored("def f(x: list[int] + dict[str, int]): pass", &[])]
    fn test_collect_covariant_collection_types(
        #[case] source: &str,
        #[case] expected: &[(&str, bool)],
    ) {
        let file = ParsedFile::new(source, Language::Python);
        let sigs = extract_function_signatures(&file);
        let type_node = sigs[0].parameters[0]
            .type_node
            .as_ref()
            .expect("param should be typed");
        let actual: Vec<(String, bool)> = collect_covariant_collection_types(type_node)
            .into_iter()
            .map(|entry| (entry.collection.path, entry.in_nested_covariant))
            .collect();
        let expected: Vec<(String, bool)> = expected
            .iter()
            .map(|&(path, nested)| (path.to_owned(), nested))
            .collect();
        assert_eq!(actual, expected);
    }

    #[test]
    fn test_collect_covariant_collection_types_returns_empty_for_non_expr_node() {
        let file = ParsedFile::new("pass", Language::Python);
        let non_expr = AstNode::from_span(&file, crate::diagnostic::SourceSpan::new(0, 4));
        assert_eq!(collect_covariant_collection_types(&non_expr), Vec::new());
    }

    /// Collects the top-level collection types of the annotation of the first parameter of the
    /// first function in `source`.
    fn top_level_collection_types(source: &str) -> Vec<PythonCollectionType> {
        let file = ParsedFile::new(source, Language::Python);
        let sigs = extract_function_signatures(&file);
        let type_node = sigs[0].parameters[0]
            .type_node
            .as_ref()
            .expect("param should be typed");
        collect_collection_types(type_node, AnnotationTraversalDepth::TransparentWrappersOnly)
    }

    #[rstest]
    #[case::list(
        "def f(x: list[int]): pass",
        "list",
        CollectionAbstraction::Concrete,
        CollectionMutability::Mutable,
        CollectionShape::Sequence
    )]
    #[case::typing_dict(
        "def f(x: typing.Dict[str, int]): pass",
        "typing.Dict",
        CollectionAbstraction::Concrete,
        CollectionMutability::Mutable,
        CollectionShape::Mapping
    )]
    #[case::unqualified_set(
        "def f(x: Set[int]): pass",
        "Set",
        CollectionAbstraction::Concrete,
        CollectionMutability::Mutable,
        CollectionShape::Set
    )]
    #[case::deque(
        "def f(x: collections.deque[int]): pass",
        "collections.deque",
        CollectionAbstraction::Concrete,
        CollectionMutability::Mutable,
        CollectionShape::Sequence
    )]
    #[case::counter(
        "def f(x: collections.Counter[str]): pass",
        "collections.Counter",
        CollectionAbstraction::Concrete,
        CollectionMutability::Mutable,
        CollectionShape::Mapping
    )]
    #[case::mutable_sequence(
        "def f(x: MutableSequence[int]): pass",
        "MutableSequence",
        CollectionAbstraction::Abstract,
        CollectionMutability::Mutable,
        CollectionShape::Sequence
    )]
    #[case::mutable_mapping(
        "def f(x: collections.abc.MutableMapping[str, int]): pass",
        "collections.abc.MutableMapping",
        CollectionAbstraction::Abstract,
        CollectionMutability::Mutable,
        CollectionShape::Mapping
    )]
    #[case::mutable_set(
        "def f(x: typing.MutableSet[int] | None): pass",
        "typing.MutableSet",
        CollectionAbstraction::Abstract,
        CollectionMutability::Mutable,
        CollectionShape::Set
    )]
    #[case::sequence(
        "def f(x: Optional[collections.abc.Sequence[int]]): pass",
        "collections.abc.Sequence",
        CollectionAbstraction::Abstract,
        CollectionMutability::ReadOnly,
        CollectionShape::Sequence
    )]
    #[case::mapping(
        "def f(x: Mapping[str, Sequence[int]]): pass",
        "Mapping",
        CollectionAbstraction::Abstract,
        CollectionMutability::ReadOnly,
        CollectionShape::Mapping
    )]
    #[case::abc_set(
        "def f(x: collections.abc.Set[int]): pass",
        "collections.abc.Set",
        CollectionAbstraction::Abstract,
        CollectionMutability::ReadOnly,
        CollectionShape::Set
    )]
    #[case::imported_abc_set(
        "from collections.abc import Set\ndef f(x: Set[int]): pass",
        "Set",
        CollectionAbstraction::Abstract,
        CollectionMutability::ReadOnly,
        CollectionShape::Set
    )]
    #[case::collection(
        "def f(x: typing.Collection[int]): pass",
        "typing.Collection",
        CollectionAbstraction::Abstract,
        CollectionMutability::ReadOnly,
        CollectionShape::Iterable
    )]
    #[case::iterable(
        "def f(x: Iterable[int]): pass",
        "Iterable",
        CollectionAbstraction::Abstract,
        CollectionMutability::ReadOnly,
        CollectionShape::Iterable
    )]
    #[case::tuple(
        "def f(x: tuple[int, ...]): pass",
        "tuple",
        CollectionAbstraction::Concrete,
        CollectionMutability::ReadOnly,
        CollectionShape::Sequence
    )]
    #[case::frozenset(
        "def f(x: frozenset[int]): pass",
        "frozenset",
        CollectionAbstraction::Concrete,
        CollectionMutability::ReadOnly,
        CollectionShape::Set
    )]
    fn test_collection_type_taxonomy(
        #[case] source: &str,
        #[case] path: &str,
        #[case] abstraction: CollectionAbstraction,
        #[case] mutability: CollectionMutability,
        #[case] shape: CollectionShape,
    ) {
        let name = path.rsplit('.').next().unwrap_or(path).to_owned();
        assert_eq!(
            top_level_collection_types(source),
            [PythonCollectionType {
                path: path.to_owned(),
                name,
                abstraction,
                mutability,
                shape,
            }]
        );
    }

    #[rstest]
    #[case::nested_not_collected("def f(x: Sequence[MutableSequence[int]]): pass", &["Sequence"])]
    #[case::unknown_module_ignored("def f(x: mylib.MutableSequence[int]): pass", &[])]
    #[case::union_in_order("def f(x: dict[str, int] | list[int] | dict[str, str]): pass", &["dict", "list"])]
    #[case::fixed_tuple_ignored("def f(x: tuple[int, str]): pass", &[])]
    #[case::fixed_typing_tuple_ignored("def f(x: Tuple[int, str]): pass", &[])]
    #[case::empty_tuple_ignored("def f(x: tuple[()]): pass", &[])]
    #[case::bare_tuple_collected("def f(x: tuple): pass", &["tuple"])]
    #[case::typing_tuple_ellipsis_collected("def f(x: Tuple[int, ...]): pass", &["Tuple"])]
    #[case::class_info_type_tuple_ignored("def f(x: tuple[type[Exception], ...]): pass", &[])]
    #[case::class_info_bare_type_tuple_ignored("def f(x: tuple[type, ...]): pass", &[])]
    #[case::class_info_typing_type_tuple_ignored("def f(x: Tuple[typing.Type[Exception], ...]): pass", &[])]
    #[case::class_info_union_type_tuple_ignored("def f(x: tuple[type[ValueError] | type[KeyError], ...]): pass", &[])]
    #[case::class_info_annotated_type_tuple_ignored("def f(x: tuple[Annotated[type[Exception], 'meta'], ...]): pass", &[])]
    #[case::mixed_type_and_value_tuple_collected("def f(x: tuple[type[int] | str, ...]): pass", &["tuple"])]
    #[case::nullable_type_element_tuple_collected("def f(x: tuple[type[int] | None, ...]): pass", &["tuple"])]
    #[case::local_shadow_type_tuple_collected("class type: pass\ndef f(x: tuple[type[int], ...]): pass", &["tuple"])]
    fn test_collect_top_level_collection_types(#[case] source: &str, #[case] expected: &[&str]) {
        let paths: Vec<String> = top_level_collection_types(source)
            .into_iter()
            .map(|collection_type| collection_type.path)
            .collect();
        assert_eq!(paths, expected);
    }

    #[rstest]
    #[case::list_display("[1]", Some(("list", CollectionShape::Sequence)))]
    #[case::set_comprehension("{x for x in y}", Some(("set", CollectionShape::Set)))]
    #[case::empty_dict_display("{}", Some(("dict", CollectionShape::Mapping)))]
    #[case::generic_constructor_call("list[str]()", Some(("list", CollectionShape::Sequence)))]
    #[case::qualified_constructor_call(
        "collections.Counter()",
        Some(("collections.Counter", CollectionShape::Mapping))
    )]
    #[case::tuple_display("(1, 2)", None)]
    #[case::unknown_call("make()", None)]
    fn test_collection_display_and_call_callee_type(
        #[case] value: &str,
        #[case] expected: Option<(&str, CollectionShape)>,
    ) {
        let file = ParsedFile::new(&format!("VALUE = {value}"), Language::Python);
        let assignments = collect_module_assignments(&file);
        let value = assignments[0].value.as_ref().expect("value");
        let built = collection_display(value)
            .or_else(|| call_callee(value).and_then(|callee| collection_type(&callee)));
        assert_eq!(
            built
                .as_ref()
                .map(|collection| (collection.path.as_str(), collection.shape)),
            expected
        );
    }

    #[rstest]
    #[case::simple_union("def f() -> str | int: pass", false, &["str", "int"])]
    #[case::optional_shorthand("def f() -> Optional[list[int]]: pass", true, &["list[int]"])]
    #[case::pep604_none("def f() -> Sequence[str] | None: pass", true, &["Sequence[str]"])]
    #[case::none_first("def f() -> None | set[int]: pass", true, &["set[int]"])]
    #[case::multiple_branches_with_none("def f() -> list[int] | set[str] | None: pass", true, &["list[int]", "set[str]"])]
    #[case::awaitable_coroutine_envelopes(
        "def f() -> Awaitable[Coroutine[Any, Any, Mapping[str, int] | None]]: pass",
        true,
        &["Mapping[str, int]"]
    )]
    #[case::annotated_wrapper("def f() -> Annotated[tuple[int, ...] | None, 'meta']: pass", true, &["tuple[int, ...]"])]
    fn test_return_type_union(
        #[case] source: &str,
        #[case] expected_has_none: bool,
        #[case] expected_branches: &[&str],
    ) {
        let file = ParsedFile::new(source, Language::Python);
        let signatures = extract_function_signatures(&file);
        let return_type_node = signatures[0]
            .return_type_node
            .as_ref()
            .expect("function should have return annotation");
        let union = return_type_union(return_type_node);
        let branches: Vec<_> = union
            .branches
            .iter()
            .map(|branch| branch.node.text())
            .collect();
        assert_eq!(union.has_none, expected_has_none);
        assert_eq!(branches, expected_branches);
    }

    #[test]
    fn test_return_type_branch_generic_type() {
        let file = ParsedFile::new("def f() -> tuple[int, ...]: pass", Language::Python);
        let signatures = extract_function_signatures(&file);
        let return_type_node = signatures[0].return_type_node.as_ref().unwrap();
        let union = return_type_union(return_type_node);
        let branch = &union.branches[0];
        let collection = branch
            .variable_length_collection()
            .expect("collection type");
        let args = branch.type_arguments.as_ref().expect("generic type");
        assert_eq!(collection.name, "tuple");
        assert_eq!(args.len(), 2);
        assert_eq!(args[0].text(), "int");
        assert_eq!(args[1].text(), "...");
    }

    #[rstest]
    #[case::top_level(
        "from typing import Annotated\nx: Annotated[str, _upper, min_length(1)] = ''",
        &["_upper", "min_length(1)"]
    )]
    #[case::nested_in_union(
        "from typing import Annotated\nx: Annotated[str, _upper] | None = None",
        &["_upper"]
    )]
    #[case::nested_in_container(
        "import typing\nx: list[typing.Annotated[int, _gt_zero]] = []",
        &["_gt_zero"]
    )]
    #[case::nested_annotated(
        "from typing import Annotated\nx: Annotated[Annotated[str, _inner], _outer] = ''",
        &["_inner", "_outer"]
    )]
    #[case::callable_param(
        "from typing import Annotated, Callable\nx: Callable[[Annotated[int, _validate]], str]",
        &["_validate"]
    )]
    #[case::aliased(
        "from typing import Annotated as Ann\nx: Ann[str, _fn] = ''",
        &["_fn"]
    )]
    #[case::local_shadow(
        indoc::indoc! {r"
            class Annotated:
                pass
            x: Annotated[str, _fn] = ''
        "},
        &[]
    )]
    fn test_annotated_metadata_exprs(#[case] source: &str, #[case] expected: &[&str]) {
        let file = ParsedFile::new(source, Language::Python);
        let annotation = last_assignment_annotation(&file);
        let actual: Vec<&str> = annotated_metadata_exprs(annotation, &file)
            .into_iter()
            .map(|expr| &file.source[expr.range()])
            .collect();
        assert_eq!(actual, expected);
    }

    #[rstest::rstest]
    #[case::bare_final("x: Final = 1", true, true, false, false)]
    #[case::typing_final(
        "from typing import Final\nx: Final[int] = 1",
        true,
        false,
        false,
        false
    )]
    #[case::typing_extensions_final(
        "from typing_extensions import Final\nx: Final[int] = 1",
        true,
        false,
        false,
        false
    )]
    #[case::annotated_final(
        "from typing import Annotated, Final\nx: Annotated[Final[int], 'meta'] = 1",
        true,
        false,
        false,
        false
    )]
    #[case::annotated_bare_final(
        "from typing import Annotated, Final\nx: Annotated[Final, 'meta'] = 1",
        true,
        true,
        false,
        false
    )]
    #[case::wrong_module_final(
        "from dataclasses import Final\nx: Final[int] = 1",
        false,
        false,
        false,
        false
    )]
    #[case::wrong_module_bare_final(
        "from dataclasses import Final\nx: Final = 1",
        false,
        false,
        false,
        false
    )]
    #[case::bare_class_var("x: ClassVar = 1", false, false, true, false)]
    #[case::typing_class_var(
        "from typing import ClassVar\nx: ClassVar[int] = 1",
        false,
        false,
        true,
        false
    )]
    #[case::typing_extensions_class_var(
        "from typing_extensions import ClassVar\nx: ClassVar[int] = 1",
        false,
        false,
        true,
        false
    )]
    #[case::aliased_class_var(
        "from typing import ClassVar as CV\nx: CV[int] = 1",
        false,
        false,
        true,
        false
    )]
    #[case::annotated_class_var(
        "from typing import Annotated, ClassVar\nx: Annotated[ClassVar[int], 'meta'] = 1",
        false,
        false,
        true,
        false
    )]
    #[case::custom_class_var(
        "from custom import ClassVar\nx: ClassVar[int] = 1",
        false,
        false,
        false,
        false
    )]
    #[case::local_shadow_class_var(
        "class ClassVar: pass\nx: ClassVar = 1",
        false,
        false,
        false,
        false
    )]
    #[case::bare_init_var("x: InitVar = 1", false, false, false, true)]
    #[case::dataclasses_init_var(
        "from dataclasses import InitVar\nx: InitVar[int] = 1",
        false,
        false,
        false,
        true
    )]
    #[case::qualified_init_var(
        "import dataclasses\nx: dataclasses.InitVar[int]",
        false,
        false,
        false,
        true
    )]
    #[case::annotated_init_var(
        indoc::indoc! {"
            from dataclasses import InitVar
            from typing import Annotated
            x: Annotated[InitVar[int], 'meta']
        "},
        false,
        false,
        false,
        true
    )]
    #[case::wrong_module_init_var(
        "from typing import InitVar\nx: InitVar[int]",
        false,
        false,
        false,
        false
    )]
    #[case::local_shadow_init_var(
        "class InitVar: pass\nx: InitVar = 1",
        false,
        false,
        false,
        false
    )]
    #[case::plain_int("x: int = 1", false, false, false, false)]
    fn test_qualifier_annotation_exprs(
        #[case] source: &str,
        #[case] expected_final: bool,
        #[case] expected_bare_final: bool,
        #[case] expected_class_var: bool,
        #[case] expected_init_var: bool,
    ) {
        let file = ParsedFile::new(source, Language::Python);
        let annotation = last_assignment_annotation(&file);
        assert_eq!(has_final_annotation_expr(annotation, &file), expected_final);
        assert_eq!(
            is_bare_final_annotation_expr(annotation, &file),
            expected_bare_final,
        );
        assert_eq!(
            has_class_var_annotation_expr(annotation, &file),
            expected_class_var,
        );
        assert_eq!(
            has_init_var_annotation_expr(annotation, &file),
            expected_init_var,
        );
    }

    #[rstest]
    #[case::bare_type_alias("Size: TypeAlias = tuple[int, int]", true)]
    #[case::typing_type_alias("from typing import TypeAlias\nSize: TypeAlias = int", true)]
    #[case::typing_extensions_type_alias(
        "from typing_extensions import TypeAlias\nSize: TypeAlias = int",
        true
    )]
    #[case::annotated_type_alias(
        "from typing import Annotated, TypeAlias\nSize: Annotated[TypeAlias, 'meta'] = int",
        true
    )]
    #[case::wrong_module_dataclasses(
        "from dataclasses import TypeAlias\nSize: TypeAlias = int",
        false
    )]
    #[case::local_shadow("class TypeAlias: pass\nSize: TypeAlias = int", false)]
    fn has_type_alias_annotation_expr_checks_typing_paths(
        #[case] source: &str,
        #[case] expected: bool,
    ) {
        let file = ParsedFile::new(source, Language::Python);
        let annotation = last_assignment_annotation(&file);
        assert_eq!(has_type_alias_annotation_expr(annotation, &file), expected);
    }

    #[rstest]
    #[case::pep613_with_value(
        "from typing import TypeAlias\nSize: TypeAlias = tuple[int, int]",
        &["tuple[int, int]"]
    )]
    #[case::pep613_without_value("from typing import TypeAlias\nSize: TypeAlias", &[])]
    #[case::pep613_attribute_target_skipped(
        indoc::indoc! {r"
            from typing import TypeAlias

            class Box:
                def __init__(self):
                    self.size: TypeAlias = tuple[int, int]
        "},
        &[]
    )]
    #[case::pep695_generic("type Boxed[T] = tuple[T, T]", &["tuple[T, T]"])]
    fn collect_type_alias_annotations_extracts_explicit_rhs(
        #[case] source: &str,
        #[case] expected: &[&str],
    ) {
        let file = ParsedFile::new(source, Language::Python);
        let actual: Vec<String> = collect_type_alias_annotations(&file)
            .into_iter()
            .map(|node| node.text().into_owned())
            .collect();
        let expected: Vec<String> = expected.iter().map(|rhs| (*rhs).to_owned()).collect();
        assert_eq!(actual, expected);
    }

    fn last_assignment_annotation(file: &ParsedFile) -> &Expr {
        let parsed = file.py_module().expect("parsed module");
        let Some(Stmt::AnnAssign(ann_assign)) = parsed.syntax().body.last() else {
            panic!("expected AnnAssign");
        };
        &ann_assign.annotation
    }
}
