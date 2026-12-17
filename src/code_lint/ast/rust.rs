//! AST helper predicates and structural extractors for Rust (`ra_ap_syntax`).

mod annotations;
mod attributes;
mod bindings;
mod calls;
mod declaration_order;
mod effects;
mod file_summary;
mod imports;
mod literals;
mod multiline_strings;
mod names;
mod positional_reads;
mod public_exports;
mod returns;
mod statement_spans;
mod test_analysis;
mod tree;
mod trivia;

pub(super) use self::annotations::{
    collect_attribute_annotations, collect_parameter_annotations, collect_type_alias_annotations,
    collect_type_annotation_candidates,
};
pub(super) use self::bindings::collect_bindings;
pub(super) use self::calls::collect_call_candidates;
pub(in crate::code_lint) use self::declaration_order::collect_associated_items_after_methods;
pub(super) use self::declaration_order::{
    collect_declaration_scopes, collect_intra_file_ref_sites,
};
pub use self::file_summary::{
    ExternalModDeclaration, RustFileSummary, RustPathReference, SpannedDefinedComponent,
    VisibleUseDeclaration, summarize_rust_file, summarize_rust_module_header,
};
pub(super) use self::imports::collect_import_map;
pub(super) use self::literals::collect_literal_occurrences;
pub(super) use self::multiline_strings::collect_multiline_strings;
pub(super) use self::positional_reads::collect_positional_reads;
pub use self::public_exports::{
    RustPubDeclaration, collect_rust_consumer_identifiers, collect_test_only_external_mods,
    collect_unrestricted_pub_declarations,
};
pub(super) use self::returns::collect_function_returns;
pub(in crate::code_lint) use self::returns::nullable_return_collection_type;
pub(super) use self::statement_spans::{
    enclosing_statement_header_span, record_decorator_and_attribute_spans,
    record_statement_header_spans,
};
pub use self::test_analysis::collect_inline_test_ranges;
pub(super) use self::test_analysis::{
    collect_assertion_checks, collect_multi_phase_test_functions,
    collect_test_function_assertion_counts, collect_test_logic_constructs,
    collect_test_setup_scopes, collect_test_to_test_calls,
};
pub(super) use self::trivia::collect_comment_spans;
pub(in crate::code_lint) use self::trivia::is_rust_doc_comment;
