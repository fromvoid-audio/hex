//! Contiguous streamed source span rendering shared by Arrangement and Session.
use crate::{Frame, MediaPages, PreparedTrackMix, STREAM_PAGE_FRAMES, StreamedSourceMetadata};

/// Interpolate first. A missing neighbour is one missed output sample,
/// regardless of how many source taps were read on either side of the seam.
pub(crate) fn read_recorded_sample(
    source: &StreamedSourceMetadata,
    pages: &mut (impl MediaPages + ?Sized),
    at: u64,
    cycle: Option<crate::session_playback::recording_clock::AudioCycle>,
    position: u64,
    gain: f32,
) -> Option<Frame> {
    let key = source.key();
    let mut read = |index: u64| {
        let number = index / STREAM_PAGE_FRAMES as u64;
        let offset = (index % STREAM_PAGE_FRAMES as u64) as usize;
        let value = pages
            .page(key, number)
            .filter(|page| page.page_index == number)
            .and_then(|page| page.frames.get(offset).copied());
        if value.is_none() {
            pages.request_page(key, number);
        }
        value
    };
    let value = match cycle {
        Some(c) => c.read(at, read),
        None => read(position),
    }
    .map(|sample| sample.map(|v| v * gain));
    let (_, fades) = pages.page_and_miss_fades(key, position / STREAM_PAGE_FRAMES as u64);
    if let Some(fades) = fades {
        // The performance cursor advances exactly once per output sample,
        // even at fractional rate and through wraps.
        let mut voice = fades.directed_voice(key, at, false);
        Some(match value {
            Some(sample) => voice.present(sample),
            None => voice.missing(),
        })
    } else {
        value
    }
}

/// Keep the applied envelope upstream of miss concealment so a missing
/// page holds the actual last audible sample, even during a live edit.
#[derive(Clone, Copy)]
pub(crate) enum SpanFade<'a> {
    Authored(&'a hex_project::ClipFade, u64),
    Live(&'a dyn Fn(u64) -> f32),
}

impl SpanFade<'_> {
    fn gain_at(self, frame: u64) -> f32 {
        match self {
            Self::Authored(fade, start) => fade.gain_at(frame.saturating_sub(start)),
            Self::Live(gain) => gain(frame),
        }
    }
}

/// Add one contiguous streamed source span, split at its page boundary. Both
/// Arrangement clips and Session one-shots use this path so page validation,
/// short-page silence, and bounded miss requests have one implementation.
#[derive(Clone, Copy)]
pub(crate) struct StreamedPageSpan<'a> {
    pub source_frame: u64,
    pub reversed: bool,
    pub timeline_frame: u64,
    pub output_offset: usize,
    pub count: usize,
    pub gain: f32,
    pub fade: Option<SpanFade<'a>>,
    pub event_fades: Option<(&'a crate::clip::EventFades, u64)>,
}

pub(crate) fn render_streamed_page_span(
    mix: PreparedTrackMix,
    source: &StreamedSourceMetadata,
    span: StreamedPageSpan<'_>,
    output: &mut [Frame],
    pages: &mut (impl MediaPages + ?Sized),
) -> usize {
    render_streamed_page_span_captured(mix, source, span, output, pages, None)
}

fn render_forward_streamed_page_span_captured(
    mix: PreparedTrackMix,
    source: &StreamedSourceMetadata,
    span: StreamedPageSpan<'_>,
    output: &mut [Frame],
    pages: &mut (impl MediaPages + ?Sized),
    mut capture: Option<&mut [Frame]>,
) -> usize {
    let StreamedPageSpan {
        source_frame,
        reversed: _,
        timeline_frame,
        output_offset,
        count: requested_count,
        fade,
        event_fades,
        gain: clip_gain,
    } = span;
    if requested_count == 0 {
        return 0;
    }
    let page_index = source_frame / STREAM_PAGE_FRAMES as u64;
    let page_offset = (source_frame % STREAM_PAGE_FRAMES as u64) as usize;
    let count = requested_count.min(STREAM_PAGE_FRAMES - page_offset);
    let Some(output_end) = output_offset.checked_add(count) else {
        return 0;
    };
    let Some(destination) = output.get_mut(output_offset..output_end) else {
        return 0;
    };
    let (page, fades) = pages.page_and_miss_fades(source.key(), page_index);
    let (frames, valid) = match page {
        Some(page) if page.page_index == page_index => (page.frames, true),
        _ => (&[][..], false),
    };
    let available = frames.len().saturating_sub(page_offset).min(count);
    let mut voice = fades.map(|fades| fades.directed_voice(source.key(), source_frame, false));
    // For ordinary stems the complete forward span is present and the miss
    // envelope is at unity. Update the held voice once and let the contiguous
    // stereo mix vectorize. Fades, capture, matrix processing and incomplete
    // pages retain their sample-accurate path below.
    let direct = if valid
        && available == count
        && fade.is_none()
        && event_fades.is_none()
        && clip_gain == 1.0
        && capture.is_none()
    {
        mix.direct_channel_gains().and_then(|gain| {
            let input = frames.get(page_offset..page_offset + count)?;
            voice
                .as_mut()
                .is_none_or(|v| v.continue_unfaded_forward(input))
                .then_some((input, gain))
        })
    } else {
        None
    };
    if let Some((input, gain)) = direct {
        for (out, sample) in destination.iter_mut().zip(input) {
            out[0] += sample[0] * gain[0];
            out[1] += sample[1] * gain[1];
        }
    } else {
        for (offset, destination) in destination.iter_mut().take(available).enumerate() {
            let mut sample = frames[page_offset + offset];
            if let Some((fades, start)) = event_fades {
                let gain = fades.gain_at(timeline_frame - start + offset as u64);
                sample = sample.map(|channel| channel * gain);
            }
            if let Some(fade) = fade
                && let Some(frame) = timeline_frame.checked_add(offset as u64)
            {
                let gain = fade.gain_at(frame);
                sample[0] *= gain;
                sample[1] *= gain;
            }
            if clip_gain != 1.0 {
                sample[0] *= clip_gain;
                sample[1] *= clip_gain;
            }
            if let Some(voice) = voice.as_mut() {
                sample = voice.present(sample);
            }
            mix.add_captured(
                destination,
                sample,
                capture
                    .as_deref_mut()
                    .and_then(|frames| frames.get_mut(output_offset + offset)),
            );
        }
    }
    let incomplete = !valid || available < count;
    // Immediate bounded lookahead (#4075, #14487): start prefetching the next
    // page from the first present callback of the current page instead of
    // waiting until the second half (46.4 ms cliff at 44.1 kHz). The provider
    // bounds depth/concurrency and yields whenever real demand is pending.
    let next_page = page_index.checked_add(1);
    let prefetch = valid
        && next_page.is_some_and(|next| {
            next.checked_mul(STREAM_PAGE_FRAMES as u64)
                .is_some_and(|start| start < source.playback_frames())
        });
    if let Some(mut voice) = voice {
        if valid && available < count {
            // A valid short page is the end of the source: true silence.
            voice.end();
        } else if !valid {
            // Conceal the miss with the held sample under the falling gain.
            for (offset, destination) in destination.iter_mut().enumerate().skip(available) {
                let sample = voice.missing();
                if sample == [0.0; 2] {
                    continue;
                }
                mix.add_captured(
                    destination,
                    sample,
                    capture
                        .as_deref_mut()
                        .and_then(|frames| frames.get_mut(output_offset + offset)),
                );
            }
        }
    }
    if incomplete {
        pages.request_page(source.key(), page_index);
    } else if prefetch && let Some(next) = next_page {
        pages.prefetch_page(source.key(), next);
    }
    count
}

pub(crate) fn render_streamed_page_span_captured(
    mix: PreparedTrackMix,
    source: &StreamedSourceMetadata,
    span: StreamedPageSpan<'_>,
    output: &mut [Frame],
    pages: &mut (impl MediaPages + ?Sized),
    mut capture: Option<&mut [Frame]>,
) -> usize {
    if !span.reversed {
        return render_forward_streamed_page_span_captured(
            mix, source, span, output, pages, capture,
        );
    }
    let StreamedPageSpan {
        source_frame,
        reversed: _,
        timeline_frame,
        output_offset,
        count: requested_count,
        fade,
        event_fades: _,
        gain: clip_gain,
    } = span;
    if requested_count == 0 {
        return 0;
    }
    let page_index = source_frame / STREAM_PAGE_FRAMES as u64;
    let page_offset = (source_frame % STREAM_PAGE_FRAMES as u64) as usize;
    let count = requested_count.min(page_offset + 1);
    let Some(output_end) = output_offset.checked_add(count) else {
        return 0;
    };
    let Some(destination) = output.get_mut(output_offset..output_end) else {
        return 0;
    };
    let (page, fades) = pages.page_and_miss_fades(source.key(), page_index);
    let (frames, valid) = match page {
        Some(page) if page.page_index == page_index => (page.frames, true),
        _ => (&[][..], false),
    };
    let mut voice = fades.map(|fades| fades.directed_voice(source.key(), source_frame, true));
    let mut incomplete = !valid;
    for (offset, destination) in destination.iter_mut().enumerate() {
        let source_offset = page_offset - offset;
        let sample = if let Some(&sample) = frames.get(source_offset).filter(|_| valid) {
            let mut sample = sample;
            if let Some(fade) = fade
                && let Some(frame) = timeline_frame.checked_add(offset as u64)
            {
                let gain = fade.gain_at(frame);
                sample[0] *= gain;
                sample[1] *= gain;
            }
            if clip_gain != 1.0 {
                sample[0] *= clip_gain;
                sample[1] *= clip_gain;
            }
            voice.as_mut().map_or(sample, |voice| voice.present(sample))
        } else if valid {
            // A short valid page denotes source-end silence, not a missing page.
            incomplete = true;
            if let Some(voice) = voice.take() {
                voice.end();
            }
            continue;
        } else {
            let sample = voice.as_mut().map_or([0.0; 2], |voice| voice.missing());
            if sample == [0.0; 2] {
                continue;
            }
            sample
        };
        mix.add_captured(
            destination,
            sample,
            capture
                .as_deref_mut()
                .and_then(|frames| frames.get_mut(output_offset + offset)),
        );
    }
    let prefetch_page = page_index.checked_sub(1);
    if incomplete {
        pages.request_page(source.key(), page_index);
    } else if valid && let Some(next) = prefetch_page {
        pages.prefetch_page(source.key(), next);
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BorrowedMediaPage, StreamSourceKey};

    struct StubPages {
        page0: Vec<Frame>,
        requested: Vec<(StreamSourceKey, u64)>,
        prefetched: Vec<(StreamSourceKey, u64)>,
    }

    impl MediaPages for StubPages {
        fn page(
            &mut self,
            _key: StreamSourceKey,
            page_index: u64,
        ) -> Option<BorrowedMediaPage<'_>> {
            (page_index == 0 && !self.page0.is_empty()).then_some(BorrowedMediaPage {
                page_index: 0,
                frames: &self.page0,
            })
        }

        fn request_page(&mut self, key: StreamSourceKey, page_index: u64) {
            self.requested.push((key, page_index));
        }

        fn prefetch_page(&mut self, key: StreamSourceKey, page_index: u64) {
            self.prefetched.push((key, page_index));
        }
    }

    #[test]
    fn forward_and_missing_streamed_spans_mix_or_request_page() {
        let mut editor =
            hex_project::Editor::new(hex_project::Project::new(48_000).unwrap(), 4).unwrap();
        let hex_project::Created::Asset(asset) = editor
            .execute(hex_project::Command::from(
                hex_project::ClipCommand::AddAsset {
                    path: "span.wav".into(),
                    sample_rate: 48_000,
                    frames: 4,
                },
            ))
            .unwrap()
        else {
            panic!("asset");
        };
        let key = StreamSourceKey::new(1, asset);
        let meta = StreamedSourceMetadata::new(
            key,
            48_000,
            48_000,
            4,
            4,
            hex_project::IDENTITY_CONVERSION,
            [0; 32],
        )
        .unwrap();
        let mut pages = StubPages {
            page0: vec![[0.5, -0.5], [1.0, -1.0], [0.25, -0.25], [0.0, 0.0]],
            requested: Vec::new(),
            prefetched: Vec::new(),
        };
        let mut out = [[0.0; 2]; 4];
        let rendered = render_streamed_page_span(
            PreparedTrackMix::identity(),
            &meta,
            StreamedPageSpan {
                source_frame: 0,
                reversed: false,
                timeline_frame: 0,
                output_offset: 0,
                count: 2,
                gain: 0.5,
                event_fades: None,
                fade: None,
            },
            &mut out,
            &mut pages,
        );
        assert_eq!(rendered, 2);
        assert_eq!(out[0], [0.25, -0.25]);
        assert_eq!(out[1], [0.5, -0.5]);
        assert!(pages.requested.is_empty());

        let mut missing_pages = StubPages {
            page0: Vec::new(),
            requested: Vec::new(),
            prefetched: Vec::new(),
        };
        let mut silent = [[0.0; 2]; 2];
        let count = render_streamed_page_span(
            PreparedTrackMix::identity(),
            &meta,
            StreamedPageSpan {
                source_frame: 0,
                reversed: false,
                timeline_frame: 0,
                output_offset: 0,
                count: 2,
                gain: 1.0,
                event_fades: None,
                fade: None,
            },
            &mut silent,
            &mut missing_pages,
        );
        assert_eq!(count, 2);
        assert_eq!(silent, [[0.0; 2]; 2]);
        assert_eq!(missing_pages.requested, vec![(key, 0)]);
    }
}
