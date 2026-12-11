//! Private VST3 processors for one isolated Arrangement bounce item.
use super::*;
use hex_audio::plugin_effects::{NativeEffect, NativeEffectCallbacks, OfflineEffectPreparation};
use hex_audio::plugin_worker::NativeWorker;
use hex_engine::AudioCandidateEffects;
use hex_export::{ExportControl, ExportError, ForeignBounceRenderer};
use hex_session::service::OfflineBounceSource;

const MAX_OFFLINE_PLUGIN_PREP_WORKERS: usize = 4;

fn run_bounded_parallel<T: Send, U: Send>(
    items: Vec<T>,
    control: &ExportControl,
    storage_error: &'static str,
    work: impl Fn(T) -> Result<U, String> + Sync,
) -> Result<Vec<U>, String> {
    let mut output = Vec::new();
    output
        .try_reserve_exact(items.len())
        .map_err(|_| storage_error)?;
    if items.len() <= 1 {
        for item in items {
            if control.is_cancelled() {
                return Err("bounce cancelled".into());
            }
            output.push(work(item)?);
        }
        return Ok(output);
    }
    let count = items.len();
    let worker_count = count.min(MAX_OFFLINE_PLUGIN_PREP_WORKERS);
    let queue = std::sync::Mutex::new(
        items
            .into_iter()
            .enumerate()
            .collect::<std::collections::VecDeque<_>>(),
    );
    let failed = std::sync::atomic::AtomicBool::new(false);
    let mut results: Vec<Option<Result<U, String>>> = (0..count).map(|_| None).collect();
    let results_mutex = std::sync::Mutex::new(&mut results);
    std::thread::scope(|scope| {
        for _ in 0..worker_count {
            scope.spawn(|| {
                loop {
                    let next = queue.lock().ok().and_then(|mut q| q.pop_front());
                    let Some((idx, item)) = next else {
                        break;
                    };
                    if failed.load(std::sync::atomic::Ordering::Acquire) || control.is_cancelled() {
                        drop(item);
                        continue;
                    }
                    let outcome = work(item);
                    if outcome.is_err() {
                        failed.store(true, std::sync::atomic::Ordering::Release);
                    }
                    if let Ok(mut guard) = results_mutex.lock() {
                        guard[idx] = Some(outcome);
                    }
                }
            });
        }
    });
    for slot in results {
        output.push(slot.unwrap_or_else(|| Err("bounce cancelled".into()))?);
    }
    Ok(output)
}

impl Plugins {
    pub(in crate::native_audio) fn prepare_offline_bounce(
        &mut self,
        input: ResidentEffectPreparation<'_>,
        control: &ExportControl,
        capacity: usize,
    ) -> Result<Option<Box<dyn OfflineBounceSource>>, String> {
        if !input.requires_plugin_profile() {
            return Ok(None);
        }
        let mut count = 0;
        input.visit_plugin_devices(|_, _, _| {
            count += 1;
            if count > capacity {
                return Err("offline vst3 processor limit reached".into());
            }
            Ok(())
        })?;
        if count == 0 {
            return Err("offline vst3 processor unavailable".into());
        }
        let catalog = self.load_catalog_cached()?;
        let host = self
            .host
            .as_ref()
            .ok_or("qualified vst3 helper unavailable")?;
        struct OfflineDeviceSpec<'a> {
            source: hex_plugin_catalog::PluginSelection,
            owner: ProcessorChainOwner,
            device_id: u64,
            profile: PluginProfile,
            state: &'a NativeDeviceState,
            authored: Option<AuthoredSelection>,
            bypassed: bool,
        }
        let mut specs = Vec::new();
        specs
            .try_reserve_exact(count)
            .map_err(|_| "offline vst3 processor storage unavailable")?;
        input.visit_plugin_devices(|destination, device, state| {
            if control.is_cancelled() {
                return Err("bounce cancelled".into());
            }
            let (profile, role) = if destination.is_instrument() {
                (
                    PluginProfile::Instrument,
                    hex_plugin_catalog::PluginRole::Instrument,
                )
            } else {
                (
                    PluginProfile::Effect,
                    hex_plugin_catalog::PluginRole::Effect,
                )
            };
            let identity = Hosting::saved_identity_on_control(state)?;
            let source = catalog.resolve_plugin(
                identity.class.bytes(),
                identity.binary.executable_sha256,
                identity.binary.info_sha256,
                role,
            )?;
            let authored = super::edits::requested_selection(&input, device)?;
            let bypassed = input
                .plugin_device_bypassed(device)
                .ok_or("offline vst3 device is missing")?;
            specs.push(OfflineDeviceSpec {
                source,
                owner: destination.owner(),
                device_id: device,
                profile,
                state,
                authored,
                bypassed,
            });
            Ok(())
        })?;
        let sample_rate = input.sample_rate();
        let effects = run_bounded_parallel(
            specs,
            control,
            "offline vst3 processor storage unavailable",
            |spec| {
                host.prepare_offline_effect_on_control(
                    hex_audio::plugin_effects::OfflineEffectRequest {
                        selection: EffectSelection {
                            module: &spec.source.module,
                            executable: &spec.source.executable_relative_path,
                            cid: spec.source.cid,
                            executable_sha256: &spec.source.executable_sha256,
                            info_sha256: &spec.source.info_sha256,
                        },
                        owner: spec.owner,
                        device_id: spec.device_id,
                        sample_rate,
                        profile: spec.profile,
                        state: spec.state,
                        authored: spec.authored.as_ref(),
                        bypassed: spec.bypassed,
                    },
                )
            },
        )?;
        let mut bytes = 0_usize;
        // Serial processors may extend one another's tails. Sum the known
        // lengths conservatively, including when a group contains branches.
        let mut tail = Some(0_u64);
        for effect in &effects {
            bytes = bytes
                .checked_add(effect.retained_data_bytes())
                .ok_or("offline vst3 worker storage unavailable")?;
            tail = tail
                .zip(effect.finite_tail_frames())
                .and_then(|(sum, frames)| sum.checked_add(frames));
        }
        if control.is_cancelled() {
            return Err("bounce cancelled".into());
        }
        let quantum = effects
            .first()
            .map(|effect| usize::from(effect.prepared().quantum_frames()))
            .ok_or("offline vst3 processor unavailable")?;
        Ok(Some(Box::new(PrivateProcessors {
            preparing: Some(effects),
            effects: None,
            running: None,
            bytes,
            quantum,
            tail,
        })))
    }
}

struct PrivateProcessors {
    preparing: Option<Vec<OfflineEffectPreparation>>,
    effects: Option<Vec<NativeEffect>>,
    running: Option<(Vec<NativeWorker>, NativeEffectCallbacks)>,
    bytes: usize,
    quantum: usize,
    tail: Option<u64>,
}

impl PrivateProcessors {
    fn render_block_inner(
        &mut self,
        playback: &mut hex_engine::SessionPlayback,
        output: &mut [hex_engine::Frame],
        pages: Option<&mut dyn hex_engine::MediaPages>,
        capture: Option<&mut hex_engine::OutputCapture<'_, '_>>,
        control: &ExportControl,
    ) -> Result<(), ExportError> {
        if let Some(effects) = self.effects.take() {
            self.running = Some(
                NativeEffectCallbacks::from_effects_on_control(effects)
                    .map_err(|_| ExportError::Invalid("offline vst3 endpoint unavailable"))?,
            );
        }
        let (workers, callbacks) = self
            .running
            .as_mut()
            .ok_or(ExportError::Invalid("offline vst3 source unavailable"))?;
        callbacks
            .begin_host_callback(output.len())
            .map_err(|_| ExportError::Invalid("offline vst3 block refused"))?;
        let render_result = if let Some(capture) = capture {
            playback.render_with_foreign_processors_and_capture(output, pages, capture, callbacks)
        } else {
            playback.render_with_foreign_processors(output, pages, None, None, callbacks)
        };
        if let Err(error) = render_result {
            let _ = callbacks.finish_host_callback(false);
            return Err(ExportError::SessionRender(error));
        }
        callbacks
            .finish_host_callback(true)
            .map_err(|_| ExportError::Invalid("offline vst3 block failed"))?;
        callbacks
            .wait_offline_on_control(workers, || control.is_cancelled())
            .map_err(|error| {
                if control.is_cancelled() {
                    ExportError::Cancelled
                } else {
                    ExportError::Media(error.to_string())
                }
            })
    }
}

impl OfflineBounceSource for PrivateProcessors {
    fn retained_data_bytes(&self) -> usize {
        self.bytes
    }

    fn prepare(
        &self,
        compile: &mut dyn FnMut(
            &AudioCandidateEffects<'_, '_>,
        ) -> Result<PreparedRevision, hex_engine::Invalid>,
    ) -> Result<PreparedRevision, String> {
        let effects = self
            .preparing
            .as_deref()
            .ok_or("offline vst3 source already prepared")?;
        OfflineEffectPreparation::prepare_revision_on_control(effects, compile)
    }
    fn finalize_on_control(
        &mut self,
        revision: &PreparedRevision,
        control: &ExportControl,
    ) -> Result<(), String> {
        let observation = hex_engine::PreparedPlaybackObservation::prepare_on_control(revision)
            .map_err(|e| e.to_string())?;
        let sources = self
            .preparing
            .take()
            .ok_or("offline vst3 source already finalized")?;
        let effects = run_bounded_parallel(
            sources,
            control,
            "offline vst3 final storage unavailable",
            |source| source.complete_on_control(&observation, || control.is_cancelled()),
        )?;
        let mut bytes = 0_usize;
        for effect in &effects {
            bytes = effect
                .constructor_storage_on_control()
                .and_then(|s| s.data_bytes())
                .and_then(|n| bytes.checked_add(n))
                .ok_or("offline vst3 final storage unavailable")?;
        }
        self.bytes = self.bytes.max(bytes);
        self.effects = Some(effects);
        Ok(())
    }
}

impl ForeignBounceRenderer for PrivateProcessors {
    fn max_block_frames(&self) -> usize {
        self.quantum
    }
    fn tail_is_drained(&self, frames_since_end: u64) -> bool {
        self.tail.is_some_and(|tail| frames_since_end >= tail)
    }
    fn has_unbounded_tail(&self) -> bool {
        self.tail.is_none()
    }

    fn render_block(
        &mut self,
        playback: &mut hex_engine::SessionPlayback,
        output: &mut [hex_engine::Frame],
        pages: Option<&mut dyn hex_engine::MediaPages>,
        control: &ExportControl,
    ) -> Result<(), ExportError> {
        self.render_block_inner(playback, output, pages, None, control)
    }

    fn render_block_with_capture(
        &mut self,
        playback: &mut hex_engine::SessionPlayback,
        output: &mut [hex_engine::Frame],
        pages: Option<&mut dyn hex_engine::MediaPages>,
        capture: &mut hex_engine::OutputCapture<'_, '_>,
        control: &ExportControl,
    ) -> Result<(), ExportError> {
        self.render_block_inner(playback, output, pages, Some(capture), control)
    }

    fn finish(&mut self, _: &ExportControl) -> Result<(), ExportError> {
        let (mut workers, _callbacks) = self.running.take().ok_or(ExportError::Invalid(
            "offline vst3 render produced no blocks",
        ))?;
        let mut failed = false;
        for worker in &mut workers {
            failed |= worker.retire_on_control().map_or(true, |retired| {
                retired.failure.is_some() || !retired.native.status.success()
            });
        }
        if failed {
            return Err(ExportError::Invalid(
                "offline vst3 worker retirement failed",
            ));
        }
        Ok(())
    }
}
