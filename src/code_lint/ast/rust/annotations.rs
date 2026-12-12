//! Parameter, field, and type-alias type contracts and structural [`TypeShape`] extraction for Rust (`ra_ap_syntax`).

use super::names::compact_path_text;
use super::returns::is_trait_or_trait_impl_function;
use super::tree::{cast_at_span, is_trait_impl_assoc_item};
use crate::code_lint::ast::imports::QualifiedName;
use crate::code_lint::ast::tree::{AstNode, ParsedFile, span_from_rowan_range};
use crate::code_lint::ast::type_annotations::{
    AttributeAnnotation, ParameterAnnotation, TypeAnnotationCandidate, TypeShape,
};
use crate::diagnostic::SourceSpan;
use ra_ap_syntax::AstNode as _;
use ra_ap_syntax::ast::{self, HasGenericArgs as _, HasName as _};

/// Unqualified name of `std::option::Option`.
const OPTION_TYPE_NAME: &str = "Option";
/// Unqualified name of `std::boxed::Box`.
const BOX_TYPE_NAME: &str = "Box";
/// Unqualified name of `std::rc::Rc`.
const RC_TYPE_NAME: &str = "Rc";
/// Unqualified name of `std::sync::Arc`.
const ARC_TYPE_NAME: &str = "Arc";
/// Unqualified name of `std::borrow::Cow`.
const COW_TYPE_NAME: &str = "Cow";

/// See [`crate::code_lint::ast::collect_parameter_annotations`].
pub fn collect_parameter_annotations(file: &ParsedFile) -> Vec<ParameterAnnotation<'_>> {
    let Some(parsed) = file.rs_parsed() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for function in parsed
        .tree()
        .syntax()
        .descendants()
        .filter_map(ast::Fn::cast)
    {
        let node = AstNode::from_span(file, span_from_rowan_range(function.syntax().text_range()));
        let is_trait_or_trait_impl = is_trait_or_trait_impl_function(&function);
        if is_trait_or_trait_impl || node.is_in_rust_inline_test() {
            continue;
        }
        let Some(name_node) = function.name() else {
            continue;
        };
        let function_name = name_node.text().trim().to_owned();
        let Some(parameters) = function.param_list() else {
            continue;
        };
        for parameter in parameters.params() {
            let Some(pattern) = parameter.pat() else {
                continue;
            };
            let Some(type_ast) = parameter.ty() else {
                continue;
            };
            let name = parameter_pattern_name(&pattern);
            let positional_tuple_arity = positional_tuple_type_arity(&type_ast, file);
            let type_node =
                AstNode::from_span(file, span_from_rowan_range(type_ast.syntax().text_range()));
            out.push(ParameterAnnotation {
                name,
                function: function_name.clone(),
                type_node,
                positional_tuple_arity,
            });
        }
    }
    out
}

/// See [`crate::code_lint::ast::collect_attribute_annotations`].
pub fn collect_attribute_annotations(file: &ParsedFile) -> Vec<AttributeAnnotation<'_>> {
    let Some(parsed) = file.rs_parsed() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for element in parsed.tree().syntax().descendants() {
        let node = AstNode::from_span(file, span_from_rowan_range(element.text_range()));
        if node.is_in_rust_inline_test() {
            continue;
        }
        if let Some(struct_item) = ast::Struct::cast(element.clone()) {
            let Some(name_node) = struct_item.name() else {
                continue;
            };
            let struct_name = name_node.text().trim().to_owned();
            if let Some(ast::FieldList::RecordFieldList(fields)) = struct_item.field_list() {
                collect_record_fields(&fields, &struct_name, file, &mut out);
            }
        } else if let Some(enum_item) = ast::Enum::cast(element) {
            let Some(name_node) = enum_item.name() else {
                continue;
            };
            let enum_name = name_node.text().trim().to_owned();
            let Some(variants) = enum_item.variant_list() else {
                continue;
            };
            for variant in variants.variants() {
                if let Some(ast::FieldList::RecordFieldList(fields)) = variant.field_list() {
                    collect_record_fields(&fields, &enum_name, file, &mut out);
                }
            }
        }
    }
    out
}

/// Collects explicit non-trait-impl Rust type-alias RHS types (`type Name<...> = <rhs>;`) outside
/// inline tests, in source order.
pub(in crate::code_lint::ast) fn collect_type_alias_annotations(
    file: &ParsedFile,
) -> Vec<AstNode<'_>> {
    let Some(parsed) = file.rs_parsed() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for type_alias in parsed
        .tree()
        .syntax()
        .descendants()
        .filter_map(ast::TypeAlias::cast)
    {
        if is_trait_impl_assoc_item(type_alias.syntax()) {
            continue;
        }
        let node = AstNode::from_span(
            file,
            span_from_rowan_range(type_alias.syntax().text_range()),
        );
        if node.is_in_rust_inline_test() {
            continue;
        }
        let Some(rhs_type) = type_alias.ty() else {
            continue;
        };
        out.push(AstNode::from_span(
            file,
            span_from_rowan_range(rhs_type.syntax().text_range()),
        ));
    }
    out
}

/// See [`crate::code_lint::ast::collect_type_annotation_candidates`].
pub(in crate::code_lint::ast) fn collect_type_annotation_candidates<'a>(
    file: &'a ParsedFile,
    roots: &[AstNode<'a>],
) -> Vec<TypeAnnotationCandidate<'a>> {
    let mut candidates = Vec::new();
    for root in roots {
        let Some(type_ast) = cast_at_span::<ast::Type>(root) else {
            continue;
        };
        let expression = root.text().into_owned();
        collect_rust_candidates_type(&type_ast, file, &expression, &mut candidates);
    }
    candidates
}

/// A path type whose terminal segment has a `<...>` generic argument list (`io::Result<T>`).
pub(super) struct GenericPathType {
    /// The source span of the base path, through its terminal segment's name (`io::Result`).
    pub(super) base_span: SourceSpan,
    /// The base path resolved through the file's imports.
    pub(super) base: QualifiedName,
    /// The type arguments, excluding lifetime and associated-type arguments.
    pub(super) arguments: Vec<ast::Type>,
}

/// The element count if `type_node` (unwrapped through `Option<T>`, `&T`, `&mut T`, `Box<T>`,
/// `Rc<T>`, `Arc<T>`, `Cow<'_, T>`) is a non-unit fixed-length tuple (`(T,)`, `(A, B)`).
pub(super) fn positional_tuple_type_arity(
    type_node: &ast::Type,
    file: &ParsedFile,
) -> Option<usize> {
    let mut current = type_node.clone();
    loop {
        if let Some(payload) = option_payload(&current, file) {
            current = payload;
            continue;
        }
        let unwrapped = unwrap_rust_pointer_wrappers(current.clone(), file);
        if unwrapped.syntax().text_range() != current.syntax().text_range() {
            current = unwrapped;
            continue;
        }
        break;
    }
    match current {
        ast::Type::TupleType(tuple) => match tuple.fields().count() {
            arity @ 1.. => Some(arity),
            0 => None,
        },
        _ => None,
    }
}

/// Returns `T` if `type_node` is `Option<T>` (unqualified, `std::option::Option`, or
/// `core::option::Option`).
pub(super) fn option_payload(type_node: &ast::Type, file: &ParsedFile) -> Option<ast::Type> {
    let ast::Type::PathType(path_type) = type_node else {
        return None;
    };
    let GenericPathType {
        base:
            QualifiedName {
                path: option_path,
                terminal: option_terminal,
            },
        arguments: option_args,
        ..
    } = extract_path_type_generics(path_type, file)?;
    if option_terminal != OPTION_TYPE_NAME
        || !matches!(
            option_path.as_str(),
            OPTION_TYPE_NAME | "option::Option" | "std::option::Option" | "core::option::Option"
        )
        || option_args.len() != 1
    {
        return None;
    }
    option_args.into_iter().next()
}

/// Unwraps transparent borrow and smart-pointer wrappers (`&T`, `&mut T`, `Box<T>`, `Rc<T>`,
/// `Arc<T>`, `Cow<'_, T>`) around a Rust type node.
pub(super) fn unwrap_rust_pointer_wrappers(type_node: ast::Type, file: &ParsedFile) -> ast::Type {
    let mut current = type_node;
    loop {
        match &current {
            ast::Type::RefType(ref_type) => {
                if let Some(inner) = ref_type.ty() {
                    current = inner;
                    continue;
                }
                break;
            }
            ast::Type::PathType(path_type) => {
                if let Some(GenericPathType {
                    base:
                        QualifiedName {
                            path: base_path,
                            terminal: base_terminal,
                        },
                    arguments: type_args,
                    ..
                }) = extract_path_type_generics(path_type, file)
                {
                    let is_pointer_wrapper = match base_terminal.as_str() {
                        BOX_TYPE_NAME => matches!(
                            base_path.as_str(),
                            BOX_TYPE_NAME | "boxed::Box" | "std::boxed::Box" | "alloc::boxed::Box"
                        ),
                        RC_TYPE_NAME => matches!(
                            base_path.as_str(),
                            RC_TYPE_NAME | "rc::Rc" | "std::rc::Rc" | "alloc::rc::Rc"
                        ),
                        ARC_TYPE_NAME => matches!(
                            base_path.as_str(),
                            ARC_TYPE_NAME | "sync::Arc" | "std::sync::Arc" | "alloc::sync::Arc"
                        ),
                        COW_TYPE_NAME => matches!(
                            base_path.as_str(),
                            COW_TYPE_NAME
                                | "borrow::Cow"
                                | "std::borrow::Cow"
                                | "alloc::borrow::Cow"
                        ),
                        _ => false,
                    };
                    if is_pointer_wrapper
                        && type_args.len() == 1
                        && let Some(first_arg) = type_args.into_iter().next()
                    {
                        current = first_arg;
                        continue;
                    }
                }
                break;
            }
            _ => break,
        }
    }
    current
}

/// Extracts the base and type arguments of an [`ast::PathType`] whose terminal segment has a
/// `<...>` generic argument list.
pub(super) fn extract_path_type_generics(
    path_type: &ast::PathType,
    file: &ParsedFile,
) -> Option<GenericPathType> {
    let path = path_type.path()?;
    let segment = path.segment()?;
    let name_ref = segment.name_ref()?;
    let generic_args = segment.generic_arg_list()?;
    let base_start: usize = path.syntax().text_range().start().into();
    let base_end: usize = name_ref.syntax().text_range().end().into();
    let base_span = SourceSpan::new(base_start, base_end);
    let normalized = normalize_type_path_text(&file.source[base_start..base_end])?;
    let base_resolved = normalized.resolve(file)?;
    let type_arguments = generic_type_args(&generic_args);
    Some(GenericPathType {
        base_span,
        base: base_resolved,
        arguments: type_arguments,
    })
}

/// Extracts the identifier or pattern text of a parameter pattern `pattern` (`mut point` -> `"point"`).
fn parameter_pattern_name(pattern: &ast::Pat) -> String {
    if let ast::Pat::IdentPat(ident_pattern) = pattern
        && let Some(name) = ident_pattern.name()
    {
        return name.text().trim().to_owned();
    }
    pattern.syntax().text().to_string().trim().to_owned()
}

/// Appends [`AttributeAnnotation`]s for each named field in `fields`.
fn collect_record_fields<'a>(
    fields: &ast::RecordFieldList,
    enclosing_name: &str,
    file: &'a ParsedFile,
    out: &mut Vec<AttributeAnnotation<'a>>,
) {
    for field in fields.fields() {
        let Some(name_node) = field.name() else {
            continue;
        };
        let Some(type_ast) = field.ty() else {
            continue;
        };
        let positional_tuple_arity = positional_tuple_type_arity(&type_ast, file);
        let type_node =
            AstNode::from_span(file, span_from_rowan_range(type_ast.syntax().text_range()));
        out.push(AttributeAnnotation {
            name: name_node.text().trim().to_owned(),
            class: enclosing_name.to_owned(),
            type_node,
            positional_tuple_arity,
        });
    }
}

/// Recursively emits [`TypeAnnotationCandidate`]s in pre-order for `type_ast` and its nested type
/// arguments.
fn collect_rust_candidates_type<'a>(
    type_ast: &ast::Type,
    file: &'a ParsedFile,
    expression: &str,
    out: &mut Vec<TypeAnnotationCandidate<'a>>,
) {
    if let ast::Type::ParenType(paren_type) = type_ast {
        if let Some(inner) = paren_type.ty() {
            collect_rust_candidates_type(&inner, file, expression, out);
        }
        return;
    }

    let node = AstNode::from_span(file, span_from_rowan_range(type_ast.syntax().text_range()));
    let shape = build_rust_type_shape(type_ast, file);
    out.push(TypeAnnotationCandidate {
        node,
        expression: expression.to_owned(),
        shape,
    });

    match type_ast {
        ast::Type::RefType(ref_type) => {
            if let Some(inner) = ref_type.ty() {
                collect_rust_candidates_type(&inner, file, expression, out);
            }
        }
        ast::Type::TupleType(tuple_type) => {
            for field in tuple_type.fields() {
                collect_rust_candidates_type(&field, file, expression, out);
            }
        }
        ast::Type::SliceType(slice_type) => {
            if let Some(inner) = slice_type.ty() {
                collect_rust_candidates_type(&inner, file, expression, out);
            }
        }
        ast::Type::ArrayType(array_type) => {
            if let Some(inner) = array_type.ty() {
                collect_rust_candidates_type(&inner, file, expression, out);
            }
        }
        ast::Type::PathType(path_type) => {
            if let Some(path) = path_type.path() {
                for segment in path.segments() {
                    if let Some(generic_args) = segment.generic_arg_list() {
                        for argument in generic_type_args(&generic_args) {
                            collect_rust_candidates_type(&argument, file, expression, out);
                        }
                    }
                }
            }
        }
        _ => {}
    }
}

/// Builds the structural [`TypeShape`] of a Rust [`ast::Type`].
fn build_rust_type_shape(type_ast: &ast::Type, file: &ParsedFile) -> TypeShape {
    match type_ast {
        ast::Type::TupleType(tuple_type) => TypeShape::Tuple(
            tuple_type
                .fields()
                .map(|field| build_rust_type_shape(&field, file))
                .collect(),
        ),
        ast::Type::RefType(ref_type) => {
            ref_type
                .ty()
                .map_or(TypeShape::Other, |inner| TypeShape::Reference {
                    mutable: ref_type.mut_token().is_some(),
                    inner: Box::new(build_rust_type_shape(&inner, file)),
                })
        }
        ast::Type::ParenType(paren_type) => paren_type.ty().map_or(TypeShape::Other, |inner| {
            build_rust_type_shape(&inner, file)
        }),
        ast::Type::PathType(path_type) => {
            build_path_type_shape(path_type, file).unwrap_or(TypeShape::Other)
        }
        _ => TypeShape::Other,
    }
}

/// Builds the [`TypeShape`] of a Rust [`ast::PathType`].
fn build_path_type_shape(path_type: &ast::PathType, file: &ParsedFile) -> Option<TypeShape> {
    let path = path_type.path()?;
    let segment = path.segment()?;
    let name_ref = segment.name_ref()?;
    let base_start: usize = path.syntax().text_range().start().into();
    let base_end: usize = name_ref.syntax().text_range().end().into();
    let written = normalize_type_path_text(&file.source[base_start..base_end])?;
    let arguments = segment
        .generic_arg_list()
        .map(|generics| generic_type_args(&generics))
        .unwrap_or_default()
        .into_iter()
        .map(|argument| build_rust_type_shape(&argument, file))
        .collect();
    Some(TypeShape::named(written, arguments, file))
}

/// Extracts the type arguments (excluding lifetimes and associated-type bindings) from `generics`.
fn generic_type_args(generics: &ast::GenericArgList) -> Vec<ast::Type> {
    generics
        .generic_args()
        .filter_map(|generic_arg| match generic_arg {
            ast::GenericArg::TypeArg(type_arg) => type_arg.ty(),
            _ => None,
        })
        .collect()
}

/// Normalizes a raw type path string by stripping whitespace and any leading `::`.
fn normalize_type_path_text(raw_text: &str) -> Option<QualifiedName> {
    let compact = compact_path_text(raw_text);
    if compact.is_empty() || compact.contains('<') || compact.contains('[') || compact.contains('(')
    {
        return None;
    }
    let normalized = compact
        .strip_prefix("::")
        .unwrap_or(compact.as_str())
        .to_owned();
    Some(QualifiedName::from_path(normalized, "::"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    #[rstest]
    #[case::module_alias("type Size = (Width, Height);", &["(Width, Height)"])]
    #[case::abstract_trait_assoc_type_skipped("trait Sizable { type Size; }", &[])]
    #[case::bound_only_trait_assoc_type_skipped("trait Sizable { type Size: Copy; }", &[])]
    #[case::default_trait_assoc_type_collected(
        "trait Sizable { type Size = (Width, Height); }",
        &["(Width, Height)"]
    )]
    #[case::trait_impl_assoc_type_skipped(
        "impl Sizable for Window { type Size = (Width, Height); }",
        &[]
    )]
    #[case::inline_test_skipped("#[cfg(test)] mod tests { type Size = (Width, Height); }", &[])]
    fn collect_type_alias_annotations_extracts_non_impl_rhs(
        #[case] source: &str,
        #[case] expected: &[&str],
    ) {
        let file = ParsedFile::rust(source);
        let actual: Vec<String> = collect_type_alias_annotations(&file)
            .into_iter()
            .map(|node| node.text().into_owned())
            .collect();
        let expected: Vec<String> = expected.iter().map(|rhs| (*rhs).to_owned()).collect();
        assert_eq!(actual, expected);
    }
}
