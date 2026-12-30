//! Finite Console reads use the original placement clock, independent of transport wraps.
use crate::stream_demand::StreamResourceExtent;
use crate::{
    Clip, Frame, Invalid, MediaPages, PreparedAudioClipView, PreparedTrackMix, clip_index,
};

pub(crate) struct AudioPlacement {
    body: hex_project::Clip,
    clips: Vec<Clip>,
    index: Vec<clip_index::ClipIndexEntry>,
    pub(crate) streamed: bool,
    pub(super) view: Option<PreparedAudioClipView>,
}

impl AudioPlacement {
    pub(crate) fn new(
        body: &hex_project::Clip,
        clips: Vec<Clip>,
        streamed: bool,
        view: Option<PreparedAudioClipView>,
    ) -> Result<Self, Invalid> {
        let mut index = Vec::new();
        index
            .try_reserve_exact(clips.len())
            .map_err(|_| Invalid("console audio index allocation failed"))?;
        clip_index::fill(&clips, Clip::index_bounds, &mut index)
            .map_err(|_| Invalid("console audio index capacity exceeded"))?;
        Ok(Self {
            body: body.clone(),
            clips,
            index,
            streamed,
            view,
        })
    }

    // Compare on the control thread so live handoff needs only pointer identity.
    pub(super) fn same_reads(&self, next: &Self) -> bool {
        fn stream(clip: &Clip) -> Option<&crate::StreamedSourceMetadata> {
            clip.metadata.as_ref()?.streamed.as_deref()
        }
        self.body == next.body
            && self.clips.len() == next.clips.len()
            && self
                .clips
                .iter()
                .zip(&next.clips)
                .all(|(a, b)| match (&a.audio, &b.audio) {
                    (Some(a), Some(b)) => a.shares_pcm_with(b),
                    (None, None) => stream(a) == stream(b),
                    _ => false,
                })
    }

    fn visit(
        &self,
        elapsed: u64,
        frames: usize,
        one_pass: bool,
        visit: impl FnMut(&Clip, u64, u64, usize),
    ) {
        if elapsed >= self.body.duration() {
            return;
        }
        let start = self.body.start() + elapsed;
        let end = start
            .saturating_add(frames as u64)
            .min(self.body.start() + self.body.duration());
        clip_index::visit_audio(&self.index, &self.clips, start, end, one_pass, visit);
    }

    pub(crate) fn render<P: MediaPages + ?Sized>(
        &self,
        elapsed: u64,
        output: &mut [Frame],
        mix: PreparedTrackMix,
        mut pages: Option<&mut P>,
    ) {
        self.visit(elapsed, output.len(), false, |clip, start, end, offset| {
            let dest = &mut output[offset..];
            if clip.is_streamed() {
                if let Some(pages) = pages.as_deref_mut() {
                    clip.visit_streamed_spans(start, end, |source, span| {
                        crate::render_streamed_page_span(mix, source, span, dest, pages)
                    });
                }
            } else {
                crate::Track::render_resident_clip(clip, start, end, dest, None, mix);
            }
        });
    }

    pub(crate) fn visit_pages(
        &self,
        elapsed: u64,
        frames: usize,
        visit: &mut impl FnMut(StreamResourceExtent) -> Result<(), Invalid>,
    ) -> Result<(), Invalid> {
        let mut result = Ok(());
        self.visit(elapsed, frames, true, |clip, start, end, _| {
            if result.is_ok() && clip.is_streamed() {
                result = clip.visit_stream_demand(start, end, &mut |page| visit(page.into()));
            }
        });
        result
    }
}
