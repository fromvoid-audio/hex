//! Control-side preparation and joining-worker PCM exchange. The session owns
//! a child process and may block on I/O even on drop. Never move it to audio.
use crate::transport::{Block, Fault, MAX_FRAMES};
use hex_clap_scan::{
    persistent_macos::{PersistentClapSession, ProcessBlockRequest},
    user_folder::ClapBundleIdentity,
};
use hex_lattice_contract::{ForeignProcessorBinding as Binding, NativeDeviceState};
use hex_plugin_state::clap::{self, ClapBinaryIdentity, ClapIdentity, ClapState};
use std::path::Path;

/// A graph edit can restore live bytes while compilation still compares the
/// exact project envelope. Both must match the independently inspected binary.
#[derive(Clone, Copy)]
pub struct ClapRestore<'a> {
    pub canonical: &'a NativeDeviceState,
    pub live: Option<&'a NativeDeviceState>,
}

pub struct InstalledClapSource<'a> {
    pub helper: &'a Path,
    pub bundle: &'a ClapBundleIdentity,
    pub plugin_id: &'a str,
}

fn digest(text: &str) -> Result<[u8; 32], String> {
    if text.len() != 64 || !text.is_ascii() {
        return Err("invalid clap binary digest".into());
    }
    let mut bytes = [0; 32];
    for (i, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[i * 2..i * 2 + 2], 16)
            .map_err(|_| "invalid clap binary digest")?;
    }
    Ok(bytes)
}

impl InstalledClapSource<'_> {
    pub fn identity(&self) -> Result<ClapIdentity<'_>, String> {
        Ok(ClapIdentity {
            plugin_id: self.plugin_id,
            profile: "clap-stereo-effect-v1",
            binary: ClapBinaryIdentity {
                executable_sha256: digest(&self.bundle.executable_sha256)?,
                info_sha256: self
                    .bundle
                    .info_plist_sha256
                    .as_deref()
                    .map(digest)
                    .transpose()?
                    .unwrap_or_default(),
            },
        })
    }

    /// Revalidate the source and restore before activation. A failed
    /// preparation never supplies an endpoint or substitutes default state.
    pub fn prepare(
        &self,
        binding: Binding,
        rate: u32,
        quantum: u16,
        restore: Option<&NativeDeviceState>,
    ) -> Result<InstalledClapEffect, String> {
        self.prepare_with_capture(
            binding,
            rate,
            quantum,
            restore.map(|canonical| ClapRestore {
                canonical,
                live: None,
            }),
        )
    }

    pub fn prepare_with_capture(
        &self,
        binding: Binding,
        rate: u32,
        quantum: u16,
        restore: Option<ClapRestore<'_>>,
    ) -> Result<InstalledClapEffect, String> {
        if !binding.is_valid() || quantum == 0 || usize::from(quantum) > MAX_FRAMES {
            return Err("invalid clap quantum".into());
        }
        let identity = self.identity()?;
        if let Some(state) = restore {
            clap::available(state.canonical, Some(&identity)).map_err(|e| e.to_string())?;
            state
                .canonical
                .require_asset_free_processing()
                .map_err(|e| format!("clap host metadata unavailable: {e:?}"))?;
        }
        let restored = restore
            .map(|state| clap::available(state.live.unwrap_or(state.canonical), Some(&identity)))
            .transpose()
            .map_err(|e| e.to_string())?;
        let descriptors = PersistentClapSession::discover_installed(self.helper, self.bundle)
            .map_err(|e| e.to_string())?;
        if !descriptors.iter().any(|d| {
            d.id == self.plugin_id
                && d.features
                    .iter()
                    .any(|f| f.eq_ignore_ascii_case("audio-effect"))
                && !d
                    .features
                    .iter()
                    .any(|f| f.eq_ignore_ascii_case("instrument"))
        }) {
            return Err("unavailable clap audio effect".into());
        }
        let mut session =
            PersistentClapSession::open_installed(self.helper, self.bundle, self.plugin_id)
                .map_err(|e| e.to_string())?;
        let token = session.token();
        if let Some(bytes) = restored.and_then(|s| s.state) {
            session
                .load_state(token, 0, bytes)
                .map_err(|e| e.to_string())?;
        }
        let ports = session.query_ports(token).map_err(|e| e.to_string())?;
        if (
            ports.audio_in_count,
            ports.audio_out_count,
            ports.audio_in_channels,
            ports.audio_out_channels,
        ) != (1, 1, 2, 2)
        {
            return Err("clap effect requires a single stereo input and output".into());
        }
        let state = if let Some(state) = restore {
            state.canonical.clone()
        } else {
            capture(&mut session, identity)?
        };
        let ready = session
            .activate(token, rate, 1, u32::from(quantum))
            .map_err(|e| e.to_string())?;
        session.start_processing(token).map_err(|e| e.to_string())?;
        Ok(InstalledClapEffect {
            session,
            binding,
            quantum,
            rate,
            state,
            latency: ready.latency_frames,
            tail: ready.tail_frames,
            sequence: 0,
            frame_origin: 0,
        })
    }
}
fn capture(
    session: &mut PersistentClapSession,
    identity: ClapIdentity<'_>,
) -> Result<NativeDeviceState, String> {
    let bytes = session
        .save_state(session.token())
        .map_err(|e| e.to_string())?
        .bytes;
    clap::encode(ClapState {
        identity,
        state: Some(&bytes),
    })
    .map_err(|e| e.to_string())
}

pub struct InstalledClapEffect {
    session: PersistentClapSession,
    binding: Binding,
    quantum: u16,
    rate: u32,
    state: NativeDeviceState,
    latency: u32,
    tail: u32,
    sequence: u64,
    frame_origin: u64,
}

impl InstalledClapEffect {
    /// Retire the actual live session after queue shutdown, including failed workers.
    pub fn retire_on_control(&mut self) -> Option<std::process::ExitStatus> {
        let token = self.session.token();
        if self.close_editor().is_ok()
            && self.session.stop_processing(token).is_ok()
            && self.session.deactivate(token).is_ok()
        {
            let _ = self.session.destroy_and_unload(token);
        }
        self.session.reap_on_control()
    }

    pub fn sample_rate(&self) -> u32 {
        self.rate
    }
    pub fn binding(&self) -> Binding {
        self.binding
    }
    pub fn quantum_frames(&self) -> u16 {
        self.quantum
    }

    /// Worker-only. The helper owns the view and all Cocoa event handling.
    pub fn show_editor(&mut self) -> Result<(), String> {
        if self.session.active_gui_gen().is_some() {
            self.close_editor()?;
        }
        let gui = self
            .session
            .gui_create("cocoa", false)
            .map_err(|e| e.to_string())?;
        if let Err(error) = self
            .session
            .gui_set_parent(gui.gui_gen)
            .and_then(|_| self.session.gui_show())
        {
            self.close_editor()?;
            return Err(error.to_string());
        }
        Ok(())
    }
    pub fn editor_active(&self) -> bool {
        self.session.active_gui_gen().is_some()
    }
    pub fn close_editor(&mut self) -> Result<(), String> {
        if self.session.active_gui_gen().is_some() {
            self.session.gui_destroy().map_err(|e| e.to_string())?;
        }
        Ok(())
    }
    pub fn poll_editor_visible(&mut self) -> Result<bool, String> {
        use hex_clap_scan::persistent_macos::PersistentGuiHostEvent;
        if self.session.active_gui_gen().is_none() {
            return Ok(false);
        }
        let events = self.session.gui_drain_events().map_err(|e| e.to_string())?;
        if events.iter().any(|e| {
            matches!(
                e,
                PersistentGuiHostEvent::RequestHide { .. } | PersistentGuiHostEvent::Closed { .. }
            )
        }) {
            self.close_editor()?;
            return Ok(false);
        }
        Ok(true)
    }

    pub fn state(&self) -> &NativeDeviceState {
        &self.state
    }
    pub fn latency_frames(&self) -> u32 {
        self.latency
    }
    pub fn tail_frames(&self) -> u32 {
        self.tail
    }

    /// The helper counts frames for its entire lifetime. Each returned graph
    /// starts a new transport sequence at zero while retaining the same editor.
    pub fn renew_on_control(&mut self, next: Binding) -> Result<(), String> {
        if next.root != self.binding.root
            || next.instance != self.binding.instance
            || next.graph < self.binding.graph
            || next.epoch <= self.binding.epoch
        {
            return Err("invalid clap renewal binding".into());
        }
        let origin = self
            .sequence
            .checked_mul(u64::from(self.quantum))
            .and_then(|n| self.frame_origin.checked_add(n))
            .ok_or("clap frame clock exhausted")?;
        self.session
            .reset(self.session.token())
            .map_err(|e| e.to_string())?;
        self.frame_origin = origin;
        self.sequence = 0;
        self.binding = next;
        Ok(())
    }
    /// Worker only. Transport fault revokes this epoch, with no request replay.
    pub fn process(&mut self, mut block: Block) -> Result<Block, Fault> {
        block.valid(self.binding, self.quantum, self.sequence)?;
        if !block.events.as_slice().is_empty() {
            return Err(Fault::InvalidEvents);
        }
        if !block.parameters.as_slice().is_empty() {
            return Err(Fault::InvalidParameters);
        }
        let n = usize::from(self.quantum);
        let mut left = [0.0; MAX_FRAMES];
        let mut right = [0.0; MAX_FRAMES];
        for (i, frame) in block.pcm[..n].iter().enumerate() {
            left[i] = frame[0];
            right[i] = frame[1];
        }
        let output = self
            .session
            .process_block(
                self.session.token(),
                ProcessBlockRequest {
                    left: &left[..n],
                    right: &right[..n],
                    events: &[],
                    is_drain: false,
                },
            )
            .map_err(|_| Fault::Protocol)?;
        if output.left.len() != n
            || output.right.len() != n
            || Some(output.start_frame) != self.frame_origin.checked_add(block.first_frame)
            || output.latency_frames != self.latency
        {
            return Err(Fault::Protocol);
        }
        for (i, frame) in block.pcm[..n].iter_mut().enumerate() {
            *frame = [output.left[i], output.right[i]];
        }
        self.sequence = self.sequence.checked_add(1).ok_or(Fault::Exhausted)?;
        block.timing_changes = Default::default();
        Ok(block)
    }

    /// Capture on the owning worker, between serialized process requests.
    pub fn capture_on_control(&mut self) -> Result<NativeDeviceState, String> {
        let identity = clap::decode(&self.state)
            .map_err(|e| e.to_string())?
            .identity;
        capture(&mut self.session, identity)?
            .with_host_metadata_from(&self.state)
            .map_err(|_| "clap host metadata changed".into())
    }

    pub fn finish(mut self) -> Result<NativeDeviceState, String> {
        self.close_editor()?;
        let token = self.session.token();
        self.session
            .stop_processing(token)
            .map_err(|e| e.to_string())?;
        self.session.deactivate(token).map_err(|e| e.to_string())?;
        let state = self.capture_on_control()?;
        self.session
            .destroy_and_unload(token)
            .map_err(|e| e.to_string())?;
        Ok(state)
    }
}
