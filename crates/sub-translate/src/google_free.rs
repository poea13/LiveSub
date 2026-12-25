use crate::{normalize_lang, percent_encode, same_language, TranslationCache, Translator};
use serde_json::Value;

const GOOGLE_ANDROID_UA: &str =
    "AndroidTranslate/5.3.0.RC02.130475354-53000263 5.1 phone TRANSLATE_OPM5_TEST_1";

pub struct GoogleFreeTranslator {
    cache: TranslationCache,
}

impl Default for GoogleFreeTranslator {
    fn default() -> Self {
        Self::new()
    }
}

impl GoogleFreeTranslator {
    pub fn new() -> Self {
        Self {
            cache: TranslationCache::new(128),
        }
    }

    fn fetch_json(&self, url: &str, user_agent: &str) -> Result<Value, String> {
        #[cfg(windows)]
        {
            let resp = crate::winhttp_client::http_request(
                "GET",
                url,
                &[("User-Agent", user_agent)],
                None,
                4_000,
            )?;
            if !(200..300).contains(&resp.status) {
                return Err(format!("http {}", resp.status));
            }
            serde_json::from_str(&resp.body)
                .map_err(|e| format!("json decode failed: {}", e))
        }
        #[cfg(not(windows))]
        {
            use std::time::Duration;
            let agent = ureq::AgentBuilder::new()
                .timeout_connect(Duration::from_millis(2_500))
                .timeout(Duration::from_millis(4_000))
                .build();
            let resp = agent
                .get(url)
                .set("User-Agent", user_agent)
                .call()
                .map_err(|e| format!("request failed: {}", e))?;
            resp.into_json()
                .map_err(|e| format!("json decode failed: {}", e))
        }
    }

    fn parse_google_array(json: &Value) -> String {
        let mut translated = String::new();
        if let Some(sentences) = json.get(0).and_then(Value::as_array) {
            for item in sentences {
                if let Some(piece) = item.get(0).and_then(Value::as_str) {
                    translated.push_str(piece);
                }
            }
        }
        translated.trim().to_string()
    }

    fn infer_mymemory_source_lang(text: &str, target_lang: &str) -> &'static str {
        let mut has_kana = false;
        let mut has_hangul = false;
        let mut has_cjk = false;
        for ch in text.chars() {
            let code = ch as u32;
            if (0x3040..=0x30FF).contains(&code) {
                has_kana = true;
            } else if (0xAC00..=0xD7AF).contains(&code) {
                has_hangul = true;
            } else if (0x4E00..=0x9FFF).contains(&code) {
                has_cjk = true;
            }
        }
        if has_kana {
            "ja"
        } else if has_hangul {
            "ko"
        } else if has_cjk {
            if target_lang.to_ascii_lowercase().starts_with("zh") {
                "ja"
            } else {
                "zh-CN"
            }
        } else {
            "en"
        }
    }
}

impl Translator for GoogleFreeTranslator {
    fn name(&self) -> &'static str {
        "google_free"
    }

    fn translate(
        &self,
        text: &str,
        source_lang: &str,
        target_lang: &str,
        _context: &[(String, String)],
    ) -> Result<String, String> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Ok(String::new());
        }
        if same_language(source_lang, target_lang) {
            return Ok(String::new());
        }

        let sl = normalize_lang(source_lang);
        let tl = normalize_lang(target_lang);
        let cache_key = format!("{}|{}|{}", sl, tl, trimmed);
        if let Some(hit) = self.cache.get(&cache_key) {
            return Ok(hit);
        }

        let q = percent_encode(trimmed);
        let p_sl = percent_encode(sl);
        let p_tl = percent_encode(tl);
        let mut errs = Vec::new();

        // Route 1: Google AndroidTranslate endpoint (client=at)
        let url_at = format!(
            "https://translate.google.com/translate_a/single?client=at&dt=t&sl={}&tl={}&q={}",
            p_sl, p_tl, q
        );
        match self.fetch_json(&url_at, GOOGLE_ANDROID_UA) {
            Ok(json) => {
                let res = Self::parse_google_array(&json);
                if !res.is_empty() {
                    self.cache.insert(cache_key, res.clone());
                    return Ok(res);
                }
                errs.push("google_at: empty".to_string());
            }
            Err(e) => errs.push(format!("google_at: {}", e)),
        }

        // Route 2: Google gtx fallback
        let url_gtx = format!(
            "https://translate.googleapis.com/translate_a/single?client=gtx&sl={}&tl={}&dt=t&q={}",
            p_sl, p_tl, q
        );
        match self.fetch_json(&url_gtx, "Mozilla/5.0 LiveSub/0.2") {
            Ok(json) => {
                let res = Self::parse_google_array(&json);
                if !res.is_empty() {
                    self.cache.insert(cache_key, res.clone());
                    return Ok(res);
                }
                errs.push("google_gtx: empty".to_string());
            }
            Err(e) => errs.push(format!("google_gtx: {}", e)),
        }

        // Route 3: MyMemory fallback
        let mm_sl = if sl == "auto" {
            Self::infer_mymemory_source_lang(trimmed, tl)
        } else {
            sl
        };
        let url_mm = format!(
            "https://api.mymemory.translated.net/get?q={}&langpair={}|{}",
            q,
            percent_encode(mm_sl),
            p_tl
        );
        match self.fetch_json(&url_mm, "Mozilla/5.0 LiveSub/0.2") {
            Ok(json) => {
                let res = json
                    .pointer("/responseData/translatedText")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if !res.is_empty() {
                    self.cache.insert(cache_key, res.clone());
                    return Ok(res);
                }
                errs.push("mymemory: empty".to_string());
            }
            Err(e) => errs.push(format!("mymemory: {}", e)),
        }

        Err(format!("all free translate routes failed ({})", errs.join("; ")))
    }
}
