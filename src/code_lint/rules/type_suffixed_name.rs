//! Bans type suffixes (Hungarian notation) in variable names.

use crate::code_lint::ast::ParsedFile;
use crate::code_lint::contract::{CodeRule, RuleTarget};
use crate::diagnostic::{Diagnostic, Language, RuleName, ViolationTemplate, violation_template};
use crate::rule_declaration::{
    Classification, Consensus, Declaration, Example, FilterListDefaults, ImpactedQuality, ListKind,
    ListOption, Reference, RuleDoc, RuleOptions, Topic,
};
use std::collections::HashSet;
use std::path::Path;

const BANNED: ListOption = ListOption {
    kind: ListKind::Deny,
    doc: "Type suffixes flagged at the end of an identifier.",
    default: FilterListDefaults {
        base: &[
            "_list", "_arr", "_dict", "_map", "_vec", "_str", "_int", "_bool", "_ptr", "_float",
            "_byte",
        ],
        extend: &[],
        remove: &[],
    },
};

const TEMPLATE: ViolationTemplate = violation_template! {
    summary: "Name `{name}` ends with the type suffix `{suffix}`.",
    rationale: "A type encoded in a name duplicates the annotation and turns misleading when the type changes.",
    suggestion: "Rename `{name}` to a domain noun such as `{stem}`.",
};

/// The rule's declaration.
pub const RULE: CodeRule<ListOption> = CodeRule {
    declaration: Declaration {
        name: RuleName("type-suffixed-name"),
        template: &TEMPLATE,
        languages: &[Language::Python, Language::Rust],
        options: RuleOptions::code_rule(BANNED),
        classification: Classification {
            topics: &[Topic::TYPE_ENCODED_NAMES],
            consensus: Consensus::Opinionated,
            impacted_quality: ImpactedQuality::Maintainability,
        },
        doc: RuleDoc {
            summary: "Flags names that end with a type suffix such as `_list` or `_str`.",
            what_it_does: indoc::indoc! {r"
                Flags variables, parameters, constants and attributes whose name ends with a
                type suffix, such as `users_dict` or `MY_INT`. Function and type names are not
                checked, nor are boolean predicates such as `is_dict`, whose type word names
                what is tested."},
            why_is_this_bad: indoc::indoc! {r"
                The suffix repeats what the type annotation or the compiler already knows, and it
                lies as soon as the type changes: a `user_list` that becomes a set or a generator
                keeps its old name unless every use is renamed. It also takes the place of what the
                name should say: what the value means.

                Name the value by its role, using a plural for collections (`users`, `name`,
                `scores_by_player`), and leave the type to the annotation."},
            when_to_allow: Some(indoc::indoc! {r"
                - External wire-protocol, database, or configuration schemas that systematically
                  suffix field or keyword-parameter names across a module (such as `_list` and
                  `_dict` in a payload schema): add only those suffixes to `remove-banned` under
                  `[rules.type-suffixed-name]` in `.omnicoach.toml` rather than ignoring the file
                  with `per-file-ignores`, so other type-suffixed local variables in the module
                  (such as `_str` or `_int`) are still checked.
                - A single parameter or attribute name fixed by an external caller contract (such as
                  `hook_arr`): suppress that site with `# omni:ignore[type-suffixed-name]` and a
                  reason rather than weakening `remove-banned` across the project."}),
            known_problems: Some(indoc::indoc! {r#"
                `_set` is excluded from the default suffix list because it frequently names an
                English past-participle state (`env_set`, `value_set`, `fields_set`) or a domain
                type (`local_set`, `syntax_set`, `theme_set`) rather than a `set`/`HashSet`
                collection. Opt in per project with `extend-banned = ["_set"]` under
                `[rules.type-suffixed-name]`."#}),
            references: &[Reference {
                title: "Making Wrong Code Look Wrong (Joel Spolsky)",
                url: "https://www.joelonsoftware.com/2005/05/11/making-wrong-code-look-wrong/",
            }],
            examples: &[
                Example {
                    language: Language::Python,
                    flagged: indoc::indoc! {r"
                        def rank_players(matches):
                            scores_dict = tally_scores(matches)
                            return sorted(scores_dict, key=scores_dict.get, reverse=True)
                    "},
                    flagged_span: "scores_dict",
                    fixed: indoc::indoc! {r"
                        def rank_players(matches):
                            scores = tally_scores(matches)
                            return sorted(scores, key=scores.get, reverse=True)
                    "},
                },
                Example {
                    language: Language::Rust,
                    flagged: indoc::indoc! {r"
                        fn rank_players(matches: &[Match]) -> Vec<PlayerId> {
                            let scores_map = tally_scores(matches);
                            rank_by_score(&scores_map)
                        }
                    "},
                    flagged_span: "scores_map",
                    fixed: indoc::indoc! {r"
                        fn rank_players(matches: &[Match]) -> Vec<PlayerId> {
                            let scores = tally_scores(matches);
                            rank_by_score(&scores)
                        }
                    "},
                },
            ],
        },
    },
    target: RuleTarget::All,
    check: check_file,
};

/// Prefixes of boolean predicate names (`is_dict`, `has_str`), whose trailing type word names
/// what is tested rather than the variable's own type.
const PREDICATE_PREFIXES: [&str; 2] = ["is_", "has_"];

fn check_file(
    rule: &CodeRule<ListOption>,
    path: &Path,
    file: &ParsedFile,
    banned: &HashSet<String>,
) -> Vec<Diagnostic> {
    rule.check_banned_suffixes_where(path, file, banned, |matched| {
        let name = matched.name.to_ascii_lowercase();
        !PREDICATE_PREFIXES
            .iter()
            .any(|prefix| name.starts_with(prefix))
    })
}

#[cfg(test)]
crate::test_utils::rule_test!(
    RULE,
    {
        Python => {
            pass: [
                unaliased_import_exempt => r#"
                    import user_list
                "#,
                aliased_import_exempt => r#"
                    from sys import stderr as err_str
                "#,
                class_exempt => r#"
                    class Items_Arr:
                        pass
                "#,
                method_exempt => r#"
                    def handle_dict(self):
                        pass
                "#,
                unsuffixed_variable => r#"
                    users = ["alice"]
                    data = None
                "#,
                exact_suffix_exempt => r#"
                    _list = []
                "#,
                is_predicate_name_exempt => r#"
                    def summarize(base):
                        is_typed_dict = base.name == "TypedDict"
                        return is_typed_dict
                "#,
                has_predicate_name_exempt => r#"
                    def summarize(base):
                        has_str = any(isinstance(arg, str) for arg in base.args)
                        return has_str
                "#,
                attribute_writes_outside_declarations_not_checked => r#"
                    class Worker:
                        def update(self) -> None:
                            self.users_dict = {}
                "#,
                set_suffix_not_banned_by_default => r#"
                    from collections.abc import Mapping

                    env_set: Mapping[str, str] = {}
                    fields_set = {"name"}
                    OP_CODE_NOT_SET = -1
                "#,
            ],
            fail: [
                assignment_binding => r#"
                    users_dict = {}
                "# => "users_dict",
                parameter_binding => r#"
                    def process(user_list: list[str]) -> None:
                        pass
                "# => "user_list",
                loop_target_binding => r#"
                    for item_str in user_list:
                        pass
                "# => "item_str",
                init_attribute_declaration => r#"
                    class Worker:
                        def __init__(self) -> None:
                            self.users_dict = {}
                "# => "users_dict",
            ],
        },
        Rust => {
            pass: [
                unaliased_import_exempt => r#"
                    use my_crate::user_vec;
                "#,
                aliased_import_exempt => r#"
                    use std::collections::HashMap as my_map;
                "#,
                struct_exempt => r#"
                    struct User_List;
                "#,
                fn_exempt => r#"
                    fn process_arr() {}
                "#,
                unsuffixed_variable => r#"
                    fn run() {
                        let users = vec!["alice"];
                        let age = 30;
                    }
                "#,
                exact_suffix_exempt => r#"
                    fn run() {
                        let _list = vec![1];
                    }
                "#,
                trait_impl_const_exempt => r#"
                    impl ExternalTrait for MyStruct {
                        const DEFAULT_INT: i32 = 42;
                    }
                "#,
                is_predicate_name_exempt => r#"
                    fn run(node: &Node) -> bool {
                        let is_vec = node.kind() == "vec";
                        is_vec
                    }
                "#,
                has_predicate_name_exempt => r#"
                    fn run(node: &Node) -> bool {
                        let has_map = node.children().any(|child| child.kind() == "map");
                        has_map
                    }
                "#,
                set_suffix_not_banned_by_default => r#"
                    struct Cell {
                        value_set: bool,
                    }

                    fn run(local_set: &LocalSet) {
                        let was_set = false;
                    }
                "#,
            ],
            fail: [
                const_binding => r#"
                    const MY_INT: i32 = 42;
                "# => "MY_INT",
                parameter_binding => r#"
                    fn run(account_map: std::collections::HashMap<String, i32>) {}
                "# => "account_map",
                let_binding => r#"
                    fn run() {
                        let user_list = vec!["alice"];
                    }
                "# => "user_list",
                loop_target_binding => r#"
                    fn run() {
                        for item_str in items {}
                    }
                "# => "item_str",
                struct_field => r#"
                    struct Directory {
                        users_map: std::collections::HashMap<String, i32>,
                    }
                "# => "users_map",
            ],
        },
    }
);
