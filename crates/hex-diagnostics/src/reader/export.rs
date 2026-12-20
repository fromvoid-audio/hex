//! Bounded filtered exports preserve the lead-in to failures across long sessions.
use super::{FILTERED_TEXT_LIMIT, LogLine, MAX_LINES};
use std::collections::{BTreeMap, VecDeque};

const ERROR_CONTEXT: usize = 12;

/// Index by matching position, not sequence (legacy logs may have gaps or resets).
/// Evict ordinary records first, then warnings, then the oldest failure context.
#[derive(Default)]
pub(super) struct ExportLines {
    rows: BTreeMap<usize, LogLine>,
    ordinary: VecDeque<usize>,
    warnings: VecDeque<usize>,
    seen: usize,
    bytes: usize,
}

impl ExportLines {
    pub(super) fn push(&mut self, line: LogLine, limit: usize) {
        let index = self.seen;
        self.seen += 1;
        let size = line.text.len() + 1;
        if size > limit {
            return;
        }
        let level = line.event.as_ref().map(|event| event.level.as_str());
        if level == Some("error") {
            let start = index.saturating_sub(ERROR_CONTEXT);
            for queue in [&mut self.ordinary, &mut self.warnings] {
                while queue.back().is_some_and(|&key| key >= start) {
                    queue.pop_back();
                }
            }
        } else if level == Some("warn") || line.text.starts_with("diagnostics_loss ") {
            self.warnings.push_back(index);
        } else {
            self.ordinary.push_back(index);
        }
        self.rows.insert(index, line);
        self.bytes += size;
        while self.bytes > limit || self.rows.len() > MAX_LINES {
            let key = self
                .ordinary
                .pop_front()
                .or_else(|| self.warnings.pop_front());
            let removed = match key {
                Some(key) => self.rows.remove(&key),
                None => self.rows.pop_first().map(|(_, line)| line),
            };
            let Some(line) = removed else { break };
            self.bytes -= line.text.len() + 1;
        }
    }

    pub(super) fn finish(self) -> (Vec<LogLine>, usize) {
        let omitted = self.seen - self.rows.len();
        (self.rows.into_values().collect(), omitted)
    }
}

impl super::FilteredLog {
    /// Reserve clipboard metadata space without cutting off the last failure.
    /// Returns additional omissions, separate from the reader's original count.
    pub fn fit_excerpt(&mut self, bytes: usize) -> usize {
        let limit = bytes.min(FILTERED_TEXT_LIMIT);
        let lines = &mut self.snapshot.lines;
        if lines.iter().map(|line| line.text.len() + 1).sum::<usize>() <= limit {
            return 0;
        }
        let mut export = ExportLines::default();
        for line in lines.drain(..) {
            export.push(line, limit);
        }
        let (kept, omitted) = export.finish();
        *lines = kept;
        omitted
    }
}
