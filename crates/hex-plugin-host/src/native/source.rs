//! Source validation, helper timeout limits, and cancellation tokens for native hosting.
use super::*;
use hex_plugin_worker::macos::identity::{
    FileStatFingerprint as FileFingerprint, canonical_bundle_dir_no_symlink, stat_relative_member,
};

#[derive(Clone, Debug)]
pub struct Source {
    pub(super) bundle: Bundle,
    pub(super) executable: Executable,
    pub(super) identity: Identity,
    pub(super) info_fingerprint: Option<FileFingerprint>,
    pub(super) executable_fingerprint: Option<FileFingerprint>,
    pub(super) grouped_editor_callbacks: bool,
    pub(super) transport_space: bool,
    pub(super) prepare_editor_panel: bool,
    pub(super) live_deadline: bool,
    pub(super) discrete_aux_output_limit: Option<u8>,
}
impl Source {
    pub fn inspect_on_control(path: &Path, executable: &str, class: ClassId) -> Result<Self> {
        // Capture symlink-safe pre-hash stat metadata and confirm identical
        // post-hash metadata before caching fingerprints (eliminating
        // hash-then-stat TOCTOU and symlink following).
        let pre_canonical = std::fs::symlink_metadata(path)
            .ok()
            .filter(|meta| !meta.file_type().is_symlink() && meta.is_dir())
            .and_then(|_| std::fs::canonicalize(path).ok());
        let pre_info = pre_canonical
            .as_deref()
            .and_then(|root| stat_relative_member(root, "Contents/Info.plist"));
        let pre_exec = pre_canonical
            .as_deref()
            .and_then(|root| stat_relative_member(root, executable));

        let bundle = Bundle::inspect(path).map_err(Error::Source)?;
        let executable = bundle.admit_for_host(executable).map_err(Error::Source)?;

        let post_canonical =
            canonical_bundle_dir_no_symlink(&bundle.supplied_path, &bundle.canonical_path);
        let post_info = post_canonical
            .as_deref()
            .and_then(|root| stat_relative_member(root, "Contents/Info.plist"));
        let post_exec = post_canonical
            .as_deref()
            .and_then(|root| stat_relative_member(root, &executable.relative_path));

        let canonical_stable = pre_canonical.as_ref() == Some(&bundle.canonical_path)
            && post_canonical.as_ref() == Some(&bundle.canonical_path);
        let info_fingerprint = if canonical_stable && pre_info == post_info {
            post_info
        } else {
            None
        };
        let executable_fingerprint = if canonical_stable && pre_exec == post_exec {
            post_exec
        } else {
            None
        };
        let identity = Identity {
            class,
            binary: BinaryIdentity {
                executable_sha256: digest(&executable.sha256)?,
                info_sha256: digest(&bundle.info_sha256)?,
            },
        };
        Ok(Self {
            bundle,
            executable,
            identity,
            info_fingerprint,
            executable_fingerprint,
            grouped_editor_callbacks: false,
            transport_space: false,
            prepare_editor_panel: false,
            live_deadline: false,
            discrete_aux_output_limit: None,
        })
    }
    /// Explicit opt-in on the exact inspected source before the SDK creates
    /// its component handler. This enables callbacks, not recording custody.
    pub fn with_grouped_editor_callbacks(mut self) -> Self {
        self.grouped_editor_callbacks = true;
        self
    }
    /// Set only for a new interactive insert that will open after graph acceptance.
    pub fn with_editor_panel_preparation(mut self) -> Self {
        self.prepare_editor_panel = true;
        self
    }
    pub fn with_transport_space(mut self) -> Self {
        self.transport_space = true;
        self
    }
    /// Request paired scheduling for a live source on an admitted output.
    /// Unsupported periods or exhausted capacity leave the source ordinary.
    pub fn with_live_audio_deadline(mut self, requested: bool) -> Self {
        self.live_deadline = requested;
        self
    }
    /// Opt this source into discrete auxiliary stereo output bus transport
    /// instead of folding active auxiliary outputs into Main. Instances that
    /// expose more than `MAX_DISCRETE_AUX_STEREO_BUSES` auxiliary buses refuse
    /// cleanly before SDK activation.
    pub fn with_discrete_aux_outputs(mut self, requested: bool) -> Self {
        self.discrete_aux_output_limit =
            requested.then_some(protocol::MAX_DISCRETE_AUX_STEREO_BUSES as u8);
        self
    }
    /// Opt this source into discrete auxiliary stereo output bus transport with
    /// an explicit bounded maximum auxiliary bus count (`<= MAX_DISCRETE_AUX_STEREO_BUSES`).
    /// Fails closed before spawning if `max_aux_buses` exceeds the wire/SHM bound.
    pub fn with_discrete_aux_output_limit(mut self, max_aux_buses: u8) -> Result<Self> {
        if usize::from(max_aux_buses) > protocol::MAX_DISCRETE_AUX_STEREO_BUSES {
            return Err(Error::Protocol(
                "discrete auxiliary output bus limit exceeds bound",
            ));
        }
        self.discrete_aux_output_limit = Some(max_aux_buses);
        Ok(self)
    }
    pub fn identity(&self) -> Identity {
        self.identity
    }
    /// Revalidate this inspected source on the control thread using its fast
    /// non-symlink stat fingerprint check, falling back to full SHA-256
    /// verification on any metadata change or symlink introduction.
    pub fn revalidate_on_control(&self) -> Result<()> {
        self.unchanged_fast()
    }
    /// Fast identity check avoiding redundant multi-MB Mach-O disk SHA-256 reads
    /// once `inspect_on_control` has already hashed both `Info.plist` and the
    /// executable. Verifies non-symlink canonical bundle path, non-symlink
    /// intermediate components, and exact `stat` fingerprints (`dev`, `ino`,
    /// `len`, `mtime`, `ctime`); falls back to full SHA-256 revalidation on any
    /// metadata change or symlink introduction so tampering is always refused
    /// with the exact validation error.
    pub(super) fn unchanged_fast(&self) -> Result<()> {
        let Some(current) = canonical_bundle_dir_no_symlink(
            &self.bundle.supplied_path,
            &self.bundle.canonical_path,
        ) else {
            return self.unchanged();
        };
        let info_matches = self.info_fingerprint.is_some()
            && stat_relative_member(&current, "Contents/Info.plist") == self.info_fingerprint;
        let exec_matches = self.executable_fingerprint.is_some()
            && stat_relative_member(&current, &self.executable.relative_path)
                == self.executable_fingerprint;
        if info_matches && exec_matches {
            return Ok(());
        }
        self.unchanged()
    }
    pub(super) fn unchanged(&self) -> Result<()> {
        self.bundle
            .executable_unchanged(&self.executable)
            .map_err(Error::Validation)
    }
}

/// Optional observation of the synchronous control-side startup. The caller
/// supplies its separate selection-inspection interval. Absent child intervals
/// mean the corresponding handoff never completed.
#[derive(Default)]
pub struct StartupTimings {
    pub selection_inspection: Duration,
    pub revalidation: Duration,
    pub waitable_probe: Option<Duration>,
    pub instance_to_facts: Option<Duration>,
}

pub(super) fn measure_revalidation<T>(
    total: Option<&mut Duration>,
    validate: impl FnOnce() -> T,
) -> T {
    let Some(total) = total else {
        return validate();
    };
    let started = Instant::now();
    let result = validate();
    *total = total.saturating_add(started.elapsed());
    result
}

pub(super) fn digest(text: &str) -> Result<[u8; 32]> {
    if text.len() != 64 {
        return Err(Error::Protocol("source digest width"));
    }
    let mut out = [0; 32];
    for (n, pair) in text.as_bytes().chunks_exact(2).enumerate() {
        let number = |c: u8| match c {
            b'0'..=b'9' => Ok(c - b'0'),
            b'a'..=b'f' => Ok(c - b'a' + 10),
            _ => Err(Error::Protocol("source digest encoding")),
        };
        out[n] = number(pair[0])? * 16 + number(pair[1])?;
    }
    Ok(out)
}
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub startup: Duration,
    pub exchange: Duration,
    pub retirement: Duration,
}
impl Limits {
    pub(super) fn validate(self) -> Result<()> {
        if [self.startup, self.exchange, self.retirement]
            .iter()
            .any(|v| v.is_zero() || *v > Duration::from_secs(30))
        {
            return Err(Error::Protocol(
                "supervision limits must be positive and at most30 seconds",
            ));
        }
        Ok(())
    }
}
#[derive(Clone, Copy, Debug)]
pub struct Preparation {
    pub binding: Binding,
    pub sample_rate: f64,
    pub quantum: u16,
    pub input_channels: u8,
    pub output_channels: u8,
    pub limits: Limits,
}
/// Known-presentation convenience preparation uses the same two-phase protocol.
#[derive(Clone, Copy, Debug)]
pub struct Options {
    pub preparation: Preparation,
    pub presentation: PresentationLatency,
}

/// Explicitly trusted user-selected module. This is caller consent, not a source
/// authenticity or native resource/publication permit.
pub enum TrustUserCode {
    Acknowledged,
}
/// Construct on control before starting preparation; retain its token for load
/// cancellation. The unique receiver can be moved into exactly one helper.
pub struct PreparationCancellation {
    pub(super) token: Cancellation,
    pub(super) receiver: UnixStream,
}
impl PreparationCancellation {
    pub fn new_on_control() -> Result<Self> {
        let (sender, receiver) = UnixStream::pair().map_err(Error::Io)?;
        // Only the parent reads shortcuts and shuts down its write half. The
        // helper's distinct socket still blocks in its cancellation guardian.
        sender.set_nonblocking(true).map_err(Error::Io)?;
        Ok(Self {
            token: Cancellation {
                stream: Arc::new(sender),
                cancelled: Arc::new(AtomicBool::new(false)),
            },
            receiver,
        })
    }
    pub fn token_on_control(&self) -> Cancellation {
        self.token.clone()
    }
}
#[derive(Clone)]
pub struct Cancellation {
    pub(super) stream: Arc<UnixStream>,
    pub(super) cancelled: Arc<AtomicBool>,
}
impl Cancellation {
    /// One editor shortcut on the helper-to-parent half of this exact
    /// source's socket. The parent-to-helper half remains cancellation only.
    pub fn take_editor_shortcut_on_control(&self) -> Option<crate::EditorShortcut> {
        let mut token = [0];
        if self.cancelled.load(Ordering::Acquire)
            || self.stream.as_ref().read(&mut token).ok() != Some(1)
        {
            return None;
        }
        crate::EditorShortcut::from_wire(token[0])
    }
    /// Test-only lifetime observation; never resource provenance or admission.
    /// A weak observer cannot keep the descriptor payload alive.
    #[cfg(feature = "test-support")]
    pub fn descriptor_lifetime_probe_on_control(&self) -> std::sync::Weak<UnixStream> {
        Arc::downgrade(&self.stream)
    }
    /// Control-only, one-shot and independent of the PCM queue. The guardian's
    /// blocking read wakes on descriptor shutdown, even during foreign entry.
    pub fn cancel_on_control(&self) {
        self.cancelled.store(true, Ordering::Release);
        let _ = self.stream.shutdown(std::net::Shutdown::Write);
    }
    /// Whether cancellation has been requested on control for this guardian.
    pub fn is_cancelled_on_control(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }
    pub(super) fn check(&self) -> Result<()> {
        if self.cancelled.load(Ordering::Acquire) {
            Err(Error::Cancelled)
        } else {
            Ok(())
        }
    }
}
#[derive(Clone, Copy, Debug)]
pub struct Retirement {
    pub status: ExitStatus,
    pub terminal: Option<Terminal>,
}
