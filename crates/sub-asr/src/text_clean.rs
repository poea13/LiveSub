//! Clean SenseVoice special control tokens (e.g. `<|zh|>`, `<|NEUTRAL|>`, `<|Speech|>`).

pub fn clean_sensevoice_text(raw: &str, reported_lang: &str) -> (String, String) {
    let mut lang = reported_lang
        .trim()
        .trim_start_matches("<|")
        .trim_end_matches("|>")
        .to_lowercase();

    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;

    while let Some(start) = rest.find("<|") {
        out.push_str(&rest[..start]);
        let after_open = &rest[start + 2..];
        if let Some(end) = after_open.find("|>") {
            let tag = &after_open[..end];
            if lang.is_empty() && is_lang_tag(tag) {
                lang = tag.to_lowercase();
            }
            rest = &after_open[end + 2..];
        } else {
            out.push_str(&rest[start..]);
            rest = "";
            break;
        }
    }
    out.push_str(rest);

    let cleaned = collapse_whitespace(&out);
    if is_noise_only(&cleaned) {
        return (String::new(), lang);
    }

    (cleaned, lang)
}

fn is_lang_tag(tag: &str) -> bool {
    matches!(
        tag.to_ascii_lowercase().as_str(),
        "zh" | "en" | "ja" | "ko" | "yue" | "nospeech"
    )
}

fn collapse_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = true;
    for ch in s.chars() {
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    out.trim().to_string()
}

fn is_noise_only(s: &str) -> bool {
    if s.is_empty() {
        return true;
    }
    s.chars().all(|c| {
        c.is_whitespace()
            || matches!(
                c,
                '.' | ',' | '!' | '?' | '。' | '，' | '！' | '？' | '、' | '…' | '-' | '~'
            )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_tags_and_extract_lang() {
        let (text, lang) =
            clean_sensevoice_text("<|en|><|NEUTRAL|><|Speech|><|withitn|>Hello   world!", "");
        assert_eq!(text, "Hello world!");
        assert_eq!(lang, "en");
    }

    #[test]
    fn prefer_reported_lang_and_drop_punctuation_only() {
        let (text, lang) = clean_sensevoice_text("<|zh|>。", "<|zh|>");
        assert!(text.is_empty());
        assert_eq!(lang, "zh");
    }
}
