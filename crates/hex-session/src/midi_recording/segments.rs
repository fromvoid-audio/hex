//! Independent, owned Console clips from one ordered keyboard admission.
use super::{CompletedMidiTake, finish::validate_notes};

impl CompletedMidiTake {
    /// Split on confirmed performance frames after latency compensation.
    /// Each cut is the first frame of the following cell. A held key ends
    /// with its original cell and does not create another attack. Empty
    /// segments retain their place so later destinations cannot slide up.
    /// On refusal the entire take is returned intact for recovery.
    pub fn into_console_segments(
        self,
        first: u64,
        cuts: &[u64],
    ) -> Result<Vec<Self>, (Self, &'static str)> {
        let mut segments = match self.reserve_segments(first, cuts) {
            Ok(segments) => segments,
            Err(reason) => return Err((self, reason)),
        };
        let mut notes = self.notes.into_iter().peekable();
        let mut expressions = self.expressions.into_iter();
        for segment in &mut segments {
            let end = segment.stop_frame;
            while let Some(mut note) = notes.next_if(|note| note.start_frame < end) {
                note.end_frame = note.end_frame.min(end);
                segment.notes.push(note);
                if let Some(mut curve) = expressions.next() {
                    curve
                        .points
                        .truncate(curve.points.partition_point(|p| p.frame <= end));
                    segment.expressions.push(curve);
                }
            }
        }
        Ok(segments)
    }

    fn reserve_segments(&self, first: u64, cuts: &[u64]) -> Result<Vec<Self>, &'static str> {
        const INVALID: &str = "invalid console recording boundaries";
        const CAPACITY: &str = "could not reserve consecutive midi clips";
        if self.author_order.is_some() || cuts.len() >= hex_project::MAX_SCENES {
            return Err(INVALID);
        }
        validate_notes(
            &self.notes,
            &self.expressions,
            first,
            self.stop_frame,
            self.stop_frame,
        )?;
        let mut segments = Vec::new();
        segments
            .try_reserve_exact(cuts.len() + 1)
            .map_err(|_| CAPACITY)?;
        let mut start = first;
        let mut remaining = self.notes.as_slice();
        for stop_frame in cuts.iter().copied().chain([self.stop_frame]) {
            if stop_frame <= start || stop_frame > self.stop_frame {
                return Err(INVALID);
            }
            let count = remaining.partition_point(|n| n.start_frame < stop_frame);
            let mut notes = Vec::new();
            notes.try_reserve_exact(count).map_err(|_| CAPACITY)?;
            let mut expressions = Vec::new();
            if !self.expressions.is_empty() {
                expressions.try_reserve_exact(count).map_err(|_| CAPACITY)?;
            }
            segments.push(Self {
                stop_frame,
                notes,
                expressions,
                author_order: None,
            });
            remaining = &remaining[count..];
            start = stop_frame;
        }
        Ok(segments)
    }
}
