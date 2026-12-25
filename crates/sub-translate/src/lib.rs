#[cfg(feature = "http")]
pub mod batch_llm;
#[cfg(feature = "http")]
pub mod google_free;
#[cfg(feature = "http")]
pub mod openai_compat;
#[cfg(all(feature = "http", windows))]
pub mod winhttp_client;

#[cfg(feature = "http")]
pub use batch_llm::{
    ensure_ollama_running, is_suspicious_duplicate, is_untranslated_foreign,
    parse_numbered_translations, probe_ollama_models, strip_leaked_prefix, OllamaBatchTranslator,
    OpenAiBatchTranslator, DEFAULT_OLLAMA_MODEL, DEFAULT_OLLAMA_URL,
};

use std::collections::VecDeque;
use std::sync::Mutex;

pub trait Translator: Send + Sync {
    fn name(&self) -> &'static str;
    fn translate(
        &self,
        text: &str,
        source_lang: &str,
        target_lang: &str,
        context: &[(String, String)],
    ) -> Result<String, String>;
}

pub struct NoopTranslator;

impl Translator for NoopTranslator {
    fn name(&self) -> &'static str {
        "none"
    }

    fn translate(
        &self,
        _text: &str,
        _source_lang: &str,
        _target_lang: &str,
        _context: &[(String, String)],
    ) -> Result<String, String> {
        Ok(String::new())
    }
}

pub fn normalize_lang(code: &str) -> &str {
    match code.trim().to_ascii_lowercase().as_str() {
        "" | "auto" => "auto",
        "zh" | "zh-cn" | "zh-hans" | "cmn" => "zh-CN",
        "zh-tw" | "zh-hant" | "yue" => "zh-TW",
        "en" | "en-us" | "en-gb" => "en",
        "ja" | "jp" => "ja",
        "ko" | "kr" => "ko",
        other => {
            if other.starts_with("zh") {
                "zh-CN"
            } else if other.starts_with("en") {
                "en"
            } else if other.starts_with("ja") {
                "ja"
            } else if other.starts_with("ko") {
                "ko"
            } else {
                "auto"
            }
        }
    }
}

pub fn same_language(source: &str, target: &str) -> bool {
    let s = normalize_lang(source);
    let t = normalize_lang(target);
    if s == "auto" || t == "auto" {
        return false;
    }
    s.eq_ignore_ascii_case(t)
}

pub fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                out.push('%');
                out.push(hex_upper(b >> 4));
                out.push(hex_upper(b & 0x0F));
            }
        }
    }
    out
}

fn hex_upper(n: u8) -> char {
    match n {
        0..=9 => (b'0' + n) as char,
        10..=15 => (b'A' + (n - 10)) as char,
        _ => '0',
    }
}

pub fn strip_thinking_tags(raw: &str) -> String {
    let mut s = raw.to_string();
    for (open, close) in [("<think>", "</think>"), ("<thought>", "</thought>")] {
        loop {
            let Some(start) = s.find(open) else { break };
            if let Some(rel_end) = s[start + open.len()..].find(close) {
                let end = start + open.len() + rel_end + close.len();
                s.replace_range(start..end, "");
            } else {
                s.truncate(start);
                break;
            }
        }
    }
    s.trim().to_string()
}

pub struct TranslationCache {
    capacity: usize,
    entries: Mutex<VecDeque<(String, String)>>,
}

impl TranslationCache {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(8),
            entries: Mutex::new(VecDeque::with_capacity(capacity.max(8))),
        }
    }

    pub fn get(&self, key: &str) -> Option<String> {
        let guard = self.entries.lock().ok()?;
        guard.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v.clone())
    }

    pub fn insert(&self, key: String, value: String) {
        if let Ok(mut guard) = self.entries.lock() {
            if guard.len() >= self.capacity {
                guard.pop_front();
            }
            guard.push_back((key, value));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_think_and_thought_blocks() {
        assert_eq!(strip_thinking_tags("<think>internal</think>你好世界"), "你好世界");
        assert_eq!(strip_thinking_tags("<thought>\nplan\n</thought>\n测试"), "测试");
    }

    #[test]
    fn percent_encode_basic() {
        assert_eq!(percent_encode("Hello world!"), "Hello%20world%21");
    }

    #[test]
    fn same_lang_detection() {
        assert!(same_language("zh", "zh-CN"));
        assert!(!same_language("en", "zh"));
        assert!(!same_language("auto", "zh"));
    }
}
