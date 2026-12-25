use crate::stabilizer::SubtitleEntry;

pub fn format_srt_timestamp(ms: u64) -> String {
    let hours = ms / 3_600_000;
    let minutes = (ms % 3_600_000) / 60_000;
    let seconds = (ms % 60_000) / 1_000;
    let millis = ms % 1_000;
    format!("{:02}:{:02}:{:02},{:03}", hours, minutes, seconds, millis)
}

pub fn export_srt(entries: &[SubtitleEntry], bilingual: bool) -> String {
    let mut out = String::new();
    for (idx, e) in entries.iter().enumerate() {
        out.push_str(&format!("{}\n", idx + 1));
        out.push_str(&format!(
            "{} --> {}\n",
            format_srt_timestamp(e.start_ms),
            format_srt_timestamp(e.end_ms)
        ));
        if bilingual {
            if !e.translated.is_empty() {
                out.push_str(&e.translated);
                out.push('\n');
            }
            out.push_str(&e.source);
            out.push('\n');
        } else if !e.translated.is_empty() {
            out.push_str(&e.translated);
            out.push('\n');
        } else {
            out.push_str(&e.source);
            out.push('\n');
        }
        out.push('\n');
    }
    out
}

pub fn export_srt_utf8_bom(entries: &[SubtitleEntry], bilingual: bool) -> Vec<u8> {
    let text = export_srt(entries, bilingual);
    let mut out = Vec::with_capacity(3 + text.len());
    out.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
    out.extend_from_slice(text.as_bytes());
    out
}

/// Parses an SRT timestamp like `00:01:02,345` or `00:01:02.345` into milliseconds.
pub fn parse_srt_timestamp(raw: &str) -> Option<u64> {
    let s = raw.trim();
    let (hms, ms_part) = if let Some(pair) = s.split_once(',') {
        pair
    } else if let Some(pair) = s.split_once('.') {
        pair
    } else {
        return None;
    };
    let mut parts = hms.trim().split(':');
    let hours: u64 = parts.next()?.trim().parse().ok()?;
    let minutes: u64 = parts.next()?.trim().parse().ok()?;
    let seconds: u64 = parts.next()?.trim().parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    let ms_digits: String = ms_part.trim().chars().take_while(|c| c.is_ascii_digit()).collect();
    if ms_digits.is_empty() {
        return None;
    }
    let mut ms_val: u64 = ms_digits.parse().ok()?;
    if ms_digits.len() == 1 {
        ms_val *= 100;
    } else if ms_digits.len() == 2 {
        ms_val *= 10;
    } else if ms_digits.len() > 3 {
        ms_val = ms_digits[..3].parse().ok()?;
    }
    Some(hours * 3_600_000 + minutes * 60_000 + seconds * 1_000 + ms_val)
}

fn strip_subtitle_markup(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '{' && chars.peek() == Some(&'\\') {
            while let Some(c) = chars.next() {
                if c == '}' {
                    break;
                }
            }
            continue;
        }
        if ch == '<' {
            let mut tag = String::new();
            let mut closed = false;
            for c in chars.by_ref() {
                if c == '>' {
                    closed = true;
                    break;
                }
                tag.push(c);
                if tag.len() > 32 {
                    break;
                }
            }
            if !closed {
                out.push('<');
                out.push_str(&tag);
            } else {
                let lower = tag.trim().to_ascii_lowercase();
                let is_simple_tag = matches!(
                    lower.as_str(),
                    "i" | "/i" | "b" | "/b" | "u" | "/u" | "s" | "/s" | "/font"
                ) || lower.starts_with("font ");
                if !is_simple_tag {
                    out.push('<');
                    out.push_str(&tag);
                    out.push('>');
                }
            }
            continue;
        }
        out.push(ch);
    }
    out
}

/// Parses SRT text (tolerates UTF-8 BOM, CRLF, multi-line cues, basic HTML/ASS tags).
pub fn parse_srt(input: &str) -> Vec<SubtitleEntry> {
    let cleaned = input.strip_prefix('\u{feff}').unwrap_or(input);
    let normalized = cleaned.replace("\r\n", "\n").replace('\r', "\n");

    let mut entries = Vec::new();
    let mut next_id = 1u64;

    for block in normalized.split("\n\n") {
        let lines: Vec<&str> = block
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        if lines.is_empty() {
            continue;
        }
        let Some(time_idx) = lines.iter().position(|l| l.contains("-->")) else {
            continue;
        };
        let time_line = lines[time_idx];
        let Some((start_raw, end_raw)) = time_line.split_once("-->") else {
            continue;
        };
        let end_clean = end_raw.split_whitespace().next().unwrap_or(end_raw);
        let (Some(start_ms), Some(end_ms)) =
            (parse_srt_timestamp(start_raw), parse_srt_timestamp(end_clean))
        else {
            continue;
        };
        if time_idx + 1 >= lines.len() {
            continue;
        }

        let text_parts: Vec<String> = lines[time_idx + 1..]
            .iter()
            .map(|l| strip_subtitle_markup(l).trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if text_parts.is_empty() {
            continue;
        }
        entries.push(SubtitleEntry {
            id: next_id,
            start_ms,
            end_ms: end_ms.max(start_ms),
            source: text_parts.join(" "),
            translated: String::new(),
            lang: String::new(),
        });
        next_id += 1;
    }

    entries
}

fn normalize_source_key(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_whitespace() && !c.is_ascii_punctuation() && !matches!(c, '，' | '。' | '！' | '？' | '；' | '：' | '、' | '…' | '“' | '”' | '‘' | '’' | '《' | '》'))
        .flat_map(|c| c.to_lowercase())
        .collect()
}

fn is_cjk_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{4E00}'..='\u{9FFF}'
            | '\u{3400}'..='\u{4DBF}'
            | '\u{3040}'..='\u{30FF}'
            | '\u{AC00}'..='\u{D7AF}'
            | '\u{3000}'..='\u{303F}'
            | '\u{FF00}'..='\u{FFEF}'
    )
}

fn weighted_text_len(s: &str) -> usize {
    s.chars().map(|c| if is_cjk_char(c) { 2 } else { 1 }).sum()
}

fn pick_split_byte_index(text: &str) -> Option<(usize, bool)> {
    let char_count = text.chars().count();
    if char_count < 14 {
        return None;
    }
    let total_w = weighted_text_len(text);
    let mid_w = total_w / 2;
    let lo_w = (total_w * 20) / 100;
    let hi_w = (total_w * 80) / 100;

    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut best_strong: Option<(usize, usize)> = None; // (dist, byte_idx)
    let mut best_weak: Option<(usize, usize)> = None;
    let mut best_space: Option<(usize, usize)> = None;
    let mut has_whitespace = false;

    let mut cur_w = 0usize;
    for i in 0..chars.len() {
        let (byte_idx, ch) = chars[i];
        cur_w += if is_cjk_char(ch) { 2 } else { 1 };
        if ch.is_whitespace() {
            has_whitespace = true;
        }
        let next_byte = if i + 1 < chars.len() {
            chars[i + 1].0
        } else {
            break;
        };
        if cur_w < lo_w || cur_w > hi_w {
            continue;
        }
        let dist = cur_w.abs_diff(mid_w);
        let next_ch = chars[i + 1].1;
        let is_strong = matches!(ch, '。' | '？' | '！' | '；')
            || (matches!(ch, '.' | '?' | '!' | ';') && next_ch.is_whitespace());
        let is_weak = matches!(ch, '，' | '、')
            || (ch == ',' && next_ch.is_whitespace())
            || (ch == '-' && i > 0 && chars[i - 1].1.is_whitespace() && next_ch.is_whitespace());

        if is_strong {
            if best_strong.map(|(d, _)| dist < d).unwrap_or(true) {
                best_strong = Some((dist, next_byte));
            }
        } else if is_weak {
            if best_weak.map(|(d, _)| dist < d).unwrap_or(true) {
                best_weak = Some((dist, next_byte));
            }
        } else if ch.is_whitespace() {
            if best_space.map(|(d, _)| dist < d).unwrap_or(true) {
                best_space = Some((dist, byte_idx));
            }
        }
    }

    if let Some((_, idx)) = best_strong {
        return Some((idx, true));
    }
    if let Some((_, idx)) = best_weak.or(best_space) {
        return Some((idx, false));
    }
    if !has_whitespace {
        let mut w = 0usize;
        for (byte_idx, ch) in &chars {
            w += if is_cjk_char(*ch) { 2 } else { 1 };
            if w >= mid_w && *byte_idx > 0 {
                return Some((*byte_idx, false));
            }
        }
    }
    None
}

fn split_entry_recursive(entry: SubtitleEntry, max_chars: usize, max_duration_ms: u64, depth: u8, out: &mut Vec<SubtitleEntry>) {
    let text = entry.source.trim();
    let dur = entry.end_ms.saturating_sub(entry.start_ms);
    let wlen = weighted_text_len(text);
    if depth >= 4 || text.chars().count() < 14 || dur < 1100 {
        out.push(entry);
        return;
    }
    let Some((split_idx, is_strong)) = pick_split_byte_index(text) else {
        out.push(entry);
        return;
    };
    let should_split_strong = is_strong && wlen > (max_chars * 85) / 100;
    if wlen <= max_chars && dur <= max_duration_ms && !should_split_strong {
        out.push(entry);
        return;
    }
    let left_txt = text[..split_idx].trim();
    let right_txt = text[split_idx..].trim();
    if left_txt.chars().count() < 4 || right_txt.chars().count() < 4 {
        out.push(entry);
        return;
    }
    let lw = weighted_text_len(left_txt).max(1) as u64;
    let rw = weighted_text_len(right_txt).max(1) as u64;
    let total_w = lw + rw;
    let mut mid_offset = (dur * lw) / total_w;
    mid_offset = mid_offset.max(480).min(dur.saturating_sub(500));
    if mid_offset < 480 || dur.saturating_sub(mid_offset) < 500 {
        out.push(entry);
        return;
    }
    let left_end = entry.start_ms + mid_offset;
    let right_start = (left_end + 20).min(entry.end_ms.saturating_sub(250));
    let left = SubtitleEntry {
        id: 0,
        start_ms: entry.start_ms,
        end_ms: left_end,
        source: left_txt.to_string(),
        translated: String::new(),
        lang: entry.lang.clone(),
    };
    let right = SubtitleEntry {
        id: 0,
        start_ms: right_start,
        end_ms: entry.end_ms,
        source: right_txt.to_string(),
        translated: String::new(),
        lang: entry.lang,
    };
    split_entry_recursive(left, max_chars, max_duration_ms, depth + 1, out);
    split_entry_recursive(right, max_chars, max_duration_ms, depth + 1, out);
}

/// Splits overly long untranslated subtitle cues on punctuation or word boundaries
/// (never breaking Latin words), allocating timestamps proportionally by weighted length.
pub fn split_long_subtitles(entries: &mut Vec<SubtitleEntry>, max_chars: usize, max_duration_ms: u64) {
    if entries.is_empty() {
        return;
    }
    let cap_chars = max_chars.max(20);
    let cap_dur = max_duration_ms.max(2000);
    let mut out = Vec::with_capacity(entries.len());
    for entry in entries.drain(..) {
        if !entry.translated.is_empty() {
            out.push(entry);
            continue;
        }
        split_entry_recursive(entry, cap_chars, cap_dur, 0, &mut out);
    }
    for (i, e) in out.iter_mut().enumerate() {
        e.id = (i + 1) as u64;
    }
    *entries = out;
}

/// Post-processes subtitle entries to eliminate adjacent duplicates, prevent overlaps,
/// pad ultra-short flashes, and renumber cleanly from 1.
pub fn calibrate_subtitles(entries: &mut Vec<SubtitleEntry>) {
    if entries.is_empty() {
        return;
    }

    entries.sort_by_key(|e| (e.start_ms, e.end_ms));

    // 1. Merge adjacent duplicate cues (gap <= 350ms and normalized source matches).
    let mut merged: Vec<SubtitleEntry> = Vec::with_capacity(entries.len());
    for cur in entries.drain(..) {
        if let Some(prev) = merged.last_mut() {
            let gap = cur.start_ms.saturating_sub(prev.end_ms);
            let prev_key = normalize_source_key(&prev.source);
            let cur_key = normalize_source_key(&cur.source);
            if !prev_key.is_empty() && prev_key == cur_key && gap <= 350 {
                prev.end_ms = prev.end_ms.max(cur.end_ms);
                if cur.translated.trim().chars().count() > prev.translated.trim().chars().count() {
                    prev.translated = cur.translated;
                }
                continue;
            }
        }
        merged.push(cur);
    }

    // 2. Ensure minimum readable duration and strict non-overlapping timeline (30ms guard gap).
    let len = merged.len();
    for i in 0..len {
        let start = merged[i].start_ms;
        if merged[i].end_ms <= start + 250 {
            merged[i].end_ms = start + 700;
        }
        if i + 1 < len {
            let next_start = merged[i + 1].start_ms;
            if merged[i].end_ms + 30 > next_start {
                let capped = next_start.saturating_sub(30);
                merged[i].end_ms = capped.max(start + 250).min(next_start);
            }
        }
        merged[i].id = (i + 1) as u64;
    }

    *entries = merged;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn srt_timestamp_and_export() {
        assert_eq!(format_srt_timestamp(62_345), "00:01:02,345");
        assert_eq!(format_srt_timestamp(3_661_005), "01:01:01,005");

        let entries = vec![SubtitleEntry {
            id: 1,
            start_ms: 62_345,
            end_ms: 65_100,
            source: "Hello world".to_string(),
            translated: "你好世界".to_string(),
            lang: "en".to_string(),
        }];
        let srt = export_srt(&entries, true);
        assert!(srt.contains("00:01:02,345 --> 00:01:05,100"));
        assert!(srt.contains("你好世界\nHello world\n"));
    }

    #[test]
    fn parse_srt_bom_multiline_codeswitch_and_tags() {
        let raw = "\u{feff}1\r\n00:00:01,200 --> 00:00:04,050\r\n<i>Wait a second,</i>\r\n¿qué estás haciendo?\r\n\r\n2\r\n00:00:05.50 --> 00:00:07.800 X1:0\r\n{\\an8}<b>Tranquilo, hermano.</b>\r\n\r\n3\r\n00:00:08,000 --> 00:00:09,000\r\n\r\n";
        let parsed = parse_srt(raw);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].start_ms, 1_200);
        assert_eq!(parsed[0].end_ms, 4_050);
        assert_eq!(parsed[0].source, "Wait a second, ¿qué estás haciendo?");
        assert_eq!(parsed[1].start_ms, 5_500);
        assert_eq!(parsed[1].end_ms, 7_800);
        assert_eq!(parsed[1].source, "Tranquilo, hermano.");

        let bom = export_srt_utf8_bom(&parsed, false);
        assert!(bom.starts_with(&[0xEF, 0xBB, 0xBF]));
    }

    #[test]
    fn calibrates_duplicates_overlaps_and_short_cues() {
        let mut entries = vec![
            SubtitleEntry {
                id: 9,
                start_ms: 1_000,
                end_ms: 2_000,
                source: "Hold on!".to_string(),
                translated: "等".to_string(),
                lang: "en".to_string(),
            },
            SubtitleEntry {
                id: 10,
                start_ms: 2_200,
                end_ms: 3_100,
                source: "hold on".to_string(),
                translated: "等一下！".to_string(),
                lang: "en".to_string(),
            },
            SubtitleEntry {
                id: 11,
                start_ms: 3_050,
                end_ms: 3_120,
                source: "Go now".to_string(),
                translated: "快走".to_string(),
                lang: "en".to_string(),
            },
            SubtitleEntry {
                id: 12,
                start_ms: 5_000,
                end_ms: 5_800,
                source: "Done".to_string(),
                translated: "搞定".to_string(),
                lang: "en".to_string(),
            },
        ];

        calibrate_subtitles(&mut entries);
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].id, 1);
        assert_eq!(entries[0].start_ms, 1_000);
        assert_eq!(entries[0].translated, "等一下！");
        // Trimmed to avoid overlap with cue 2 (starts 3_050 -> cap 3_020)
        assert_eq!(entries[0].end_ms, 3_020);
        // Ultra-short cue padded to 700ms (3_050 -> 3_750, well before 5_000)
        assert_eq!(entries[1].id, 2);
        assert_eq!(entries[1].end_ms, 3_750);
        assert_eq!(entries[2].id, 3);
    }

    #[test]
    fn splits_overlong_cue_on_punctuation_and_word_boundaries() {
        let mut entries = vec![SubtitleEntry {
            id: 1,
            start_ms: 1_000,
            end_ms: 10_000,
            source: "We ran into the site super fast, and then everyone started shouting in German before the round ended.".to_string(),
            translated: String::new(),
            lang: "en".to_string(),
        }];
        split_long_subtitles(&mut entries, 62, 5_200);
        assert!(entries.len() >= 2 && entries.len() <= 3);
        for w in entries.windows(2) {
            assert!(w[0].end_ms < w[1].start_ms);
            assert!(!w[0].source.ends_with('-'));
        }
        assert_eq!(entries[0].id, 1);
        assert_eq!(entries.last().unwrap().end_ms, 10_000);
        let rejoined = entries
            .iter()
            .map(|e| e.source.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        assert!(rejoined.contains("super fast,") && rejoined.contains("round ended."));
    }

    #[test]
    fn splits_real_tv_vlog_four_line_block_into_single_line_cues() {
        let mut entries = vec![SubtitleEntry {
            id: 1,
            start_ms: 0,
            end_ms: 6_000,
            source: "You want me to crash? Someone's gonna be hitting dream out of this event. 140 kilos coming across of you, huh, Nikola? Fucking tank, man. Fucking tank.".to_string(),
            translated: String::new(),
            lang: "en".to_string(),
        }];
        split_long_subtitles(&mut entries, 48, 4_200);
        assert!(
            entries.len() >= 3 && entries.len() <= 5,
            "got {} cues: {:?}",
            entries.len(),
            entries.iter().map(|e| &e.source).collect::<Vec<_>>()
        );
        for e in &entries {
            assert!(
                e.source.chars().count() <= 58,
                "cue too long ({}): {}",
                e.source.chars().count(),
                e.source
            );
        }
        for w in entries.windows(2) {
            assert!(w[0].end_ms < w[1].start_ms);
        }
        assert_eq!(entries[0].start_ms, 0);
        assert_eq!(entries.last().unwrap().end_ms, 6_000);
    }
}
