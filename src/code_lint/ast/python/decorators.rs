//! Python decorators: expressions applied to a definition, resolved through imports, with
//! arguments.

use super::names::written_name;
use crate::code_lint::ast::tree::ParsedFile;
use ruff_python_ast::{Decorator, Expr};

/// Structured metadata for a Python decorator.
#[derive(Clone)]
pub(super) struct DecoratorInfo {
    /// Full path string as written (e.g. `"dataclasses.dataclass"`, `"pytest.mark.parametrize"`).
    path: String,
    /// Terminal identifier as written (e.g. `"dataclass"`, `"parametrize"`).
    terminal_name: String,
    /// Canonical path resolved through [`crate::code_lint::ast::resolve_name`], or `None` when the
    /// first segment is a module-level definition in the file.
    resolved_path: Option<String>,
    /// Keyword arguments if invoked as a call.
    keyword_args: Vec<DecoratorKeywordArg>,
}

impl DecoratorInfo {
    /// Returns true if a keyword argument with `key` was explicitly passed.
    #[must_use]
    pub(super) fn has_arg(&self, key: &str) -> bool {
        self.keyword_args.iter().any(|arg| arg.name == key)
    }

    /// Returns the boolean literal value (`True` or `False`) of keyword argument `key`, or `None`
    /// if `key` was omitted or passed a non-literal expression.
    #[must_use]
    pub(super) fn bool_arg(&self, key: &str) -> Option<bool> {
        self.keyword_args
            .iter()
            .find(|arg| arg.name == key)
            .and_then(|arg| arg.bool_value)
    }

    /// Returns true if the import-resolved decorator path equals one of `candidates`,
    /// excluding decorators whose first segment is defined in the file.
    #[must_use]
    pub(super) fn matches_any(&self, candidates: &[&str]) -> bool {
        self.resolved_path
            .as_deref()
            .is_some_and(|path| candidates.contains(&path))
    }

    /// Returns true if this decorator is an attribute access (`@<receiver>.<attr>`) whose
    /// attribute name is in `attrs` (e.g. `@prop.setter`, `@func.register`).
    #[must_use]
    pub(super) fn is_attribute_named(&self, attrs: &[&str]) -> bool {
        self.path.contains('.') && attrs.contains(&self.terminal_name.as_str())
    }
}

/// Converts a slice of `ruff_python_ast::Decorator` nodes into `DecoratorInfo` values.
pub(super) fn extract_decorators_from_slice(
    decorators: &[Decorator],
    file: &ParsedFile,
) -> Vec<DecoratorInfo> {
    let mut out = Vec::with_capacity(decorators.len());
    for decorator in decorators {
        let (target_expr, keyword_args) = if let Expr::Call(call) = &decorator.expression {
            let kwargs = call
                .arguments
                .keywords
                .iter()
                .filter_map(|kw| {
                    let name = kw.arg.as_ref()?.id.to_string();
                    let bool_value = match &kw.value {
                        Expr::BooleanLiteral(boolean) => Some(boolean.value),
                        _ => None,
                    };
                    Some(DecoratorKeywordArg { name, bool_value })
                })
                .collect();
            (call.func.as_ref(), kwargs)
        } else {
            (&decorator.expression, Vec::new())
        };

        let written = written_name(target_expr, &file.source);
        let resolved_path = written.clone().resolve(file).map(|name| name.path);
        out.push(DecoratorInfo {
            path: written.path,
            terminal_name: written.terminal,
            resolved_path,
            keyword_args,
        });
    }
    out
}

/// A keyword argument passed to a decorator call, recording its boolean literal value when static.
#[derive(Clone)]
struct DecoratorKeywordArg {
    name: String,
    bool_value: Option<bool>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diagnostic::Language;
    use ruff_python_ast::{Stmt, StmtFunctionDef};

    /// Returns the first top-level function definition of `file`.
    fn first_function_def(file: &ParsedFile) -> &StmtFunctionDef {
        let parsed = file.py_module().expect("source should parse");
        let Some(Stmt::FunctionDef(func_def)) = parsed.syntax().body.first() else {
            unreachable!("source should start with a function definition");
        };
        func_def
    }

    /// Extracts the decorators of the first top-level function definition in `file`.
    fn first_function_decorators(file: &ParsedFile) -> Vec<DecoratorInfo> {
        extract_decorators_from_slice(&first_function_def(file).decorator_list, file)
    }

    #[test]
    fn test_extract_decorators_count() {
        let source = indoc::indoc! {r#"
            @dataclass(frozen=True, slots=False)
            @pytest.mark.parametrize("x", [1, 2])
            @custom
            def foo():
                pass
        "#};
        let file = ParsedFile::new(source, Language::Python);
        let decorators = first_function_decorators(&file);
        assert_eq!(decorators.len(), 3);
    }

    #[test]
    fn test_extract_decorator_keyword_args() {
        let source = indoc::indoc! {r"
            @dataclass(frozen=True, slots=False)
            def foo():
                pass
        "};
        let file = ParsedFile::new(source, Language::Python);
        let decorators = first_function_decorators(&file);

        let dec0 = &decorators[0];
        assert_eq!(dec0.terminal_name, "dataclass");
        assert!(dec0.has_arg("frozen"));
        assert!(dec0.has_arg("slots"));
        assert!(!dec0.has_arg("unknown"));
    }

    #[rstest::rstest]
    #[case::true_literal("@dataclass(frozen=True, slots=False)", "frozen", Some(true))]
    #[case::false_literal("@dataclass(frozen=True, slots=False)", "slots", Some(false))]
    #[case::missing_key("@dataclass(frozen=True)", "slots", None)]
    #[case::dynamic_name("@dataclass(frozen=flag)", "frozen", None)]
    #[case::non_bool_literal("@dataclass(frozen=1)", "frozen", None)]
    #[case::starred_kwargs("@dataclass(**extra)", "frozen", None)]
    #[case::bare_decorator("@dataclass", "frozen", None)]
    fn test_extract_decorator_bool_arg(
        #[case] decorator: &str,
        #[case] key: &str,
        #[case] expected: Option<bool>,
    ) {
        let source = indoc::formatdoc! {"
            {decorator}
            def foo():
                pass
        "};
        let file = ParsedFile::new(&source, Language::Python);
        let decorators = first_function_decorators(&file);

        assert_eq!(decorators[0].bool_arg(key), expected);
    }

    #[test]
    fn test_extract_decorators_metadata_and_path() {
        let source = indoc::indoc! {r#"
            @pytest.mark.parametrize("x", [1, 2])
            @custom
            def foo():
                pass
        "#};
        let file = ParsedFile::new(source, Language::Python);
        let decorators = first_function_decorators(&file);
        let dec0 = &decorators[0];
        let dec1 = &decorators[1];

        assert_eq!(dec0.terminal_name, "parametrize");
        assert_eq!(dec0.path, "pytest.mark.parametrize");
        assert_eq!(dec1.terminal_name, "custom");
        assert_eq!(dec1.path, "custom");
    }
}
