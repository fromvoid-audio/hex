use std::sync::OnceLock;

/// Control-side admission for authored notes and retained playback occurrences.
/// Cache installed RAM so saves, loads, edits and undo agree under changing
/// memory pressure. This does not preallocate storage or change polyphony.
pub fn midi_note_capacity() -> usize {
    static CAPACITY: OnceLock<usize> = OnceLock::new();
    *CAPACITY.get_or_init(|| {
        let mut system = sysinfo::System::new();
        system.refresh_memory_specifics(sysinfo::MemoryRefreshKind::new().with_ram());
        capacity_for_ram(system.total_memory())
    })
}

fn capacity_for_ram(bytes: u64) -> usize {
    // Budget 1/32 of RAM. The 2 KiB planning charge allows for the source,
    // undo copy, note bank, compiled spans and transient edit/decoder indices.
    // Preserve legacy projects on small/unknown hosts. The upper bound
    // limits untrusted expansion and the depth of playback interval trees.
    const NOTE_BYTES: u64 = 2048;
    (bytes / 32 / NOTE_BYTES).clamp(65_536, 1 << 20) as usize
}

#[test]
fn midi_capacity_scales_without_losing_legacy_projects_or_overflowing() {
    assert_eq!(capacity_for_ram(0), 65_536);
    assert_eq!(capacity_for_ram(4 << 30), 65_536);
    assert_eq!(capacity_for_ram(8 << 30), 131_072);
    assert_eq!(capacity_for_ram(24 << 30), 393_216);
    assert_eq!(capacity_for_ram(u64::MAX), 1 << 20);
}
