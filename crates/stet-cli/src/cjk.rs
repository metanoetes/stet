//! Offline CJK phrase segmentation, tone-marked pinyin + sandhi, and 3-tier gloss lookup
//! for `stet serve` (`POST /api/stet-cjk`), mirroring `plugins/dsh-cjk/host/cjk-lexicon.js`.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const MAX_MATCH_LEN: usize = 8;
const MAX_ANNOTATE_TEXTS: usize = 128;
const MAX_ANNOTATE_TEXT_LEN: usize = 8192;
const MAX_WORD_RUNES: usize = 16;

#[derive(Debug, Default, Deserialize)]
struct RawLexicon {
    #[serde(default)]
    overrides: HashMap<String, Vec<String>>,
    #[serde(default, rename = "pinyinOverrides")]
    pinyin_overrides: HashMap<String, Vec<String>>,
    #[serde(default)]
    t2s: HashMap<char, char>,
    #[serde(default)]
    words: HashMap<String, Vec<String>>,
    #[serde(default)]
    chars: HashMap<String, (Vec<String>, Vec<String>)>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct UserOverrideEntry {
    #[serde(default)]
    pinyin: Option<String>,
    #[serde(default)]
    gloss: String,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    updated_at: Option<u64>,
    #[serde(default)]
    created_at: Option<u64>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct UserEntriesFile {
    #[serde(default = "default_version")]
    version: u32,
    #[serde(default)]
    entries: BTreeMap<String, UserOverrideEntry>,
}

fn default_version() -> u32 {
    1
}

#[derive(Debug, Serialize)]
struct AnnotatedSpan {
    start: usize,
    end: usize,
    word: String,
    pinyin: Option<String>,
    #[serde(rename = "charPinyin")]
    char_pinyin: Vec<String>,
    gloss: Option<String>,
    source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<String>,
}

#[derive(Debug, Serialize)]
struct AnnotatedTextResult {
    spans: Vec<AnnotatedSpan>,
    #[serde(rename = "pinyinPerChar")]
    pinyin_per_char: Vec<String>,
}

#[derive(Debug, Serialize)]
struct CharInfo {
    pinyin: Vec<String>,
    english: Vec<String>,
}

static BASE_LEXICON: OnceLock<RawLexicon> = OnceLock::new();
static USER_IO_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

pub fn is_cjk_char(ch: char) -> bool {
    let cp = ch as u32;
    (0x3400..=0x4DBF).contains(&cp)
        || (0x4E00..=0x9FFF).contains(&cp)
        || (0xF900..=0xFAFF).contains(&cp)
        || (0x20000..=0x2FA1F).contains(&cp)
}

pub fn has_cjk(text: &str) -> bool {
    text.chars().any(is_cjk_char)
}

fn tone_of_syllable(syll: &str) -> Option<u8> {
    if syll.is_empty() {
        return None;
    }
    for ch in syll.chars() {
        if let Some(d) = ch.to_digit(10) {
            if (1..=5).contains(&d) {
                return Some(if d == 5 { 0 } else { d as u8 });
            }
        }
    }
    for ch in syll.chars() {
        match ch {
            'ā' | 'ē' | 'ī' | 'ō' | 'ū' | 'ǖ' | 'Ā' | 'Ē' | 'Ī' | 'Ō' | 'Ū' | 'Ǖ' => {
                return Some(1);
            }
            'á' | 'é' | 'í' | 'ó' | 'ú' | 'ǘ' | 'Á' | 'É' | 'Í' | 'Ó' | 'Ú' | 'Ǘ' => {
                return Some(2);
            }
            'ǎ' | 'ě' | 'ǐ' | 'ǒ' | 'ǔ' | 'ǚ' | 'Ǎ' | 'Ě' | 'Ǐ' | 'Ǒ' | 'Ǔ' | 'Ǚ' => {
                return Some(3);
            }
            'à' | 'è' | 'ì' | 'ò' | 'ù' | 'ǜ' | 'À' | 'È' | 'Ì' | 'Ò' | 'Ù' | 'Ǜ' => {
                return Some(4);
            }
            _ => {}
        }
    }
    if syll.chars().any(|c| "aeiouüAEIOUÜ".contains(c)) {
        return Some(0);
    }
    None
}

fn flip_t3_to_t2(syll: &str) -> String {
    syll.chars()
        .map(|c| match c {
            'ǎ' => 'á',
            'ě' => 'é',
            'ǐ' => 'í',
            'ǒ' => 'ó',
            'ǔ' => 'ú',
            'ǚ' => 'ǘ',
            'Ǎ' => 'Á',
            'Ě' => 'É',
            'Ǐ' => 'Í',
            'Ǒ' => 'Ó',
            'Ǔ' => 'Ú',
            'Ǚ' => 'Ǘ',
            other => other,
        })
        .collect()
}

fn apply_tone_sandhi(runes: &[char], syllables: &[String]) -> Vec<String> {
    let mut out = syllables.to_vec();
    if out.len() >= 2 {
        for i in 0..(out.len() - 1) {
            if !out[i].is_empty()
                && tone_of_syllable(&out[i]) == Some(3)
                && !out[i + 1].is_empty()
                && tone_of_syllable(&out[i + 1]) == Some(3)
            {
                out[i] = flip_t3_to_t2(&out[i]);
            }
        }
    }
    for i in 0..out.len() {
        if out[i] == "bù" && runes.get(i).copied() == Some('不') {
            let mut j = i + 1;
            while j < out.len() && out[j].is_empty() {
                j += 1;
            }
            if j < out.len() && tone_of_syllable(&out[j]) == Some(4) {
                out[i] = "bú".to_owned();
            }
        }
    }
    out
}

fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn user_data_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("STET_CJK_DATA_DIR") {
        let trimmed = dir.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    home_dir().join(".stet")
}

fn locate_lexicon_path() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("STET_CJK_LEXICON") {
        let pb = PathBuf::from(p.trim());
        if pb.is_file() {
            return Some(pb);
        }
    }
    let mut candidates = vec![
        user_data_dir().join("cjk-lexicon.json.gz"),
        PathBuf::from("plugins/dsh-cjk/data/cjk-lexicon.json.gz"),
    ];
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("cjk-lexicon.json.gz"));
            candidates.push(dir.join("../share/stet/cjk-lexicon.json.gz"));
            if let Some(repo) = dir.parent().and_then(Path::parent) {
                candidates.push(repo.join("plugins/dsh-cjk/data/cjk-lexicon.json.gz"));
            }
        }
    }
    candidates.into_iter().find(|p| p.is_file())
}

fn load_lexicon_from_disk() -> RawLexicon {
    let Some(path) = locate_lexicon_path() else {
        return RawLexicon::default();
    };
    let raw_bytes = if path.extension().and_then(|e| e.to_str()) == Some("gz") {
        match Command::new("gzip").arg("-dc").arg(&path).output() {
            Ok(out) if out.status.success() => out.stdout,
            _ => return RawLexicon::default(),
        }
    } else {
        match fs::read(&path) {
            Ok(b) => b,
            Err(_) => return RawLexicon::default(),
        }
    };
    serde_json::from_slice::<RawLexicon>(&raw_bytes).unwrap_or_default()
}

fn base_lexicon() -> &'static RawLexicon {
    BASE_LEXICON.get_or_init(load_lexicon_from_disk)
}

fn load_user_entries(path: &Path) -> BTreeMap<String, UserOverrideEntry> {
    let Ok(raw) = fs::read_to_string(path) else {
        return BTreeMap::new();
    };
    serde_json::from_str::<UserEntriesFile>(&raw)
        .map(|f| f.entries)
        .unwrap_or_default()
}

fn write_user_entries_atomic(
    path: &Path,
    entries: BTreeMap<String, UserOverrideEntry>,
) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| "invalid user lexicon path".to_owned())?;
    fs::create_dir_all(parent).map_err(|e| format!("create dir failed: {e}"))?;
    let mut rand_bytes = [0u8; 8];
    let _ = getrandom::fill(&mut rand_bytes);
    let tmp = parent.join(format!(".cjk-{}.tmp", hex::encode(rand_bytes)));
    let body = serde_json::to_string_pretty(&UserEntriesFile {
        version: 1,
        entries,
    })
    .map_err(|e| format!("serialize failed: {e}"))?;
    fs::write(&tmp, format!("{body}\n")).map_err(|e| format!("write tmp failed: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
    }
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("atomic rename failed: {e}"));
    }
    Ok(())
}

fn to_simplified(lex: &RawLexicon, s: &str) -> String {
    s.chars()
        .map(|c| lex.t2s.get(&c).copied().unwrap_or(c))
        .collect()
}

fn lookup_char(lex: &RawLexicon, ch: char) -> CharInfo {
    let key = ch.to_string();
    if let Some((py, en)) = lex.chars.get(&key) {
        return CharInfo {
            pinyin: py.clone(),
            english: en.clone(),
        };
    }
    if let Some(&simp) = lex.t2s.get(&ch) {
        let skey = simp.to_string();
        if let Some((py, en)) = lex.chars.get(&skey) {
            return CharInfo {
                pinyin: py.clone(),
                english: en.clone(),
            };
        }
    }
    CharInfo {
        pinyin: Vec::new(),
        english: Vec::new(),
    }
}

fn annotate_one(
    lex: &RawLexicon,
    personal: &BTreeMap<String, UserOverrideEntry>,
    llm_cache: &BTreeMap<String, UserOverrideEntry>,
    text: &str,
    chars_out: &mut BTreeMap<String, CharInfo>,
) -> AnnotatedTextResult {
    if !has_cjk(text) {
        return AnnotatedTextResult {
            spans: Vec::new(),
            pinyin_per_char: Vec::new(),
        };
    }

    let runes: Vec<char> = text.chars().collect();
    let n = runes.len();
    let mut spans: Vec<AnnotatedSpan> = Vec::new();
    let mut raw_pinyin: Vec<String> = vec![String::new(); n];

    // Pass 1: Deterministic longest-match segmentation (Tiers 1 & 2 ONLY).
    let mut i = 0;
    while i < n {
        if !is_cjk_char(runes[i]) {
            i += 1;
            continue;
        }
        let mut matched = false;
        let max_len = (n - i).min(MAX_MATCH_LEN);
        for len in (1..=max_len).rev() {
            if !runes[i..(i + len)].iter().all(|&c| is_cjk_char(c)) {
                continue;
            }
            let phrase: String = runes[i..(i + len)].iter().collect();
            let simp = to_simplified(lex, &phrase);

            if let Some(p) = personal.get(&phrase).or_else(|| personal.get(&simp)) {
                if !p.gloss.is_empty() {
                    spans.push(AnnotatedSpan {
                        start: i,
                        end: i + len,
                        word: phrase,
                        pinyin: p.pinyin.clone(),
                        char_pinyin: Vec::new(),
                        gloss: Some(p.gloss.clone()),
                        source: "personal".to_owned(),
                        model: None,
                    });
                    i += len;
                    matched = true;
                    break;
                }
            }

            if let Some(ov) = lex
                .overrides
                .get(&phrase)
                .or_else(|| lex.overrides.get(&simp))
            {
                spans.push(AnnotatedSpan {
                    start: i,
                    end: i + len,
                    word: phrase,
                    pinyin: ov.first().cloned().filter(|s| !s.is_empty()),
                    char_pinyin: Vec::new(),
                    gloss: ov.get(1).cloned().filter(|s| !s.is_empty()),
                    source: "classical-override".to_owned(),
                    model: None,
                });
                i += len;
                matched = true;
                break;
            }

            if len >= 2 {
                if let Some(w) = lex.words.get(&phrase).or_else(|| lex.words.get(&simp)) {
                    spans.push(AnnotatedSpan {
                        start: i,
                        end: i + len,
                        word: phrase,
                        pinyin: w.first().cloned().filter(|s| !s.is_empty()),
                        char_pinyin: Vec::new(),
                        gloss: w.get(1).cloned().filter(|s| !s.is_empty()),
                        source: "CC-CEDICT".to_owned(),
                        model: None,
                    });
                    i += len;
                    matched = true;
                    break;
                }
            }
        }

        if !matched {
            let word = runes[i].to_string();
            let simp = to_simplified(lex, &word);
            let cached = llm_cache.get(&word).or_else(|| llm_cache.get(&simp));
            let has_cached = cached.is_some_and(|c| !c.gloss.is_empty());
            spans.push(AnnotatedSpan {
                start: i,
                end: i + 1,
                word,
                pinyin: cached.and_then(|c| c.pinyin.clone()),
                char_pinyin: Vec::new(),
                gloss: cached.map(|c| c.gloss.clone()).filter(|s| !s.is_empty()),
                source: if has_cached {
                    "llm".to_owned()
                } else {
                    "char".to_owned()
                },
                model: cached.and_then(|c| c.model.clone()),
            });
            i += 1;
        }
    }

    // Pass 2a: classical pinyin overrides
    let mut p = 0;
    while p < n {
        if !is_cjk_char(runes[p]) {
            p += 1;
            continue;
        }
        let mut hit = false;
        let max_len = (n - p).min(MAX_MATCH_LEN);
        for len in (2..=max_len).rev() {
            if !runes[p..(p + len)].iter().all(|&c| is_cjk_char(c)) {
                continue;
            }
            let phrase: String = runes[p..(p + len)].iter().collect();
            let simp = to_simplified(lex, &phrase);
            if let Some(py_list) = lex
                .pinyin_overrides
                .get(&phrase)
                .or_else(|| lex.pinyin_overrides.get(&simp))
            {
                if py_list.len() == len {
                    raw_pinyin[p..(p + len)].clone_from_slice(&py_list[..len]);
                    p += len;
                    hit = true;
                    break;
                }
            }
        }
        if !hit {
            p += 1;
        }
    }

    // Pass 2b: word span pinyin
    for span in &spans {
        let len = span.end - span.start;
        if let Some(py) = &span.pinyin {
            let parts: Vec<&str> = py.split_whitespace().collect();
            if parts.len() == len {
                for (k, part) in parts.into_iter().enumerate() {
                    if raw_pinyin[span.start + k].is_empty() {
                        raw_pinyin[span.start + k] = part.to_owned();
                    }
                }
            }
        }
    }

    // Pass 2c: per-char fallback + char info collection
    for k in 0..n {
        if !is_cjk_char(runes[k]) {
            continue;
        }
        let ch = runes[k];
        let key = ch.to_string();
        let info = chars_out.entry(key).or_insert_with(|| lookup_char(lex, ch));
        if raw_pinyin[k].is_empty() {
            if let Some(first_py) = info.pinyin.first() {
                raw_pinyin[k] = first_py.clone();
            }
        }
    }

    // Pass 3: tone sandhi
    let pinyin_per_char = apply_tone_sandhi(&runes, &raw_pinyin);
    for span in &mut spans {
        let slice = pinyin_per_char[span.start..span.end].to_vec();
        if span.pinyin.is_none() && slice.iter().all(|s| !s.is_empty()) {
            span.pinyin = Some(slice.join(" "));
        }
        span.char_pinyin = slice;
    }

    AnnotatedTextResult {
        spans,
        pinyin_per_char,
    }
}

pub fn dispatch_cjk_rpc(method: &str, params: &Value) -> Result<Value, Value> {
    let lex = base_lexicon();
    let dir = user_data_dir();
    let personal_path = dir.join("cjk-overrides.json");
    let llm_path = dir.join("cjk-llm-cache.json");

    match method {
        "annotate" => {
            let Some(arr) = params.get("texts").and_then(Value::as_array) else {
                return Err(
                    json!({"code": "invalid_params", "message": "params.texts must be an array of strings"}),
                );
            };
            if arr.len() > MAX_ANNOTATE_TEXTS {
                return Err(
                    json!({"code": "invalid_params", "message": "params.texts exceeds max batch size"}),
                );
            }
            let personal = load_user_entries(&personal_path);
            let llm_cache = load_user_entries(&llm_path);
            let mut chars_out: BTreeMap<String, CharInfo> = BTreeMap::new();
            let mut results: Vec<AnnotatedTextResult> = Vec::with_capacity(arr.len());
            for item in arr {
                let Some(s) = item.as_str() else {
                    return Err(
                        json!({"code": "invalid_params", "message": "every entry in params.texts must be a string"}),
                    );
                };
                let bounded: String = s.chars().take(MAX_ANNOTATE_TEXT_LEN).collect();
                results.push(annotate_one(
                    lex,
                    &personal,
                    &llm_cache,
                    &bounded,
                    &mut chars_out,
                ));
            }
            Ok(json!({ "results": results, "chars": chars_out }))
        }
        "gloss_fallback" => {
            let word = params
                .get("word")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let rune_count = word.chars().count();
            if rune_count == 0 || rune_count > MAX_WORD_RUNES || !has_cjk(word) {
                return Err(
                    json!({"code": "invalid_params", "message": "params.word must be a valid CJK phrase"}),
                );
            }
            let simp = to_simplified(lex, word);
            let personal = load_user_entries(&personal_path);
            if let Some(p) = personal.get(word).or_else(|| personal.get(&simp)) {
                if !p.gloss.is_empty() {
                    return Ok(json!({
                        "available": true,
                        "cached": true,
                        "word": word,
                        "pinyin": p.pinyin,
                        "gloss": p.gloss,
                        "source": "personal",
                    }));
                }
            }
            if let Some(ov) = lex.overrides.get(word).or_else(|| lex.overrides.get(&simp)) {
                return Ok(json!({
                    "available": true,
                    "cached": true,
                    "word": word,
                    "pinyin": ov.first(),
                    "gloss": ov.get(1),
                    "source": "classical-override",
                }));
            }
            if let Some(w) = lex.words.get(word).or_else(|| lex.words.get(&simp)) {
                return Ok(json!({
                    "available": true,
                    "cached": true,
                    "word": word,
                    "pinyin": w.first(),
                    "gloss": w.get(1),
                    "source": "CC-CEDICT",
                }));
            }
            let llm_cache = load_user_entries(&llm_path);
            if let Some(c) = llm_cache.get(word).or_else(|| llm_cache.get(&simp)) {
                if !c.gloss.is_empty() {
                    return Ok(json!({
                        "available": true,
                        "cached": true,
                        "word": word,
                        "pinyin": c.pinyin,
                        "gloss": c.gloss,
                        "source": "llm",
                        "model": c.model,
                    }));
                }
            }
            Ok(json!({
                "available": false,
                "reason": "fallback_unconfigured",
            }))
        }
        "pin_override" => {
            let word = params
                .get("word")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let gloss = params
                .get("gloss")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let pinyin = params
                .get("pinyin")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if word.is_empty() || !has_cjk(word) || word.chars().count() > MAX_WORD_RUNES {
                return Err(json!({"code": "invalid_params", "message": "invalid word"}));
            }
            if gloss.is_empty() || gloss.chars().count() > 240 {
                return Err(json!({"code": "invalid_params", "message": "invalid gloss"}));
            }
            let lock = USER_IO_LOCK.get_or_init(|| Mutex::new(()));
            let _guard = lock
                .lock()
                .map_err(|_| json!({"code": "internal", "message": "lock poisoned"}))?;
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            let mut personal = load_user_entries(&personal_path);
            let py_opt = if pinyin.is_empty() {
                None
            } else {
                Some(pinyin.chars().take(120).collect::<String>())
            };
            personal.insert(
                word.to_owned(),
                UserOverrideEntry {
                    pinyin: py_opt.clone(),
                    gloss: gloss.to_owned(),
                    source: Some("personal".to_owned()),
                    model: None,
                    updated_at: Some(now),
                    created_at: None,
                },
            );
            write_user_entries_atomic(&personal_path, personal)
                .map_err(|m| json!({"code": "io", "message": m}))?;
            // Evict any stale LLM fallback entry for this phrase (matching dsh-cjk host semantics).
            let simp = to_simplified(lex, word);
            let mut llm_cache = load_user_entries(&llm_path);
            if llm_cache.remove(word).is_some() | llm_cache.remove(&simp).is_some() {
                write_user_entries_atomic(&llm_path, llm_cache)
                    .map_err(|m| json!({"code": "io", "message": m}))?;
            }
            Ok(json!({
                "word": word,
                "pinyin": py_opt,
                "gloss": gloss,
                "source": "personal",
            }))
        }
        "clear_fallback" => {
            let word = params
                .get("word")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if word.is_empty() || word.chars().count() > MAX_WORD_RUNES {
                return Err(json!({"code": "invalid_params", "message": "word is required"}));
            }
            let scope = params.get("scope").and_then(Value::as_str).unwrap_or("llm");
            let lock = USER_IO_LOCK.get_or_init(|| Mutex::new(()));
            let _guard = lock
                .lock()
                .map_err(|_| json!({"code": "internal", "message": "lock poisoned"}))?;
            let target = if scope == "personal" {
                &personal_path
            } else {
                &llm_path
            };
            let mut entries = load_user_entries(target);
            let simp = to_simplified(lex, word);
            let removed = entries.remove(word).is_some() | entries.remove(&simp).is_some();
            if removed {
                write_user_entries_atomic(target, entries)
                    .map_err(|m| json!({"code": "io", "message": m}))?;
            }
            Ok(json!({ "word": word, "scope": scope, "removed": removed }))
        }
        other => Err(
            json!({"code": "unknown_method", "message": format!("unknown CJK method `{other}`")}),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tone_sandhi_and_cjk_detection_work() {
        assert!(is_cjk_char('道'));
        assert!(has_cjk("Hello 世界"));
        assert!(!has_cjk("Hello world"));

        let s1 = apply_tone_sandhi(&['你', '好'], &["nǐ".into(), "hǎo".into()]);
        assert_eq!(s1, vec!["ní", "hǎo"]);

        let s2 = apply_tone_sandhi(&['不', '是'], &["bù".into(), "shì".into()]);
        assert_eq!(s2, vec!["bú", "shì"]);

        let s3 = apply_tone_sandhi(&['不', '知'], &["bù".into(), "zhī".into()]);
        assert_eq!(s3, vec!["bù", "zhī"]);
    }

    #[test]
    fn annotate_segments_classical_overrides_and_cedict_with_t2s() {
        let mut lex = RawLexicon::default();
        lex.overrides.insert(
            "大学之道".into(),
            vec![
                "dà xué zhī dào".into(),
                "The way of the Great Learning".into(),
            ],
        );
        lex.words.insert(
            "道德".into(),
            vec!["dào dé".into(), "virtue; morality".into()],
        );
        lex.t2s.insert('學', '学');
        lex.chars.insert(
            "学".into(),
            (
                vec!["xué".into()],
                vec!["to learn".into(), "to study".into()],
            ),
        );
        lex.chars
            .insert("大".into(), (vec!["dà".into()], vec!["great".into()]));
        lex.chars
            .insert("之".into(), (vec!["zhī".into()], vec!["of".into()]));
        lex.chars
            .insert("道".into(), (vec!["dào".into()], vec!["the Way".into()]));
        lex.chars
            .insert("德".into(), (vec!["dé".into()], vec!["virtue".into()]));

        let personal = BTreeMap::new();
        let llm_cache = BTreeMap::new();
        let mut chars_out = BTreeMap::new();
        let res = annotate_one(
            &lex,
            &personal,
            &llm_cache,
            "大學之道與道德",
            &mut chars_out,
        );
        let words: Vec<&str> = res.spans.iter().map(|s| s.word.as_str()).collect();
        assert_eq!(words, vec!["大學之道", "與", "道德"]);
        assert_eq!(res.spans[0].source, "classical-override");
        assert_eq!(res.spans[2].source, "CC-CEDICT");
        assert!(chars_out.contains_key("學"));
    }

    #[test]
    fn pin_override_evicts_stale_llm_cache_entry() {
        let dir = tempfile::tempdir().unwrap();
        let llm_path = dir.path().join("cjk-llm-cache.json");
        let personal_path = dir.path().join("cjk-overrides.json");
        let mut seeded = BTreeMap::new();
        seeded.insert(
            "無為".to_owned(),
            UserOverrideEntry {
                pinyin: Some("wú wéi".into()),
                gloss: "stale llm gloss".into(),
                source: Some("llm".into()),
                model: Some("test-model".into()),
                updated_at: Some(1),
                created_at: Some(1),
            },
        );
        write_user_entries_atomic(&llm_path, seeded).unwrap();

        let prev = std::env::var_os("STET_CJK_DATA_DIR");
        std::env::set_var("STET_CJK_DATA_DIR", dir.path());
        let res = dispatch_cjk_rpc(
            "pin_override",
            &json!({ "word": "無為", "pinyin": "wú wéi", "gloss": "effortless action" }),
        );
        match prev {
            Some(v) => std::env::set_var("STET_CJK_DATA_DIR", v),
            None => std::env::remove_var("STET_CJK_DATA_DIR"),
        }

        let val = res.expect("pin_override succeeds");
        assert_eq!(val["source"], "personal");
        let personal = load_user_entries(&personal_path);
        assert_eq!(
            personal.get("無為").map(|e| e.gloss.as_str()),
            Some("effortless action")
        );
        let llm = load_user_entries(&llm_path);
        assert!(
            !llm.contains_key("無為"),
            "stale LLM cache entry must be evicted on pin_override"
        );
    }
}
