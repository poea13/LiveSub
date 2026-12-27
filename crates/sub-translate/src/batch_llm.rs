//! Context-aware batch subtitle translator using local Ollama (e.g. `gemma4:e2b`).
//! Designed for offline movie/series subtitling: runs *after* ASR releases the GPU,
//! preserves multi-language code-switching (English + Spanish + etc.), keeps 1:1 cue numbering,
//! and falls back to per-line translation for any missing index.

use crate::strip_thinking_tags;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::{Duration, Instant};
use sub_core::SubtitleEntry;

pub const DEFAULT_OLLAMA_URL: &str = "http://127.0.0.1:11434";
pub const DEFAULT_OLLAMA_MODEL: &str = "gemma4:e2b";

fn normalize_ollama_root(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    trimmed
        .strip_suffix("/v1")
        .unwrap_or(trimmed)
        .trim_end_matches('/')
        .to_string()
}

fn ollama_http_get(url: &str, timeout_ms: i32) -> Result<String, String> {
    #[cfg(windows)]
    {
        let resp = crate::winhttp_client::http_request("GET", url, &[], None, timeout_ms)?;
        if !(200..300).contains(&resp.status) {
            return Err(format!("ollama http {}: {}", resp.status, resp.body));
        }
        Ok(resp.body)
    }
    #[cfg(not(windows))]
    {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_millis(timeout_ms.max(500) as u64))
            .timeout(Duration::from_millis(timeout_ms.max(500) as u64))
            .build();
        let resp = agent
            .get(url)
            .call()
            .map_err(|e| format!("ollama GET error: {}", e))?;
        resp.into_string()
            .map_err(|e| format!("ollama GET read error: {}", e))
    }
}

fn ollama_http_post(url: &str, payload: &Value, timeout_ms: i32) -> Result<String, String> {
    let body_bytes =
        serde_json::to_vec(payload).map_err(|e| format!("ollama json encode error: {}", e))?;
    #[cfg(windows)]
    {
        let resp = crate::winhttp_client::http_request(
            "POST",
            url,
            &[("Content-Type", "application/json")],
            Some(&body_bytes),
            timeout_ms,
        )?;
        if !(200..300).contains(&resp.status) {
            return Err(format!("ollama http {}: {}", resp.status, resp.body));
        }
        Ok(resp.body)
    }
    #[cfg(not(windows))]
    {
        let _ = body_bytes;
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_millis(3_000))
            .timeout(Duration::from_millis(timeout_ms.max(1_000) as u64))
            .build();
        let resp = agent
            .post(url)
            .set("Content-Type", "application/json")
            .send_json(payload.clone())
            .map_err(|e| format!("ollama POST error: {}", e))?;
        resp.into_string()
            .map_err(|e| format!("ollama POST read error: {}", e))
    }
}

/// Probes installed model names from Ollama `/api/tags`.
pub fn probe_ollama_models(base_url: &str) -> Result<Vec<String>, String> {
    let root = normalize_ollama_root(base_url);
    let body = ollama_http_get(&format!("{}/api/tags", root), 800)?;
    let parsed: Value =
        serde_json::from_str(&body).map_err(|e| format!("ollama tags decode error: {}", e))?;
    let mut models = Vec::new();
    if let Some(arr) = parsed.get("models").and_then(Value::as_array) {
        for item in arr {
            if let Some(name) = item.get("name").and_then(Value::as_str) {
                models.push(name.to_string());
            }
        }
    }
    Ok(models)
}

/// Ensures Ollama is reachable; on Windows tries launching `ollama serve` silently if offline.
pub fn ensure_ollama_running(base_url: &str) -> Result<Vec<String>, String> {
    if let Ok(models) = probe_ollama_models(base_url) {
        return Ok(models);
    }

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = Command::new("ollama")
            .arg("serve")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut last_err = String::from("ollama unreachable");
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(500));
        match probe_ollama_models(base_url) {
            Ok(models) => return Ok(models),
            Err(e) => last_err = e,
        }
    }
    Err(format!("Ollama 未启动或无法连接: {}", last_err))
}

fn target_lang_label(code: &str) -> &'static str {
    match code.trim().to_ascii_lowercase().as_str() {
        "zh" | "zh-cn" | "zh-hans" => "简体中文",
        "zh-tw" | "zh-hant" => "繁體中文",
        "en" | "en-us" | "en-gb" => "英语",
        "ja" | "jp" => "日语",
        "ko" | "kr" => "韩语",
        "es" => "西班牙语",
        _ => "简体中文",
    }
}

fn clean_single_line(raw: &str) -> String {
    let mut s = strip_thinking_tags(raw);
    s = s.replace('\r', " ").replace('\n', " ");
    let mut trimmed = s.trim().to_string();
    for (open, close) in [('"', '"'), ('“', '”'), ('「', '」')] {
        if trimmed.len() >= 2 && trimmed.starts_with(open) && trimmed.ends_with(close) {
            trimmed = trimmed[open.len_utf8()..trimmed.len() - close.len_utf8()]
                .trim()
                .to_string();
        }
    }
    trimmed
}

fn normalize_cmp(s: &str) -> String {
    s.chars()
        .filter(|c| {
            !c.is_whitespace()
                && !c.is_ascii_punctuation()
                && !matches!(
                    c,
                    '，' | '。' | '！' | '？' | '；' | '：' | '、' | '…' | '“' | '”' | '‘' | '’'
                )
        })
        .flat_map(|c| c.to_lowercase())
        .collect()
}

/// Strips accidental numbering or context-example echoes like `[1] `, `2. `, or `- orig => `.
pub fn strip_leaked_prefix(raw: &str) -> String {
    let mut t = raw.trim();
    if let Some((_, after)) = t.split_once("=>") {
        if t.starts_with('-') || t.starts_with('•') {
            t = after.trim();
        }
    }
    if let Some(rest) = t.strip_prefix('[') {
        if let Some((num_s, after)) = rest.split_once(']') {
            if !num_s.trim().is_empty() && num_s.trim().chars().all(|c| c.is_ascii_digit()) {
                t = after.trim_start_matches([':', '：', '.', '-', ' ']).trim();
            }
        }
    } else {
        let digit_len = t.chars().take_while(|c| c.is_ascii_digit()).count();
        if digit_len > 0 && digit_len <= 3 {
            let after = t[digit_len..].trim_start();
            if let Some(sep) = after.chars().next() {
                if matches!(sep, '.' | ')' | ':' | '：' | '、') {
                    t = after[sep.len_utf8()..].trim();
                }
            }
        }
    }
    t.to_string()
}

/// Detects when a batch LLM mistakenly repeats an earlier line's translation for a different source line.
pub fn is_suspicious_duplicate(src: &str, tr: &str, recent_pairs: &[(String, String)]) -> bool {
    let tr_key = normalize_cmp(tr);
    if tr_key.chars().count() < 2 {
        return false;
    }
    let src_key = normalize_cmp(src);
    for (prev_src, prev_tr) in recent_pairs.iter().rev().take(6) {
        if normalize_cmp(prev_tr) == tr_key && normalize_cmp(prev_src) != src_key {
            return true;
        }
    }
    false
}

fn is_cjk_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{4E00}'..='\u{9FFF}'
            | '\u{3400}'..='\u{4DBF}'
            | '\u{3040}'..='\u{30FF}'
            | '\u{AC00}'..='\u{D7AF}'
    )
}

/// Detects when a model leaves a foreign-language cue (e.g. German, Danish, English) untranslated
/// instead of outputting Chinese, or leaves Chinese untranslated when targeting English,
/// while allowing proper nouns like player/map/tech names.
pub fn is_untranslated_foreign(src: &str, tr: &str, target_lang: &str) -> bool {
    if is_polish_target(target_lang) {
        return false;
    }
    let tgt = target_lang.trim().to_ascii_lowercase();
    if matches!(tgt.as_str(), "en" | "en-us" | "en-gb") {
        let src_cjk = src.chars().filter(|c| is_cjk_char(*c)).count();
        if src_cjk < 4 {
            return false;
        }
        let tr_cjk = tr.chars().filter(|c| is_cjk_char(*c)).count();
        let tr_latin = tr
            .chars()
            .filter(|c| c.is_alphabetic() && !is_cjk_char(*c))
            .count();
        let src_key = normalize_cmp(src);
        let tr_key = normalize_cmp(tr);
        if !src_key.is_empty() && src_key == tr_key {
            return true;
        }
        if tr_cjk >= 4 {
            return true;
        }
        if tr_latin < 3 && tr_cjk > 0 {
            return true;
        }
        return false;
    }
    if !matches!(tgt.as_str(), "zh" | "zh-cn" | "zh-tw" | "zh-hans" | "zh-hant") {
        return false;
    }
    let src_latin = src.chars().filter(|c| c.is_alphabetic() && !is_cjk_char(*c)).count();
    if src_latin < 10 {
        return false;
    }
    let tr_cjk = tr.chars().filter(|c| is_cjk_char(*c)).count();
    let tr_latin = tr.chars().filter(|c| c.is_alphabetic() && !is_cjk_char(*c)).count();

    let src_key = normalize_cmp(src);
    let tr_key = normalize_cmp(tr);
    if !src_key.is_empty() && src_key == tr_key {
        return true;
    }
    if tr_cjk == 0 && tr_latin >= 10 {
        return true;
    }
    if src_latin >= 20 && tr_cjk <= 2 && tr_latin * 4 >= (tr_latin + tr_cjk) * 3 {
        return true;
    }
    false
}

fn is_english_target(target_lang: &str) -> bool {
    matches!(
        target_lang.trim().to_ascii_lowercase().as_str(),
        "en" | "en-us" | "en-gb"
    )
}

fn is_polish_target(target_lang: &str) -> bool {
    matches!(
        target_lang.trim().to_ascii_lowercase().as_str(),
        "polish" | "zh-polish" | "polish-zh" | "zh-refine"
    )
}

fn build_batch_prompts(
    entries: &[SubtitleEntry],
    context_history: &[(String, String)],
    target_lang: &str,
) -> (String, String) {
    let sys = if is_polish_target(target_lang) {
        "你是专业中文口播字幕精校与润色编辑。请结合上下文，把下面带编号的语音识别初稿逐条润色为干净、准确、适合视频观看的简体中文字幕。\
         要求：\
         1. 纠正语音识别同音错字和断词错误，补全自然标点；\
         2. 剔除明显拖节奏的无意义口癖/结巴重复（如多余的「那个」「呃」「嗯」「就是说」），但严禁改变原意、删掉有效信息或凭空编造内容；\
         3. 保留并规范英文与技术专有名词大小写（如 Rust、Vulkan、LiveSub、Android TV、Ollama、Qwen3、Gemma 4、GPU、API、Token、SRT、GitHub、YouTube 等）；\
         4. 严格按 [编号] 润色后字幕 格式每行输出一条，编号与输入 100% 一一对应，绝不合并、绝不漏行、绝不增行；\
         5. 不要输出解释、思考过程或多余空话。"
            .to_string()
    } else if is_english_target(target_lang) {
        "You are a professional video/YouTube subtitle translator. Translate each numbered line below into concise, natural, idiomatic English subtitles.\
         Rules:\
         1. Lines may contain spoken Chinese or mixed multilingual speech; accurately understand all of it and translate cleanly into natural English;\
         2. Keep technical and proper nouns accurate (e.g., Rust, Vulkan, LiveSub, GPU, API, YouTube, names), and NEVER leave untranslated Chinese characters or copy the source line;\
         3. Output strictly one line per entry in the exact format [index] translation, matching input indices 100% 1:1 with no merges, no omissions, and no extra lines;\
         4. Keep each subtitle concise and readable for video captions; translate only the current line and never repeat the previous line;\
         5. Do not output explanations, thinking process, or extra commentary."
            .to_string()
    } else {
        let tgt = target_lang_label(target_lang);
        format!(
            "你是专业影视剧字幕翻译器。请把下面带编号的台词逐条自然、口语化、精炼地翻译为{}。\
             要求：\
             1. 同一句可能混杂英语、德语、西班牙语、法语、丹麦语、日语、韩语等多语种，必须全部准确理解并统一译为自然流畅的{}；\
             2. 严禁照搬外语原句或大段残留德语/英语原文（除人名、战队名、地图名等专有名词外必须完整意译）；\
             3. 严格按 [编号] 译文 格式每行输出一条，编号与输入 100% 一一对应，绝不合并、绝不漏行、绝不增行；\
             4. 表达简洁适合电视字幕阅读，每条译文严格忠实当前编号原文，绝不可照抄或重复上一条译文；\
             5. 不要输出解释、思考过程或多余空话。",
            tgt, tgt
        )
    };
    let mut user = String::new();
    if !context_history.is_empty() {
        user.push_str(if is_english_target(target_lang) {
            "Previous context (for reference only, do NOT repeat):\n"
        } else {
            "前文语境（仅供参考，勿重复输出）：\n"
        });
        for (s, tr) in context_history.iter().rev().take(3).rev() {
            user.push_str(&format!("- {} => {}\n", s, tr));
        }
        user.push('\n');
    }
    user.push_str(if is_english_target(target_lang) {
        "Lines to translate:\n"
    } else {
        "待翻译台词：\n"
    });
    for (i, entry) in entries.iter().enumerate() {
        user.push_str(&format!("[{}] {}\n", i + 1, entry.source));
    }
    (sys, user)
}

fn build_single_prompts(
    source: &str,
    context: &[(String, String)],
    target_lang: &str,
) -> (String, String) {
    let sys = if is_polish_target(target_lang) {
        "你是专业中文口播字幕润色编辑。请纠正这句语音识别初稿中的错别字、补全自然标点，去掉多余的「那个」「呃」「嗯」等口癖，保留并规范技术名词大小写（如 Rust、Vulkan、LiveSub、Android TV、Ollama、Qwen3、Gemma 4、GPU、API、Token、SRT、GitHub、YouTube），严禁改变原意或编造内容。\
         只输出润色后的这一行，不要编号、不要引号、不要解释、不要思考过程，不要重复前情。"
            .to_string()
    } else if is_english_target(target_lang) {
        "You are a professional video/YouTube subtitle translator. Translate the line below into concise, natural, idiomatic English.\
         Keep technical/proper nouns (e.g., Rust, Vulkan, LiveSub, GPU, API) accurate and never leave untranslated Chinese characters.\
         Output ONLY the single translated English line with no numbering, no quotes, no explanation, no thinking, and do not repeat previous lines."
            .to_string()
    } else {
        let tgt = target_lang_label(target_lang);
        format!(
            "你是专业影视剧字幕翻译器。请将待翻台词自然、精炼、地道地翻译为{}。\
             台词可能包含英语、德语、西班牙语、法语、丹麦语、日语、韩语等多种语言，请全部统一译为通顺的{}，除专有名词外严禁照搬原文。\
             只输出译文这一行，不要编号、不要解释、不要思考过程、不要加引号、不要重复前情台词。",
            tgt, tgt
        )
    };
    let mut user = String::new();
    if !context.is_empty() {
        user.push_str(if is_english_target(target_lang) {
            "Previous context (for reference only, do NOT repeat):\n"
        } else {
            "前情台词（仅供参考语境，勿重复输出）：\n"
        });
        for (s, tr) in context.iter().rev().take(3).rev() {
            user.push_str(&format!("- {} => {}\n", s, tr));
        }
        user.push('\n');
    }
    user.push_str(if is_english_target(target_lang) {
        "Line to translate:\n"
    } else {
        "待翻台词：\n"
    });
    user.push_str(source);
    (sys, user)
}

fn build_strict_single_prompts(source: &str, target_lang: &str) -> (String, String) {
    let sys = if is_polish_target(target_lang) {
        "请只对下面这句中文口播字幕做纠错、去口癖（如多余的「那个」「呃」「嗯」）与标点润色，规范英文/技术专有名词，严禁改变原意，只输出润色后的那一行。"
            .to_string()
    } else if is_english_target(target_lang) {
        "Translate the following spoken subtitle line completely into natural, concise English.\
         Keep proper/technical nouns accurate (Rust, Vulkan, LiveSub, GPU, API). NEVER copy the original Chinese text. Output ONLY the English translation."
            .to_string()
    } else {
        let tgt = target_lang_label(target_lang);
        format!(
            "请直接把下面这句台词（可能是德语、英语、西语、法语、丹麦语等外语）完整翻译成自然口语的{}。\
             绝对不要原样复述外语，只输出翻译后的{}译文。",
            tgt, tgt
        )
    };
    (sys, source.to_string())
}

fn translate_batches_shared<ChatFn, ProgFn>(
    entries: &mut [SubtitleEntry],
    target_lang: &str,
    mut chat_once: ChatFn,
    mut on_progress: ProgFn,
) -> Result<(), String>
where
    ChatFn: FnMut(&str, &str, u32) -> Result<String, String>,
    ProgFn: FnMut(usize, usize),
{
    let total = entries.len();
    if total == 0 {
        on_progress(0, 0);
        return Ok(());
    }

    const BATCH_SIZE: usize = 8;
    let mut context_history: Vec<(String, String)> = Vec::new();
    let mut start = 0usize;
    while start < total {
        let end = (start + BATCH_SIZE).min(total);
        let batch_len = end - start;

        let (sys, user) = build_batch_prompts(&entries[start..end], &context_history, target_lang);
        let raw_resp = chat_once(&sys, &user, 1024)?;
        let mut parsed = parse_numbered_translations(&raw_resp, batch_len);

        for i in 0..batch_len {
            let idx_1 = i + 1;
            let src = entries[start + i].source.clone();
            let candidate = parsed
                .remove(&idx_1)
                .map(|s| strip_leaked_prefix(&clean_single_line(&s)))
                .filter(|s| !s.is_empty());

            let need_untranslated_retry = candidate
                .as_deref()
                .map(|tr| is_untranslated_foreign(&src, tr, target_lang))
                .unwrap_or(false);
            let suspicious = candidate
                .as_deref()
                .map(|tr| need_untranslated_retry || is_suspicious_duplicate(&src, tr, &context_history))
                .unwrap_or(true);

            let final_tr = if suspicious {
                let (s_sys, s_user) = if need_untranslated_retry {
                    build_strict_single_prompts(&src, target_lang)
                } else {
                    build_single_prompts(&src, &context_history, target_lang)
                };
                let retry = chat_once(&s_sys, &s_user, 220)
                    .ok()
                    .map(|r| strip_leaked_prefix(&clean_single_line(&r)))
                    .filter(|r| !r.is_empty());
                retry.or(candidate)
            } else {
                candidate
            };

            if let Some(tr) = final_tr {
                let is_dup = is_suspicious_duplicate(&src, &tr, &context_history);
                let is_untr = is_untranslated_foreign(&src, &tr, target_lang);
                entries[start + i].translated = tr.clone();
                // Do not poison rolling context with a duplicated or untranslated line.
                if !is_dup && !is_untr {
                    context_history.push((src, tr));
                    if context_history.len() > 8 {
                        context_history.remove(0);
                    }
                }
            }
        }

        on_progress(end, total);
        start = end;
    }

    Ok(())
}

/// Parses numbered lines like `[1] 你好`, `[1]: 你好`, or `1. 你好` into a 1-based map.
pub fn parse_numbered_translations(raw: &str, expected: usize) -> HashMap<usize, String> {
    let cleaned = strip_thinking_tags(raw);
    let mut map = HashMap::new();

    for line in cleaned.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        let parsed = if let Some(rest) = t.strip_prefix('[') {
            rest.split_once(']').and_then(|(num_s, body)| {
                let idx: usize = num_s.trim().parse().ok()?;
                let body = body
                    .trim_start_matches([':', '：', '.', '-', ' '])
                    .trim();
                Some((idx, body))
            })
        } else {
            let digit_len = t.chars().take_while(|c| c.is_ascii_digit()).count();
            if digit_len > 0 {
                let (num_s, after) = t.split_at(digit_len);
                let idx: usize = num_s.parse().ok().unwrap_or(0);
                let trimmed_after = after.trim_start();
                if let Some(sep) = trimmed_after.chars().next() {
                    if matches!(sep, '.' | ')' | ':' | '：' | '、' | ']') {
                        let body = trimmed_after[sep.len_utf8()..].trim();
                        Some((idx, body))
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            }
        };

        if let Some((idx, body)) = parsed {
            if idx >= 1 && idx <= expected {
                let text = clean_single_line(body);
                if !text.is_empty() {
                    map.entry(idx).or_insert(text);
                }
            }
        }
    }

    map
}

pub struct OllamaBatchTranslator {
    pub base_url: String,
    pub model: String,
}

impl OllamaBatchTranslator {
    pub fn new(base_url: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            base_url: normalize_ollama_root(&base_url.into()),
            model: model.into(),
        }
    }

    fn chat_once(&self, system_prompt: &str, user_prompt: &str, num_predict: u32) -> Result<String, String> {
        let url = format!("{}/api/chat", self.base_url);
        let payload = json!({
            "model": self.model,
            "messages": [
                { "role": "system", "content": system_prompt },
                { "role": "user", "content": user_prompt }
            ],
            "stream": false,
            "think": false,
            "keep_alive": "45s",
            "options": {
                "num_ctx": 2048,
                "num_predict": num_predict,
                "temperature": 0.15
            }
        });
        let raw = ollama_http_post(&url, &payload, 120_000)?;
        let body: Value =
            serde_json::from_str(&raw).map_err(|e| format!("ollama chat decode error: {}", e))?;
        let content = body
            .pointer("/message/content")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        Ok(content)
    }

    /// Asks Ollama to release VRAM promptly once a movie/episode job finishes.
    pub fn unload_model(&self) {
        let url = format!("{}/api/chat", self.base_url);
        let payload = json!({
            "model": self.model,
            "messages": [],
            "stream": false,
            "keep_alive": 0
        });
        let _ = ollama_http_post(&url, &payload, 5_000);
    }

    /// Translates subtitle entries in batches of 8 with rolling context,
    /// duplicate-translation guarding, and per-line fallback.
    pub fn translate_entries_with_progress<F>(
        &self,
        entries: &mut [SubtitleEntry],
        target_lang: &str,
        on_progress: F,
    ) -> Result<(), String>
    where
        F: FnMut(usize, usize),
    {
        translate_batches_shared(
            entries,
            target_lang,
            |sys, user, num_predict| self.chat_once(sys, user, num_predict),
            on_progress,
        )
    }
}

/// OpenAI-compatible batch subtitle translator (DeepSeek / Qwen / Gemini / GLM / SiliconFlow / Kimi / llama.cpp).
pub struct OpenAiBatchTranslator {
    pub base_url: String,
    pub model: String,
    pub api_key: String,
}

impl OpenAiBatchTranslator {
    pub fn new(
        base_url: impl Into<String>,
        model: impl Into<String>,
        api_key: impl Into<String>,
    ) -> Self {
        let mut clean_url = base_url.into().trim().trim_end_matches('/').to_string();
        if let Some(stripped) = clean_url.strip_suffix("/chat/completions") {
            clean_url = stripped.trim_end_matches('/').to_string();
        }
        Self {
            base_url: clean_url,
            model: model.into().trim().to_string(),
            api_key: api_key.into().trim().to_string(),
        }
    }

    fn chat_once(&self, system_prompt: &str, user_prompt: &str, max_tokens: u32) -> Result<String, String> {
        let url = format!("{}/chat/completions", self.base_url);
        let mut payload = json!({
            "model": self.model,
            "messages": [
                { "role": "system", "content": system_prompt },
                { "role": "user", "content": user_prompt }
            ],
            "temperature": 0.15,
            "max_tokens": max_tokens,
            "stream": false
        });
        let lower_url = self.base_url.to_ascii_lowercase();
        if lower_url.contains("dashscope") || lower_url.contains("modelscope") {
            payload["enable_thinking"] = json!(false);
        }

        let body_bytes =
            serde_json::to_vec(&payload).map_err(|e| format!("api json encode error: {}", e))?;

        #[cfg(windows)]
        let raw = {
            let auth_val = if !self.api_key.is_empty() {
                Some(format!("Bearer {}", self.api_key))
            } else {
                None
            };
            let mut hdrs = vec![("Content-Type", "application/json")];
            if let Some(ref a) = auth_val {
                hdrs.push(("Authorization", a.as_str()));
            }
            let resp = crate::winhttp_client::http_request(
                "POST",
                &url,
                &hdrs,
                Some(&body_bytes),
                120_000,
            )?;
            if !(200..300).contains(&resp.status) {
                return Err(format!("API HTTP {}: {}", resp.status, resp.body.chars().take(240).collect::<String>()));
            }
            resp.body
        };

        #[cfg(not(windows))]
        let raw = {
            let _ = body_bytes;
            let agent = ureq::AgentBuilder::new()
                .timeout_connect(Duration::from_secs(5))
                .timeout(Duration::from_secs(120))
                .build();
            let mut req = agent
                .post(&url)
                .set("Content-Type", "application/json");
            if !self.api_key.is_empty() {
                req = req.set("Authorization", &format!("Bearer {}", self.api_key));
            }
            let resp = req
                .send_json(payload)
                .map_err(|e| format!("API POST error: {}", e))?;
            resp.into_string()
                .map_err(|e| format!("API read error: {}", e))?
        };

        let body: Value =
            serde_json::from_str(&raw).map_err(|e| format!("API 响应 JSON 解析失败: {}", e))?;
        let content = body
            .pointer("/choices/0/message/content")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        Ok(content)
    }

    pub fn translate_entries_with_progress<F>(
        &self,
        entries: &mut [SubtitleEntry],
        target_lang: &str,
        on_progress: F,
    ) -> Result<(), String>
    where
        F: FnMut(usize, usize),
    {
        translate_batches_shared(
            entries,
            target_lang,
            |sys, user, max_tok| self.chat_once(sys, user, max_tok),
            on_progress,
        )
    }

    pub fn test_connection(&self, target_lang: &str) -> Result<(u64, String), String> {
        let t0 = Instant::now();
        let (sys, user) = build_single_prompts(
            "Stay low and watch the door, ¿entendido?",
            &[],
            target_lang,
        );
        let raw = self.chat_once(&sys, &user, 128)?;
        let cleaned = strip_leaked_prefix(&clean_single_line(&raw));
        if cleaned.is_empty() {
            return Err("接口已响应但返回内容为空".to_string());
        }
        Ok((t0.elapsed().as_millis() as u64, cleaned))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_numbered_translations_variants_and_missing() {
        let raw = "<thought>hmm</thought>\n[1] 等等，你在干嘛？\n\n2. 冷静点，兄弟。\n[3]: 快走吧！\n";
        let map = parse_numbered_translations(raw, 4);
        assert_eq!(map.get(&1).map(String::as_str), Some("等等，你在干嘛？"));
        assert_eq!(map.get(&2).map(String::as_str), Some("冷静点，兄弟。"));
        assert_eq!(map.get(&3).map(String::as_str), Some("快走吧！"));
        assert!(!map.contains_key(&4));
    }

    #[test]
    fn detects_duplicate_translation_and_strips_leaked_prefixes() {
        assert_eq!(strip_leaked_prefix("[2] 快跑！"), "快跑！");
        assert_eq!(strip_leaked_prefix("- Wait => 等等"), "等等");

        let history = vec![("Stay right here.".to_string(), "待在这里别动。".to_string())];
        assert!(is_suspicious_duplicate(
            "We need to leave now!",
            "待在这里别动！",
            &history
        ));
        assert!(!is_suspicious_duplicate(
            "Stay right here!",
            "待在这里别动。",
            &history
        ));
        assert!(!is_suspicious_duplicate(
            "We need to leave now!",
            "我们得立刻离开！",
            &history
        ));
    }

    #[test]
    fn detects_untranslated_german_and_allows_proper_nouns() {
        assert!(is_untranslated_foreign(
            "Das ist wirklich unglaublich, wir müssen los.",
            "Das ist wirklich unglaublich, wir müssen los.",
            "zh"
        ));
        assert!(is_untranslated_foreign(
            "Das ist wirklich unglaublich, wir müssen los.",
            "This is really unbelievable, we must go.",
            "zh"
        ));
        assert!(!is_untranslated_foreign(
            "karrigan popped off on Mirage today!",
            "karrigan 今天在 Mirage 上打得太猛了！",
            "zh"
        ));
        assert!(!is_untranslated_foreign("GG Mirage", "GG Mirage", "zh"));
    }

    #[test]
    fn detects_untranslated_chinese_when_targeting_english() {
        assert!(is_untranslated_foreign(
            "我们用 Rust 和 Vulkan 做了一个本地字幕工具",
            "我们用 Rust 和 Vulkan 做了一个本地字幕工具",
            "en"
        ));
        assert!(is_untranslated_foreign(
            "今天我们来聊聊这个功能怎么用",
            "今天我们来聊聊 how to use it",
            "en"
        ));
        assert!(!is_untranslated_foreign(
            "我们用 Rust 和 Vulkan 做了 LiveSub 本地字幕工具",
            "We built LiveSub, a local subtitle tool, using Rust and Vulkan.",
            "en"
        ));
    }

    #[test]
    fn polish_target_uses_chinese_polish_prompt_and_skips_foreign_guard() {
        let entries = vec![SubtitleEntry {
            id: 1,
            start_ms: 0,
            end_ms: 2000,
            source: "今天那个用 rust 写了字幕软件".to_string(),
            translated: String::new(),
            lang: "zh".to_string(),
        }];
        let (sys, _) = build_batch_prompts(&entries, &[], "polish");
        assert!(sys.contains("润色"));
        assert!(!is_untranslated_foreign(
            "今天用 Rust 写了字幕软件",
            "今天用 Rust 写了字幕软件",
            "polish"
        ));
    }
}
