//! Reusable Ableton-style fuzzy subsequence matcher and type-ahead query buffer
//! for dropdown menus and [`crate::Selector`] popups.
use std::time::{Duration, Instant};

/// Idle gap after which the next typed character starts a fresh query instead
/// of appending to the previous search string.
pub const TYPEAHEAD_RESET_TIMEOUT: Duration = Duration::from_millis(1_200);

const MAX_QUERY_CHARS: usize = 64;
const MAX_CANDIDATE_CHARS: usize = 256;

/// Bounded, case-insensitive type-ahead search buffer with idle auto-reset.
#[derive(Clone, Debug)]
pub struct TypeAheadSearch {
    query: String,
    last_typed: Option<Instant>,
    reset_timeout: Duration,
}

impl Default for TypeAheadSearch {
    fn default() -> Self {
        Self::new(TYPEAHEAD_RESET_TIMEOUT)
    }
}

impl TypeAheadSearch {
    pub fn new(reset_timeout: Duration) -> Self {
        Self {
            query: String::new(),
            last_typed: None,
            reset_timeout,
        }
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    pub fn is_empty(&self) -> bool {
        self.query.is_empty()
    }

    pub fn clear(&mut self) -> bool {
        let had = !self.query.is_empty() || self.last_typed.is_some();
        self.query.clear();
        self.last_typed = None;
        had
    }

    /// Append printable text at `now`, starting a fresh query if the previous
    /// keystroke was longer than `reset_timeout` ago.
    pub fn push_str(&mut self, text: &str, now: Instant) -> bool {
        let expired = self
            .last_typed
            .is_some_and(|prev| now.saturating_duration_since(prev) > self.reset_timeout);
        if expired {
            self.query.clear();
        }
        let mut pushed = false;
        let mut count = self.query.chars().count();
        for ch in text.chars() {
            if ch.is_control() || count >= MAX_QUERY_CHARS {
                continue;
            }
            if ch.is_whitespace() && self.query.is_empty() {
                continue;
            }
            for lower in ch.to_lowercase() {
                if count >= MAX_QUERY_CHARS {
                    break;
                }
                self.query.push(lower);
                count += 1;
                pushed = true;
            }
        }
        if pushed {
            self.last_typed = Some(now);
        }
        pushed
    }

    /// Remove the last typed character. Returns `true` when the query changed.
    pub fn pop_char(&mut self, now: Instant) -> bool {
        if self.query.pop().is_some() {
            self.last_typed = (!self.query.is_empty()).then_some(now);
            true
        } else {
            false
        }
    }
}

/// Extract printable text from a GPUI keystroke when no command/control/alt
/// modifier is held. Returns `None` for navigation, function, or modifier keys.
pub fn printable_keystroke_text(keystroke: &gpui::Keystroke) -> Option<&str> {
    if keystroke.modifiers.platform || keystroke.modifiers.control || keystroke.modifiers.alt {
        return None;
    }
    if let Some(key_char) = keystroke.key_char.as_deref()
        && !key_char.is_empty()
        && !key_char.chars().all(char::is_control)
    {
        return Some(key_char);
    }
    match keystroke.key.as_str() {
        "space" => Some(" "),
        key if key.chars().count() == 1 && !key.chars().all(char::is_control) => Some(key),
        _ => None,
    }
}

fn is_word_separator(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '-' | '_' | '.' | ':' | '/' | '(' | ')')
}

fn lowercase_bounded(input: &str, max_chars: usize) -> Vec<char> {
    let mut out = Vec::new();
    for ch in input.chars() {
        for lower in ch.to_lowercase() {
            if out.len() >= max_chars {
                return out;
            }
            out.push(lower);
        }
    }
    out
}

/// Score `query` against `candidate` using case-insensitive ordered fuzzy
/// matching. Higher scores indicate stronger matches (exact > prefix >
/// word-start substring > tight word-boundary/consecutive subsequence).
/// Returns `None` if `query` is blank or not a subsequence of `candidate`.
pub fn fuzzy_match_score(query: &str, candidate: &str) -> Option<i32> {
    let trimmed = query.trim_start();
    if trimmed.is_empty() {
        return None;
    }
    let q = lowercase_bounded(trimmed, MAX_QUERY_CHARS);
    if q.is_empty() {
        return None;
    }
    let c = lowercase_bounded(candidate, MAX_CANDIDATE_CHARS);
    if q.len() > c.len() {
        return None;
    }

    if c == q {
        return Some(100_000);
    }
    if c.starts_with(&q) {
        return Some(50_000 - c.len() as i32);
    }

    // Check for a contiguous substring starting at a word boundary (e.g. "track 7" in "26 track 7").
    for start in 1..=(c.len() - q.len()) {
        if is_word_separator(c[start - 1]) && c[start..start + q.len()] == q[..] {
            return Some(30_000 - (start as i32 * 4) - (c.len() - q.len()) as i32);
        }
    }

    let word_start: Vec<bool> = (0..c.len())
        .map(|j| j == 0 || is_word_separator(c[j - 1]))
        .collect();

    const NEG_INF: i32 = i32::MIN / 4;
    let mut prev_match = vec![NEG_INF; c.len()];
    let mut prev_best = vec![NEG_INF; c.len()];
    let mut prev_best_pos = vec![0usize; c.len()];

    for (qi, &qc) in q.iter().enumerate() {
        let mut curr_match = vec![NEG_INF; c.len()];
        let mut curr_best = vec![NEG_INF; c.len()];
        let mut curr_best_pos = vec![0usize; c.len()];

        for (cj, &cc) in c.iter().enumerate() {
            if cc == qc {
                let mut bonus = 16;
                if word_start[cj] {
                    bonus += 24;
                }
                if cj == 0 {
                    bonus += 12;
                }
                let score = if qi == 0 {
                    bonus - (cj as i32).min(12)
                } else if cj > 0 {
                    let consecutive = if prev_match[cj - 1] > NEG_INF / 2 {
                        prev_match[cj - 1] + bonus + 28
                    } else {
                        NEG_INF
                    };
                    let gapped = if prev_best[cj - 1] > NEG_INF / 2 {
                        let gap = (cj - 1 - prev_best_pos[cj - 1]) as i32;
                        prev_best[cj - 1] + bonus - gap.min(12)
                    } else {
                        NEG_INF
                    };
                    consecutive.max(gapped)
                } else {
                    NEG_INF
                };
                curr_match[cj] = score;
            }
            if cj == 0 || curr_match[cj] >= curr_best[cj - 1] {
                curr_best[cj] = curr_match[cj];
                curr_best_pos[cj] = cj;
            } else {
                curr_best[cj] = curr_best[cj - 1];
                curr_best_pos[cj] = curr_best_pos[cj - 1];
            }
        }
        prev_match = curr_match;
        prev_best = curr_best;
        prev_best_pos = curr_best_pos;
    }

    let best = *prev_best.last()?;
    if best <= NEG_INF / 2 {
        return None;
    }
    Some(best - (c.len() - q.len()) as i32)
}

/// Return the index of the highest-scoring fuzzy match for `query` across
/// `candidates`. Exact ties preserve original order.
pub fn best_fuzzy_match<'a, I>(query: &str, candidates: I) -> Option<usize>
where
    I: IntoIterator<Item = &'a str>,
{
    let mut best: Option<(usize, i32)> = None;
    for (index, candidate) in candidates.into_iter().enumerate() {
        let Some(score) = fuzzy_match_score(query, candidate) else {
            continue;
        };
        if best.is_none_or(|(_, best_score)| score > best_score) {
            best = Some((index, score));
        }
    }
    best.map(|(index, _)| index)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fuzzy_match_ranks_exact_prefix_word_start_and_subsequence_matches() {
        let items = [
            "ext. in",
            "1 kick",
            "2 bass synth",
            "3 electric guitar",
            "10 track 10",
            "26 track 7",
            "a reverb",
        ];

        assert_eq!(best_fuzzy_match("ext", items), Some(0));
        assert_eq!(best_fuzzy_match("kick", items), Some(1));
        assert_eq!(best_fuzzy_match("kck", items), Some(1));
        assert_eq!(best_fuzzy_match("bs", items), Some(2));
        assert_eq!(best_fuzzy_match("eg", items), Some(3));
        assert_eq!(best_fuzzy_match("10", items), Some(4));
        assert_eq!(best_fuzzy_match("track 7", items), Some(5));
        assert_eq!(best_fuzzy_match("t7", items), Some(5));
        assert_eq!(best_fuzzy_match("rev", items), Some(6));
        assert_eq!(best_fuzzy_match("   ", items), None);
        assert_eq!(best_fuzzy_match("zzz", items), None);
    }

    #[test]
    fn fuzzy_match_prefers_exact_and_shorter_candidates() {
        let items = ["default (main)", "main", "26 track 70", "26 track 7"];
        assert_eq!(best_fuzzy_match("main", items), Some(1));
        assert_eq!(best_fuzzy_match("track 7", items), Some(3));
    }

    #[test]
    fn typeahead_buffer_appends_edits_and_resets_after_idle_timeout() {
        let t0 = Instant::now();
        let mut search = TypeAheadSearch::new(Duration::from_millis(1_000));
        assert!(search.is_empty());
        assert!(!search.push_str(" ", t0));
        assert!(search.push_str("Ba", t0));
        assert_eq!(search.query(), "ba");
        assert!(search.push_str("ss", t0 + Duration::from_millis(200)));
        assert_eq!(search.query(), "bass");
        assert!(search.pop_char(t0 + Duration::from_millis(300)));
        assert_eq!(search.query(), "bas");
        // Pausing past reset_timeout begins a fresh search on the next character.
        assert!(search.push_str("k", t0 + Duration::from_millis(1_500)));
        assert_eq!(search.query(), "k");
        assert!(search.clear());
        assert!(search.is_empty());
        assert!(!search.pop_char(t0 + Duration::from_millis(1_600)));
    }

    #[test]
    fn printable_keystroke_ignores_shortcuts_and_extracts_text() {
        assert_eq!(
            printable_keystroke_text(&gpui::Keystroke::parse("a").unwrap()),
            Some("a")
        );
        assert_eq!(
            printable_keystroke_text(&gpui::Keystroke::parse("space").unwrap()),
            Some(" ")
        );
        assert_eq!(
            printable_keystroke_text(&gpui::Keystroke::parse("cmd-a").unwrap()),
            None
        );
        assert_eq!(
            printable_keystroke_text(&gpui::Keystroke::parse("escape").unwrap()),
            None
        );
        assert_eq!(
            printable_keystroke_text(&gpui::Keystroke::parse("backspace").unwrap()),
            None
        );
    }
}
