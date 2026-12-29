//! Reconstruct the recorded passes of a fixed saved range from the delivered
//! clocks. Turning Loop off leaves a linear tail after the last actual wrap.
//! Turning it on beyond the old end cannot retroactively add another pass.
use hex_project::LoopRegion;

pub(crate) struct RecordedPasses {
    first_frame: u64,
    first_pass: u64,
    last_pass: u64,
    region: Option<LoopRegion>,
}

impl RecordedPasses {
    pub(crate) fn new(
        first_frame: u64,
        first_pass: u64,
        last_pass: u64,
        saved: Option<LoopRegion>,
    ) -> Result<Self, &'static str> {
        if last_pass < first_pass {
            return Err("recording loop pass moved backwards");
        }
        let region = if last_pass == first_pass {
            None
        } else {
            Some(
                saved
                    .filter(|region| first_frame < region.end())
                    .ok_or("recorded wrap has no reachable loop end")?,
            )
        };
        Ok(Self {
            first_frame,
            first_pass,
            last_pass,
            region,
        })
    }

    pub(crate) fn wrapped_region(&self) -> Option<LoopRegion> {
        self.region
    }

    pub(crate) fn position(&self, delta: u64) -> Result<(u64, u64), &'static str> {
        if let Some(region) = self.region
            && let Some(after_first) = delta.checked_sub(region.end() - self.first_frame)
        {
            let width = region.end() - region.start();
            // The final pass can be longer than a loop. Cap the number of
            // complete cycles, then validate every receipt against that law.
            let cycles = (after_first / width).min(self.last_pass - self.first_pass - 1);
            let frame = region
                .start()
                .checked_add(after_first - cycles * width)
                .ok_or("recording frame overflow")?;
            return Ok((frame, self.first_pass + 1 + cycles));
        }
        Ok((
            self.first_frame
                .checked_add(delta)
                .ok_or("recording frame overflow")?,
            self.first_pass,
        ))
    }

    pub(crate) fn pieces(&self, end_frame: u64) -> Result<usize, &'static str> {
        let wraps = self.last_pass - self.first_pass;
        // A release exactly at a wrap contributes no empty terminal span.
        let tail = self.region.is_none_or(|region| end_frame != region.start());
        wraps
            .checked_add(u64::from(tail))
            .and_then(|n| usize::try_from(n).ok())
            .ok_or("recording loop count overflow")
    }

    pub(crate) fn span_length(&self, frame: u64, pass: u64, remaining: u64) -> u64 {
        match self.region {
            Some(region) if pass < self.last_pass => (region.end() - frame).min(remaining),
            _ => remaining,
        }
    }
}
