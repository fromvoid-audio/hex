//! Negotiated audio output descriptors and discrete auxiliary stereo output
//! transport contracts copied from the original stopped SDK instance.

#[cfg(any(test, all(target_os = "macos", target_arch = "aarch64")))]
use super::{Configuration, Reader};
use crate::transport::MAX_FRAMES;
use crate::{Error, Result};
#[cfg(any(test, all(target_os = "macos", target_arch = "aarch64")))]
use hex_plugin_state::buses::{BusAddress, BusDescriptor, BusDirection, BusKind, BusMedia};

const MAX_OUTPUTS: usize = hex_plugin_state::buses::MAX_AUDIO_BUSES;
const MAX_NAME_UNITS: usize = 127;
pub(super) const BODY_LIMIT: usize = 51 + MAX_OUTPUTS * (4 + 2 * MAX_NAME_UNITS);

/// Maximum number of discrete auxiliary stereo output buses transported
/// alongside Main (VST3 output bus 0) per quantum inside one bounded SHM slot.
pub const MAX_DISCRETE_AUX_STEREO_BUSES: usize = 4;

static SILENT_FRAMES: [[f32; 2]; MAX_FRAMES] = [[0.0; 2]; MAX_FRAMES];

/// Negotiated discrete auxiliary stereo output bus layout for an opted-in VST3
/// instance. Auxiliary slot `i` (`0..aux_bus_count`) corresponds to VST3 audio
/// output bus `i + 1` (bus 0 remains Main in `Block::pcm`). Inactive slots stay
/// silent and never shift higher bus indices.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DiscreteAuxOutputConfig {
    /// Number of auxiliary output slots (`0..=MAX_DISCRETE_AUX_STEREO_BUSES`).
    pub aux_bus_count: u8,
    /// Bitmask of active auxiliary output slots: bit `i` (`1 << i`) is set iff
    /// auxiliary slot `i` (VST3 output bus `i + 1`) is active.
    pub active_aux_mask: u8,
}

impl DiscreteAuxOutputConfig {
    /// Valid bitmask covering `0..aux_bus_count`, or `None` when out of bounds.
    pub const fn valid_mask(aux_bus_count: u8) -> Option<u8> {
        if (aux_bus_count as usize) > MAX_DISCRETE_AUX_STEREO_BUSES {
            None
        } else {
            Some(((1_u16 << aux_bus_count) - 1) as u8)
        }
    }

    pub fn validate(self) -> Result<()> {
        let Some(mask) = Self::valid_mask(self.aux_bus_count) else {
            return Err(Error::Protocol(
                "discrete auxiliary output bus count exceeds bound",
            ));
        };
        if self.active_aux_mask & !mask != 0 {
            return Err(Error::Protocol(
                "discrete auxiliary output active mask exceeds bus count",
            ));
        }
        Ok(())
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(crate) fn from_negotiated_outputs(
        buses: &[BusDescriptor],
        max_aux_buses: u8,
    ) -> Result<Self> {
        if usize::from(max_aux_buses) > MAX_DISCRETE_AUX_STEREO_BUSES {
            return Err(Error::Protocol(
                "discrete auxiliary output bus limit exceeds bound",
            ));
        }
        let aux_count = buses
            .len()
            .checked_sub(1)
            .ok_or(Error::Protocol("missing main audio output bus descriptor"))?;
        if aux_count > usize::from(max_aux_buses) {
            return Err(Error::Protocol(
                "negotiated auxiliary output bus count exceeds discrete limit",
            ));
        }
        let mut active_aux_mask = 0_u8;
        for (slot, bus) in buses[1..].iter().enumerate() {
            if usize::from(bus.address.index) != slot + 1 {
                return Err(Error::Protocol(
                    "negotiated auxiliary output bus index mismatch",
                ));
            }
            if bus.active {
                active_aux_mask |= 1_u8 << slot;
            }
        }
        let config = Self {
            aux_bus_count: aux_count as u8,
            active_aux_mask,
        };
        config.validate()?;
        Ok(config)
    }

    pub const fn aux_bus_count(self) -> usize {
        self.aux_bus_count as usize
    }

    pub const fn active_aux_mask(self) -> u8 {
        self.active_aux_mask
    }

    /// Whether auxiliary slot `aux_index` (VST3 output bus `aux_index + 1`) is
    /// valid and active. Out-of-bounds indices always return `false`.
    pub const fn is_aux_bus_active(self, aux_index: usize) -> bool {
        aux_index < (self.aux_bus_count as usize)
            && aux_index < MAX_DISCRETE_AUX_STEREO_BUSES
            && (self.active_aux_mask & (1_u8 << aux_index)) != 0
    }
}

/// Preallocated, zero-allocation storage for discrete auxiliary stereo output
/// frames returned by one native VST3 quantum exchange.
///
/// Auxiliary slot `i` (`0..aux_bus_count`) corresponds to VST3 audio output bus
/// `i + 1` (bus 0 remains Main in `Block::pcm`). Inactive buses and invalid or
/// out-of-range bus indices always yield silence without shifting any other bus
/// index or downmixing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DiscreteAuxOutputBlock {
    frames: u16,
    config: DiscreteAuxOutputConfig,
    buses: [[[f32; 2]; MAX_FRAMES]; MAX_DISCRETE_AUX_STEREO_BUSES],
}

impl Default for DiscreteAuxOutputBlock {
    fn default() -> Self {
        Self::new()
    }
}

impl DiscreteAuxOutputBlock {
    pub const fn new() -> Self {
        Self {
            frames: 0,
            config: DiscreteAuxOutputConfig {
                aux_bus_count: 0,
                active_aux_mask: 0,
            },
            buses: [[[0.0; 2]; MAX_FRAMES]; MAX_DISCRETE_AUX_STEREO_BUSES],
        }
    }

    pub fn clear(&mut self) {
        let len = usize::from(self.frames).min(MAX_FRAMES);
        let count = self
            .config
            .aux_bus_count()
            .min(MAX_DISCRETE_AUX_STEREO_BUSES);
        for bus in &mut self.buses[..count] {
            bus[..len].fill([0.0; 2]);
        }
        self.frames = 0;
        self.config = DiscreteAuxOutputConfig::default();
    }

    pub const fn frames(&self) -> usize {
        self.frames as usize
    }

    pub const fn config(&self) -> DiscreteAuxOutputConfig {
        self.config
    }

    pub const fn aux_bus_count(&self) -> usize {
        self.config.aux_bus_count()
    }

    pub const fn active_aux_mask(&self) -> u8 {
        self.config.active_aux_mask()
    }

    pub const fn is_aux_bus_active(&self, aux_index: usize) -> bool {
        self.config.is_aux_bus_active(aux_index)
    }

    /// Read stereo frames for active auxiliary slot `aux_index` (VST3 output
    /// bus `aux_index + 1`). Returns `None` when inactive or out of range.
    pub fn active_aux_bus_frames(&self, aux_index: usize) -> Option<&[[f32; 2]]> {
        if self.config.is_aux_bus_active(aux_index) {
            let len = usize::from(self.frames).min(MAX_FRAMES);
            Some(&self.buses[aux_index][..len])
        } else {
            None
        }
    }

    /// Read stereo frames for auxiliary slot `aux_index` (VST3 output bus
    /// `aux_index + 1`), returning a silent slice of length `self.frames()`
    /// when the bus is inactive or out of range. Never shifts other bus indices.
    pub fn aux_bus_frames_or_silence(&self, aux_index: usize) -> &[[f32; 2]] {
        let len = usize::from(self.frames).min(MAX_FRAMES);
        if self.config.is_aux_bus_active(aux_index) {
            &self.buses[aux_index][..len]
        } else {
            &SILENT_FRAMES[..len]
        }
    }

    /// Copy stereo frames for auxiliary slot `aux_index` into `dst`, filling
    /// silence when inactive or out of range. Fails closed if `dst.len()` does
    /// not match `self.frames()`.
    pub fn copy_aux_bus_or_silence(&self, aux_index: usize, dst: &mut [[f32; 2]]) -> Result<()> {
        let len = usize::from(self.frames).min(MAX_FRAMES);
        if dst.len() != len {
            return Err(Error::Protocol(
                "discrete auxiliary destination frame count mismatch",
            ));
        }
        dst.copy_from_slice(self.aux_bus_frames_or_silence(aux_index));
        Ok(())
    }

    /// Decode `expected.aux_bus_count` discrete stereo auxiliary bus rows from
    /// `reader` into preallocated storage without allocating. Fails closed on
    /// non-finite samples or non-zero samples in an inactive bus slot.
    #[cfg(any(test, all(target_os = "macos", target_arch = "aarch64")))]
    pub(super) fn decode_into(
        &mut self,
        reader: &mut Reader<'_>,
        frames: usize,
        expected: DiscreteAuxOutputConfig,
    ) -> Result<()> {
        expected.validate()?;
        if frames == 0 || frames > MAX_FRAMES {
            return Err(Error::Protocol("invalid discrete auxiliary frame count"));
        }
        self.clear();
        let bus_count = expected.aux_bus_count();
        for bus_index in 0..bus_count {
            let active = expected.is_aux_bus_active(bus_index);
            let dst = &mut self.buses[bus_index][..frames];
            for sample_pair in dst.iter_mut() {
                let left = f32::from_le_bytes(reader.array()?);
                let right = f32::from_le_bytes(reader.array()?);
                if !left.is_finite() || !right.is_finite() {
                    self.clear();
                    return Err(Error::Protocol(
                        "discrete auxiliary output contains nonfinite samples",
                    ));
                }
                if !active && (left != 0.0 || right != 0.0) {
                    self.clear();
                    return Err(Error::Protocol(
                        "inactive discrete auxiliary output bus carried nonzero samples",
                    ));
                }
                *sample_pair = if active { [left, right] } else { [0.0, 0.0] };
            }
        }
        self.frames = frames as u16;
        self.config = expected;
        Ok(())
    }
}

/// Maximum retained descriptor and UTF-8 name capacities on the control lane.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub(crate) const MAX_RETAINED_BYTES: usize =
    MAX_OUTPUTS * (size_of::<BusDescriptor>() + MAX_NAME_UNITS * 3);

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub(crate) fn retained_bytes(buses: &[BusDescriptor]) -> Option<usize> {
    buses.iter().try_fold(size_of_val(buses), |bytes, bus| {
        bytes.checked_add(bus.name.capacity())
    })
}

/// None means the original helper could not report a complete inventory.
/// This observation neither activates a bus nor assigns a destination.
#[cfg(any(test, all(target_os = "macos", target_arch = "aarch64")))]
pub(crate) fn decode(body: &[u8], config: &Configuration) -> Result<Option<Box<[BusDescriptor]>>> {
    let mut input = Reader::new(body);
    if input.binding()? != config.binding || input.array::<16>()? != config.identity.class.bytes() {
        return Err(Error::Protocol("output bus inventory source mismatch"));
    }
    let count = input.byte()?;
    if count == 0 {
        input.end()?;
        return Ok(None);
    }
    if usize::from(count) > MAX_OUTPUTS || (config.input_channels != 0 && count != 1) {
        return Err(Error::Protocol("invalid negotiated audio output bus count"));
    }
    let mut buses = Vec::new();
    buses
        .try_reserve_exact(usize::from(count))
        .map_err(|_| Error::Protocol("output bus inventory allocation refused"))?;
    if buses.capacity() != usize::from(count) {
        return Err(Error::Protocol(
            "output bus inventory allocation bound differs",
        ));
    }
    for index in 0..count {
        let sdk_index = input.byte()?;
        let channel_count = input.byte()?;
        let flags = input.byte()?;
        let length = usize::from(input.byte()?);
        let active = flags & 1 != 0;
        let auxiliary = flags & 4 != 0;
        if sdk_index != index
            || !(1..=64).contains(&channel_count)
            || flags & !7 != 0
            || (active && channel_count > 2)
            || (index == 0 && (!active || auxiliary || channel_count != config.output_channels))
            || length > MAX_NAME_UNITS
        {
            return Err(Error::Protocol(
                "invalid negotiated audio output descriptor",
            ));
        }
        let raw = input.take(length * 2)?;
        let units = raw
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]));
        let name_bound = length * 3;
        let mut name = String::new();
        name.try_reserve_exact(name_bound)
            .map_err(|_| Error::Protocol("output bus name allocation refused"))?;
        if name.capacity() != name_bound {
            return Err(Error::Protocol("output bus name allocation bound differs"));
        }
        for unit in char::decode_utf16(units) {
            let ch = unit
                .ok()
                .filter(|ch| *ch != '\0')
                .ok_or(Error::Protocol("invalid audio output bus name"))?;
            name.push(ch);
        }
        buses.push(BusDescriptor {
            address: BusAddress {
                media: BusMedia::Audio,
                direction: BusDirection::Output,
                index: u16::from(index),
            },
            kind: if auxiliary {
                BusKind::Auxiliary
            } else {
                BusKind::Main
            },
            channel_count,
            default_active: flags & 2 != 0,
            active,
            name,
        });
    }
    input.end()?;
    Ok(Some(buses.into_boxed_slice()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{stamp, tests::config};

    #[test]
    fn instrument_inventory_accepts_all_32_stereo_outputs_and_rejects_overflow() {
        let mut instrument = config();
        instrument.input_channels = 0;
        let inventory = |count: u8| {
            let mut bytes = Vec::new();
            stamp(&mut bytes, instrument.binding);
            bytes.extend(instrument.identity.class.bytes());
            bytes.push(count);
            for index in 0..count {
                bytes.extend([index, 2, 3, 127]);
                for _ in 0..127 {
                    bytes.extend(u16::from(b'A').to_le_bytes());
                }
            }
            bytes
        };
        let full = inventory(32);
        let buses = decode(&full, &instrument).unwrap().unwrap();
        assert_eq!(full.len(), BODY_LIMIT);
        assert_eq!(buses.len(), 32);
        for (index, bus) in buses.iter().enumerate() {
            assert_eq!(usize::from(bus.address.index), index);
            assert!(bus.active && bus.default_active);
            assert_eq!(bus.channel_count, 2);
            assert_eq!(bus.name.len(), 127);
        }
        assert!(decode(&inventory(33), &instrument).is_err());
        assert!(decode(&full, &config()).is_err());
    }

    #[test]
    fn inventory_refuses_wrong_source_slots_width_names_and_trailing_data() {
        let config = config();
        let mut header = Vec::new();
        stamp(&mut header, config.binding);
        header.extend(config.identity.class.bytes());
        let frame = |suffix: &[u8]| [header.as_slice(), suffix].concat();
        assert_eq!(decode(&frame(&[0]), &config).unwrap(), None);
        let valid = frame(&[1, 0, config.output_channels, 3, 1, 65, 0]);
        let parsed = decode(&valid, &config).unwrap().unwrap();
        assert_eq!((parsed[0].address.index, parsed[0].name.as_str()), (0, "A"));
        for suffix in [
            &[17][..],
            &[1, 1, 2, 3, 0],
            &[1, 0, 0, 3, 0],
            &[1, 0, 2, 7, 0],
            &[1, 0, 2, 2, 0],
            &[1, 0, 2, 11, 0],
            &[1, 0, 2, 3, 128],
            &[1, 0, 2, 3, 1, 0, 220],
            &[1, 0, 2, 3, 1, 0, 0],
            &[1, 0, 2, 3, 2, 65, 0],
            &[0, 0],
        ] {
            assert!(decode(&frame(suffix), &config).is_err(), "{suffix:?}");
        }
        for offset in [2, 34] {
            let mut stale = valid.clone();
            stale[offset] ^= 2;
            assert!(decode(&stale, &config).is_err());
        }
        let request = config.startup_with_output_buses().unwrap();
        let old = config.startup_request().unwrap();
        assert_eq!(&request[..8], b"HXVIST03");
        assert_eq!(&request[8..], &old[8..]);
    }

    #[test]
    fn discrete_aux_config_and_block_enforce_bounds_silence_and_index_stability() {
        let config = config();
        let startup = config
            .startup_with_discrete_aux_outputs(MAX_DISCRETE_AUX_STEREO_BUSES as u8)
            .unwrap();
        assert_eq!(&startup[..8], b"HXVIST04");
        assert_eq!(startup[46], MAX_DISCRETE_AUX_STEREO_BUSES as u8);
        assert!(
            config
                .startup_with_discrete_aux_outputs((MAX_DISCRETE_AUX_STEREO_BUSES + 1) as u8)
                .is_err()
        );

        let sparse = DiscreteAuxOutputConfig {
            aux_bus_count: 3,
            active_aux_mask: 0b101,
        };
        sparse.validate().unwrap();
        assert!(sparse.is_aux_bus_active(0));
        assert!(!sparse.is_aux_bus_active(1));
        assert!(sparse.is_aux_bus_active(2));
        assert!(!sparse.is_aux_bus_active(3));
        assert!(!sparse.is_aux_bus_active(99));

        assert!(
            DiscreteAuxOutputConfig {
                aux_bus_count: (MAX_DISCRETE_AUX_STEREO_BUSES + 1) as u8,
                active_aux_mask: 0,
            }
            .validate()
            .is_err()
        );
        assert!(
            DiscreteAuxOutputConfig {
                aux_bus_count: 2,
                active_aux_mask: 0b100,
            }
            .validate()
            .is_err()
        );

        // Encode 3 auxiliary buses x 2 frames where slot 1 is inactive.
        let mut raw = Vec::new();
        for frame in [[0.25_f32, -0.25], [0.5, -0.5]] {
            raw.extend(frame[0].to_le_bytes());
            raw.extend(frame[1].to_le_bytes());
        }
        for frame in [[0.0_f32, 0.0], [0.0, 0.0]] {
            raw.extend(frame[0].to_le_bytes());
            raw.extend(frame[1].to_le_bytes());
        }
        for frame in [[-0.75_f32, 0.75], [0.125, -0.125]] {
            raw.extend(frame[0].to_le_bytes());
            raw.extend(frame[1].to_le_bytes());
        }

        let mut block = DiscreteAuxOutputBlock::new();
        let mut reader = Reader::new(&raw);
        block.decode_into(&mut reader, 2, sparse).unwrap();
        reader.end().unwrap();

        assert_eq!(block.frames(), 2);
        assert_eq!(block.aux_bus_count(), 3);
        assert_eq!(block.active_aux_mask(), 0b101);
        assert_eq!(
            block.active_aux_bus_frames(0),
            Some(&[[0.25, -0.25], [0.5, -0.5]][..])
        );
        assert_eq!(block.active_aux_bus_frames(1), None);
        assert_eq!(block.aux_bus_frames_or_silence(1), &[[0.0, 0.0]; 2]);
        assert_eq!(
            block.active_aux_bus_frames(2),
            Some(&[[-0.75, 0.75], [0.125, -0.125]][..])
        );
        // Out-of-bounds index yields silence without panicking or shifting.
        assert_eq!(block.active_aux_bus_frames(3), None);
        assert_eq!(block.aux_bus_frames_or_silence(3), &[[0.0, 0.0]; 2]);
        assert_eq!(block.aux_bus_frames_or_silence(99), &[[0.0, 0.0]; 2]);

        let mut copy = [[9.0; 2]; 2];
        block.copy_aux_bus_or_silence(1, &mut copy).unwrap();
        assert_eq!(copy, [[0.0, 0.0]; 2]);
        block.copy_aux_bus_or_silence(2, &mut copy).unwrap();
        assert_eq!(copy, [[-0.75, 0.75], [0.125, -0.125]]);
        assert!(
            block
                .copy_aux_bus_or_silence(0, &mut [[0.0; 2]; 1])
                .is_err()
        );

        // Non-zero sample in inactive slot 1 is refused fail-closed.
        let mut bad_inactive = raw.clone();
        bad_inactive[16..20].copy_from_slice(&0.125_f32.to_le_bytes());
        let mut reader = Reader::new(&bad_inactive);
        assert!(block.decode_into(&mut reader, 2, sparse).is_err());
        assert_eq!(block.frames(), 0);

        // Non-finite sample in active slot 0 is refused fail-closed.
        let mut bad_nan = raw;
        bad_nan[0..4].copy_from_slice(&f32::NAN.to_le_bytes());
        let mut reader = Reader::new(&bad_nan);
        assert!(block.decode_into(&mut reader, 2, sparse).is_err());
        assert_eq!(block.frames(), 0);
    }
}
