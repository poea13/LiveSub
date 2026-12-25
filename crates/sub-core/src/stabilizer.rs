use std::collections::VecDeque;

#[derive(Debug, Clone, Default)]
pub struct SubtitleSnapshot {
    pub status_line: String,
    pub draft_source: String,
    pub draft_translated: String,
    pub recent_final: Vec<SubtitleEntry>,
    pub is_paused: bool,
    pub click_through: bool,
}

#[derive(Debug, Clone)]
pub struct SubtitleEntry {
    pub id: u64,
    pub start_ms: u64,
    pub end_ms: u64,
    pub source: String,
    pub translated: String,
    pub lang: String,
}

const MAX_HISTORY: usize = 200;

pub struct SubtitleStabilizer {
    next_id: u64,
    status_line: String,
    draft_source: String,
    draft_translated: String,
    history: VecDeque<SubtitleEntry>,
    pub is_paused: bool,
    pub click_through: bool,
}

impl SubtitleStabilizer {
    pub fn new(initial_status: impl Into<String>) -> Self {
        Self {
            next_id: 1,
            status_line: initial_status.into(),
            draft_source: String::new(),
            draft_translated: String::new(),
            history: VecDeque::with_capacity(MAX_HISTORY),
            is_paused: false,
            click_through: false,
        }
    }

    pub fn set_status(&mut self, status: impl Into<String>) -> bool {
        let s = status.into();
        if self.status_line == s {
            return false;
        }
        self.status_line = s;
        true
    }

    /// Update draft source text; returns true if snapshot changed.
    pub fn set_draft_source(&mut self, text: &str) -> bool {
        let cleaned = text.trim();
        if self.draft_source == cleaned {
            return false;
        }
        self.draft_source.clear();
        self.draft_source.push_str(cleaned);
        if cleaned.is_empty() {
            self.draft_translated.clear();
        }
        true
    }

    /// Update draft translation only if it matches the latest draft source.
    pub fn set_draft_translation(&mut self, for_source: &str, translated: &str) -> bool {
        if self.draft_source != for_source.trim() {
            return false;
        }
        let cleaned = translated.trim();
        if self.draft_translated == cleaned {
            return false;
        }
        self.draft_translated.clear();
        self.draft_translated.push_str(cleaned);
        true
    }

    /// Commit a finalized utterance and clear the active draft.
    pub fn commit_final(
        &mut self,
        start_ms: u64,
        end_ms: u64,
        source: &str,
        lang: &str,
    ) -> SubtitleEntry {
        let id = self.next_id;
        self.next_id += 1;

        let entry = SubtitleEntry {
            id,
            start_ms,
            end_ms: end_ms.max(start_ms + 300),
            source: source.trim().to_string(),
            translated: String::new(),
            lang: lang.trim().to_string(),
        };

        self.draft_source.clear();
        self.draft_translated.clear();

        if self.history.len() >= MAX_HISTORY {
            self.history.pop_front();
        }
        self.history.push_back(entry.clone());
        entry
    }

    /// Fill translated text back into an existing finalized entry by id.
    pub fn fill_translation(&mut self, id: u64, translated: &str) -> bool {
        let cleaned = translated.trim();
        if let Some(entry) = self.history.iter_mut().rev().find(|e| e.id == id) {
            if entry.translated == cleaned {
                return false;
            }
            entry.translated.clear();
            entry.translated.push_str(cleaned);
            return true;
        }
        false
    }

    /// Get up to `limit` recent finalized (source, translated) pairs for LLM context.
    pub fn recent_context(&self, limit: usize) -> Vec<(String, String)> {
        self.history
            .iter()
            .rev()
            .filter(|e| !e.source.is_empty() && !e.translated.is_empty())
            .take(limit)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .map(|e| (e.source.clone(), e.translated.clone()))
            .collect()
    }

    pub fn snapshot(&self, max_recent: usize) -> SubtitleSnapshot {
        let len = self.history.len();
        let start = len.saturating_sub(max_recent);
        let recent_final: Vec<SubtitleEntry> = self.history.iter().skip(start).cloned().collect();
        SubtitleSnapshot {
            status_line: self.status_line.clone(),
            draft_source: self.draft_source.clone(),
            draft_translated: self.draft_translated.clone(),
            recent_final,
            is_paused: self.is_paused,
            click_through: self.click_through,
        }
    }

    pub fn all_entries(&self) -> Vec<SubtitleEntry> {
        self.history.iter().cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draft_dedup_and_final_backfill() {
        let mut st = SubtitleStabilizer::new("ready");
        assert!(st.set_draft_source("Hello"));
        assert!(!st.set_draft_source("Hello"));
        assert!(st.set_draft_translation("Hello", "你好"));
        assert!(!st.set_draft_translation("Stale", "错误"));

        let e = st.commit_final(1000, 2500, "Hello world", "en");
        assert_eq!(e.id, 1);
        assert!(st.snapshot(2).draft_source.is_empty());

        assert!(st.fill_translation(e.id, "你好世界"));
        let snap = st.snapshot(2);
        assert_eq!(snap.recent_final.len(), 1);
        assert_eq!(snap.recent_final[0].translated, "你好世界");
    }
}
