//! Clip-local listening on the existing sample preview output. No transport
//! or project commands. Each retarget replaces one cancellable preparation.
use super::{ClipId, EditorView};
use crate::editor::{EditorMode, audio_event_editor::prepared_event_root_waveform};
use gpui::Context;
use hex_engine::Audio;
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Target {
    project: u64,
    clip: ClipId,
    revision: u64,
    bounds: (u64, u64),
}
pub(super) struct Audition {
    target: Target,
    output: u64,
    request: u64,
    _job: gpui::Task<()>,
}
impl Audition {
    fn owns(&self, view: &EditorView) -> bool {
        view.audio.as_ref().is_some_and(|audio| {
            audio.control.output_identity() == Some(self.output)
                && audio
                    .control
                    .preview_snapshot()
                    .is_some_and(|p| p.generation == self.request)
        })
    }
}

struct Source {
    waveform: Arc<hex_session::CachedWaveform>,
    first: usize,
    end: usize,
}

impl Source {
    fn prepare(self) -> Result<Audio, String> {
        let pcm = self
            .waveform
            .resident_source_pcm()
            .ok_or("scope requires resident audio")?;
        let frames = pcm
            .frames()
            .get(self.first..self.end)
            .filter(|s| !s.is_empty())
            .ok_or("scope is outside available audio")?;
        let rate = pcm.sample_rate();
        // Keep the real join intact. Only taper the artificial outer cut,
        // with a short silence separating successive listens.
        let width = frames.len().min((rate as usize / 5).clamp(1, 48_000));
        let gap = (rate as usize / 10).min(24_000);
        let mut output = Vec::with_capacity(width * 2 + gap);
        output.extend_from_slice(&frames[frames.len() - width..]);
        output.extend_from_slice(&frames[..width]);
        let fade = (rate as usize / 200).min(width / 2);
        for i in 0..fade {
            let gain = i as f32 / fade as f32;
            for k in [i, 2 * width - 1 - i] {
                output[k] = output[k].map(|s| s * gain);
            }
        }
        output.resize(width * 2 + gap, [0.; 2]);
        Audio::new(rate, output).map_err(|e| e.to_string())
    }
}

impl EditorView {
    pub(in crate::editor) fn seam_active(&self) -> bool {
        self.audio_detail.clip_loop.seam.is_some()
    }

    fn seam_target(&self) -> Option<Target> {
        if self.mode != EditorMode::Arrangement
            || !self.audio_detail.clip_view_open
            || self.device_panel.active
        {
            return None;
        }
        let state = self.state.as_ref()?;
        let clip = self.detail_clip_id()?;
        let original = state.project.clip(clip)?;
        let bounds = self.displayed_audio_scope(original, state.revision);
        Some(Target {
            project: self.project_generation,
            clip,
            revision: state.revision,
            bounds,
        })
    }

    fn seam_source(&self, target: Target) -> Option<Source> {
        let state = self.state.as_ref()?;
        let clip = state.project.clip(target.clip)?;
        let (first, end) = target.bounds;
        let (waveform, first, end) = if let Some(root) = clip.audio_edit() {
            // The outer arrangement may already be cropped or repeated.
            // Read only the accepted forward editor root.
            if root.content_view.is_some() {
                return None;
            }
            let waveform =
                prepared_event_root_waveform(clip, state.audio_clip_waveforms.get(&target.clip)?)?;
            let tempo = state.project.tempo_map();
            (
                waveform,
                root.root_frame_at(first, tempo).ok()?,
                root.root_frame_at(end, tempo).ok()?,
            )
        } else {
            if clip.source_phase() != 0 || end > clip.source_length() {
                return None;
            }
            (
                state.waveforms.get(&clip.asset())?,
                clip.source_offset().checked_add(first)?,
                clip.source_offset().checked_add(end)?,
            )
        };
        let pcm = waveform.resident_source_pcm()?;
        if pcm.sample_rate() != self.audio.as_ref()?.sample_rate {
            return None;
        }
        Some(Source {
            waveform: Arc::clone(waveform),
            first: usize::try_from(first).ok()?,
            end: usize::try_from(end).ok()?,
        })
    }

    fn stop_seam(&mut self) {
        if let Some(active) = self.audio_detail.clip_loop.seam.take()
            && active.owns(self)
            && let Some(audio) = self.audio.as_mut()
        {
            audio.control.preview_cancel();
        }
    }

    pub(in crate::editor) fn toggle_seam(&mut self, cx: &mut Context<Self>) {
        if self.seam_active() {
            self.stop_seam();
        } else if let Some(target) = self.seam_target() {
            self.start_seam(target, cx);
        }
        cx.notify();
    }

    pub(in crate::editor) fn reconcile_seam(&mut self, cx: &mut Context<Self>) {
        let Some(active) = self.audio_detail.clip_loop.seam.as_ref() else {
            return;
        };
        if !active.owns(self) {
            self.stop_seam();
            return;
        }
        let previous = active.target;
        let Some(next) = self
            .seam_target()
            .filter(|n| n.project == previous.project && n.clip == previous.clip)
        else {
            self.stop_seam();
            return;
        };
        if next != previous {
            self.stop_seam();
            self.start_seam(next, cx);
        }
    }

    fn start_seam(&mut self, target: Target, cx: &mut Context<Self>) {
        let Some(output) = self
            .audio
            .as_ref()
            .and_then(|a| a.control.output_identity())
        else {
            self.error = Some("seam audition requires an audio output".into());
            return;
        };
        let Some(source) = self.seam_source(target) else {
            self.error = Some(
                "seam audition requires a forward, resident audio scope at output rate".into(),
            );
            return;
        };
        self.cancel_browser_sample_playback();
        let Some(audio) = self.audio.as_mut() else {
            return;
        };
        let gain = self.surfaces.browser.read(cx).state.audition_gain;
        let request = match audio
            .control
            .preview_set_gain(gain)
            .and_then(|()| audio.control.preview_request())
        {
            Ok(token) => token,
            Err(e) => {
                self.error = Some(e.to_string().into());
                return;
            }
        };
        let work = cx
            .background_executor()
            .spawn(async move { source.prepare() });
        let job =
            cx.spawn(async move |this, cx| {
                let pcm = work.await;
                let _ =
                    this.update(cx, |v, cx| {
                        if !v.audio_detail.clip_loop.seam.as_ref().is_some_and(|s| {
                            s.output == output && s.request == request && s.owns(v)
                        }) {
                            return;
                        }
                        if v.seam_target() != Some(target) {
                            v.reconcile_seam(cx);
                            cx.notify();
                            return;
                        }
                        let Some(audio) = v.audio.as_mut() else {
                            return;
                        };
                        if let Err(error) = pcm.and_then(|pcm| {
                            audio
                                .control
                                .preview_publish_loop(request, pcm)
                                .map_err(|e| e.to_string())
                        }) {
                            v.stop_seam();
                            v.error = Some(error.into());
                            cx.notify();
                        }
                    });
            });
        self.audio_detail.clip_loop.seam = Some(Audition {
            target,
            output,
            request,
            _job: job,
        });
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use super::*;
    #[test]
    fn exact_tail_then_head_preserves_the_join_and_tapers_only_outer_edges() {
        let mut frames = vec![[0.8; 2]; 48_000];
        frames[29_999] = [-0.7, 0.2];
        frames[3000] = [0.3, -0.5];
        let waveform = Arc::new(
            hex_media::waveform::summarize(&Audio::new(48000, frames).unwrap(), 256).unwrap(),
        );
        let build = |first, end| {
            Source {
                waveform: Arc::clone(&waveform),
                first,
                end,
            }
            .prepare()
        };
        let result = build(3000, 30000).unwrap();
        let output = result.frames();
        assert_eq!(output.len(), 24000);
        assert_eq!(output[0], [0.; 2]);
        assert_eq!(output[9599], [-0.7, 0.2]);
        assert_eq!(output[9600], [0.3, -0.5]);
        assert!(output[19199..].iter().all(|s| *s == [0.; 2]));
        assert_eq!(&build(3000, 3001).unwrap().frames()[..2], &[[0.3, -0.5]; 2]);
        assert!(build(20, 20).is_err());
        assert!(build(4, 48001).is_err());
    }
}
