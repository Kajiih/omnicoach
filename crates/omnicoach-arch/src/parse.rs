//! Fail-closed parser for the [`crate::define_architecture!`] and
//! [`crate::architecture_component!`] macro DSL, backed by `syn` (`parsing` only) and `proc-macro2`
//! (`span-locations`).

use core::ops::Range;
use syn::parse::{Parse, ParseBuffer, ParseStream, Parser as _};
use syn::punctuated::Punctuated;
use syn::token::Paren;
use syn::{Ident, LitStr, Token, braced, bracketed, parenthesized};

const MODULES_CLAUSE: &str = "modules";
const OWNS_EXTERNAL_CLAUSE: &str = "owns_external";

/// A top-level component entry parsed from a [`crate::define_architecture!`] invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefinedComponent {
    /// Component variant identifier (for example `"Domain"`).
    pub name: String,
    /// Half-open `[start, end)` UTF-8 byte range of [`Self::name`] relative to the `input` slice
    /// passed to [`parse_define_architecture`].
    ///
    /// Guaranteed to slice `input` to [`Self::name`] when called outside procedural macros and
    /// `cfg(fuzzing)`. Inside a procedural macro (including nightly with `proc_macro_span`, where
    /// `proc_macro::TokenStream::from_str` produces `Span::call_site()` offsets) or under
    /// `cfg(fuzzing)`, `parse_define_architecture` resets non-matching ranges to `0..0` so slicing
    /// `input` never panics.
    pub name_span: Range<usize>,
    /// Directly permitted dependency component identifiers (`=> [Core]`).
    pub depends_on: Vec<String>,
    /// External crates encapsulated by this component (`(owns_external: ["thiserror"])`).
    pub owns_external: Vec<String>,
    /// Optional intra-component submodule DAG (`(modules: { ... })`).
    pub submodules: Vec<DefinedSubmodule>,
}

/// A submodule entry parsed from a `(modules: { ... })` clause.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefinedSubmodule {
    /// Submodule identifier (for example `"foundation"`).
    pub name: String,
    /// Directly permitted sibling submodule identifiers (`=> [config]`).
    pub depends_on: Vec<String>,
    /// Optional nested submodule DAG (`(modules: { ... })`).
    pub submodules: Vec<Self>,
}

/// A component reference parsed from an [`crate::architecture_component!`] argument.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComponentRef {
    /// Unqualified reference inside the library crate or single-binary `src/main.rs` (`Domain`).
    Local(String),
    /// Crate-qualified reference from a sibling target such as `src/bin/<pkg>.rs` (`my_pkg::Bin`).
    Crate {
        /// Library crate identifier (`my_pkg`).
        crate_name: String,
        /// Component variant identifier (`Bin`).
        component: String,
    },
}

impl ComponentRef {
    /// Returns the component variant identifier, ignoring any leading crate qualifier.
    #[must_use]
    pub const fn component(&self) -> &str {
        match self {
            Self::Local(component) | Self::Crate { component, .. } => component.as_str(),
        }
    }
}

/// Error returned when parsing a [`crate::define_architecture!`] or
/// [`crate::architecture_component!`] invocation fails.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ParseError {
    /// A [`crate::define_architecture!`] invocation declared zero components.
    #[error("`define_architecture!` must declare at least one component")]
    EmptyDeclaration,
    /// A parenthesized clause is not recognized at that nesting level (including `owns_external`
    /// inside `modules: { ... }`).
    #[error("unknown clause `({clause}: ...)` on `{target}`")]
    UnknownClause {
        /// Component or submodule identifier carrying the unknown clause.
        target: String,
        /// Unrecognized clause identifier.
        clause: String,
    },
    /// A parenthesized clause appears more than once on the same component or submodule.
    #[error("duplicate clause `({clause}: ...)` on `{target}`")]
    DuplicateClause {
        /// Component or submodule identifier carrying the duplicate clause.
        target: String,
        /// Repeated clause identifier.
        clause: String,
    },
    /// `(owns_external: [...])` appeared after `(modules: { ... })`.
    #[error("clause `owns_external` must appear before `modules` on `{target}`")]
    OutOfOrderClause {
        /// Component identifier with out-of-order clauses.
        target: String,
    },
    /// Lexing error, malformed macro syntax, or unexpected trailing tokens.
    #[error("{0}")]
    Syntax(String),
}

/// Parses the delimiter-stripped body of a [`crate::define_architecture!`] invocation.
///
/// Outer `#[...]` attributes (including `///` and `/** ... */` doc comments) are accepted on
/// top-level components and skipped as balanced token trees without full `meta` validation (to
/// keep `syn` on its `parsing`-only feature; `rustc` validates attribute contents). Empty
/// declarations (including whitespace- or comment-only bodies), inner `#![...]` attributes,
/// attributes inside `modules`, unknown or duplicate clauses, `owns_external` inside `modules`,
/// `owns_external` after `modules`, and unexpected trailing tokens fail closed with [`ParseError`].
///
/// # Errors
///
/// Returns [`ParseError`] when `input` does not match the [`crate::define_architecture!`] grammar.
///
/// # Notes for long-lived callers
///
/// With `proc-macro2`'s `span-locations` enabled, `proc-macro2` retains parsed source strings in a
/// thread-local source map; long-lived processes or hosts calling this repeatedly on one thread
/// should clear spans between batches via `proc_macro2::extra::invalidate_current_thread_spans`.
pub fn parse_define_architecture(input: &str) -> Result<Vec<DefinedComponent>, ParseError> {
    let mut structured_error: Option<ParseError> = None;
    let result = (|stream: ParseStream<'_>| parse_components(stream, &mut structured_error))
        .parse_str(input);
    match (result, structured_error) {
        (Ok(mut components), None) => {
            for component in &mut components {
                if input.get(component.name_span.clone()) != Some(component.name.as_str()) {
                    component.name_span = 0..0;
                }
            }
            Ok(components)
        }
        (_, Some(error)) => Err(error),
        (Err(error), None) => Err(ParseError::Syntax(error.to_string())),
    }
}

/// Parses the delimiter-stripped argument of an [`crate::architecture_component!`] invocation.
///
/// Accepts either `Component` ([`ComponentRef::Local`]) or `krate::Component`
/// ([`ComponentRef::Crate`]).
///
/// # Errors
///
/// Returns [`ParseError::Syntax`] for empty input, deeper paths (such as `a::b::C`), leading `::`,
/// or unexpected trailing tokens.
pub fn parse_component_arg(input: &str) -> Result<ComponentRef, ParseError> {
    let parsed = syn::parse_str::<ParsedComponentRef>(input)
        .map_err(|error| ParseError::Syntax(error.to_string()))?;
    Ok(parsed.0)
}

struct ParsedComponentRef(ComponentRef);

impl Parse for ParsedComponentRef {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let first: Ident = input.parse()?;
        if input.peek(Token![::]) {
            let _colons: Token![::] = input.parse()?;
            let second: Ident = input.parse()?;
            Ok(Self(ComponentRef::Crate {
                crate_name: first.to_string(),
                component: second.to_string(),
            }))
        } else {
            Ok(Self(ComponentRef::Local(first.to_string())))
        }
    }
}

fn parse_components(
    input: ParseStream<'_>,
    structured_error: &mut Option<ParseError>,
) -> syn::Result<Vec<DefinedComponent>> {
    if input.is_empty() {
        return Err(record_error(
            structured_error,
            input,
            ParseError::EmptyDeclaration,
        ));
    }
    let mut components = Vec::new();
    while !input.is_empty() {
        skip_outer_attributes(input)?;
        let EntryHeader {
            name,
            name_span,
            depends_on,
        } = parse_entry_header(input)?;
        let mut owns_external: Option<Vec<String>> = None;
        let mut submodules: Option<Vec<DefinedSubmodule>> = None;
        while input.peek(Paren) {
            let clause_content;
            parenthesized!(clause_content in input);
            let clause_ident: Ident = clause_content.parse()?;
            let _colon: Token![:] = clause_content.parse()?;
            let clause_name = clause_ident.to_string();
            match clause_name.as_str() {
                OWNS_EXTERNAL_CLAUSE => {
                    if owns_external.is_some() {
                        return Err(record_error(
                            structured_error,
                            &clause_content,
                            ParseError::DuplicateClause {
                                target: name,
                                clause: clause_name,
                            },
                        ));
                    }
                    if submodules.is_some() {
                        return Err(record_error(
                            structured_error,
                            &clause_content,
                            ParseError::OutOfOrderClause { target: name },
                        ));
                    }
                    owns_external = Some(parse_string_list(&clause_content)?);
                }
                MODULES_CLAUSE => {
                    if submodules.is_some() {
                        return Err(record_error(
                            structured_error,
                            &clause_content,
                            ParseError::DuplicateClause {
                                target: name,
                                clause: clause_name,
                            },
                        ));
                    }
                    submodules = Some(parse_modules_block(&clause_content, structured_error)?);
                }
                _ => {
                    return Err(record_error(
                        structured_error,
                        &clause_content,
                        ParseError::UnknownClause {
                            target: name,
                            clause: clause_name,
                        },
                    ));
                }
            }
            reject_trailing(&clause_content)?;
        }
        components.push(DefinedComponent {
            name,
            name_span,
            depends_on,
            owns_external: owns_external.unwrap_or_default(),
            submodules: submodules.unwrap_or_default(),
        });
        consume_separator_if_more(input)?;
    }
    Ok(components)
}

fn parse_submodules(
    input: ParseStream<'_>,
    structured_error: &mut Option<ParseError>,
) -> syn::Result<Vec<DefinedSubmodule>> {
    let mut submodules = Vec::new();
    while !input.is_empty() {
        let EntryHeader {
            name, depends_on, ..
        } = parse_entry_header(input)?;
        let mut nested: Option<Vec<DefinedSubmodule>> = None;
        while input.peek(Paren) {
            let clause_content;
            parenthesized!(clause_content in input);
            let clause_ident: Ident = clause_content.parse()?;
            let _colon: Token![:] = clause_content.parse()?;
            let clause_name = clause_ident.to_string();
            if clause_name == MODULES_CLAUSE {
                if nested.is_some() {
                    return Err(record_error(
                        structured_error,
                        &clause_content,
                        ParseError::DuplicateClause {
                            target: name,
                            clause: clause_name,
                        },
                    ));
                }
                nested = Some(parse_modules_block(&clause_content, structured_error)?);
            } else {
                return Err(record_error(
                    structured_error,
                    &clause_content,
                    ParseError::UnknownClause {
                        target: name,
                        clause: clause_name,
                    },
                ));
            }
            reject_trailing(&clause_content)?;
        }
        submodules.push(DefinedSubmodule {
            name,
            depends_on,
            submodules: nested.unwrap_or_default(),
        });
        consume_separator_if_more(input)?;
    }
    Ok(submodules)
}

struct EntryHeader {
    name: String,
    name_span: Range<usize>,
    depends_on: Vec<String>,
}

fn parse_entry_header(input: ParseStream<'_>) -> syn::Result<EntryHeader> {
    let name: Ident = input.parse()?;
    let name_span = name.span().byte_range();
    let _arrow: Token![=>] = input.parse()?;
    let deps_content;
    bracketed!(deps_content in input);
    let depends_on = Punctuated::<Ident, Token![,]>::parse_terminated(&deps_content)?
        .into_iter()
        .map(|ident| ident.to_string())
        .collect();
    Ok(EntryHeader {
        name: name.to_string(),
        name_span,
        depends_on,
    })
}

fn parse_string_list(input: ParseStream<'_>) -> syn::Result<Vec<String>> {
    let list_content;
    bracketed!(list_content in input);
    let items = Punctuated::<LitStr, Token![,]>::parse_terminated(&list_content)?
        .into_iter()
        .map(|literal| literal.value())
        .collect();
    Ok(items)
}

fn parse_modules_block(
    input: ParseStream<'_>,
    structured_error: &mut Option<ParseError>,
) -> syn::Result<Vec<DefinedSubmodule>> {
    let block_content;
    braced!(block_content in input);
    parse_submodules(&block_content, structured_error)
}

fn skip_outer_attributes(input: ParseStream<'_>) -> syn::Result<()> {
    while input.peek(Token![#]) {
        let _pound: Token![#] = input.parse()?;
        let attr_content;
        bracketed!(attr_content in input);
        skip_remaining(&attr_content)?;
    }
    Ok(())
}

fn skip_remaining(input: &ParseBuffer<'_>) -> syn::Result<()> {
    input.step(|cursor| {
        let mut rest = *cursor;
        while let Some((_, next)) = rest.token_tree() {
            rest = next;
        }
        Ok(((), rest))
    })
}

fn consume_separator_if_more(input: ParseStream<'_>) -> syn::Result<()> {
    if !input.is_empty() {
        let _comma: Token![,] = input.parse()?;
    }
    Ok(())
}

fn reject_trailing(input: &ParseBuffer<'_>) -> syn::Result<()> {
    if input.is_empty() {
        Ok(())
    } else {
        Err(input.error("unexpected token in clause"))
    }
}

fn record_error(
    slot: &mut Option<ParseError>,
    stream: &ParseBuffer<'_>,
    error: ParseError,
) -> syn::Error {
    let syn_error = stream.error(error.to_string());
    *slot = Some(error);
    syn_error
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    #[rstest]
    #[case::empty("")]
    #[case::whitespace_and_comment("   // comment\n")]
    fn parse_rejects_empty_body_with_empty_declaration(#[case] input: &str) {
        assert_eq!(
            parse_define_architecture(input),
            Err(ParseError::EmptyDeclaration)
        );
    }

    #[test]
    fn parse_components_with_attrs_escaped_strings_and_nested_modules() {
        let input = indoc::indoc! {r##"
            // section comment
            /// Documented core component.
            #[allow(dead_code)]
            Foundation => [],
            /** Block-documented adapter. */
            Adapter => [Foundation] (owns_external: ["thiserror", r#"serde_json"#, "line\x5findex",]) (modules: {
                foundation => [] (modules: {
                    source => [],
                    config => [source,],
                }),
                context => [foundation],
            }),
            Cli => [Adapter, Foundation]
        "##};

        let parsed = parse_define_architecture(input).expect("valid DSL should parse");
        let span_of = |needle: &str| {
            let start = input.find(needle).expect("component name in fixture");
            start..start + needle.len()
        };

        assert_eq!(
            parsed,
            vec![
                DefinedComponent {
                    name: "Foundation".to_owned(),
                    name_span: span_of("Foundation"),
                    depends_on: Vec::new(),
                    owns_external: Vec::new(),
                    submodules: Vec::new(),
                },
                DefinedComponent {
                    name: "Adapter".to_owned(),
                    name_span: span_of("Adapter"),
                    depends_on: vec!["Foundation".to_owned()],
                    owns_external: vec![
                        "thiserror".to_owned(),
                        "serde_json".to_owned(),
                        "line_index".to_owned(),
                    ],
                    submodules: vec![
                        DefinedSubmodule {
                            name: "foundation".to_owned(),
                            depends_on: Vec::new(),
                            submodules: vec![
                                DefinedSubmodule {
                                    name: "source".to_owned(),
                                    depends_on: Vec::new(),
                                    submodules: Vec::new(),
                                },
                                DefinedSubmodule {
                                    name: "config".to_owned(),
                                    depends_on: vec!["source".to_owned()],
                                    submodules: Vec::new(),
                                },
                            ],
                        },
                        DefinedSubmodule {
                            name: "context".to_owned(),
                            depends_on: vec!["foundation".to_owned()],
                            submodules: Vec::new(),
                        },
                    ],
                },
                DefinedComponent {
                    name: "Cli".to_owned(),
                    name_span: span_of("Cli"),
                    depends_on: vec!["Adapter".to_owned(), "Foundation".to_owned()],
                    owns_external: Vec::new(),
                    submodules: Vec::new(),
                },
            ]
        );
    }

    #[test]
    fn parse_records_utf8_and_crlf_name_spans() {
        let input = indoc::indoc! {"
            // caf\u{00e9} \u{1f680}
            /// doc
            Core => [],
            Api => [Core],
        "}
        .replace('\n', "\r\n");
        let parsed = parse_define_architecture(&input).expect("valid UTF-8/CRLF DSL");
        let slices: Vec<(&str, Range<usize>)> = parsed
            .iter()
            .map(|component| {
                (
                    &input[component.name_span.clone()],
                    component.name_span.clone(),
                )
            })
            .collect();

        let core_start = input.find("Core =>").expect("Core");
        let api_start = input.find("Api =>").expect("Api");
        assert_eq!(
            slices,
            vec![
                ("Core", core_start..core_start + 4),
                ("Api", api_start..api_start + 3),
            ]
        );
    }

    #[rstest]
    #[case::unknown_component_clause(
        "Domain => [] (exports: [\"Order\"]), Cli => [Domain],",
        ParseError::UnknownClause {
            target: "Domain".to_owned(),
            clause: "exports".to_owned(),
        }
    )]
    #[case::owns_external_inside_submodule(
        "Domain => [] (modules: { inner => [] (owns_external: [\"serde\"]) }),",
        ParseError::UnknownClause {
            target: "inner".to_owned(),
            clause: "owns_external".to_owned(),
        }
    )]
    #[case::unknown_submodule_clause(
        "Domain => [] (modules: { inner => [] (seal: true) }),",
        ParseError::UnknownClause {
            target: "inner".to_owned(),
            clause: "seal".to_owned(),
        }
    )]
    #[case::duplicate_owns_external(
        "Domain => [] (owns_external: [\"a\"]) (owns_external: [\"b\"]),",
        ParseError::DuplicateClause {
            target: "Domain".to_owned(),
            clause: "owns_external".to_owned(),
        }
    )]
    #[case::duplicate_modules(
        "Domain => [] (modules: { a => [] }) (modules: { b => [] }),",
        ParseError::DuplicateClause {
            target: "Domain".to_owned(),
            clause: "modules".to_owned(),
        }
    )]
    #[case::duplicate_nested_modules(
        "Domain => [] (modules: { a => [] (modules: {}) (modules: {}) }),",
        ParseError::DuplicateClause {
            target: "a".to_owned(),
            clause: "modules".to_owned(),
        }
    )]
    #[case::owns_external_after_modules(
        "Domain => [] (modules: { a => [] }) (owns_external: [\"serde\"]),",
        ParseError::OutOfOrderClause {
            target: "Domain".to_owned(),
        }
    )]
    fn parse_rejects_invalid_clauses_with_structured_errors(
        #[case] input: &str,
        #[case] expected: ParseError,
    ) {
        assert_eq!(parse_define_architecture(input), Err(expected));
    }

    #[rstest]
    #[case::missing_arrow("Domain [],")]
    #[case::missing_comma_between_components("Core => [] Cli => [Core]")]
    #[case::missing_comma_between_deps("Core => [], Cli => [Core Other]")]
    #[case::non_string_external("Core => [] (owns_external: [123]),")]
    #[case::missing_colon_in_clause("Core => [] (owns_external [\"a\"]),")]
    #[case::trailing_tokens_in_clause("Core => [] (owns_external: [\"a\"] extra),")]
    #[case::trailing_tokens_in_clause_before_unknown_clause(
        "Core => [] (owns_external: [\"a\"] extra) (exports: []),"
    )]
    #[case::trailing_tokens_in_submodule_clause(
        "Core => [] (modules: { a => [] (modules: {} extra) }),"
    )]
    #[case::trailing_tokens_in_submodule_clause_before_unknown_clause(
        "Core => [] (modules: { a => [] (modules: {} extra) (seal: true) }),"
    )]
    #[case::inner_attribute("#![allow(dead_code)] Core => [],")]
    #[case::doc_comment_inside_modules("Core => [] (modules: { /// doc\n a => [] }),")]
    #[case::unclosed_brace("Core => [] (modules: { a => [] )")]
    fn parse_rejects_malformed_syntax(#[case] input: &str) {
        let error = parse_define_architecture(input).expect_err("malformed DSL must fail");
        assert!(
            matches!(error, ParseError::Syntax(_)),
            "expected ParseError::Syntax for `{input}`, got `{error:?}`"
        );
    }

    #[rstest]
    #[case::local("  Domain /* comment */ ", ComponentRef::Local("Domain".to_owned()), "Domain")]
    #[case::crate_qualified(
        "my_pkg::Bin",
        ComponentRef::Crate {
            crate_name: "my_pkg".to_owned(),
            component: "Bin".to_owned(),
        },
        "Bin"
    )]
    fn parse_component_arg_accepts_local_and_crate_qualified(
        #[case] input: &str,
        #[case] expected: ComponentRef,
        #[case] expected_name: &str,
    ) {
        let parsed = parse_component_arg(input).expect("valid component argument");

        assert_eq!(parsed, expected);
        assert_eq!(parsed.component(), expected_name);
    }

    #[rstest]
    #[case::empty("")]
    #[case::whitespace("   ")]
    #[case::three_segments("a::b::C")]
    #[case::leading_colons("::Domain")]
    #[case::trailing_colons("my_pkg::")]
    #[case::trailing_comma("Domain,")]
    #[case::extra_token("Domain Cli")]
    #[case::string_literal("\"Domain\"")]
    fn parse_component_arg_rejects_invalid_inputs(#[case] input: &str) {
        let error = parse_component_arg(input).expect_err("invalid argument must fail");
        assert!(
            matches!(error, ParseError::Syntax(_)),
            "expected ParseError::Syntax for `{input}`, got `{error:?}`"
        );
    }
}
