//! `PersistentClapSession` lifecycle owner: Seatbelt spawn, generation
//! fencing, `create_and_init`, `destroy_and_unload`, and `Drop` custody.

use super::transport::read_bounded_stderr;
use super::wire::{ParsedResponse, WireReader, WireWriter, parse_response_payload};
use super::*;
use crate::{containment_macos::MacosContainmentPolicy, hash};
use std::{
    num::NonZeroU64,
    path::Path,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::atomic::Ordering,
    thread::JoinHandle,
    time::Duration,
};

/// Seatbelt-contained supervisor owning one persistent isolated CLAP helper process.
pub struct PersistentClapSession {
    pub(super) instance_gen: u64,
    pub(super) op_gen: u64,
    pub(super) next_gui_gen: u64,
    pub(super) gui_gen: Option<NonZeroU64>,
    pub(super) gui_phase: PersistentGuiPhase,
    pub(super) gui_parent_attached: bool,
    pub(super) live: bool,
    pub(super) phase: SessionPhase,
    pub(super) command_timeout: Duration,
    pub(super) profile_sha256: String,
    pub(super) child: Option<Child>,
    pub(super) stdin: Option<ChildStdin>,
    pub(super) stdout: Option<ChildStdout>,
    pub(super) stderr_reader: Option<JoinHandle<Vec<u8>>>,
    pub(super) direct_reaped: bool,
    pub(super) exit_status: Option<std::process::ExitStatus>,
    pub(super) captured_stderr: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HelperMode {
    Isolated,
    LiveEditor,
}

impl HelperMode {
    fn configure(self, profile: &mut String) {
        // Only installed live instances own a Cocoa window. Discovery and
        // controlled fixtures retain the original deny-all Mach lookup rule.
        if self == Self::LiveEditor {
            profile.push_str(concat!(
                "(allow mach-lookup (global-name \"com.apple.windowserver.active\") ",
                "(global-name \"com.apple.windowserver\"))\n"
            ));
        }
    }
}

#[test]
fn discovery_retains_isolation_and_only_live_editors_gain_window_services() {
    let policy = MacosContainmentPolicy::new(Vec::new());
    let executable = std::env::current_exe().unwrap();
    let original = policy.render_profile(&executable).unwrap();
    let mut profile = original.clone();
    HelperMode::Isolated.configure(&mut profile);
    assert_eq!(profile, original);
    HelperMode::LiveEditor.configure(&mut profile);
    for rule in [
        "(deny network*)",
        "(deny file-write*)",
        "(deny mach-lookup)",
        "(deny process-fork)",
    ] {
        assert!(profile.contains(rule));
    }
    assert_eq!(
        profile.strip_prefix(&original).unwrap(),
        "(allow mach-lookup (global-name \"com.apple.windowserver.active\") (global-name \"com.apple.windowserver\"))\n"
    );
}

impl PersistentClapSession {
    /// Launch `hex-clap-persistent-helper` inside macOS Seatbelt containment,
    /// granting read + `file-map-executable` only within `root`.
    pub fn spawn(
        root: &PersistentDarwinRoot,
        command_timeout: Duration,
    ) -> Result<Self, PersistentError> {
        if !cfg!(all(target_os = "macos", target_arch = "aarch64")) {
            return Err(PersistentError::UnsupportedPlatform);
        }
        if command_timeout.is_zero() || command_timeout > MAX_COMMAND_TIMEOUT {
            return Err(PersistentError::InvalidTimeout);
        }
        Self::spawn_scoped(
            &root.helper_path()?,
            root.root(),
            command_timeout,
            HelperMode::Isolated,
        )
    }

    fn spawn_scoped(
        helper_path: &Path,
        root: &Path,
        command_timeout: Duration,
        mode: HelperMode,
    ) -> Result<Self, PersistentError> {
        let allowed_root = root.to_path_buf();
        let policy = MacosContainmentPolicy::new(vec![allowed_root.clone()]);
        let (mut profile, canonical_helper) = policy
            .render_profile_for_canonical(helper_path, &[allowed_root])
            .map_err(PersistentError::Containment)?;
        // The helper redirects stray plug-in stdout to the null device before
        // loading a module. No regular file may be opened for writing.
        profile.push_str("(allow file-write-data (literal \"/dev/null\"))\n");
        mode.configure(&mut profile);
        let profile_sha256 = hash(profile.as_bytes());
        let instance_gen = NEXT_INSTANCE_GEN.fetch_add(1, Ordering::Relaxed);

        let mut cmd = Command::new(&policy.sandbox_exec);
        cmd.env_clear()
            .arg("-p")
            .arg(&profile)
            .arg(&canonical_helper)
            .arg(instance_gen.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| PersistentError::SpawnFailed(e.to_string()))?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let mut stderr = child.stderr.take();
        let stderr_reader = std::thread::spawn(move || read_bounded_stderr(stderr.as_mut()));

        Ok(Self {
            instance_gen,
            op_gen: 0,
            next_gui_gen: 1,
            gui_gen: None,
            gui_phase: PersistentGuiPhase::Closed,
            gui_parent_attached: false,
            live: mode == HelperMode::LiveEditor,
            phase: SessionPhase::Spawned,
            command_timeout,
            profile_sha256,
            child: Some(child),
            stdin,
            stdout,
            stderr_reader: Some(stderr_reader),
            direct_reaped: false,
            exit_status: None,
            captured_stderr: String::new(),
        })
    }

    /// Discover a single installed bundle in a fresh helper without creating an instance.
    pub fn discover_installed(
        helper: &Path,
        bundle: &crate::user_folder::ClapBundleIdentity,
    ) -> Result<Vec<crate::Descriptor>, PersistentError> {
        const DISCOVER: u8 = 22;
        let (mut child, executable) = Self::installed_helper(helper, bundle, HelperMode::Isolated)?;
        let op = child.next_op_gen()?;
        let mut w = WireWriter::new(child.instance_gen, op, DISCOVER);
        w.push_blob(executable.as_os_str().as_encoded_bytes())?;
        w.push_blob(&[])?;
        let descriptors = child.rpc_call(op, DISCOVER, w.into_framed()?, |r| {
            let count = r.u32()?;
            if !(1..=1024).contains(&count) {
                return Err(PersistentError::Protocol("invalid descriptor count".into()));
            }
            let mut ids = std::collections::BTreeSet::new();
            let mut descriptors = Vec::with_capacity(count as usize);
            for _ in 0..count {
                let api = [r.u32()?, r.u32()?, r.u32()?];
                let id = r.text(512)?;
                let name = r.text(512)?;
                if api[0] != 1
                    || id.trim().is_empty()
                    || name.trim().is_empty()
                    || !ids.insert(id.clone())
                {
                    return Err(PersistentError::Protocol(
                        "invalid or duplicate clap descriptor".into(),
                    ));
                }
                descriptors.push(crate::Descriptor {
                    api,
                    id,
                    name,
                    vendor: r.text(512)?,
                    url: r.text(512)?,
                    manual_url: r.text(512)?,
                    support_url: r.text(512)?,
                    version: r.text(512)?,
                    description: r.text(512)?,
                    features: r.string_list(64, 128)?,
                });
            }
            Ok(descriptors)
        })?;
        let receipt = child.destroy_and_unload(child.token())?;
        if !receipt.direct_reaped || receipt.exit_code != Some(0) || !receipt.unloaded_cleanly {
            return Err(PersistentError::Protocol(
                "clap scan helper failed during shutdown".into(),
            ));
        }
        bundle.unchanged().map_err(PersistentError::Validation)?;
        Ok(descriptors)
    }

    fn installed_helper(
        helper: &Path,
        bundle: &crate::user_folder::ClapBundleIdentity,
        mode: HelperMode,
    ) -> Result<(Self, std::path::PathBuf), PersistentError> {
        if !cfg!(all(target_os = "macos", target_arch = "aarch64")) {
            return Err(PersistentError::UnsupportedPlatform);
        }
        bundle.unchanged().map_err(PersistentError::Validation)?;
        let executable = bundle.canonical_path.join(&bundle.executable_relative_path);
        let child = Self::spawn_scoped(
            helper,
            &bundle.canonical_path,
            DEFAULT_COMMAND_TIMEOUT,
            mode,
        )?;
        Ok((child, executable))
    }

    /// Initialize only the chosen descriptor from the revalidated catalog entry.
    pub fn open_installed(
        helper: &Path,
        bundle: &crate::user_folder::ClapBundleIdentity,
        id: &str,
    ) -> Result<Self, PersistentError> {
        if id.trim().is_empty() {
            return Err(PersistentError::Validation(
                "missing clap descriptor id".into(),
            ));
        }
        let (mut child, executable) =
            Self::installed_helper(helper, bundle, HelperMode::LiveEditor)?;
        let actual = child.create_and_init(child.token(), &executable, Some(id))?;
        if actual.plugin_id != id {
            return Err(PersistentError::Protocol("clap descriptor changed".into()));
        }
        bundle.unchanged().map_err(PersistentError::Validation)?;
        Ok(child)
    }

    pub fn token(&self) -> SessionToken {
        SessionToken {
            instance_gen: self.instance_gen,
        }
    }

    pub fn instance_gen(&self) -> u64 {
        self.instance_gen
    }

    pub fn last_op_gen(&self) -> u64 {
        self.op_gen
    }

    pub fn active_gui_gen(&self) -> Option<NonZeroU64> {
        self.gui_gen
    }

    pub fn gui_phase(&self) -> PersistentGuiPhase {
        self.gui_phase
    }

    pub fn phase(&self) -> SessionPhase {
        self.phase
    }

    pub fn profile_sha256(&self) -> &str {
        &self.profile_sha256
    }

    pub fn is_direct_reaped(&self) -> bool {
        self.direct_reaped
    }

    /// Direct child status only after wait. Terminate any session left alive by a failed RPC.
    pub fn reap_on_control(&mut self) -> Option<std::process::ExitStatus> {
        if self.child.is_some() {
            self.kill_and_reap(SessionPhase::Closed);
        }
        self.exit_status
    }

    pub fn captured_stderr(&self) -> &str {
        &self.captured_stderr
    }

    pub(super) fn verify_token(&self, token: SessionToken) -> Result<(), PersistentError> {
        if token.instance_gen != self.instance_gen {
            return Err(PersistentError::StaleGeneration {
                expected: self.instance_gen,
                actual: token.instance_gen,
            });
        }
        Ok(())
    }

    pub(super) fn verify_alive(&self) -> Result<(), PersistentError> {
        match self.phase {
            SessionPhase::Closed | SessionPhase::Crashed | SessionPhase::TimedOut => {
                Err(PersistentError::SessionUnavailable(self.phase))
            }
            _ => Ok(()),
        }
    }

    pub(super) fn next_op_gen(&mut self) -> Result<u64, PersistentError> {
        self.op_gen = self
            .op_gen
            .checked_add(1)
            .ok_or_else(|| PersistentError::Protocol("op_gen overflow".into()))?;
        Ok(self.op_gen)
    }

    pub fn create_and_init(
        &mut self,
        token: SessionToken,
        module_path: &Path,
        plugin_id: Option<&str>,
    ) -> Result<PluginIdentity, PersistentError> {
        self.verify_token(token)?;
        self.verify_alive()?;
        if self.phase != SessionPhase::Spawned {
            return Err(PersistentError::InvalidPhase {
                phase: self.phase,
                operation: "create_and_init",
            });
        }
        let path_str = module_path
            .to_str()
            .ok_or_else(|| PersistentError::Validation("module path must be valid UTF-8".into()))?;
        if path_str.is_empty() || path_str.len() > 2048 || path_str.contains('\0') {
            return Err(PersistentError::Validation("invalid module path".into()));
        }
        let id_str = plugin_id.unwrap_or("");
        if id_str.len() > 512 || id_str.contains('\0') {
            return Err(PersistentError::Validation("invalid plugin id".into()));
        }

        let op_gen = self.next_op_gen()?;
        let mut w = WireWriter::new(self.instance_gen, op_gen, OP_CREATE_INIT);
        w.push_blob(path_str.as_bytes())?;
        w.push_blob(id_str.as_bytes())?;
        let identity = self.rpc_call(op_gen, OP_CREATE_INIT, w.into_framed()?, |r| {
            let plugin_id = r.text(512)?;
            let plugin_name = r.text(512)?;
            let api_version = [r.u32()?, r.u32()?, r.u32()?];
            Ok(PluginIdentity {
                plugin_id,
                plugin_name,
                api_version,
            })
        })?;
        self.phase = SessionPhase::Initialized;
        Ok(identity)
    }

    pub(super) fn rpc_call<T, F>(
        &mut self,
        op_gen: u64,
        opcode: u8,
        framed: Vec<u8>,
        decode_ok: F,
    ) -> Result<T, PersistentError>
    where
        F: FnOnce(&mut WireReader<'_>) -> Result<T, PersistentError>,
    {
        let payload = self.round_trip(framed)?;
        self.finish_rpc_payload(&payload, op_gen, opcode, decode_ok)
    }

    pub(super) fn finish_rpc_payload<T, F>(
        &mut self,
        payload: &[u8],
        op_gen: u64,
        opcode: u8,
        decode_ok: F,
    ) -> Result<T, PersistentError>
    where
        F: FnOnce(&mut WireReader<'_>) -> Result<T, PersistentError>,
    {
        let parsed = match parse_response_payload(payload, self.instance_gen, op_gen, opcode) {
            Ok(parsed) => parsed,
            Err(err) => {
                self.fault_and_terminate();
                return Err(err);
            }
        };
        match parsed {
            ParsedResponse::Err {
                code,
                faulted,
                message,
                lifecycle,
            } => {
                if faulted {
                    self.phase = SessionPhase::Faulted;
                    self.clear_gui_state();
                }
                Err(PersistentError::HelperRefused {
                    code,
                    faulted,
                    message,
                    lifecycle,
                })
            }
            ParsedResponse::Ok(mut r) => {
                let decoded = decode_ok(&mut r).and_then(|value| {
                    r.finish()?;
                    Ok(value)
                });
                match decoded {
                    Ok(value) => Ok(value),
                    Err(err) => {
                        self.fault_and_terminate();
                        Err(err)
                    }
                }
            }
        }
    }

    pub(super) fn fault_and_terminate(&mut self) {
        self.phase = SessionPhase::Faulted;
        self.stdin = None;
        let _ = self.wait_or_kill_and_reap(Duration::from_millis(50));
        self.clear_gui_state();
    }

    /// Cleanly stop, deactivate, destroy, deinit, unload, and directly reap the helper.
    pub fn destroy_and_unload(
        &mut self,
        token: SessionToken,
    ) -> Result<TeardownReceipt, PersistentError> {
        self.verify_token(token)?;
        self.verify_alive()?;
        let op_gen = self.next_op_gen()?;
        let w = WireWriter::new(self.instance_gen, op_gen, OP_DESTROY_UNLOAD);
        let payload = self.round_trip(w.into_framed()?)?;
        let parsed =
            match parse_response_payload(&payload, self.instance_gen, op_gen, OP_DESTROY_UNLOAD) {
                Ok(parsed) => parsed,
                Err(err) => {
                    self.fault_and_terminate();
                    return Err(err);
                }
            };

        // Close stdin so the helper sees EOF, keep stdout open as the exit-EOF
        // sentinel for event-driven waiting, and directly reap within command_timeout.
        self.stdin = None;
        let (reaped, exit_code) = self.wait_or_kill_and_reap(self.command_timeout);
        self.phase = SessionPhase::Closed;
        self.clear_gui_state();

        match parsed {
            ParsedResponse::Err {
                code,
                faulted,
                message,
                lifecycle,
            } => Err(PersistentError::HelperRefused {
                code,
                faulted,
                message,
                lifecycle,
            }),
            ParsedResponse::Ok(mut r) => {
                let unloaded_cleanly = r.u8()? != 0;
                let lifecycle = r.string_list(256, 512)?;
                let callbacks = r.string_list(256, 512)?;
                r.finish()?;
                Ok(TeardownReceipt {
                    unloaded_cleanly,
                    direct_reaped: reaped,
                    exit_code,
                    lifecycle,
                    callbacks,
                    stderr: self.captured_stderr.clone(),
                    profile_sha256: self.profile_sha256.clone(),
                })
            }
        }
    }
}

impl Drop for PersistentClapSession {
    fn drop(&mut self) {
        if self.child.is_some() {
            self.kill_and_reap(SessionPhase::Closed);
        } else {
            self.collect_stderr();
        }
    }
}
