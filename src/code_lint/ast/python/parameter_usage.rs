//! Python parameter-usage analysis: one walk of a function body classifies every use of its
//! parameters (mutation or escape, and the read-only collection capability they need).

use super::bindings::parameters_shadow_name;
use super::effects::MUTATING_METHODS;
use super::functions::PythonFunctionSignature;
use ruff_python_ast::visitor::source_order::{SourceOrderVisitor, walk_expr, walk_stmt};
use ruff_python_ast::{Expr, Parameters, Stmt};
use std::collections::HashMap;

/// Read-only methods available on `Sequence`, `Mapping`, or `Set` (`collections.abc`).
const READONLY_COLLECTION_METHODS: &[&str] = &[
    "count",
    "index",
    "get",
    "keys",
    "values",
    "items",
    "isdisjoint",
    "issubset",
    "issuperset",
    "copy",
    "__contains__",
    "__len__",
    "__iter__",
    "__getitem__",
    "__reversed__",
];

const BOOL_CONSTRUCTOR: &str = "bool";
const BUILTIN_LEN: &str = "len";

/// Builtins that consume an `Iterable` in a single pass.
const SINGLE_PASS_ITERABLE_BUILTINS: &[&str] = &[
    "enumerate",
    "zip",
    "sorted",
    "sum",
    "min",
    "max",
    "any",
    "all",
    "list",
    "tuple",
    "set",
    "frozenset",
    "dict",
    "iter",
    "map",
    "filter",
];

/// Additional builtins that read a collection without mutating it in place or retaining a
/// mutable alias to the outer container.
const SAFE_READONLY_BUILTINS: &[&str] = &[
    "reversed",
    "repr",
    "str",
    "hash",
    "issubclass",
    "print",
    "range",
    "next",
];

/// Classifies how `signature`'s body uses each of its parameters, keyed by parameter name.
#[must_use]
pub fn summarize_parameter_usages<'a>(
    signature: &PythonFunctionSignature<'a>,
) -> HashMap<&'a str, ParameterUsage> {
    let func = signature.definition;
    let mut visitor = ParameterUseVisitor {
        usages: func
            .parameters
            .iter()
            .map(|parameter| (parameter.name().as_str(), ParameterUsage::default()))
            .collect(),
        shadowed: Vec::new(),
        loop_or_closure_depth: 0,
    };
    visitor.visit_body(&func.body);
    visitor.usages
}

/// How a function body uses one of its parameters; see [`summarize_parameter_usages`].
#[derive(Debug, Clone, Copy, Default)]
pub struct ParameterUsage {
    level: UsageLevel,
}

impl ParameterUsage {
    /// Returns true if the parameter is mutated in place or escapes (aliased, returned, yielded,
    /// or passed to an unknown function or method).
    #[must_use]
    pub(in crate::code_lint) const fn is_mutated_or_escaping(self) -> bool {
        matches!(self.level, UsageLevel::Escaped | UsageLevel::MutatedInPlace)
    }

    /// Returns true if the parameter is directly mutated in place (mutating method call,
    /// subscript store/delete, or augmented assignment).
    #[must_use]
    pub(in crate::code_lint) const fn is_mutated_in_place(self) -> bool {
        matches!(self.level, UsageLevel::MutatedInPlace)
    }

    /// Returns the minimum read-only collection capability the parameter's uses require.
    #[must_use]
    pub(in crate::code_lint) const fn collection_capability(self) -> ParameterCollectionCapability {
        match self.level {
            UsageLevel::Unused => ParameterCollectionCapability::Unused,
            UsageLevel::Iterable => ParameterCollectionCapability::Iterable,
            UsageLevel::Collection => ParameterCollectionCapability::Collection,
            UsageLevel::SequenceRead | UsageLevel::Escaped | UsageLevel::MutatedInPlace => {
                ParameterCollectionCapability::Sequence
            }
        }
    }
}

/// Minimum read-only `collections.abc` capability required by a parameter's usages inside
/// its function body.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum ParameterCollectionCapability {
    /// Parameter has no collection operations (unreferenced or only inspected by identity or type
    /// checks such as `is None`, `isinstance`, `id`, or `type`).
    #[default]
    Unused,
    /// Parameter is only iterated once at top-level depth (`Iterable` suffices).
    Iterable,
    /// Parameter uses `len(x)`, `v in x`, truthiness (`if x:`), or multi-pass iteration (`Collection` suffices).
    Collection,
    /// Parameter uses indexing/slicing, `reversed(x)`, `.index()`/`.count()`, pattern matching, or escapes (`Sequence` required).
    Sequence,
}

/// Classifies every use of a function's parameters in one walk of its body.
struct ParameterUseVisitor<'a> {
    usages: HashMap<&'a str, ParameterUsage>,
    /// Parameters shadowed by the parameters of an enclosing nested `def` or `lambda`.
    shadowed: Vec<&'a str>,
    loop_or_closure_depth: usize,
}

impl<'a> ParameterUseVisitor<'a> {
    /// Visits the body of a nested `def` or `lambda`, whose `parameters` shadow ours.
    fn visit_nested_scope(
        &mut self,
        parameters: Option<&'a Parameters>,
        visit_body: impl FnOnce(&mut Self),
    ) {
        let outer_shadowed = self.shadowed.len();
        if let Some(parameters) = parameters {
            self.shadowed.extend(
                self.usages
                    .keys()
                    .filter(|name| parameters_shadow_name(parameters, name)),
            );
        }
        self.loop_or_closure_depth += 1;
        visit_body(self);
        self.loop_or_closure_depth -= 1;
        self.shadowed.truncate(outer_shadowed);
    }

    /// Visits a comprehension: later iterables and the elements run once per outer item.
    fn visit_comprehension_scope(
        &mut self,
        generators: &'a [ruff_python_ast::Comprehension],
        elements: impl IntoIterator<Item = &'a Expr>,
    ) {
        let outer_depth = self.loop_or_closure_depth;
        for generator in generators {
            self.visit_expr_as(&generator.iter, UseRole::Iterated);
            self.loop_or_closure_depth += 1;
            self.visit_expr(&generator.target);
            for condition in &generator.ifs {
                self.visit_expr(condition);
            }
        }
        for element in elements {
            self.visit_expr(element);
        }
        self.loop_or_closure_depth = outer_depth;
    }

    fn visit_display_elements(&mut self, elements: &'a [Expr]) {
        for element in elements {
            match element {
                Expr::Starred(starred) => self.visit_expr_as(&starred.value, UseRole::Iterated),
                _ => self.visit_expr(element),
            }
        }
    }

    fn visit_call_expr(&mut self, call: &'a ruff_python_ast::ExprCall) {
        match call.func.as_ref() {
            Expr::Attribute(attr) if READONLY_COLLECTION_METHODS.contains(&attr.attr.as_str()) => {
                self.visit_expr_as(&attr.value, UseRole::Read);
            }
            Expr::Attribute(attr) if MUTATING_METHODS.contains(&attr.attr.as_str()) => {
                self.visit_expr_as(&attr.value, UseRole::Mutated);
            }
            func => self.visit_expr(func),
        }
        let Expr::Name(func_name) = call.func.as_ref() else {
            self.visit_arguments(&call.arguments);
            return;
        };
        if call.arguments.keywords.is_empty() {
            match (func_name.id.as_str(), call.arguments.args.as_ref()) {
                ("isinstance", [object_arg, classinfo_arg]) => {
                    self.visit_expr_as(object_arg, UseRole::Identity);
                    self.visit_expr_as(classinfo_arg, UseRole::Read);
                    return;
                }
                ("id" | "type", [object_arg]) => {
                    self.visit_expr_as(object_arg, UseRole::Identity);
                    return;
                }
                _ => {}
            }
        }
        let Some(positional_role) = (match func_name.id.as_str() {
            BUILTIN_LEN => Some(UseRole::Sized),
            BOOL_CONSTRUCTOR => Some(UseRole::Truthiness),
            "min" | "max" if call.arguments.args.len() > 1 => None,
            name if SINGLE_PASS_ITERABLE_BUILTINS.contains(&name) => Some(UseRole::Iterated),
            name if SAFE_READONLY_BUILTINS.contains(&name) => Some(UseRole::Read),
            _ => None,
        }) else {
            self.visit_arguments(&call.arguments);
            return;
        };
        for arg in &call.arguments.args {
            match arg {
                Expr::Starred(starred) => self.visit_expr_as(&starred.value, UseRole::Read),
                _ => self.visit_expr_as(arg, positional_role),
            }
        }
        for keyword in &call.arguments.keywords {
            self.visit_expr_as(&keyword.value, UseRole::Read);
        }
    }

    fn visit_compare_expr(&mut self, comp: &'a ruff_python_ast::ExprCompare) {
        let has_in_operator = comp.ops.iter().any(|op| {
            matches!(
                op,
                ruff_python_ast::CmpOp::In | ruff_python_ast::CmpOp::NotIn
            )
        });
        let is_identity_check = comp.ops.iter().any(|op| {
            matches!(
                op,
                ruff_python_ast::CmpOp::Is | ruff_python_ast::CmpOp::IsNot
            )
        });
        for (idx, operand) in comp.operands.iter().enumerate() {
            let role = if has_in_operator && idx + 1 == comp.operands.len() {
                UseRole::Sized
            } else if is_identity_check {
                UseRole::Identity
            } else {
                UseRole::Read
            };
            self.visit_expr_as(operand, role);
        }
    }

    /// Visits `expr`, recording `role` if it is a direct read of a parameter.
    fn visit_expr_as(&mut self, expr: &'a Expr, role: UseRole) {
        match expr {
            Expr::Name(name) if matches!(name.ctx, ruff_python_ast::ExprContext::Load) => {
                self.record(name.id.as_str(), role);
            }
            Expr::BoolOp(bool_op) if role == UseRole::Truthiness => {
                for value in &bool_op.values {
                    self.visit_expr_as(value, role);
                }
            }
            _ => self.visit_expr(expr),
        }
    }

    fn record(&mut self, name: &str, role: UseRole) {
        if self.shadowed.contains(&name) {
            return;
        }
        let Some(usage) = self.usages.get_mut(name) else {
            return;
        };
        match role {
            UseRole::Mutated => usage.level = UsageLevel::MutatedInPlace,
            UseRole::Escape => usage.level = usage.level.max(UsageLevel::Escaped),
            UseRole::Read => usage.level = usage.level.max(UsageLevel::SequenceRead),
            UseRole::Truthiness | UseRole::Sized => {
                usage.level = usage.level.max(UsageLevel::Collection);
            }
            UseRole::Iterated => {
                let needed =
                    if self.loop_or_closure_depth > 0 || usage.level == UsageLevel::Iterable {
                        UsageLevel::Collection
                    } else {
                        UsageLevel::Iterable
                    };
                usage.level = usage.level.max(needed);
            }
            UseRole::Identity => {}
        }
    }
}

impl<'a> SourceOrderVisitor<'a> for ParameterUseVisitor<'a> {
    fn visit_annotation(&mut self, _expr: &'a Expr) {}

    fn visit_stmt(&mut self, statement: &'a Stmt) {
        match statement {
            Stmt::TypeAlias(_) => {}
            Stmt::FunctionDef(func) => {
                for decorator in &func.decorator_list {
                    self.visit_decorator(decorator);
                }
                // Defaults are evaluated in the enclosing scope; only the body is shadowed.
                self.visit_parameters(&func.parameters);
                self.visit_nested_scope(Some(&func.parameters), |visitor| {
                    visitor.visit_body(&func.body);
                });
            }
            Stmt::For(for_statement) => {
                self.visit_expr_as(&for_statement.iter, UseRole::Iterated);
                self.loop_or_closure_depth += 1;
                self.visit_expr(&for_statement.target);
                self.visit_body(&for_statement.body);
                self.visit_body(&for_statement.orelse);
                self.loop_or_closure_depth -= 1;
            }
            Stmt::While(while_statement) => {
                self.loop_or_closure_depth += 1;
                self.visit_expr_as(&while_statement.test, UseRole::Truthiness);
                self.visit_body(&while_statement.body);
                self.visit_body(&while_statement.orelse);
                self.loop_or_closure_depth -= 1;
            }
            Stmt::If(if_statement) => {
                self.visit_expr_as(&if_statement.test, UseRole::Truthiness);
                self.visit_body(&if_statement.body);
                for clause in &if_statement.elif_else_clauses {
                    if let Some(test) = &clause.test {
                        self.visit_expr_as(test, UseRole::Truthiness);
                    }
                    self.visit_body(&clause.body);
                }
            }
            Stmt::Assert(assert_statement) => {
                self.visit_expr_as(&assert_statement.test, UseRole::Truthiness);
                if let Some(message) = &assert_statement.msg {
                    self.visit_expr_as(message, UseRole::Read);
                }
            }
            Stmt::AugAssign(aug_assign) => {
                match aug_assign.target.as_ref() {
                    Expr::Name(name) => self.record(name.id.as_str(), UseRole::Mutated),
                    target => self.visit_expr(target),
                }
                self.visit_expr(&aug_assign.value);
            }
            _ => walk_stmt(self, statement),
        }
    }

    fn visit_expr(&mut self, expr: &'a Expr) {
        match expr {
            Expr::Name(name) => self.record(name.id.as_str(), UseRole::Escape),
            Expr::YieldFrom(yield_from) => {
                self.visit_expr_as(&yield_from.value, UseRole::Iterated);
            }
            Expr::Lambda(lambda) => {
                if let Some(parameters) = &lambda.parameters {
                    self.visit_parameters(parameters);
                }
                self.visit_nested_scope(lambda.parameters.as_deref(), |visitor| {
                    visitor.visit_expr(&lambda.body);
                });
            }
            Expr::UnaryOp(unary) if unary.op == ruff_python_ast::UnaryOp::Not => {
                self.visit_expr_as(&unary.operand, UseRole::Truthiness);
            }
            Expr::If(if_expr) => {
                self.visit_expr_as(&if_expr.test, UseRole::Truthiness);
                self.visit_expr(&if_expr.body);
                self.visit_expr(&if_expr.orelse);
            }
            Expr::Call(call) => self.visit_call_expr(call),
            Expr::Compare(comp) => self.visit_compare_expr(comp),
            Expr::Subscript(sub) => match sub.ctx {
                ruff_python_ast::ExprContext::Load => {
                    self.visit_expr_as(&sub.value, UseRole::Read);
                    self.visit_expr_as(&sub.slice, UseRole::Read);
                }
                ruff_python_ast::ExprContext::Store | ruff_python_ast::ExprContext::Invalid => {
                    self.visit_expr_as(&sub.value, UseRole::Mutated);
                    self.visit_expr(&sub.slice);
                }
                ruff_python_ast::ExprContext::Del => {
                    self.visit_expr_as(&sub.value, UseRole::Mutated);
                    self.visit_expr_as(&sub.slice, UseRole::Read);
                }
            },
            Expr::BinOp(bin) => {
                self.visit_expr_as(&bin.left, UseRole::Read);
                self.visit_expr_as(&bin.right, UseRole::Read);
            }
            Expr::List(list) if matches!(list.ctx, ruff_python_ast::ExprContext::Load) => {
                self.visit_display_elements(&list.elts);
            }
            Expr::Tuple(tuple) if matches!(tuple.ctx, ruff_python_ast::ExprContext::Load) => {
                self.visit_display_elements(&tuple.elts);
            }
            Expr::Set(set) => self.visit_display_elements(&set.elts),
            Expr::Dict(dict) => {
                for item in &dict.items {
                    match &item.key {
                        Some(key) => {
                            self.visit_expr(key);
                            self.visit_expr(&item.value);
                        }
                        None => self.visit_expr_as(&item.value, UseRole::Read),
                    }
                }
            }
            Expr::ListComp(comp) => self.visit_comprehension_scope(&comp.generators, [&*comp.elt]),
            Expr::SetComp(comp) => self.visit_comprehension_scope(&comp.generators, [&*comp.elt]),
            Expr::Generator(comp) => {
                self.visit_comprehension_scope(&comp.generators, [&*comp.elt]);
            }
            Expr::DictComp(comp) => self.visit_comprehension_scope(
                &comp.generators,
                comp.key.as_deref().into_iter().chain([&*comp.value]),
            ),
            _ => walk_expr(self, expr),
        }
    }
}

/// Monotonic lattice of the strongest operation observed on a parameter across a function body.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
enum UsageLevel {
    #[default]
    Unused,
    Iterable,
    Collection,
    SequenceRead,
    Escaped,
    MutatedInPlace,
}

/// How a function body reads a parameter at one use site.
#[derive(Clone, Copy, PartialEq, Eq)]
enum UseRole {
    /// Directly mutated in place: mutating method call, subscript store/delete, or augmented
    /// assignment.
    Mutated,
    /// Rebound, aliased, returned, yielded, or passed to an unknown function or method.
    Escape,
    /// Read without mutation by an operation that needs more than `Collection`: indexing,
    /// `reversed`, `.index()`, equality, arithmetic, `repr`, `print`, ...
    Read,
    /// Truth-tested: `if x`, `not x`, `bool(x)`; propagates to `and`/`or` operands.
    Truthiness,
    /// Sized or membership-tested: `len(x)`, `v in x`.
    Sized,
    /// Iterated once: `for _ in x`, a comprehension, a single-pass builtin, or `*x` in a display.
    Iterated,
    /// Inspected without accessing elements: `x is None`, `isinstance(x, T)`, `id(x)`, `type(x)`.
    Identity,
}

#[cfg(test)]
mod tests {
    use super::super::functions::extract_function_signatures;
    use super::*;
    use crate::code_lint::ast::tree::ParsedFile;
    use crate::diagnostic::Language;

    #[rstest::rstest]
    #[case::unused("def f(x):\n    return 1", ParameterCollectionCapability::Unused)]
    #[case::single_for(
        indoc::indoc! {r"
            def f(x):
                for i in x:
                    print(i)"},
        ParameterCollectionCapability::Iterable
    )]
    #[case::single_comprehension(
        "def f(x):\n    return [i for i in x]",
        ParameterCollectionCapability::Iterable
    )]
    #[case::single_consuming_builtin(
        "def f(x):\n    return sum(x)",
        ParameterCollectionCapability::Iterable
    )]
    #[case::yield_from("def f(x):\n    yield from x", ParameterCollectionCapability::Iterable)]
    #[case::multi_arg_min_escapes(
        "def f(x, y):\n    return min(x, y, key=len)",
        ParameterCollectionCapability::Sequence
    )]
    #[case::len(
        "def f(x):\n    return len(x)",
        ParameterCollectionCapability::Collection
    )]
    #[case::membership(
        "def f(x):\n    return 1 in x",
        ParameterCollectionCapability::Collection
    )]
    #[case::truthiness(
        indoc::indoc! {r"
            def f(x):
                if x:
                    return 1"},
        ParameterCollectionCapability::Collection
    )]
    #[case::negation(
        "def f(x):\n    return not x",
        ParameterCollectionCapability::Collection
    )]
    #[case::assert_truthiness(
        indoc::indoc! {r"
            def f(x):
                assert x
                return 1"},
        ParameterCollectionCapability::Collection
    )]
    #[case::two_passes(
        "def f(x):\n    return sum(x) + max(x)",
        ParameterCollectionCapability::Collection
    )]
    #[case::iteration_inside_loop(
        indoc::indoc! {r"
            def f(x):
                for _ in range(3):
                    for i in x:
                        print(i)"},
        ParameterCollectionCapability::Collection
    )]
    #[case::index("def f(x):\n    return x[0]", ParameterCollectionCapability::Sequence)]
    #[case::index_then_len(
        "def f(x):\n    return x[0] + len(x)",
        ParameterCollectionCapability::Sequence
    )]
    #[case::reversed(
        "def f(x):\n    return list(reversed(x))",
        ParameterCollectionCapability::Sequence
    )]
    #[case::index_method(
        "def f(x):\n    return x.index(1)",
        ParameterCollectionCapability::Sequence
    )]
    #[case::pattern_matching(
        indoc::indoc! {r"
            def f(x):
                match x:
                    case [a]:
                        return a"},
        ParameterCollectionCapability::Sequence
    )]
    #[case::passed_to_unknown_function(
        "def f(x):\n    return helper(x)",
        ParameterCollectionCapability::Sequence
    )]
    #[case::shadowing_nested_def_default(
        indoc::indoc! {r"
            def f(x):
                def g(x=x[0]):
                    return x
                return g"},
        ParameterCollectionCapability::Sequence
    )]
    #[case::augmented_assignment_requires_sequence(
        "def f(x):\n    x += [1]",
        ParameterCollectionCapability::Sequence
    )]
    #[case::mutating_method_requires_sequence(
        "def f(x):\n    x.append(1)",
        ParameterCollectionCapability::Sequence
    )]
    #[case::iteration_and_mutating_method_requires_sequence(
        indoc::indoc! {r"
            def f(x):
                for item in x:
                    print(item)
                x.append(1)"},
        ParameterCollectionCapability::Sequence
    )]
    #[case::isinstance_guard_plus_single_pass(
        indoc::indoc! {r"
            def f(x):
                if isinstance(x, str):
                    raise TypeError()
                return [item.lower() for item in x]"},
        ParameterCollectionCapability::Iterable
    )]
    #[case::isinstance_guard_plus_len(
        indoc::indoc! {r"
            def f(x):
                if isinstance(x, str):
                    raise TypeError()
                return len(x)"},
        ParameterCollectionCapability::Collection
    )]
    #[case::isinstance_guard_alone_is_unused(
        "def f(x):\n    return isinstance(x, str)",
        ParameterCollectionCapability::Unused
    )]
    #[case::isinstance_classinfo_arg_requires_sequence(
        "def f(x):\n    return isinstance(1, x)",
        ParameterCollectionCapability::Sequence
    )]
    #[case::isinstance_starred_single_arg_escapes(
        "def f(x):\n    return isinstance(*x)",
        ParameterCollectionCapability::Sequence
    )]
    #[case::isinstance_starred_first_arg_escapes(
        "def f(x):\n    return isinstance(*x, str)",
        ParameterCollectionCapability::Sequence
    )]
    #[case::isinstance_with_keyword_escapes(
        "def f(x):\n    return isinstance(x, str, extra=1)",
        ParameterCollectionCapability::Sequence
    )]
    #[case::id_plus_single_pass(
        indoc::indoc! {r"
            def f(x):
                _ = id(x)
                return sum(x)"},
        ParameterCollectionCapability::Iterable
    )]
    #[case::type_one_arg_plus_single_pass(
        indoc::indoc! {r"
            def f(x):
                _ = type(x)
                return sum(x)"},
        ParameterCollectionCapability::Iterable
    )]
    #[case::type_three_arg_escapes(
        "def f(x):\n    return type('C', (), x)",
        ParameterCollectionCapability::Sequence
    )]
    #[case::type_starred_arg_escapes(
        "def f(x):\n    return type(*x)",
        ParameterCollectionCapability::Sequence
    )]
    #[case::type_with_keyword_escapes(
        "def f(x):\n    return type(x, extra=1)",
        ParameterCollectionCapability::Sequence
    )]
    #[case::id_with_keyword_escapes(
        "def f(x):\n    return id(x, extra=1)",
        ParameterCollectionCapability::Sequence
    )]
    #[case::parameter_called_directly_escapes(
        "def f(x):\n    return x(1)",
        ParameterCollectionCapability::Sequence
    )]
    #[case::subscript_del_slice_requires_sequence(
        "def f(x):\n    del cache[x]",
        ParameterCollectionCapability::Sequence
    )]
    fn test_parameter_collection_capability(
        #[case] source: &str,
        #[case] expected: ParameterCollectionCapability,
    ) {
        let file = ParsedFile::new(source, Language::Python);
        let sigs = extract_function_signatures(&file);
        assert_eq!(
            summarize_parameter_usages(&sigs[0])["x"].collection_capability(),
            expected
        );
    }

    #[test]
    fn test_parameter_named_type_invoked_as_one_arg_callable_escapes() {
        let file = ParsedFile::new("def f(type, val):\n    return type(val)", Language::Python);
        let sigs = extract_function_signatures(&file);
        let usages = summarize_parameter_usages(&sigs[0]);
        assert!(usages["type"].is_mutated_or_escaping());
        assert!(!usages["type"].is_mutated_in_place());
        assert_eq!(
            usages["type"].collection_capability(),
            ParameterCollectionCapability::Sequence
        );
    }

    #[rstest::rstest]
    #[case::method_mutation("def f(x):\n    x.append(1)", true, true)]
    #[case::sort_mutation("def f(x):\n    x.sort()", true, true)]
    #[case::deque_appendleft_mutation("def f(x):\n    x.appendleft(1)", true, true)]
    #[case::deque_extendleft_mutation("def f(x):\n    x.extendleft([1])", true, true)]
    #[case::deque_popleft_mutation("def f(x):\n    x.popleft()", true, true)]
    #[case::deque_rotate_mutation("def f(x):\n    x.rotate(1)", true, true)]
    #[case::ordered_dict_move_to_end_mutation("def f(x):\n    x.move_to_end('k')", true, true)]
    #[case::subscript_write("def f(x):\n    x[0] = 1", true, true)]
    #[case::subscript_delete("def f(x):\n    del x[0]", true, true)]
    #[case::augmented_assignment("def f(x):\n    x += [1]", true, true)]
    #[case::subscript_augmented_assignment("def f(x):\n    x[0] += 1", true, true)]
    #[case::mutated_and_passed_to_self("def f(x):\n    x.append(x)", true, true)]
    #[case::mutated_then_escaped_stays_mutated(
        indoc::indoc! {r"
            def f(x):
                x.append(1)
                return x"},
        true,
        true
    )]
    #[case::mutated_then_read_stays_mutated(
        indoc::indoc! {r"
            def f(x):
                x.append(1)
                return x[0]"},
        true,
        true
    )]
    #[case::escaped_then_read_stays_escaping(
        indoc::indoc! {r"
            def f(x):
                helper(x)
                return x[0]"},
        false,
        true
    )]
    #[case::unknown_method_escapes("def f(x):\n    x.custom()", false, true)]
    #[case::passed_as_mutating_method_arg_escapes(
        indoc::indoc! {r"
            def f(x):
                out = []
                out.append(x)"},
        false,
        true
    )]
    #[case::alias(
        indoc::indoc! {r"
            def f(x):
                y = x
                return len(y)"},
        false,
        true
    )]
    #[case::plain_rebinding_escapes("def f(x):\n    x = [1]", false, true)]
    #[case::stored_in_container(
        indoc::indoc! {r"
            def f(x):
                y = [x]
                return len(y)"},
        false,
        true
    )]
    #[case::returned("def f(x):\n    return x", false, true)]
    #[case::yielded("def f(x):\n    yield x", false, true)]
    #[case::passed_to_unknown_function("def f(x):\n    helper(x)", false, true)]
    #[case::passed_to_method("def f(x):\n    registry.register(x)", false, true)]
    #[case::aug_assign_rhs_escapes(
        indoc::indoc! {r"
            def f(x):
                out = []
                out += x"},
        false,
        true
    )]
    #[case::attribute_aug_assign_escapes("def f(x):\n    x.attr += 1", false, true)]
    #[case::subscript_store_slice_escapes("def f(x):\n    cache[x] = 1", false, true)]
    #[case::isinstance_starred_escapes("def f(x):\n    return isinstance(*x, str)", false, true)]
    #[case::type_starred_escapes("def f(x):\n    return type(*x)", false, true)]
    #[case::mutated_in_closure(
        indoc::indoc! {r"
            def f(x):
                def g():
                    x.append(1)
                g()"},
        true,
        true
    )]
    #[case::shadowing_nested_def_default(
        indoc::indoc! {r"
            def f(x):
                def g(x=x):
                    x.append(1)
                g()"},
        false,
        true
    )]
    #[case::subscript_del_slice_is_readonly("def f(x):\n    del cache[x]", false, false)]
    #[case::nested_element_method_mutation_is_readonly(
        "def f(x):\n    x[0].append(1)",
        false,
        false
    )]
    #[case::nested_element_subscript_write_is_readonly("def f(x):\n    x[0][1] = 2", false, false)]
    #[case::isinstance_classinfo_arg_is_readonly(
        "def f(x):\n    return isinstance(1, x)",
        false,
        false
    )]
    #[case::read_only_iteration(
        indoc::indoc! {r"
            def f(x):
                for i in x:
                    print(i)"},
        false,
        false
    )]
    #[case::read_only_len("def f(x):\n    return len(x)", false, false)]
    #[case::shadowed_by_nested_def(
        indoc::indoc! {r"
            def f(x):
                def g(x):
                    x.append(1)
                g([])"},
        false,
        false
    )]
    #[case::shadowed_by_lambda(
        indoc::indoc! {r"
            def f(x):
                g = lambda x: x.append(1)
                return len(x)"},
        false,
        false
    )]
    #[case::shadowed_while_sibling_mutated(
        indoc::indoc! {r"
            def f(x, y):
                def g(x):
                    y.append(x)
                return len(x)"},
        false,
        false
    )]
    fn test_parameter_mutated_and_escaping(
        #[case] source: &str,
        #[case] expected_mutated: bool,
        #[case] expected_mutated_or_escaping: bool,
    ) {
        let file = ParsedFile::new(source, Language::Python);
        let sigs = extract_function_signatures(&file);
        let usage = summarize_parameter_usages(&sigs[0])["x"];
        assert_eq!(usage.is_mutated_in_place(), expected_mutated);
        assert_eq!(usage.is_mutated_or_escaping(), expected_mutated_or_escaping);
    }
}
