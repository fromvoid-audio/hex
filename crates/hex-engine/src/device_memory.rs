//! Native control-side device admission. Installed RAM sets a stable envelope
//! for graph quotes and tail transfers. Available RAM only gates new allocations.
//! Neither measurement reserves memory or runs on the render thread.
use std::sync::OnceLock;

const MIB: usize = 1 << 20;
const HOST_BYTES: usize = 64 * MIB;
static CONFIGURED: OnceLock<()> = OnceLock::new();

fn runtime_limit(installed: u64) -> usize {
    // Three resident roles with two graphs each, plus one export, can use
    // at most 7/24 of RAM above the standalone floor. Leave the remainder
    // for the OS, sample storage, project history and external plug-ins.
    let baseline = crate::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES;
    if usize::BITS < 64 {
        return baseline;
    }
    (installed / 24).clamp(baseline as u64, 2 << 30) as usize
}

fn memory() -> (u64, u64) {
    let mut system = sysinfo::System::new();
    system.refresh_memory_specifics(sysinfo::MemoryRefreshKind::new().with_ram());
    let installed = system.total_memory();
    #[cfg(target_os = "macos")]
    let available = macos_headroom(installed, system.used_memory(), system.available_memory());
    #[cfg(not(target_os = "macos"))]
    let available = system.available_memory();
    (installed, available)
}

// sysinfo 0.31 on Darwin subtracts compressor pages from free + inactive.
// Its used count already includes the compressor alongside active, wired
// and speculative pages. Use that single accounting basis so an old
// compression backlog cannot hide otherwise reusable pages.
#[cfg(any(test, target_os = "macos"))]
fn macos_headroom(total: u64, used: u64, reported: u64) -> u64 {
    if used == 0 {
        reported
    } else {
        total.saturating_sub(used)
    }
}

/// Call before quoting the first native graph. Standalone hosts without a
/// concurrent graph policy use the conservative baseline.
pub fn configure_device_memory_on_control() {
    CONFIGURED.get_or_init(|| {
        hex_lattice::configure_processor_pair_limit(runtime_limit(memory().0) - HOST_BYTES);
    });
}

/// Maximum owned storage for one playback runtime including host scratch.
/// The DSP pool leaves room for host ledgers, checkpoints and routing.
pub fn runtime_storage_limit_bytes() -> usize {
    hex_lattice::processor_pair_limit_bytes() + HOST_BYTES
}

pub(super) fn configured() -> bool {
    CONFIGURED.get().is_some()
}

pub(super) fn admit_on_control(bytes: usize) -> Result<(), &'static str> {
    let (installed, available) = memory();
    check_headroom(bytes, installed, available)
}

fn check_headroom(bytes: usize, installed: u64, available: u64) -> Result<(), &'static str> {
    // Available memory already excludes the currently resident graph. Leave
    // half for overlapping allocations and changes between quote and install.
    if installed != 0 && bytes as u64 > available.min(installed) / 2 {
        return Err("not enough available memory for playback. free memory and retry");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pressure_refuses_the_candidate_without_losing_playback_or_redo() {
        use crate::{
            DeviceTypeId, PreparedRevision, SessionPlayback, SessionPlaybackCommand, SineTable,
        };
        use hex_project::{Created, DeviceCommand, Editor, Invalid, Project, TrackCommand};
        use std::sync::Arc;

        let mut editor = Editor::new(Project::new(48_000).unwrap(), 4).unwrap();
        let Created::Track(track) = editor
            .execute(
                TrackCommand::AddTrack {
                    name: "test".into(),
                }
                .into(),
            )
            .unwrap()
        else {
            panic!("track")
        };
        let insert = DeviceCommand::InsertDevice {
            track,
            before: None,
            state: crate::default_native_device_state(DeviceTypeId::from_static("hex.delay"))
                .unwrap(),
        };
        editor.execute(insert.clone().into()).unwrap();
        assert!(editor.undo());
        let before = editor.project().snapshot();
        let table = Arc::new(SineTable::new());
        let prepare = |project: &Project| {
            PreparedRevision::prepare(project, &Default::default(), Arc::clone(&table), None)
        };
        let mut live = SessionPlayback::new(Arc::new(prepare(editor.project()).unwrap())).unwrap();
        live.apply(SessionPlaybackCommand::Play).unwrap();
        live.render(&mut [[0.; 2]; 64]).unwrap();
        let frame = live.performance_frame();
        let result = editor.execute_validated(insert.into(), |candidate| {
            let bytes =
                SessionPlayback::interactive_runtime_allowance(&prepare(candidate).unwrap())
                    .unwrap();
            check_headroom(bytes, 24 << 30, 1 << 20).map_err(Invalid)
        });
        assert_eq!(
            result.unwrap_err(),
            Invalid("not enough available memory for playback. free memory and retry")
        );
        assert_eq!(editor.project().snapshot(), before);
        live.render(&mut [[0.; 2]; 64]).unwrap();
        assert_eq!(live.performance_frame(), frame + 64);
        assert!(editor.redo());
        assert_eq!(editor.project().tracks()[0].devices().len(), 1);
        assert!(editor.undo());
        assert!(editor.project().tracks()[0].devices().is_empty());
    }

    #[test]
    fn compressor_pages_are_charged_once_on_macos() {
        let total = 24 << 30;
        let reusable = macos_headroom(total, 17 << 30, 600 << 20);
        assert_eq!(reusable, 7 << 30);
        assert!(check_headroom(332 * MIB, total, reusable).is_ok());
        assert_eq!(macos_headroom(total, total + 1, 0), 0);
        assert_eq!(macos_headroom(total, 0, 0), 0);
    }

    #[test]
    fn installed_ram_scales_graphs_and_current_pressure_only_gates_new_owners() {
        for (gib, mib) in [(0, 192), (4, 192), (8, 341), (24, 1024), (96, 2048)] {
            let expected = if usize::BITS < 64 { 192 } else { mib };
            assert_eq!(runtime_limit(gib << 30) / MIB, expected);
        }
        let installed = 24 << 30;
        let active = runtime_limit(installed);
        let candidate = 256 * MIB;
        assert!(check_headroom(candidate, installed, 512 << 20).is_ok());
        assert!(check_headroom(candidate, installed, (512 << 20) - 1).is_err());
        assert!(check_headroom(candidate, installed, 0).is_err());
        assert!(check_headroom(1, 0, 0).is_ok());
        assert_eq!(runtime_limit(installed), active);
    }
}
