//! Effective SDK editor input carried beside one original successful PCM reply.
//! No editor receipt is consumed here and this is not host output acceptance.
#[cfg(any(test, all(target_os = "macos", target_arch = "aarch64")))]
use super::frames::read_pcm;
use super::*;
use crate::transport::{MAX_EVENTS, MAX_PARAMETER_POINTS, wire::HEADER_BYTES};
#[cfg(any(test, all(target_os = "macos", target_arch = "aarch64")))]
use std::io::Read;

pub(crate) const EDITOR_PCM_BIT: u16 = 0x4000;
pub(crate) const EDITOR_TOUCH_BIT: u16 = 0x2000;
pub(crate) const EDITOR_GROUP_TOUCH_BIT: u16 = 0x1000;
pub(crate) const SDK_TIMING_BIT: u16 = 0x0400;
pub(crate) const SDK_THREAD_CPU_BIT: u16 = 0x0100;
pub(crate) const DISCRETE_AUX_OUTPUTS_BIT: u16 = 0x0080;
const SDK_TIMING_FLAGS: u16 = SDK_TIMING_BIT | SDK_THREAD_CPU_BIT;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub(crate) const SIDECHAIN_PCM_BIT: u16 = 0x0200;
const EDITOR_RESTORE_BYTES: usize = 24;
const EDITOR_POINT_BYTES: usize = 32;

struct Layout {
    frames: usize,
    pcm_end: usize,
    len: usize,
    #[cfg_attr(
        not(any(test, all(target_os = "macos", target_arch = "aarch64"))),
        allow(dead_code)
    )]
    editor: bool,
    #[cfg_attr(
        not(any(test, all(target_os = "macos", target_arch = "aarch64"))),
        allow(dead_code)
    )]
    touch: u16,
    restore: usize,
    sdk_timing: bool,
    thread_cpu: bool,
    #[cfg(any(test, all(target_os = "macos", target_arch = "aarch64")))]
    discrete_aux: bool,
    discrete_aux_config: DiscreteAuxOutputConfig,
}
impl Layout {
    fn extent(&self) -> usize {
        self.pcm_end
            + self.len * EDITOR_POINT_BYTES
            + self.restore * EDITOR_RESTORE_BYTES
            + usize::from(self.sdk_timing) * 8
            + usize::from(self.thread_cpu) * 8
            + self.discrete_aux_config.aux_bus_count() * self.frames * 8
    }
}

#[cfg(any(test, all(target_os = "macos", target_arch = "aarch64")))]
fn read_discrete_aux(
    layout: &Layout,
    reader: &mut Reader<'_>,
    discrete_aux: Option<(DiscreteAuxOutputConfig, &mut DiscreteAuxOutputBlock)>,
) -> Result<()> {
    match (layout.discrete_aux, discrete_aux) {
        (false, None) => Ok(()),
        (true, Some((expected, dst))) => {
            if layout.discrete_aux_config != expected {
                return Err(Error::Protocol(
                    "discrete auxiliary output bus layout differs from negotiated configuration",
                ));
            }
            dst.decode_into(reader, layout.frames, expected)
        }
        (true, None) | (false, Some(_)) => Err(Error::Protocol(
            "discrete auxiliary output opt-in differs from reply",
        )),
    }
}

#[cfg(any(test, all(target_os = "macos", target_arch = "aarch64")))]
fn read_timing(layout: &Layout, reader: &mut Reader<'_>) -> Result<(Option<u64>, Option<u64>)> {
    let wall = if layout.sdk_timing {
        Some(u64::from_le_bytes(reader.array()?))
    } else {
        None
    };
    let cpu = if layout.thread_cpu {
        let value = u64::from_le_bytes(reader.array()?);
        (value != u64::MAX).then_some(value)
    } else {
        None
    };
    Ok((wall, cpu))
}

fn layout(header: &[u8; HEADER_BYTES]) -> Result<Layout> {
    let pcm = &header[..4] == b"HXVB";
    let terminal = &header[..4] == b"HXVE";
    let frames = usize::from(u16::from_le_bytes([header[6], header[7]]));
    let wire_version = u16::from_le_bytes([header[4], header[5]]);
    let editor = wire_version & EDITOR_PCM_BIT != 0;
    let sdk_timing = wire_version & SDK_TIMING_BIT != 0;
    let thread_cpu = wire_version & SDK_THREAD_CPU_BIT != 0;
    let discrete_aux = wire_version & DISCRETE_AUX_OUTPUTS_BIT != 0;
    let touch = wire_version & (EDITOR_TOUCH_BIT | EDITOR_GROUP_TOUCH_BIT);
    let restore = usize::from(header[13]);
    let limit = match touch {
        0 => 0,
        EDITOR_TOUCH_BIT => 1,
        EDITOR_GROUP_TOUCH_BIT => MAX_PARAMETER_EDITS,
        _ => return Err(Error::Protocol("conflicting editor touch modes")),
    };
    let version = wire_version
        & !(EDITOR_PCM_BIT
            | EDITOR_TOUCH_BIT
            | EDITOR_GROUP_TOUCH_BIT
            | SDK_TIMING_FLAGS
            | DISCRETE_AUX_OUTPUTS_BIT);
    let events = usize::from(u16::from_le_bytes([header[8], header[9]]));
    let valid_events = match version {
        1 | 2 => events == 0,
        3 => pcm && frames != 0 && (1..=MAX_EVENTS).contains(&events),
        _ => false,
    };
    let parameters = usize::from(u16::from_le_bytes([header[10], header[11]]));
    let len = usize::from(header[12]);
    let discrete_aux_config = if discrete_aux {
        let cfg = DiscreteAuxOutputConfig {
            aux_bus_count: header[14],
            active_aux_mask: header[15],
        };
        cfg.validate()?;
        cfg
    } else {
        if header[14..16] != [0; 2] {
            return Err(Error::Protocol("unsupported instance PCM extent or events"));
        }
        DiscreteAuxOutputConfig::default()
    };
    if !(pcm || terminal)
        || frames > MAX_FRAMES
        || !valid_events
        || (version == 1 && parameters != 0)
        || parameters > MAX_PARAMETER_POINTS
        || restore > limit
        || (touch != 0 && !editor)
        || (parameters != 0 && (frames == 0 || !pcm))
        || (editor && (!pcm || frames == 0))
        || (sdk_timing && (!pcm || frames == 0))
        || (discrete_aux && (!pcm || frames == 0))
        || (thread_cpu && !sdk_timing)
        || len > MAX_PARAMETER_EDITS
        || (!editor && len != 0)
    {
        return Err(Error::Protocol("unsupported instance PCM extent or events"));
    }
    Ok(Layout {
        frames,
        pcm_end: HEADER_BYTES + frames * 8 + events * 12 + parameters * 16,
        len,
        editor,
        touch,
        restore,
        sdk_timing,
        thread_cpu,
        #[cfg(any(test, all(target_os = "macos", target_arch = "aarch64")))]
        discrete_aux,
        discrete_aux_config,
    })
}

#[cfg(any(test, all(target_os = "macos", target_arch = "aarch64")))]
pub(crate) fn timed_pcm_with_discrete_aux(
    bytes: &[u8],
    config: &Configuration,
    sequence: u64,
    discrete_aux: Option<(DiscreteAuxOutputConfig, &mut DiscreteAuxOutputBlock)>,
) -> Result<EditorPcm> {
    let (header, payload) = bytes
        .split_first_chunk::<HEADER_BYTES>()
        .ok_or(Error::Protocol("missing instance PCM header"))?;
    let layout = layout(header)?;
    if layout.editor || bytes.len() != layout.extent() {
        return Err(Error::Protocol("instance PCM extent or opt-in differs"));
    }
    let mut ordinary = *header;
    ordinary[4] &= !(DISCRETE_AUX_OUTPUTS_BIT as u8);
    ordinary[5] &= !((SDK_TIMING_FLAGS >> 8) as u8);
    ordinary[14] = 0;
    ordinary[15] = 0;
    let block = read_pcm(
        ordinary
            .as_slice()
            .chain(&payload[..layout.pcm_end - HEADER_BYTES]),
        config,
        sequence,
    )?;
    let mut reader = Reader::new(&bytes[layout.pcm_end..]);
    let (sdk_process_ns, sdk_thread_cpu_ns) = read_timing(&layout, &mut reader)?;
    read_discrete_aux(&layout, &mut reader, discrete_aux)?;
    reader.end()?;
    Ok(EditorPcm {
        block,
        performs: Default::default(),
        restorations: Default::default(),
        sdk_process_ns,
        sdk_thread_cpu_ns,
    })
}

#[cfg(test)]
pub(crate) fn timed_pcm(bytes: &[u8], config: &Configuration, sequence: u64) -> Result<EditorPcm> {
    timed_pcm_with_discrete_aux(bytes, config, sequence, None)
}

pub(crate) fn pcm_packet_extent(header: &[u8]) -> Result<usize> {
    let header = header
        .try_into()
        .map_err(|_| Error::Protocol("instance PCM header extent differs"))?;
    let layout = layout(header)?;
    Ok(layout.extent())
}

#[cfg(any(test, all(target_os = "macos", target_arch = "aarch64")))]
pub(crate) fn editor_pcm_with_discrete_aux(
    bytes: &[u8],
    config: &Configuration,
    sequence: u64,
    previous: u64,
    discrete_aux: Option<(DiscreteAuxOutputConfig, &mut DiscreteAuxOutputBlock)>,
) -> Result<EditorPcm> {
    decode(
        bytes,
        config,
        EditorDecodeExpectation {
            sequence,
            previous,
            touch: 0,
            targets: &[],
            previous_restoration: 0,
        },
        discrete_aux,
    )
}

#[cfg(test)]
pub(crate) fn editor_pcm(
    bytes: &[u8],
    config: &Configuration,
    sequence: u64,
    previous: u64,
) -> Result<EditorPcm> {
    editor_pcm_with_discrete_aux(bytes, config, sequence, previous, None)
}

#[cfg(any(test, all(target_os = "macos", target_arch = "aarch64")))]
pub(crate) fn editor_touch_pcm_with_discrete_aux(
    bytes: &[u8],
    config: &Configuration,
    sequence: u64,
    previous: u64,
    plan: EditorTouchPlan,
    previous_restoration: u64,
    discrete_aux: Option<(DiscreteAuxOutputConfig, &mut DiscreteAuxOutputBlock)>,
) -> Result<EditorPcm> {
    decode(
        bytes,
        config,
        EditorDecodeExpectation {
            sequence,
            previous,
            touch: EDITOR_TOUCH_BIT,
            targets: &[EditorTouchTarget {
                parameter: plan.parameter,
                base: plan.base,
                reading: plan.reading,
            }],
            previous_restoration,
        },
        discrete_aux,
    )
}

#[cfg(test)]
pub(crate) fn editor_touch_pcm(
    bytes: &[u8],
    config: &Configuration,
    sequence: u64,
    previous: u64,
    plan: EditorTouchPlan,
    previous_restoration: u64,
) -> Result<EditorPcm> {
    editor_touch_pcm_with_discrete_aux(
        bytes,
        config,
        sequence,
        previous,
        plan,
        previous_restoration,
        None,
    )
}

#[cfg(any(test, all(target_os = "macos", target_arch = "aarch64")))]
pub(crate) fn editor_group_touch_pcm_with_discrete_aux(
    bytes: &[u8],
    config: &Configuration,
    sequence: u64,
    previous: u64,
    plan: &EditorTouchPlanSet,
    previous_restoration: u64,
    discrete_aux: Option<(DiscreteAuxOutputConfig, &mut DiscreteAuxOutputBlock)>,
) -> Result<EditorPcm> {
    decode(
        bytes,
        config,
        EditorDecodeExpectation {
            sequence,
            previous,
            touch: EDITOR_GROUP_TOUCH_BIT,
            targets: plan.targets(),
            previous_restoration,
        },
        discrete_aux,
    )
}

#[cfg(test)]
pub(crate) fn editor_group_touch_pcm(
    bytes: &[u8],
    config: &Configuration,
    sequence: u64,
    previous: u64,
    plan: &EditorTouchPlanSet,
    previous_restoration: u64,
) -> Result<EditorPcm> {
    editor_group_touch_pcm_with_discrete_aux(
        bytes,
        config,
        sequence,
        previous,
        plan,
        previous_restoration,
        None,
    )
}

#[cfg(any(test, all(target_os = "macos", target_arch = "aarch64")))]
struct EditorDecodeExpectation<'a> {
    sequence: u64,
    previous: u64,
    touch: u16,
    targets: &'a [EditorTouchTarget],
    previous_restoration: u64,
}

#[cfg(any(test, all(target_os = "macos", target_arch = "aarch64")))]
fn decode(
    bytes: &[u8],
    config: &Configuration,
    expected: EditorDecodeExpectation<'_>,
    discrete_aux: Option<(DiscreteAuxOutputConfig, &mut DiscreteAuxOutputBlock)>,
) -> Result<EditorPcm> {
    let EditorDecodeExpectation {
        sequence,
        previous,
        touch,
        targets,
        mut previous_restoration,
    } = expected;
    let (header, payload) = bytes
        .split_first_chunk::<HEADER_BYTES>()
        .ok_or(Error::Protocol("missing instance editor PCM header"))?;
    let layout = layout(header)?;
    if !layout.editor || layout.touch != touch || bytes.len() != layout.extent() {
        return Err(Error::Protocol(
            "instance editor PCM extent or opt-in differs",
        ));
    }
    // Pass the unchanged ordinary PCM payload through the same strict decoder.
    let mut ordinary = *header;
    ordinary[4] &= !(DISCRETE_AUX_OUTPUTS_BIT as u8);
    ordinary[5] &=
        !(((EDITOR_PCM_BIT | EDITOR_TOUCH_BIT | EDITOR_GROUP_TOUCH_BIT | SDK_TIMING_FLAGS) >> 8)
            as u8);
    ordinary[12] = 0;
    ordinary[13] = 0;
    ordinary[14] = 0;
    ordinary[15] = 0;
    let ordinary_reader = ordinary
        .as_slice()
        .chain(&payload[..layout.pcm_end - HEADER_BYTES]);
    let block = read_pcm(ordinary_reader, config, sequence)?;
    let mut reader = Reader::new(&bytes[layout.pcm_end..]);
    let mut performs = EditorPerforms::default();
    let mut previous = previous;
    for _ in 0..layout.len {
        let sequence = u64::from_le_bytes(reader.array()?);
        let gesture = u64::from_le_bytes(reader.array()?);
        let normalized = f64::from_le_bytes(reader.array()?);
        let id = u32::from_le_bytes(reader.array()?);
        let reserved = reader.array::<4>()?;
        if sequence <= previous
            || gesture == 0
            || gesture >= sequence
            || id > i32::MAX as u32
            || !(0.0..=1.0).contains(&normalized)
            || reserved != [0; 4]
            || performs.as_slice().iter().any(|point| point.id == id)
        {
            return Err(Error::Protocol("invalid effective editor PCM input"));
        }
        performs.push(EditorPerform {
            sequence,
            gesture,
            id,
            normalized,
        })?;
        previous = sequence;
    }
    let mut restorations = EditorRestorations::default();
    for _ in 0..layout.restore {
        let sequence = u64::from_le_bytes(reader.array()?);
        let gesture = u64::from_le_bytes(reader.array()?);
        let parameter = u32::from_le_bytes(reader.array()?);
        if sequence <= previous_restoration
            || gesture == 0
            || gesture >= sequence
            || !targets.iter().any(|target| target.parameter == parameter)
            || restorations
                .as_slice()
                .iter()
                .any(|row| row.parameter == parameter)
            || reader.array::<4>()? != [0; 4]
            || performs
                .as_slice()
                .iter()
                .any(|point| point.id == parameter)
        {
            return Err(Error::Protocol("invalid effective editor restoration"));
        }
        restorations.push(EditorRestoration {
            sequence,
            gesture,
            parameter,
        })?;
        previous_restoration = sequence;
    }
    let (sdk_process_ns, sdk_thread_cpu_ns) = read_timing(&layout, &mut reader)?;
    read_discrete_aux(&layout, &mut reader, discrete_aux)?;
    reader.end()?;
    Ok(EditorPcm {
        block,
        performs,
        restorations,
        sdk_process_ns,
        sdk_thread_cpu_ns,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(config: &Configuration, sequence: u64, points: &[EditorPerform]) -> Vec<u8> {
        let pcm = Block {
            binding: config.binding,
            sequence,
            first_frame: sequence * u64::from(config.quantum),
            frames: config.quantum,
            pcm: [[0.0; 2]; MAX_FRAMES],
            events: Default::default(),
            parameters: Default::default(),
            timing: None,
            timing_changes: Default::default(),
        };
        let mut bytes = Vec::new();
        crate::transport::wire::write(&mut bytes, &pcm).unwrap();
        bytes[5] = (EDITOR_PCM_BIT >> 8) as u8;
        bytes[12] = u8::try_from(points.len()).unwrap();
        for point in points {
            bytes.extend(point.sequence.to_le_bytes());
            bytes.extend(point.gesture.to_le_bytes());
            bytes.extend(point.normalized.to_le_bytes());
            bytes.extend(point.id.to_le_bytes());
            bytes.extend([0; 4]);
        }
        bytes
    }

    #[test]
    fn identified_output_notes_precede_parameters_editor_and_timing() {
        let config = super::super::tests::config();
        let edit = EditorPerform {
            sequence: 5,
            gesture: 1,
            id: 17,
            normalized: 0.875,
        };
        let mut bytes = packet(&config, 4, &[edit]);
        let frames = usize::from(config.quantum);
        let event_start = HEADER_BYTES + frames * 8;
        bytes[HEADER_BYTES..HEADER_BYTES + 4].copy_from_slice(&0.25_f32.to_le_bytes());
        bytes[4] = 3;
        bytes[5] |= (SDK_TIMING_BIT >> 8) as u8;
        bytes[8..10].copy_from_slice(&3_u16.to_le_bytes());
        bytes[10..12].copy_from_slice(&1_u16.to_le_bytes());
        let mut rows = Vec::new();
        let notes = [
            (0_u16, 0x92, 103),
            (3, 0xa2, 49),
            (config.quantum - 1, 0x82, 0),
        ];
        for (offset, status, value) in notes {
            rows.extend(offset.to_le_bytes());
            rows.extend([3, status, 60, value, 0, 0]);
            rows.extend(42_u32.to_le_bytes());
        }
        rows.extend(6_u16.to_le_bytes());
        rows.extend([0, 0]);
        rows.extend(9_u32.to_le_bytes());
        rows.extend(0.25_f64.to_le_bytes());
        bytes.splice(event_start..event_start, rows);
        bytes.extend(123_u64.to_le_bytes());

        assert_eq!(
            pcm_packet_extent(&bytes[..HEADER_BYTES]).unwrap(),
            bytes.len()
        );
        let decoded = editor_pcm(&bytes, &config, 4, 3).unwrap();
        assert_eq!(decoded.block.pcm[0], [0.25, 0.0]);
        assert_eq!(decoded.performs.as_slice(), [edit]);
        assert_eq!(decoded.sdk_process_ns, Some(123));
        let parameters = decoded.block.parameters.as_slice();
        assert_eq!(parameters.len(), 1);
        assert_eq!(
            (
                parameters[0].frame,
                parameters[0].id,
                parameters[0].normalized
            ),
            (6, 9, 0.25)
        );
        let events = decoded.block.events.as_slice();
        assert_eq!(events.len(), notes.len());
        for (event, (frame, status, value)) in events.iter().zip(notes) {
            assert_eq!(
                (event.frame, event.bytes, event.note_id.unwrap().get()),
                (frame, [status, 60, value], 42)
            );
        }

        let mut plain = bytes[..event_start + 3 * 12 + 16].to_vec();
        plain[5] = 0;
        plain[12] = 0;
        assert_eq!(pcm(&plain, &config, 4).unwrap().events.as_slice(), events);
        assert_eq!(
            timed_pcm(&plain, &config, 4)
                .unwrap()
                .block
                .events
                .as_slice(),
            events
        );
        assert!(pcm(&plain[..plain.len() - 1], &config, 4).is_err());
        for (index, value) in [
            (event_start + 3, 0xb2),
            (event_start, config.quantum as u8),
            (event_start + 7, 1),
        ] {
            let mut malformed = plain.clone();
            malformed[index] = value;
            assert!(pcm(&malformed, &config, 4).is_err());
        }
        // Identified input bends and CC74 are valid in their own direction.
        // A legacy controller in a processor reply cannot claim a note ID.
        for (status, data) in [(0xe2, 2), (0xb2, 74)] {
            let mut forged = plain.clone();
            forged[event_start + 3] = status;
            forged[event_start + 4] = data;
            assert!(pcm(&forged, &config, 4).is_err());
            forged[event_start + 8..event_start + 12].fill(0);
            let decoded = pcm(&forged, &config, 4).unwrap();
            assert_eq!(decoded.events.as_slice()[0].bytes, [status, data, 103]);
        }
        for count in [0, crate::transport::MAX_EVENTS as u16 + 1] {
            plain[8..10].copy_from_slice(&count.to_le_bytes());
            assert!(pcm_packet_extent(&plain[..HEADER_BYTES]).is_err());
        }
        plain[8..10].copy_from_slice(&(crate::transport::MAX_EVENTS as u16).to_le_bytes());
        plain[6..8].copy_from_slice(&(MAX_FRAMES as u16).to_le_bytes());
        plain[10..12].copy_from_slice(&(MAX_PARAMETER_POINTS as u16).to_le_bytes());
        plain[5] = ((EDITOR_PCM_BIT | EDITOR_GROUP_TOUCH_BIT | SDK_TIMING_BIT) >> 8) as u8;
        plain[12..14].fill(MAX_PARAMETER_EDITS as u8);
        let maximum_extent = pcm_packet_extent(&plain[..HEADER_BYTES]).unwrap();
        assert_eq!(
            maximum_extent,
            HEADER_BYTES
                + MAX_FRAMES * 8
                + crate::transport::MAX_EVENTS * 12
                + MAX_PARAMETER_POINTS * 16
                + MAX_PARAMETER_EDITS * (EDITOR_POINT_BYTES + EDITOR_RESTORE_BYTES)
                + 8
        );
        #[cfg(unix)]
        assert!(maximum_extent <= crate::channel::PCM_BYTES);
        let mut terminal = [0_u8; HEADER_BYTES];
        terminal[..4].copy_from_slice(b"HXVE");
        terminal[4] = 1;
        assert_eq!(pcm_packet_extent(&terminal).unwrap(), HEADER_BYTES);
        terminal[4] = 3;
        terminal[8] = 1;
        assert!(pcm_packet_extent(&terminal).is_err());
    }

    #[test]
    fn sdk_output_identity_survives_native_reply_and_callback_without_input_admission() {
        let config = super::super::tests::config();
        let mut bytes = packet(&config, 0, &[]);
        bytes[4..6].copy_from_slice(&3_u16.to_le_bytes());
        let ids = [
            0_u32,
            u32::MAX,
            42,
            (-10_000_i32) as u32,
            (-1000_i32) as u32,
            i32::MAX as u32,
        ];
        bytes[8..10].copy_from_slice(&(ids.len() as u16).to_le_bytes());
        for (frame, id) in ids.into_iter().enumerate() {
            bytes.extend((frame as u16).to_le_bytes());
            bytes.extend([3, 0x90, 60, 100, 0, 0]);
            bytes.extend(id.to_le_bytes());
        }
        let decoded = pcm(&bytes, &config, 0).unwrap();
        assert!(config.validate_block(&decoded, 0).is_err());
        assert!(crate::transport::wire::read(&mut bytes.as_slice()).is_err());

        let (_control, mut callback, mut worker) =
            crate::transport::channel(config.binding, config.quantum).unwrap();
        let input = [[0.0; 2]; 8];
        let mut output = input;
        for sequence in 0..2 {
            assert!(
                callback
                    .stage(&input, &[], &mut output)
                    .unwrap()
                    .as_slice()
                    .is_empty()
            );
            callback.finish(true).unwrap();
            let request = worker.receive().unwrap().unwrap();
            assert_eq!(request.sequence, sequence);
            worker
                .complete(if sequence == 0 { decoded } else { request })
                .unwrap();
        }
        let mut events = None;
        let counts = allocation_counter::measure(|| {
            events = Some(callback.stage(&input, &[], &mut output).unwrap());
            callback.finish(true).unwrap();
        });
        assert_eq!(
            (
                counts.count_total,
                counts.bytes_total,
                counts.count_current,
                counts.bytes_current
            ),
            (0, 0, 0, 0)
        );
        let events = events.unwrap();
        let sdk_ids = [
            None,
            Some(0),
            Some(42),
            Some(-10_000),
            Some(-1_000),
            Some(i32::MAX),
        ];
        assert_eq!(events.as_slice().len(), ids.len());
        for (frame, (event, id)) in events.as_slice().iter().zip(ids).enumerate() {
            assert_eq!(usize::from(event.frame), frame);
            assert_eq!(event.note_id.map_or(0, |id| id.get()), id);
            assert_eq!(event.vst3_output_note_id(), sdk_ids[frame]);
        }

        let last = bytes.len();
        for invalid in [(-10_001_i32) as u32, (-999_i32) as u32, (-2_i32) as u32] {
            bytes[last - 4..].copy_from_slice(&invalid.to_le_bytes());
            assert!(pcm(&bytes, &config, 0).is_err());
        }
    }

    #[test]
    fn sdk_timing_is_bound_to_the_validated_pcm_and_editor_reply() {
        let config = super::super::tests::config();
        let mut bytes = packet(&config, 4, &[]);
        bytes[5] |= (SDK_TIMING_BIT >> 8) as u8;
        bytes.extend(123_456_u64.to_le_bytes());
        assert_eq!(
            pcm_packet_extent(&bytes[..HEADER_BYTES]).unwrap(),
            bytes.len()
        );
        let decoded = editor_pcm(&bytes, &config, 4, 0).unwrap();
        assert_eq!(decoded.block.binding, config.binding);
        assert_eq!(decoded.block.sequence, 4);
        assert_eq!(decoded.sdk_process_ns, Some(123_456));
        assert!(editor_pcm(&bytes[..bytes.len() - 1], &config, 4, 0).is_err());
        assert!(editor_pcm(&bytes, &config, 5, 0).is_err());
        bytes[5] &= !((EDITOR_PCM_BIT >> 8) as u8);
        let plain = timed_pcm(&bytes, &config, 4).unwrap();
        assert_eq!(plain.block.binding, config.binding);
        assert_eq!(plain.sdk_process_ns, Some(123_456));
        assert_eq!(plain.sdk_thread_cpu_ns, None);
        bytes[5] |= (SDK_THREAD_CPU_BIT >> 8) as u8;
        assert!(timed_pcm(&bytes, &config, 4).is_err());
        bytes.extend(0_u64.to_le_bytes());
        assert_eq!(
            timed_pcm(&bytes, &config, 4).unwrap().sdk_thread_cpu_ns,
            Some(0)
        );
        bytes[5] |= (EDITOR_PCM_BIT >> 8) as u8;
        assert_eq!(
            editor_pcm(&bytes, &config, 4, 0).unwrap().sdk_thread_cpu_ns,
            Some(0)
        );
        let cpu_at = bytes.len() - 8;
        bytes[cpu_at..].copy_from_slice(&u64::MAX.to_le_bytes());
        assert_eq!(
            editor_pcm(&bytes, &config, 4, 0).unwrap().sdk_thread_cpu_ns,
            None
        );
        bytes[5] &= !((EDITOR_PCM_BIT >> 8) as u8);
        bytes[5] &= !((SDK_TIMING_BIT >> 8) as u8);
        assert!(timed_pcm(&bytes, &config, 4).is_err());
        bytes[5] |= (SDK_TIMING_BIT >> 8) as u8;
        assert!(timed_pcm(&bytes[..bytes.len() - 1], &config, 4).is_err());
        bytes.push(0);
        assert!(timed_pcm(&bytes, &config, 4).is_err());
    }

    #[test]
    fn editor_reply_admits_exact_raw_zero_and_refuses_malformed_or_replayed_points() {
        let config = super::super::tests::config();
        let point = EditorPerform {
            sequence: 5,
            gesture: 1,
            id: 0,
            normalized: 0.875,
        };
        let next = EditorPerform {
            sequence: 6,
            gesture: 2,
            id: 7,
            normalized: 0.125,
        };
        let valid = packet(&config, 4, &[point, next]);
        assert_eq!(
            pcm_packet_extent(&valid[..HEADER_BYTES]).unwrap(),
            valid.len()
        );
        assert!(
            pcm(&valid, &config, 4).is_err(),
            "ordinary mode must refuse an editor tail"
        );
        let decoded = editor_pcm(&valid, &config, 4, 3).unwrap();
        assert_eq!(decoded.block.binding, config.binding);
        assert_eq!(decoded.block.first_frame, 32);
        assert_eq!(decoded.performs.as_slice(), [point, next]);
        assert!(editor_pcm(&valid, &config, 5, 3).is_err());
        assert!(editor_pcm(&valid, &config, 4, 5).is_err());
        assert!(editor_pcm(&valid[..valid.len() - 1], &config, 4, 3).is_err());
        let mut wrong_source = config.clone();
        wrong_source.binding.epoch += 1;
        assert!(editor_pcm(&valid, &wrong_source, 4, 3).is_err());
        for bad in [
            [point, EditorPerform { id: 0, ..next }],
            [next, point],
            [
                point,
                EditorPerform {
                    normalized: f64::NAN,
                    ..next
                },
            ],
            [
                point,
                EditorPerform {
                    normalized: 1.01,
                    ..next
                },
            ],
            [
                point,
                EditorPerform {
                    gesture: next.sequence,
                    ..next
                },
            ],
        ] {
            assert!(editor_pcm(&packet(&config, 4, &bad), &config, 4, 3).is_err());
        }
        let mut too_many = valid.clone();
        too_many[12] = (MAX_PARAMETER_EDITS + 1) as u8;
        assert!(pcm_packet_extent(&too_many[..HEADER_BYTES]).is_err());
        let mut unknown = valid.clone();
        unknown[5] = 0;
        assert!(pcm_packet_extent(&unknown[..HEADER_BYTES]).is_err());
        let mut reserved = valid;
        *reserved.last_mut().unwrap() = 1;
        assert!(editor_pcm(&reserved, &config, 4, 3).is_err());
    }

    #[test]
    fn restoration_reply_requires_exact_touch_mode_target_and_new_end_sequence() {
        let config = super::super::tests::config();
        let plan = EditorTouchPlan {
            scope: std::num::NonZeroU64::MIN,
            parameter: 0,
            base: 0.25,
            reading: false,
        };
        let mut bytes = packet(&config, 4, &[]);
        bytes[5] |= (EDITOR_TOUCH_BIT >> 8) as u8;
        bytes[13] = 1;
        bytes.extend(10_u64.to_le_bytes());
        bytes.extend(8_u64.to_le_bytes());
        bytes.extend(0_u32.to_le_bytes());
        bytes.extend([0; 4]);
        let reply = editor_touch_pcm(&bytes, &config, 4, 0, plan, 9).unwrap();
        assert_eq!(
            reply.restorations.as_slice(),
            [EditorRestoration {
                sequence: 10,
                gesture: 8,
                parameter: 0
            }]
        );
        assert!(reply.performs.as_slice().is_empty());
        assert!(editor_pcm(&bytes, &config, 4, 0).is_err());
        assert!(editor_touch_pcm(&bytes, &config, 4, 0, plan, 10).is_err());
        let other = EditorTouchPlan {
            parameter: 1,
            ..plan
        };
        assert!(editor_touch_pcm(&bytes, &config, 4, 0, other, 0).is_err());
        assert!(editor_touch_pcm(&bytes[..bytes.len() - 1], &config, 4, 0, plan, 0).is_err());
    }
    #[test]
    fn grouped_restoration_reply_requires_exact_unique_targets_and_order() {
        let config = super::super::tests::config();
        let scope = std::num::NonZeroU64::MIN;
        let targets = [
            EditorTouchTarget {
                parameter: 0,
                base: 0.25,
                reading: true,
            },
            EditorTouchTarget {
                parameter: 11,
                base: 0.75,
                reading: false,
            },
        ];
        let plan = EditorTouchPlanSet::new(scope, &targets).unwrap();
        assert!(EditorTouchPlanSet::new(scope, &[targets[1], targets[0]]).is_err());
        assert!(EditorTouchPlanSet::new(scope, &[targets[0]; 2]).is_err());
        assert!(EditorTouchPlanSet::new(scope, &[targets[0]]).is_err());
        let rows = [
            EditorRestoration {
                sequence: 14,
                gesture: 3,
                parameter: 11,
            },
            EditorRestoration {
                sequence: 15,
                gesture: 2,
                parameter: 0,
            },
        ];
        let encode = |rows: &[EditorRestoration]| {
            let mut bytes = packet(&config, 4, &[]);
            bytes[5] |= (EDITOR_GROUP_TOUCH_BIT >> 8) as u8;
            bytes[13] = rows.len() as u8;
            for row in rows {
                bytes.extend(row.sequence.to_le_bytes());
                bytes.extend(row.gesture.to_le_bytes());
                bytes.extend(row.parameter.to_le_bytes());
                bytes.extend([0; 4]);
            }
            bytes
        };
        let valid = encode(&rows);
        assert_eq!(
            pcm_packet_extent(&valid[..HEADER_BYTES]).unwrap(),
            valid.len()
        );
        let decode = |bytes: &[u8]| editor_group_touch_pcm(bytes, &config, 4, 0, &plan, 13);
        assert_eq!(decode(&valid).unwrap().restorations.as_slice(), rows);
        assert!(editor_pcm(&valid, &config, 4, 0).is_err());
        assert!(decode(&valid[..valid.len() - 1]).is_err());
        assert!(decode(&encode(&[rows[1], rows[0]])).is_err());
        assert!(
            decode(&encode(&[
                rows[0],
                EditorRestoration {
                    parameter: 11,
                    ..rows[1]
                }
            ]))
            .is_err()
        );
        assert!(
            decode(&encode(&[
                rows[0],
                EditorRestoration {
                    parameter: 12,
                    ..rows[1]
                }
            ]))
            .is_err()
        );
        let mut mixed = valid.clone();
        mixed[5] |= (EDITOR_TOUCH_BIT >> 8) as u8;
        assert!(decode(&mixed).is_err());
        let mut unbounded = valid;
        unbounded[13] = (MAX_PARAMETER_EDITS + 1) as u8;
        assert!(pcm_packet_extent(&unbounded[..HEADER_BYTES]).is_err());
    }

    #[test]
    fn discrete_aux_reply_framing_decodes_unmixed_buses_and_refuses_mismatches() {
        let config = super::super::tests::config();
        let frames = usize::from(config.quantum);
        let expected_aux = DiscreteAuxOutputConfig {
            aux_bus_count: 3,
            active_aux_mask: 0b101,
        };
        let mut bytes = packet(&config, 4, &[]);
        bytes[4] |= DISCRETE_AUX_OUTPUTS_BIT as u8;
        bytes[5] |= (SDK_TIMING_BIT >> 8) as u8;
        bytes[14] = expected_aux.aux_bus_count;
        bytes[15] = expected_aux.active_aux_mask;
        bytes[HEADER_BYTES..HEADER_BYTES + 4].copy_from_slice(&0.5_f32.to_le_bytes());
        bytes[HEADER_BYTES + 4..HEADER_BYTES + 8].copy_from_slice(&(-0.5_f32).to_le_bytes());
        bytes.extend(456_u64.to_le_bytes());
        // Bus 0 (active), Bus 1 (inactive silence), Bus 2 (active)
        for bus in 0..3 {
            for frame in 0..frames {
                let sample = match bus {
                    0 => [0.25_f32 + frame as f32 * 0.01, -0.125_f32],
                    1 => [0.0_f32, 0.0_f32],
                    _ => [-0.75_f32, 0.375_f32],
                };
                bytes.extend(sample[0].to_le_bytes());
                bytes.extend(sample[1].to_le_bytes());
            }
        }
        assert_eq!(
            pcm_packet_extent(&bytes[..HEADER_BYTES]).unwrap(),
            bytes.len()
        );
        let mut aux_out = DiscreteAuxOutputBlock::new();
        let decoded =
            editor_pcm_with_discrete_aux(&bytes, &config, 4, 0, Some((expected_aux, &mut aux_out)))
                .unwrap();
        assert_eq!(decoded.block.pcm[0], [0.5, -0.5]);
        assert_eq!(decoded.sdk_process_ns, Some(456));
        assert_eq!(aux_out.frames(), frames);
        assert_eq!(aux_out.aux_bus_frames_or_silence(0)[0], [0.25, -0.125]);
        assert_eq!(aux_out.active_aux_bus_frames(1), None);
        assert_eq!(aux_out.aux_bus_frames_or_silence(1)[0], [0.0, 0.0]);
        assert_eq!(aux_out.aux_bus_frames_or_silence(2)[0], [-0.75, 0.375]);
        assert_eq!(aux_out.aux_bus_frames_or_silence(3)[0], [0.0, 0.0]);

        // Unexpected discrete reply when legacy caller expects None is refused.
        assert!(editor_pcm(&bytes, &config, 4, 0).is_err());

        // Mismatched negotiated config is refused.
        let wrong_mask = DiscreteAuxOutputConfig {
            aux_bus_count: 3,
            active_aux_mask: 0b111,
        };
        assert!(
            editor_pcm_with_discrete_aux(&bytes, &config, 4, 0, Some((wrong_mask, &mut aux_out)))
                .is_err()
        );

        // Worst-case discrete reply fits in PCM_BYTES and SHM SLOT_CAPACITY.
        let mut worst = [0_u8; HEADER_BYTES];
        worst[..4].copy_from_slice(b"HXVB");
        worst[4] = 3 | (DISCRETE_AUX_OUTPUTS_BIT as u8);
        worst[5] = ((EDITOR_PCM_BIT | EDITOR_GROUP_TOUCH_BIT | SDK_TIMING_FLAGS) >> 8) as u8;
        worst[6..8].copy_from_slice(&(MAX_FRAMES as u16).to_le_bytes());
        worst[8..10].copy_from_slice(&(crate::transport::MAX_EVENTS as u16).to_le_bytes());
        worst[10..12].copy_from_slice(&(MAX_PARAMETER_POINTS as u16).to_le_bytes());
        worst[12] = MAX_PARAMETER_EDITS as u8;
        worst[13] = MAX_PARAMETER_EDITS as u8;
        worst[14] = MAX_DISCRETE_AUX_STEREO_BUSES as u8;
        worst[15] =
            DiscreteAuxOutputConfig::valid_mask(MAX_DISCRETE_AUX_STEREO_BUSES as u8).unwrap();
        let worst_extent = pcm_packet_extent(&worst).unwrap();
        assert!(worst_extent >= HEADER_BYTES);
        #[cfg(unix)]
        {
            assert!(worst_extent <= crate::channel::PCM_BYTES);
            assert!(worst_extent <= hex_shm_ring::SLOT_CAPACITY);
        }

        // Oversized bus count or invalid active mask in header is refused.
        worst[14] = (MAX_DISCRETE_AUX_STEREO_BUSES + 1) as u8;
        assert!(pcm_packet_extent(&worst).is_err());
        worst[14] = 2;
        worst[15] = 0b100;
        assert!(pcm_packet_extent(&worst).is_err());
    }
}
