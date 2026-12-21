//! Deterministic WP4 taste evidence: the positive-voice half of the Author Taste Profile.
//!
//! The L2 burst analyzer describes *how* a writer struggled. This module describes what the
//! writer actually did: the positive diction and style choices present in eligible authored prose,
//! without a model, network, clock, or random source. The pure [`analyze_taste`] function takes
//! already-filtered [`TasteDocument`] rows, explicit [`TasteRule`] directions and the append-only
//! evidence ledger; storage owns the privacy/visibility filtering.
//!
//! Explicit rules are copied into the profile untouched. They outrank anything inferred from the
//! corpus. Diction counts are positive evidence, not bans; a single unusual word is not promoted to
//! a rule.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Snapshot schema written into `taste_snapshots.profile_json`.
pub const TASTE_PROFILE_SCHEMA: &str = "stet.taste.profile.v1";
/// Version of this deterministic analyzer. Change whenever the output changes for the same input.
pub const TASTE_ALGORITHM_VERSION: &str = "taste-1";

/// The largest number of raw diction entries kept in a profile snapshot.
const TOP_TERMS: usize = 40;
const TOP_BIGRAMS: usize = 24;
const MIN_BIGRAM_COUNT: usize = 2;
const QUOTE_CHARS: usize = 140;

/// One current projected node offered to the full-corpus scanner.
///
/// The loader is responsible for excluding `vault_only` subtrees, pruned bodies and non-authored
/// material. Keeping that filtering at the store boundary makes this function pure and auditable.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TasteDocument {
    /// The post that owns this node.
    pub post_id: String,
    /// Persistent Automerge node id.
    pub node_id: String,
    /// Latest change that wrote this projection.
    pub tx_id: i64,
    /// `paragraph` or `heading` (the `post_nodes.kind` text).
    pub kind: String,
    /// Current node text.
    pub text: String,
    /// Provenance spans from the node projection. The first implementation retains this verbatim;
    /// later attribution filters can exclude non-authored spans without changing the profile shape.
    pub attribution_json: String,
}

/// An explicit, human-authored style direction. These are pinned: inference never drops them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TasteRule {
    /// Stable rule id.
    pub rule_id: String,
    /// 64-character lowercase hex of the author pubkey.
    pub author_pubkey: String,
    /// `global`, `project` or `document`.
    pub scope: String,
    /// Empty only for `global`; otherwise the project/board or document (post) id.
    pub scope_ref: String,
    /// `prefer` or `avoid`.
    pub polarity: String,
    /// The author's direction text, verbatim.
    pub instruction: String,
    /// Inactive rules remain stored but do not enter a profile.
    pub active: bool,
    /// Creation time.
    pub created_at: i64,
    /// Last active/instruction update time.
    pub updated_at: i64,
}

/// New explicit rule input. The store supplies the author and validates the actor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewTasteRule {
    /// Stable rule id.
    pub rule_id: String,
    /// Author pubkey.
    pub author_pubkey: [u8; 32],
    /// `global`, `project` or `document`.
    pub scope: String,
    /// Project or document id; empty only for global scope.
    pub scope_ref: String,
    /// `prefer` or `avoid`.
    pub polarity: String,
    /// Verbatim author direction.
    pub instruction: String,
    /// Creation time.
    pub created_at: i64,
}

/// One append-only taste-evidence observation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TasteEvidence {
    /// Caller-chosen stable evidence id.
    pub evidence_id: String,
    /// `diction`, `style`, `revision`, `rejection` or `acceptance`.
    pub kind: String,
    /// `positive` or `negative`.
    pub polarity: String,
    /// `global`, `project` or `document`.
    pub scope: String,
    /// Empty only for global scope.
    pub scope_ref: String,
    /// Short evidence key, e.g. a word, construction, or revision operation.
    pub subject: String,
    /// Full observation JSON (examples, spans, counts, rationale).
    pub detail_json: String,
    /// Source post, when this observation came from an authored passage.
    pub post_id: Option<String>,
    /// Source node, paired with `post_id`.
    pub node_id: Option<String>,
    /// Source change, paired with `post_id`.
    pub tx_id: Option<i64>,
    /// `human`, `human_adopted`, `ai`, `quoted` or `imported`.
    pub origin: String,
    /// Host observation time in Unix milliseconds.
    pub observed_at: i64,
}

/// New evidence ledger row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewTasteEvidence {
    /// Stable evidence id.
    pub evidence_id: String,
    /// Evidence kind.
    pub kind: String,
    /// Evidence polarity.
    pub polarity: String,
    /// Scope kind.
    pub scope: String,
    /// Scope reference.
    pub scope_ref: String,
    /// Short evidence key.
    pub subject: String,
    /// Full JSON detail.
    pub detail_json: String,
    /// Source post, optional.
    pub post_id: Option<String>,
    /// Source node, optional.
    pub node_id: Option<String>,
    /// Source change, optional.
    pub tx_id: Option<i64>,
    /// Provenance class.
    pub origin: String,
    /// Observation time.
    pub observed_at: i64,
}

/// One immutable profile snapshot row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TasteSnapshot {
    /// Caller-chosen snapshot id.
    pub snapshot_id: String,
    /// Scope kind.
    pub scope: String,
    /// Scope reference.
    pub scope_ref: String,
    /// Snapshot schema (`stet.taste.profile.v1`).
    pub schema: String,
    /// Deterministic analyzer version.
    pub algorithm_version: String,
    /// Content-derived watermark of every document scanned.
    pub corpus_watermark: String,
    /// Serialized [`TasteProfile`].
    pub profile_json: String,
    /// Record time.
    pub created_at: i64,
}

/// New snapshot input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewTasteSnapshot {
    /// Caller-chosen snapshot id.
    pub snapshot_id: String,
    /// Scope kind.
    pub scope: String,
    /// Scope reference.
    pub scope_ref: String,
    /// Snapshot schema.
    pub schema: String,
    /// Analyzer version.
    pub algorithm_version: String,
    /// Watermark from [`TasteProfile::corpus_watermark`].
    pub corpus_watermark: String,
    /// Serialized profile.
    pub profile_json: String,
    /// Record time.
    pub created_at: i64,
}

/// The deterministic positive-voice snapshot. This is raw evidence, not a model-written summary.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TasteProfile {
    /// Snapshot schema.
    pub schema: String,
    /// Analyzer version.
    pub algorithm_version: String,
    /// Whole-corpus counters and content watermark.
    pub corpus: TasteCorpusStats,
    /// Raw diction evidence (top words and repeated bigrams).
    pub diction: TasteDiction,
    /// Direct style measurements.
    pub style: TasteStyle,
    /// Counts of recorded revision/rejection/acceptance evidence by kind and polarity.
    pub evidence_summary: Vec<TasteEvidenceSummary>,
    /// Active explicit directions, verbatim and pinned.
    pub rules: Vec<TasteRule>,
}

/// Corpus counters and the deterministic watermark used to identify a reanalysis snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TasteCorpusStats {
    /// Distinct posts contributing at least one node.
    pub document_count: usize,
    /// Current projected nodes scanned.
    pub node_count: usize,
    /// Total word tokens.
    pub word_count: usize,
    /// Total characters in the scanned prose.
    pub character_count: usize,
    /// `sha256:<hex>` over the sorted document fields (post, node, tx, kind, text, attribution).
    pub corpus_watermark: String,
}

/// Raw positive diction: words and phrases the author actually uses.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TasteDiction {
    /// Frequent non-stopword terms.
    pub top_terms: Vec<DictionTerm>,
    /// Repeated two-word phrases.
    pub top_bigrams: Vec<DictionTerm>,
}

/// One diction entry with a citation-bearing example.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DictionTerm {
    /// Lowercased term.
    pub term: String,
    /// Total occurrences across the corpus.
    pub count: usize,
    /// Distinct posts where it occurs.
    pub document_count: usize,
    /// First occurrence (stable sorted document order).
    pub example: TasteExample,
}

/// A source citation for a raw evidence item.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TasteExample {
    /// Post id.
    pub post_id: String,
    /// Node id.
    pub node_id: String,
    /// Latest transaction that wrote the node.
    pub tx_id: i64,
    /// A bounded quote from the source node.
    pub quote: String,
}

/// Direct style measurements independent of any model judgment.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TasteStyle {
    /// Count of sentence-like units.
    pub sentence_count: usize,
    /// Mean words per sentence.
    pub mean_sentence_words: f64,
    /// Median words per sentence.
    pub median_sentence_words: f64,
    /// Share of sentences at most 8 words.
    pub short_sentence_ratio: f64,
    /// Share of sentences of 25 words or more.
    pub long_sentence_ratio: f64,
    /// Share of sentences ending with a question mark.
    pub question_sentence_ratio: f64,
    /// Share of sentences ending with an exclamation mark.
    pub exclamation_sentence_ratio: f64,
    /// Contractions (apostrophe-bearing tokens) per 1,000 words.
    pub contraction_rate_per_1000_words: f64,
    /// First-person pronouns per 1,000 words.
    pub first_person_rate_per_1000_words: f64,
    /// Second-person pronouns per 1,000 words.
    pub second_person_rate_per_1000_words: f64,
    /// Type-token ratio (unique lowercase word types / all word tokens).
    pub lexical_diversity: f64,
    /// Heading nodes in the corpus.
    pub heading_count: usize,
    /// Punctuation counts per 1,000 words.
    pub punctuation_per_1000_words: PunctuationRates,
}

/// Punctuation-use rates (count occurrences per 1,000 words).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PunctuationRates {
    /// Em dash characters.
    pub em_dash: f64,
    /// En dash characters.
    pub en_dash: f64,
    /// Semicolons.
    pub semicolon: f64,
    /// Colons.
    pub colon: f64,
    /// Ellipsis sequences (`...` or `…`).
    pub ellipsis: f64,
    /// Opening parentheses.
    pub open_paren: f64,
    /// Question marks.
    pub question_mark: f64,
    /// Exclamation marks.
    pub exclamation_mark: f64,
}

/// Aggregated revision/rejection/acceptance evidence count.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TasteEvidenceSummary {
    /// Evidence kind.
    pub kind: String,
    /// Evidence polarity.
    pub polarity: String,
    /// Count in the supplied ledger slice.
    pub count: usize,
}

#[derive(Default)]
struct TermAccumulator {
    count: usize,
    documents: BTreeSet<String>,
    example: Option<TasteExample>,
}

const STOP_WORDS: &[&str] = &[
    "a",
    "about",
    "above",
    "after",
    "again",
    "against",
    "all",
    "am",
    "an",
    "and",
    "any",
    "are",
    "as",
    "at",
    "be",
    "because",
    "been",
    "before",
    "being",
    "below",
    "between",
    "both",
    "but",
    "by",
    "could",
    "did",
    "do",
    "does",
    "doing",
    "down",
    "during",
    "each",
    "few",
    "for",
    "from",
    "further",
    "had",
    "has",
    "have",
    "having",
    "he",
    "her",
    "here",
    "hers",
    "herself",
    "him",
    "himself",
    "his",
    "how",
    "i",
    "if",
    "in",
    "into",
    "is",
    "it",
    "its",
    "itself",
    "just",
    "me",
    "more",
    "most",
    "my",
    "myself",
    "no",
    "nor",
    "not",
    "now",
    "of",
    "off",
    "on",
    "once",
    "only",
    "or",
    "other",
    "our",
    "ours",
    "ourselves",
    "out",
    "over",
    "own",
    "same",
    "she",
    "should",
    "so",
    "some",
    "such",
    "than",
    "that",
    "the",
    "their",
    "theirs",
    "them",
    "themselves",
    "then",
    "there",
    "these",
    "they",
    "this",
    "those",
    "through",
    "to",
    "too",
    "under",
    "until",
    "up",
    "very",
    "was",
    "we",
    "were",
    "what",
    "when",
    "where",
    "which",
    "while",
    "who",
    "whom",
    "why",
    "will",
    "with",
    "would",
    "you",
    "your",
    "yours",
    "yourself",
    "yourselves",
];

const FIRST_PERSON: &[&str] = &[
    "i",
    "me",
    "my",
    "mine",
    "myself",
    "we",
    "us",
    "our",
    "ours",
    "ourselves",
];
const SECOND_PERSON: &[&str] = &["you", "your", "yours", "yourself", "yourselves"];

fn is_stop_word(word: &str) -> bool {
    STOP_WORDS.contains(&word)
}

fn round6(value: f64) -> f64 {
    (value * 1_000_000.0).round() / 1_000_000.0
}

/// Split on apostrophe-preserving Unicode alphanumeric runs, lowercasing each run.
///
/// This deliberately tiny tokenizer has no locale or model dependency. CJK runs count as one
/// token; WP4's model layer can add language-specific measurements without changing these raw
/// counts.
fn tokenize(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let flush = |current: &mut String, out: &mut Vec<String>| {
        let word = current.trim_matches(|character: char| character == '\'' || character == '’');
        if !word.is_empty() {
            out.push(word.to_lowercase());
        }
        current.clear();
    };
    for character in text.chars() {
        if character.is_alphanumeric() || character == '\'' || character == '’' {
            if character == '\'' || character == '’' {
                current.push('\'');
            } else {
                for lowercase in character.to_lowercase() {
                    current.push(lowercase);
                }
            }
        } else {
            flush(&mut current, &mut out);
        }
    }
    flush(&mut current, &mut out);
    out
}

fn sentences(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    for (index, character) in text.char_indices() {
        if matches!(character, '.' | '!' | '?' | '…') {
            let end = index + character.len_utf8();
            if !text[start..end].trim().is_empty() {
                out.push(&text[start..end]);
            }
            start = end;
        }
    }
    if start < text.len() && !text[start..].trim().is_empty() {
        out.push(&text[start..]);
    }
    out
}

fn clip(text: &str, limit: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= limit {
        return trimmed.to_string();
    }
    let mut clipped: String = trimmed.chars().take(limit).collect();
    clipped.push('…');
    clipped
}

fn rate(count: usize, words: usize) -> f64 {
    if words == 0 {
        0.0
    } else {
        round6(count as f64 * 1000.0 / words as f64)
    }
}

/// The deterministic watermark for the exact document projection a profile was derived from.
/// Sorting before hashing makes submission order irrelevant.
pub fn corpus_watermark(documents: &[TasteDocument]) -> String {
    let mut ordered: Vec<&TasteDocument> = documents.iter().collect();
    ordered.sort_by(|left, right| {
        (&left.post_id, &left.node_id, left.tx_id).cmp(&(
            &right.post_id,
            &right.node_id,
            right.tx_id,
        ))
    });
    let bytes = serde_json::to_vec(&ordered).expect("taste documents are serializable JSON");
    format!("sha256:{}", hex::encode(Sha256::digest(bytes)))
}

/// Build the deterministic Author Taste Profile for one full-corpus pass.
///
/// The caller supplies only eligible documents and the desired rule/evidence slices. Sorting every
/// collection before output keeps the JSON byte-for-byte reproducible for the same inputs.
pub fn analyze_taste(
    documents: &[TasteDocument],
    rules: &[TasteRule],
    evidence: &[TasteEvidence],
) -> TasteProfile {
    let mut ordered: Vec<&TasteDocument> = documents.iter().collect();
    ordered.sort_by(|left, right| {
        (&left.post_id, &left.node_id, left.tx_id).cmp(&(
            &right.post_id,
            &right.node_id,
            right.tx_id,
        ))
    });

    let mut document_ids: BTreeSet<&str> = BTreeSet::new();
    let mut word_count = 0usize;
    let mut character_count = 0usize;
    let mut heading_count = 0usize;
    let mut all_words: BTreeSet<String> = BTreeSet::new();

    let mut terms: BTreeMap<String, TermAccumulator> = BTreeMap::new();
    let mut bigrams: BTreeMap<String, TermAccumulator> = BTreeMap::new();

    let mut sentence_words: Vec<usize> = Vec::new();
    let mut question_sentences = 0usize;
    let mut exclamation_sentences = 0usize;
    let mut contractions = 0usize;
    let mut first_person = 0usize;
    let mut second_person = 0usize;

    for document in &ordered {
        document_ids.insert(document.post_id.as_str());
        word_count += tokenize(&document.text).len();
        character_count += document.text.chars().count();
        if document.kind == "heading" {
            heading_count += 1;
        }

        let example = TasteExample {
            post_id: document.post_id.clone(),
            node_id: document.node_id.clone(),
            tx_id: document.tx_id,
            quote: clip(&document.text, QUOTE_CHARS),
        };

        let words = tokenize(&document.text);
        for word in &words {
            all_words.insert(word.clone());
            if word.contains('\'') && word.chars().count() > 2 {
                contractions += 1;
            }
            if FIRST_PERSON.contains(&word.as_str()) {
                first_person += 1;
            }
            if SECOND_PERSON.contains(&word.as_str()) {
                second_person += 1;
            }
            if word.chars().count() >= 3 && !is_stop_word(word) {
                let accumulator = terms.entry(word.clone()).or_default();
                accumulator.count += 1;
                accumulator.documents.insert(document.post_id.clone());
                accumulator.example.get_or_insert_with(|| example.clone());
            }
        }

        for sentence in sentences(&document.text) {
            let words = tokenize(sentence);
            if words.is_empty() {
                continue;
            }
            sentence_words.push(words.len());
            let ending = sentence.trim_end().chars().last();
            if ending == Some('?') {
                question_sentences += 1;
            }
            if ending == Some('!') {
                exclamation_sentences += 1;
            }
            for pair in words.windows(2) {
                let term = format!("{} {}", pair[0], pair[1]);
                let accumulator = bigrams.entry(term).or_default();
                accumulator.count += 1;
                accumulator.documents.insert(document.post_id.clone());
                accumulator.example.get_or_insert_with(|| TasteExample {
                    post_id: document.post_id.clone(),
                    node_id: document.node_id.clone(),
                    tx_id: document.tx_id,
                    quote: clip(sentence, QUOTE_CHARS),
                });
            }
        }
    }

    sentence_words.sort_unstable();
    let sentence_count = sentence_words.len();
    let mean_sentence_words = if sentence_count == 0 {
        0.0
    } else {
        round6(sentence_words.iter().sum::<usize>() as f64 / sentence_count as f64)
    };
    let median_sentence_words = if sentence_count == 0 {
        0.0
    } else if sentence_count % 2 == 1 {
        sentence_words[sentence_count / 2] as f64
    } else {
        (sentence_words[sentence_count / 2 - 1] + sentence_words[sentence_count / 2]) as f64 / 2.0
    };
    let short_sentence_ratio = if sentence_count == 0 {
        0.0
    } else {
        round6(
            sentence_words.iter().filter(|count| **count <= 8).count() as f64
                / sentence_count as f64,
        )
    };
    let long_sentence_ratio = if sentence_count == 0 {
        0.0
    } else {
        round6(
            sentence_words.iter().filter(|count| **count >= 25).count() as f64
                / sentence_count as f64,
        )
    };

    let join_text = ordered
        .iter()
        .map(|document| document.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");

    let punctuation = PunctuationRates {
        em_dash: rate(join_text.matches('—').count(), word_count),
        en_dash: rate(join_text.matches('–').count(), word_count),
        semicolon: rate(join_text.matches(';').count(), word_count),
        colon: rate(join_text.matches(':').count(), word_count),
        ellipsis: rate(
            join_text.matches("...").count() + join_text.matches('…').count(),
            word_count,
        ),
        open_paren: rate(join_text.matches('(').count(), word_count),
        question_mark: rate(join_text.matches('?').count(), word_count),
        exclamation_mark: rate(join_text.matches('!').count(), word_count),
    };

    let style = TasteStyle {
        sentence_count,
        mean_sentence_words,
        median_sentence_words,
        short_sentence_ratio,
        long_sentence_ratio,
        question_sentence_ratio: if sentence_count == 0 {
            0.0
        } else {
            round6(question_sentences as f64 / sentence_count as f64)
        },
        exclamation_sentence_ratio: if sentence_count == 0 {
            0.0
        } else {
            round6(exclamation_sentences as f64 / sentence_count as f64)
        },
        contraction_rate_per_1000_words: rate(contractions, word_count),
        first_person_rate_per_1000_words: rate(first_person, word_count),
        second_person_rate_per_1000_words: rate(second_person, word_count),
        lexical_diversity: if word_count == 0 {
            0.0
        } else {
            round6(all_words.len() as f64 / word_count as f64)
        },
        heading_count,
        punctuation_per_1000_words: punctuation,
    };

    let top_terms = top_entries(terms, TOP_TERMS, 1);
    let mut top_bigrams = top_entries(bigrams, TOP_BIGRAMS, MIN_BIGRAM_COUNT);
    top_bigrams.retain(|entry| entry.count >= MIN_BIGRAM_COUNT);

    let mut active_rules: Vec<TasteRule> =
        rules.iter().filter(|rule| rule.active).cloned().collect();
    active_rules.sort_by(|left, right| left.rule_id.cmp(&right.rule_id));

    let mut evidence_counts: BTreeMap<(String, String), usize> = BTreeMap::new();
    for row in evidence {
        *evidence_counts
            .entry((row.kind.clone(), row.polarity.clone()))
            .or_insert(0) += 1;
    }
    let evidence_summary = evidence_counts
        .into_iter()
        .map(|((kind, polarity), count)| TasteEvidenceSummary {
            kind,
            polarity,
            count,
        })
        .collect();

    TasteProfile {
        schema: TASTE_PROFILE_SCHEMA.to_string(),
        algorithm_version: TASTE_ALGORITHM_VERSION.to_string(),
        corpus: TasteCorpusStats {
            document_count: document_ids.len(),
            node_count: ordered.len(),
            word_count,
            character_count,
            corpus_watermark: corpus_watermark(documents),
        },
        diction: TasteDiction {
            top_terms,
            top_bigrams,
        },
        style,
        evidence_summary,
        rules: active_rules,
    }
}

fn top_entries(
    entries: BTreeMap<String, TermAccumulator>,
    limit: usize,
    min_count: usize,
) -> Vec<DictionTerm> {
    let mut sorted: Vec<(String, TermAccumulator)> = entries
        .into_iter()
        .filter(|(_, accumulator)| accumulator.count >= min_count)
        .collect();
    sorted.sort_by(|(left_term, left), (right_term, right)| {
        right
            .count
            .cmp(&left.count)
            .then_with(|| left_term.cmp(right_term))
    });
    sorted
        .into_iter()
        .take(limit)
        .map(|(term, accumulator)| DictionTerm {
            term,
            count: accumulator.count,
            document_count: accumulator.documents.len(),
            example: accumulator
                .example
                .expect("a counted term has at least one source example"),
        })
        .collect()
}

/// True for the locked scope values (`global`, `project`, `document`).
pub fn valid_scope(scope: &str) -> bool {
    matches!(scope, "global" | "project" | "document")
}

/// Validate a scope/ref pair. Global requires an empty ref; project/document require a non-empty ref.
pub fn validate_scope(scope: &str, scope_ref: &str) -> Result<(), String> {
    if !valid_scope(scope) {
        return Err(format!("unknown taste scope: {scope}"));
    }
    if scope == "global" && !scope_ref.is_empty() {
        return Err("global taste scope must have an empty scope_ref".to_string());
    }
    if scope != "global" && scope_ref.trim().is_empty() {
        return Err(format!(
            "{scope} taste scope requires a non-empty scope_ref"
        ));
    }
    Ok(())
}

/// Validate an explicit-rule polarity.
pub fn valid_rule_polarity(polarity: &str) -> bool {
    matches!(polarity, "prefer" | "avoid")
}

/// Validate an evidence kind.
pub fn valid_evidence_kind(kind: &str) -> bool {
    matches!(
        kind,
        "diction" | "style" | "revision" | "rejection" | "acceptance"
    )
}

/// Validate an evidence polarity.
pub fn valid_evidence_polarity(polarity: &str) -> bool {
    matches!(polarity, "positive" | "negative")
}

/// Validate an evidence origin.
pub fn valid_evidence_origin(origin: &str) -> bool {
    matches!(
        origin,
        "human" | "human_adopted" | "ai" | "quoted" | "imported"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn document(post_id: &str, node_id: &str, text: &str) -> TasteDocument {
        TasteDocument {
            post_id: post_id.into(),
            node_id: node_id.into(),
            tx_id: 1,
            kind: "paragraph".into(),
            text: text.into(),
            attribution_json: "[]".into(),
        }
    }

    fn rule(rule_id: &str, polarity: &str, instruction: &str, active: bool) -> TasteRule {
        TasteRule {
            rule_id: rule_id.into(),
            author_pubkey: "a".repeat(64),
            scope: "global".into(),
            scope_ref: String::new(),
            polarity: polarity.into(),
            instruction: instruction.into(),
            active,
            created_at: 10,
            updated_at: 10,
        }
    }

    #[test]
    fn empty_corpus_has_zeroed_measurements_and_only_active_rules() {
        let profile = analyze_taste(
            &[],
            &[
                rule("r_1", "prefer", "short sentences", true),
                rule("r_2", "avoid", "unused", false),
            ],
            &[],
        );
        assert_eq!(profile.corpus.document_count, 0);
        assert_eq!(profile.corpus.word_count, 0);
        assert_eq!(profile.style.sentence_count, 0);
        assert_eq!(profile.style.mean_sentence_words, 0.0);
        assert!(profile.diction.top_terms.is_empty());
        assert_eq!(profile.rules.len(), 1);
        assert_eq!(profile.rules[0].instruction, "short sentences");
        assert_eq!(profile.evidence_summary, Vec::new());
    }

    #[test]
    fn positive_diction_and_style_come_from_authored_prose_not_just_edits() {
        let docs = vec![
            document(
                "p_1",
                "n_1",
                "The lighthouse remembers every storm. Its keeper listens.",
            ),
            document(
                "p_2",
                "n_2",
                "The lighthouse keeps watch. Short sentences win!",
            ),
        ];
        let profile = analyze_taste(&docs, &[], &[]);
        assert_eq!(profile.corpus.document_count, 2);
        assert_eq!(profile.corpus.node_count, 2);
        assert_eq!(profile.corpus.word_count, 15);
        assert_eq!(profile.style.heading_count, 0);
        assert_eq!(profile.style.sentence_count, 4);
        assert_eq!(profile.style.mean_sentence_words, 3.75);
        assert!(profile.style.short_sentence_ratio > 0.0);
        assert_eq!(profile.style.exclamation_sentence_ratio, 0.25);
        let lighthouse = profile
            .diction
            .top_terms
            .iter()
            .find(|entry| entry.term == "lighthouse")
            .expect("repeated term is present");
        assert_eq!(lighthouse.count, 2);
        assert_eq!(lighthouse.document_count, 2);
        assert_eq!(lighthouse.example.post_id, "p_1");
        let phrase = profile
            .diction
            .top_bigrams
            .iter()
            .find(|entry| entry.term == "the lighthouse")
            .expect("repeated bigram is present");
        assert_eq!(phrase.count, 2);
    }

    #[test]
    fn explicit_style_rules_are_pinned_even_when_corpus_disagrees() {
        let docs = vec![document(
            "p_1",
            "n_1",
            "A sentence with an em dash — and a semicolon; yes.",
        )];
        let rules = vec![
            rule("r_b", "avoid", "no em dashes", true),
            rule("r_a", "prefer", "short clauses", true),
        ];
        let profile = analyze_taste(&docs, &rules, &[]);
        assert_eq!(profile.style.punctuation_per_1000_words.em_dash, 100.0);
        assert_eq!(profile.rules.len(), 2);
        assert_eq!(profile.rules[0].rule_id, "r_a");
        assert_eq!(profile.rules[0].instruction, "short clauses");
        assert_eq!(profile.rules[1].instruction, "no em dashes");
    }

    #[test]
    fn evidence_summary_counts_kinds_without_dropping_negative_evidence() {
        let row = |id: &str, kind: &str, polarity: &str| TasteEvidence {
            evidence_id: id.into(),
            kind: kind.into(),
            polarity: polarity.into(),
            scope: "global".into(),
            scope_ref: String::new(),
            subject: "s".into(),
            detail_json: "{}".into(),
            post_id: None,
            node_id: None,
            tx_id: None,
            origin: "human".into(),
            observed_at: 1,
        };
        let evidence = vec![
            row("e1", "revision", "negative"),
            row("e2", "revision", "negative"),
            row("e3", "acceptance", "positive"),
        ];
        let profile = analyze_taste(&[], &[], &evidence);
        assert_eq!(
            profile.evidence_summary,
            vec![
                TasteEvidenceSummary {
                    kind: "acceptance".into(),
                    polarity: "positive".into(),
                    count: 1
                },
                TasteEvidenceSummary {
                    kind: "revision".into(),
                    polarity: "negative".into(),
                    count: 2
                },
            ]
        );
    }

    #[test]
    fn watermark_and_profile_are_reproducible_in_any_submission_order() {
        let first = document("p_1", "n_1", "One voice.");
        let second = document("p_2", "n_2", "Two voices.");
        let forward = analyze_taste(&[first.clone(), second.clone()], &[], &[]);
        let reverse = analyze_taste(&[second, first], &[], &[]);
        assert_eq!(forward, reverse);
        assert_eq!(forward.corpus.corpus_watermark.len(), 71);
        assert!(forward.corpus.corpus_watermark.starts_with("sha256:"));
    }

    #[test]
    fn scope_validation_is_closed() {
        assert!(validate_scope("global", "").is_ok());
        assert!(validate_scope("document", "p_1").is_ok());
        assert!(validate_scope("project", "board").is_ok());
        assert!(validate_scope("global", "p_1").is_err());
        assert!(validate_scope("document", "").is_err());
        assert!(validate_scope("planet", "x").is_err());
    }
}
