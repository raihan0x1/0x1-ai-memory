use crate::models::{MemoryHit, SearchExplain};

/// Result of running the zero-LLM pre-search Recall Precision Gate on a prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptGateDecision {
    /// Prompt is empty after stripping host `<system-reminder>` blocks.
    Empty,
    /// Prompt is conversational filler, a bare slash command, or host resume boilerplate.
    Skip,
    /// Prompt carries substantive technical/domain signal; carries the cleaned query string.
    Allow(String),
}

const WRAPPER_PREFIXES: &[&str] = &[
    "continue where you left off",
    "the saved chat history below provides context",
    "orca restarted.",
];

/// English and Indonesian conversational acknowledgments, fillers, and bare git-ack verbs
/// that should never trigger prompt Recall on their own without technical/domain signal.
const CONVERSATIONAL_FILLER: &[&str] = &[
    // English
    "a",
    "an",
    "the",
    "and",
    "or",
    "but",
    "if",
    "then",
    "else",
    "so",
    "for",
    "to",
    "of",
    "in",
    "on",
    "at",
    "by",
    "with",
    "from",
    "as",
    "is",
    "are",
    "was",
    "were",
    "be",
    "been",
    "being",
    "do",
    "does",
    "did",
    "have",
    "has",
    "had",
    "can",
    "could",
    "will",
    "would",
    "should",
    "may",
    "might",
    "i",
    "me",
    "my",
    "we",
    "us",
    "our",
    "you",
    "your",
    "it",
    "its",
    "this",
    "that",
    "these",
    "those",
    "they",
    "them",
    "their",
    "yes",
    "yeah",
    "yep",
    "yup",
    "no",
    "nope",
    "nah",
    "ok",
    "okay",
    "okey",
    "sure",
    "fine",
    "alright",
    "cool",
    "nice",
    "great",
    "good",
    "lgtm",
    "all",
    "both",
    "everything",
    "anything",
    "something",
    "nothing",
    "none",
    "any",
    "some",
    "more",
    "less",
    "only",
    "just",
    "also",
    "too",
    "very",
    "really",
    "go",
    "ahead",
    "proceed",
    "continue",
    "done",
    "please",
    "pls",
    "thanks",
    "thank",
    "thx",
    "now",
    "next",
    "first",
    "second",
    "third",
    "last",
    "again",
    "commit",
    "push",
    "try",
    "retry",
    "help",
    "explain",
    "show",
    "tell",
    "give",
    "let",
    "use",
    "using",
    "what",
    "how",
    "why",
    "where",
    "when",
    "which",
    "who",
    "not",
    "still",
    "already",
    "yet",
    "here",
    "there",
    "about",
    "into",
    "out",
    "up",
    "down",
    "off",
    "over",
    // Indonesian
    "aku",
    "ku",
    "kamu",
    "kita",
    "kami",
    "dia",
    "mereka",
    "ini",
    "itu",
    "yang",
    "dan",
    "atau",
    "tapi",
    "tetapi",
    "karena",
    "karna",
    "kalau",
    "kalo",
    "jika",
    "bila",
    "di",
    "ke",
    "dari",
    "pada",
    "untuk",
    "buat",
    "dengan",
    "sama",
    "oleh",
    "sebagai",
    "seperti",
    "tentang",
    "soal",
    "dalam",
    "luar",
    "atas",
    "bawah",
    "ada",
    "tidak",
    "tak",
    "gak",
    "ga",
    "nggak",
    "ngga",
    "enggak",
    "bukan",
    "belum",
    "sudah",
    "udah",
    "masih",
    "akan",
    "mau",
    "bisa",
    "boleh",
    "harus",
    "perlu",
    "ya",
    "iya",
    "yah",
    "yaa",
    "yaw",
    "yaww",
    "oke",
    "sip",
    "siap",
    "mantap",
    "gas",
    "gass",
    "gaskeun",
    "letsgo",
    "letsgoo",
    "mari",
    "ayo",
    "yuk",
    "lanjut",
    "lanjutkan",
    "langsung",
    "aja",
    "saja",
    "sekalian",
    "gapapa",
    "gpp",
    "dulu",
    "sekarang",
    "tadi",
    "nanti",
    "sebentar",
    "sebelum",
    "sesudah",
    "terus",
    "sih",
    "deh",
    "dong",
    "lah",
    "lahh",
    "loh",
    "kan",
    "nih",
    "tuh",
    "gitu",
    "begitu",
    "gini",
    "begini",
    "kayak",
    "kaya",
    "banget",
    "bgt",
    "cuma",
    "hanya",
    "paling",
    "lebih",
    "lagi",
    "nahh",
    "wah",
    "weh",
    "oh",
    "owalah",
    "oalah",
    "waduh",
    "hmm",
    "eh",
    "kok",
    "kenapa",
    "apa",
    "apakah",
    "gimana",
    "bagaimana",
    "caranya",
    "cara",
    "biar",
    "supaya",
    "berarti",
    "jadi",
    "semua",
    "semuanya",
    "lain",
    "lainnya",
    "nextnya",
    "langkah",
    "step",
    "kurang",
    "aman",
    "rapih",
    "rapi",
    "enak",
    "penting",
    "tunda",
    "hapus",
    "tambahin",
    "tambah",
    "lakuin",
    "kerjain",
    "coba",
    "cek",
    "lihat",
    "bantu",
    "tolong",
    "makasih",
    "terima",
    "kasih",
    "menurutku",
    "menurutmu",
    "masalahnya",
    "kapan",
    "nya",
    "kali",
    "jugaa",
    "juga",
    "pun",
    "punya",
    "tetap",
    "emang",
    "memang",
    "bikin",
    "bikinin",
    "buatkan",
    "halo",
    "hai",
    "selamat",
    "pagi",
    "siang",
    "sore",
    "malam",
];

fn is_conversational_filler(tok: &str) -> bool {
    CONVERSATIONAL_FILLER.contains(&tok)
}

fn token_is_tech_signal(raw_tok: &str) -> bool {
    let tok = raw_tok.trim_matches(|c: char| {
        matches!(
            c,
            ',' | '.' | ';' | ':' | '!' | '?' | '(' | ')' | '[' | ']' | '"' | '\''
        )
    });
    if tok.is_empty() {
        return false;
    }
    let is_cli_flag = tok.starts_with("--")
        && tok.len() >= 4
        && tok[2..]
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-');
    let is_path = tok.contains('/') && tok.split('/').filter(|s| !s.is_empty()).count() >= 2;
    let is_snake = tok.contains('_') && tok.len() >= 4 && tok.chars().any(char::is_alphabetic);
    let is_camel =
        tok.chars().skip(1).any(char::is_uppercase) && tok.chars().any(char::is_lowercase);
    let is_mixed_alnum = tok.len() >= 3
        && tok.chars().any(|c| c.is_ascii_alphabetic())
        && tok.chars().any(|c| c.is_ascii_digit());
    is_cli_flag || is_path || is_snake || is_camel || is_mixed_alnum
}

fn has_strong_tech_signal(text: &str) -> bool {
    if text.contains("http://")
        || text.contains("https://")
        || text.contains("::")
        || text.contains('`')
    {
        return true;
    }
    text.split_whitespace().any(token_is_tech_signal)
}

/// Extracts substantive (non-filler, non-pure-digit, >= 3 char) lowercase tokens from `text`.
pub fn extract_substantive_tokens(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for raw in text.split(|c: char| !c.is_alphanumeric() && c != '_') {
        if raw.chars().count() < 3 {
            continue;
        }
        if raw.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let low = raw.to_ascii_lowercase();
        if !is_conversational_filler(&low) && !out.iter().any(|existing| existing == &low) {
            out.push(low);
        }
    }
    out
}

/// Evaluates whether a cleaned prompt (already stripped of `<system-reminder>`) should run Recall.
pub fn evaluate_prompt_query(cleaned_prompt: &str) -> PromptGateDecision {
    let trimmed = cleaned_prompt.trim();
    if trimmed.is_empty() {
        return PromptGateDecision::Empty;
    }

    let collapsed_lower: String = trimmed
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    if WRAPPER_PREFIXES
        .iter()
        .any(|prefix| collapsed_lower.starts_with(prefix))
    {
        return PromptGateDecision::Skip;
    }

    // Strip leading `/slash-command` tokens so `/compact` skips, while `/diagnosing-bugs chart...`
    // searches only the substantive body after the command name.
    let mut rest = trimmed;
    while rest.starts_with('/') {
        let Some(ws_idx) = rest.find(char::is_whitespace) else {
            return PromptGateDecision::Skip;
        };
        rest = rest[ws_idx..].trim_start();
        if rest.is_empty() {
            return PromptGateDecision::Skip;
        }
    }

    let bounded: String = rest.chars().take(300).collect();
    // Check strong technical signals before length floor so short identifiers (`pg16`, `--cwd`, `` `db` ``) pass.
    if has_strong_tech_signal(&bounded) {
        return PromptGateDecision::Allow(bounded);
    }

    if bounded.chars().count() < 6 {
        return PromptGateDecision::Skip;
    }

    let substantive = extract_substantive_tokens(&bounded);
    if substantive.is_empty() || !crate::db::has_meaningful_fts_tokens(&bounded) {
        return PromptGateDecision::Skip;
    }

    PromptGateDecision::Allow(bounded)
}

fn prompt_recall_keeps_hit(
    exp: &SearchExplain,
    hit: &MemoryHit,
    substantive_tokens: Option<&[String]>,
    has_vector: bool,
) -> bool {
    if !has_vector {
        let rank_ok =
            exp.fts_rank.is_some_and(|r| r <= 5) || exp.trigram_rank.is_some_and(|r| r <= 3);
        if !rank_ok {
            return false;
        }
        // In vectorless mode, require at least one substantive query token to appear in the hit's
        // title, summary, tags, or files so incidental filler/digit matches never leak through.
        if let Some(tokens) = substantive_tokens {
            if tokens.is_empty() {
                return false;
            }
            let haystack = format!(
                "{} {} {} {}",
                hit.title,
                hit.summary,
                hit.tags.join(" "),
                hit.files.join(" ")
            )
            .to_ascii_lowercase();
            return tokens.iter().any(|tok| haystack.contains(tok));
        }
        return true;
    }
    let sig = exp.model_sig.as_deref().unwrap_or("");
    let (pure_knn_max, hybrid_knn_max, top_fts_knn_max) = if sig.starts_with("local_onnx:") {
        (0.66, 0.74, 0.78)
    } else {
        (0.36, 0.42, 0.50)
    };
    let max_dist = match (exp.fts_rank, exp.trigram_rank) {
        (Some(1), _) => top_fts_knn_max,
        (Some(_), _) | (None, Some(_)) => hybrid_knn_max,
        (None, None) => pure_knn_max,
    };
    exp.knn_distance.is_some_and(|d| d <= max_dist)
}

/// Filters prompt-hook recall hits using model-calibrated KNN distance cutoffs (when vectorized)
/// or rank-bounded substantive lexical overlap (when vectorless), stripping `pin_boost`.
pub fn filter_prompt_recall_hits(
    hits: Vec<MemoryHit>,
    query: &str,
    has_vector: bool,
) -> Vec<MemoryHit> {
    let substantive = (!query.trim().is_empty()).then(|| extract_substantive_tokens(query));
    let mut filtered = Vec::new();
    for mut hit in hits {
        let Some(exp) = hit.explain.take() else {
            continue;
        };
        if prompt_recall_keeps_hit(&exp, &hit, substantive.as_deref(), has_vector) {
            hit.score -= exp.pin_boost;
            filtered.push(hit);
        }
    }
    filtered.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| b.updated_at.cmp(&a.updated_at))
            .then_with(|| a.id.cmp(&b.id))
    });
    filtered.truncate(3);
    filtered
}
