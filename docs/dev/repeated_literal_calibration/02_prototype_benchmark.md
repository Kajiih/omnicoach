# `repeated-literal` calibration: 02 Prototype benchmark

> [!NOTE]
> **Status: RECORDED (2026-12-13).** "Current rule" means omnicoach 0.7.1. Design and outcome: [03_design.md](03_design.md).
> Scope: candidate policies against the evidence of [01_understand.md](01_understand.md).

## 1. Conclusion

- **Strings: exempt identifier-like strings** (`[_\-a-zA-Z0-9]+`, SonarSource S1192's default exclusion). On their own:
  - **Labelled findings:** false-positive groups drop 482 → 68 while 42 of 49 genuine groups are kept.
  - **Untuned holdout:** tautological constants re-flagged drop 92 → 9, and those 9 are mostly worth a fix.
  - **Letters outside ASCII (§9):** the exemption covers the characters of Unicode `XID_Continue`, the property from which Python and Rust build identifiers. On code written in other scripts, an ASCII-only exemption reports the keys and words the exemption exists to skip.
- **Position filters are dominated.** Skipping strings in key, pattern and `==` positions keeps every genuine group but removes only half the noise. On top of the identifier-like exemption they add almost nothing.
- **Numbers: keep grouping by value.** Slot grouping looked promising on the labelled findings (19 more false-positive groups removed for 1 genuine), but the numeric holdout (§7) rejects it: it loses a quarter of the repeated constants the rule catches. A narrower variant, splitting only differently named slots, doesn't pay off either. The residual number noise (small and round values) stays a known limitation.
- **Suggestion text: replace it, on first principles.** The current text tells agents to "reuse the existing" constant, which was wrong in every collision group. In a blind pilot (§8), agents avoided both traps under either text, so the trial can't separate them. The replacement text produced fewer suppressions and more constants named after their meaning.
- **Policies compose.** A weighted score over many signals was considered and set aside (§6).

## 2. Setup

- **Prototype:** a throwaway change with no production code kept.
  - The literal collectors record each inline literal's context: position (key, `match`/`case` pattern, `==`/`!=` operand, other), the tuple, list or array display it sits in, and its slot.
  - A slot is either `name:<keyword, parameter, field or assigned name>` or `call:<callee>#<argument index>`.
  - The rule read candidate policies from an environment variable, so one binary ran every combination.
- **Labelled findings (development):** the 538 classified groups of [01_understand.md §2.1](01_understand.md), minus one duplicated clone (531 groups).
- **Holdout (untuned):** adopter repositories with 213 extracted constants written back inline at every use: 160 tautological and 53 schema tables. These are the 214 constants of [01_understand.md §2.2](01_understand.md) minus one whose value contains a backslash, which the inlining script skips. This recreates the code agents wrote before the rule made them extract. No policy was tuned on it.
- **Guardrail:** the rule's own `rule_test!` cases, run under each policy.

## 3. How each policy decides

| Policy | Decision | Example skipped | Example still checked |
| :--- | :--- | :--- | :--- |
| Key, pattern, comparison positions | Skip strings that are subscript or dict keys, `.get("k")`-style key arguments, `in` operands, `json!` keys, `match`/`case` patterns, or `==`/`!=` operands | `d["batch_size"]`, `"br" => …`, `mode == "fast"` | `log("deploy")` |
| Identifier-like strings | Skip strings made only of ASCII letters, digits, `_` and `-`, wherever they appear | `"jsonrpc"`, `"h2"`, `"--dry-run"`, `"primary-db"` | `"expected string"`, `".pdf"`, `"application/json"` |
| Numbers by slot | Equal numbers are the same value only if they fill the same slot; numbers without a slot are grouped by value as before | `eval_games: int = 64` vs. `num_channels: int = 64`; `retry(30)` vs. `wait(30)` | `timeout=5` ×4 (same `name:timeout` slot) |
| Numbers need a slot | As above, and slotless inline numbers are skipped | formula coefficients | — |

## 4. Results

| Policy | Genuine kept (of 49) | False positives kept (of 482) | Holdout tautological flagged (of 160) | Holdout schema flagged (of 53) | Unit cases broken |
| :--- | ---: | ---: | ---: | ---: | ---: |
| Current rule | 49 | 482 | 92 | 45 | 0 |
| Skip strings in key positions | 49 | 265 | 70 | 28 | — |
| Skip strings in key, pattern and `==` positions | 49 | 254 | 48 | 19 | 8 |
| Skip identifier-like strings | 42 | 68 | 9 | 0 | 15 |
| Identifier-like strings need ≥ 3 copies | 42 | 279 | 36 | 16 | 15 |
| Group numbers by slot | 48 | 463 | 92 | 45 | 9 |
| Group numbers by slot, skip slotless numbers | 33 | 423 | 92 | 45 | 10 |
| Identifier-like + positions + minor number toggles | 41 | 63 | 9 | 0 | — |
| Identifier-like + number slots | 41 | 49 | 9 | 0 | 24 |

**Toggles that barely moved anything:**

- **Stop pairing inline numbers with an equal number constant:** removed 3 findings.
- **Count equal numbers inside one display once:** removed 3 false-positive groups and 1 genuine one.
- **One diagnostic per group:** cuts the finding count, not the number of groups flagged.

### 4.1 What identifier-like strings plus number slots leave behind

- **Holdout constants still flagged (9).** These are mostly worth fixing:
  - Error messages repeated 5–6 times as identical call arguments. A helper or error variant would fix them.
  - Coupled suffixes and prefixes (`".pdf"`, `".tex"`, `"title:"`) that feed `strip_prefix` together with `.len()`.
  - Two path labels.
- **Genuine groups lost (8):**
  - Seven identifier-like strings that appear twice and must stay in sync, such as a `"TOTAL"` row label written to both a CSV and the console, and an environment id returned by two properties.
  - One number pair, `indent=4` vs. `width=4`, split by the slots.
- **False positives kept (49):**
  - **About 25 numbers in toy and demo code:** puzzle data, README snippets, sweep grids.
  - **About 15 formula or structural constants:** alphabet size `26`, RGB components, `180°`.
  - **About 8 protocol values with punctuation:** HTTP `200`/`404`, `"application/json"`, `".git"`, `"https://"`.
  - **2 collisions with an unrelated constant.**
- **Unit cases broken (24).** These encode the 0.7.1 policy:
  - Identifier-like fixtures (`"primary-db"`, `"fast"`, `"deploy"`, `"jj"`).
  - Cross-callee number pairs (`retry(30)` / `wait(30)`, `limit(1_000)` / `cap(1000)`).

  An adopted policy rewrites them deliberately.

## 5. Why identifier-like strings count as right to repeat

The exemption rests on what a constant buys, not on the string's shape alone:

- **The constant adds no information.**
  - A magic literal is a problem because the reader can't tell what it means (`30`, `"ACME-7"`).
  - An identifier-like string already names itself, so its constant can only restate it with a role prefix.
  - Agents extracted 214 constants for such strings in the repositories developed under the hook ([01_understand.md §2.2](01_understand.md)), and none carried a name that added meaning. The scan selected names matching their values, so this shows what agents produce under the rule, not that no meaningful name exists.
- **The value is fixed by a contract owned elsewhere.**
  - Examples: a JSON or config schema (`config["training"]["batch_size"]`), an HTML tag, a CLI flag, a protocol method.
  - "Change it in one place" rarely applies. When the contract changes, every site needs review anyway, because the change is a schema migration rather than a constant edit.
- **The real hazard has a better fix than a string constant.**
  - Typo safety is the one genuine benefit: `BATCH_SIZE_KEY` fails at name resolution, `"batch_sise"` fails at runtime. A constant only provides it when every site uses it.
  - The mixed styles of [01_understand.md §2.2](01_understand.md) show the rule produces partial adoption instead.
  - A typed schema provides it fully: a dataclass or `TypedDict` config, serde struct fields, an `Enum`.
- **The data agrees at a precision this rule has never had.**
  - Among identifier-like groups in the labelled findings, false positives outnumber genuine ones by about 60 to 1: 414 false-positive groups removed for 7 genuine groups lost.

**Where the argument is weakest:** application-owned identifiers rather than vocabulary words. `"primary-db"` (then the rule's documentation example), `"device-audit"`, a `"TOTAL"` label: the application defines these, so it can change them, and two copies can drift. That is exactly the 7 genuine losses.

A position test cannot win them back. They sit in value positions (call arguments, keyword arguments, returns), but so do about 88 vocabulary groups. Restoring them costs about 12 false positives per genuine finding.

**Decision (validated by the lead, 2026-12-12):** accept this loss. Identifier-like strings are exempt wherever they appear. The rule's documentation must state the trade-off: application-owned identifiers repeated in one file, such as a row label or a resource name, are no longer reported. When typo safety matters for a vocabulary, the recommended fix is a typed schema or `Enum` rather than a string constant.

**Other values the exemption skips.** The test looks at characters only, so it also skips values that a name would clarify:

- **Inline copies of an existing constant.** An inline copy of a value that a constant in the same file already holds (`MODE = "fast"` next to `run("fast")`) is skipped too. A variant that keeps reporting those copies was measured on the labelled findings: it re-reports 5 groups, and all 5 are collisions with a constant that means something else (an output CSV header equal to an input-column constant, an API parameter equal to a config-key constant). It restores no genuine group, so the variant is not adopted.
- **Opaque values.** Dates (`"2024-01-15"`), UUIDs, hex digests and digit strings are made only of letters, digits and hyphens. None of the 7 genuine losses is one.

## 6. Combining signals: ordered rules vs. a score

A weighted score is possible. It would sum identifier-likeness, key position, same slot, copy count, string length, and coupled use (`strip_prefix` with `.len()`), then flag above a threshold.

It was set aside for three reasons:

1. **Agents act on the diagnostic's explanation.** A score can't name why a literal was flagged.
2. **Overfitting risk.** 49 genuine groups are too few to fit weights without circularity.
3. **The tested combinations show the signals overlap.** On top of the identifier-like exemption, the position filters remove only 5 more false-positive groups.

A short ordered list of rules, each one nameable in the diagnostic, captures the same gains. After §7, that list is a single string filter.

## 7. Numeric holdout

**Method.** Every non-trivial, single-line numeric constant in a production file of the adopter repositories is written back inline at each same-file use, and the position of each inlined copy is recorded. The structure provides the ground truth without labels:

- **Constants used twice or more (231):** one value repeated. A policy should flag at least one copy.
- **Constants used once (275):** no repetition of their own. A flag can only come from merging with a different constant or an unrelated literal of equal value.

| Number policy | Repeated constants flagged (of 231) | Single-use constants flagged: false merges (of 275) |
| :--- | ---: | ---: |
| Current rule (group by value) | 185 | 51 |
| Group by slot | 142 | 34 |
| Group by slot, skip slotless numbers | 50 | 4 |
| Split only when every copy fills a differently named slot | 176 | 50 |
| Stop pairing with an equal number constant; count once per display | 185 | 51 |

- **Slot grouping loses 43 repeated constants (23% of those caught) to avoid 17 false merges.** Real constants are used in mixed positions (`.take(MAX)` in one place, `n > MAX` in another), so slots split them. The losses include distinctive values (`65_536`, `495_000`, `0o700`).
- **False merges concentrate on small and round values.** 35 of 51 are ≤ 12, and 9 more are powers of ten. A value-frequency or distinctiveness prior is the remaining idea; it is not pursued without a fresh holdout to test it on.
- **The named-slot variant loses 9 repeated constants** to save 1 false merge and 5 false-positive groups on the labelled findings.

## 8. Suggestion-text pilot

**Design.**

- **Fixture:** a small Python project with passing tests and six cases the identifier-like policy still flags:
  - an error message raised three times by copied checks,
  - a request timeout repeated three times,
  - a URL repeated twice, plus an f-string variant,
  - a `"title: "` prefix used by `startswith` and `len`,
  - **trap:** the `3` in `split(":", 3)` next to an unrelated `MAX_RETRIES = 3`,
  - **trap:** `thumbnail_width_px = 64` next to `upload_batch_size = 64`.
- **Two binaries, identical except the template:**
  - **A (current):** "Extract … into one named constant (or reuse the existing one)".
  - **B:** one meaning gets one name; a repeated expression gets a helper; equal-by-coincidence values stay apart, and a constant meaning something else is never reused.
- **Protocol:** 8 agents were randomly assigned 4 per variant, each working on its own copy with the binary under an anonymized path. A separate grader, blind to the assignment, scored six cases on a 0–2 rubric.

| Variant | Total score (of 48) | Trap failures | Split count named after its meaning | Suppressions added |
| :--- | ---: | ---: | ---: | ---: |
| A (current) | 48 | 0 | 1 of 4 | 7 |
| B | 48 | 0 | 3 of 4 | 5 |

- **Both variants hit the rubric ceiling.** Every agent extracted a helper for the copied check, named the URL and timeout after their meaning, and kept both traps independent, including agents told to "reuse the existing" constant.
- **The visible difference is how agents left coincidences apart.** Under B, three of four named the split count after its meaning (`RECORD_FIELD_COUNT - 1`); under A, three of four suppressed it.
- **Interpretation.** In a fixture whose docstrings and field names make each meaning explicit, capable agents reason past the current text. The harm seen in real repositories (§2.2 of [01_understand.md](01_understand.md)) comes from vocabulary strings, which the identifier-like exemption removes. Text B is still preferable: it drops an instruction that was wrong in every observed collision, and points to helpers and meaning-based names. With 4 trials per variant, this is a direction, not a measured effect.

## 9. Letters outside ASCII

**Result.** An identifier-like string may hold `-` and the characters of Unicode `XID_Continue`, the property from which Python and Rust build identifiers ([UAX #31](https://www.unicode.org/reports/tr31/)). The two alternatives fail on code written in other scripts: an ASCII-only test reports its keys and words, and Rust's `char::is_alphanumeric` reports or skips a word depending on which combining mark spells it. The consumer repositories hold no repeated non-ASCII string, so this was measured on a separate sample.

**Method.**

- **Sample:** 18 public Python and Rust repositories written by speakers of languages that use other scripts: data libraries (akshare, pykrx), text-processing libraries (jieba, jieba-rs, lindera, pythainlp, konlpy, pymorphy2, natasha, underthesea, indic_nlp_library, indic_transliteration_py, pyarabic), applications (chatgpt-on-wechat, voicevox_engine) and multi-locale data (holidays, jpholiday, openfisca-france). Its limits are in §10.
- **Unit:** a group is one string value that the current rule reports in one file and that holds a non-ASCII character: 5,303 groups in 13 of the repositories. Every candidate counts the 532 that hold a space, punctuation or a symbol. The candidates can differ on the other 4,771.
- **Candidates,** for the characters allowed besides `-`: ASCII letters, digits and `_` (SonarSource); `char::is_alphanumeric` and `_`; `XID_Continue`.
- **Labels:** 562 groups were labelled by reading the source, without the candidates' verdicts:
  - **Key:** the program uses the value as an identifier (a column name, a dict key, an option or tag value).
  - **Data word:** one word, term or name used as content (a lexicon entry, a number word, a holiday name).
  - **Free text:** a phrase or sentence (a message, a description, a sample sentence).
  - Every repository and script is labelled in full, except akshare (80 of 4,233 groups, drawn at random), pykrx (80 of 134) and two Devanagari groups.
- **Decision rule,** fixed before the labels were read: a class of scripts keeps the exemption when free text is under 5% of the groups the exemption skips, loses it at 10% or more, and is undecided in between.
  - Free text is the loss specific to scripts written without spaces between words (Han, kana, Thai, Lao, Khmer), where a phrase holds no separator.
  - The 5% bound is a tolerance of the order accepted for ASCII strings: 7 genuine groups among the 421 skipped (1.7%, §4). Those 7 are identifier-like values that a name would clarify (§5), a loss that exists in every script and was not labelled here.

**Results.** Of the 4,771 groups, the ASCII test reports all, `char::is_alphanumeric` reports 35 and `XID_Continue` reports 14.

**Free text is absent from scripts written with spaces; elsewhere it follows the kind of repository.**

| Script class, repositories | Groups made only of `XID_Continue` characters and `-` | Labelled | Free text |
| :--- | ---: | ---: | ---: |
| **Written with spaces** | 275 | 219 | 0 |
| **Written without spaces:** akshare (data library) | 4,233 | 80 | 0 |
| **Written without spaces:** holidays, lindera, pythainlp, jieba (libraries) | 212 | 212 | 7 |
| **Written without spaces:** chatgpt-on-wechat, voicevox_engine (applications) | 37 | 37 | 15 |

- **Scripts written with spaces: a string without a separator is one word.** None of the 219 labelled groups contradicts it. The class is mostly Hangul column names (140 groups) and phoneme tables (79); 11 groups are words in Latin with diacritics, Cyrillic or Hebrew. An ASCII-only test reports all 275.
- **`char::is_alphanumeric` splits strings by which combining mark they hold.** It accepts vowel signs and rejects tone marks, viramas and the phonetic tie bar.
  - The 35 groups it reports are Thai, Lao, Khmer, Devanagari and phonetic strings. 32 of the 33 labelled are data words, like the neighbouring strings it skips.
  - In one Thai number-word table, `"สิบ"` (ten) is skipped and `"ศูนย์"` (zero) is reported.
- **`XID_Continue` reports 14 groups:** superscript tone numerals such as `"²¹"`, all data words in one repository. Superscripts, fractions and circled digits are outside the property.
- **Scripts written without spaces: a phrase and a key look alike,** and their lengths overlap. The free-text share follows what the repository holds: none of the 80 labelled groups in the data library, 7 of 212 in four libraries, 15 of 37 in the two applications. The chat application holds 13 of them, such as `"插件不存在"` ("plugin does not exist").
  - **The rule's outcome rests on one repository.** Outside akshare, every group is labelled and 22 of 249 are free text (8.8%), in the undecided band. With akshare, where none of the 80 labelled groups is free text, the estimate is 0.5% of the 4,482 groups, under the 5% bound. Because only 80 of the 4,233 akshare groups are labelled, the one-sided 95% bound on that estimate is about 4%.
  - **The exemption is kept for these scripts on other grounds:** no consumer of the rule writes applications in them, and counting them needs a table of scripts. [03_design.md](03_design.md) §11 records the option as deferred.

## 10. Limits

- **Labels come from one annotator** (an LLM reading the source). For §9, a second blind pass over 121 groups agreed on 118, and on 120 for free text against the other two labels.
- **The non-ASCII sample (§9) was picked by hand** and over-represents code about language, whose strings are lexicon entries. One repository (akshare) holds 89% of the 4,771 groups, and two repositories are applications. The sample shows where a candidate misbehaves; it gives no rate for a script.
- **The pilot fixture has strong semantic cues and only 8 trials.** A harder fixture, with undocumented coincidences and vocabulary-like strings containing punctuation, would discriminate better.
- **The trial agents share the author's global agent rules,** which include omnicoach suppression conventions. Both variants were equally exposed.

## References

- [sonar-python `StringLiteralDuplicationCheck.java`](https://github.com/SonarSource/sonar-python/blob/master/python-checks/src/main/java/org/sonar/python/checks/StringLiteralDuplicationCheck.java): source of the identifier-like exclusion pattern `[_\-a-zA-Z0-9]+`.
- [goconst README](https://github.com/jgautheron/goconst): `-ignore-map-keys` and `-ignore-composite-literals`, the position-based alternative evaluated here.
- [Unicode Standard Annex #31, Unicode Identifiers and Syntax](https://www.unicode.org/reports/tr31/): defines `XID_Continue` (§2) and why it includes combining marks (§2.1).
- [Unicode Standard Annex #29, Unicode Text Segmentation](https://www.unicode.org/reports/tr29/): §4 states that default word boundaries are not adequate for East Asian scripts and that South East Asian scripts such as Thai have no demarcation of words; the script classes of §9 follow it.
