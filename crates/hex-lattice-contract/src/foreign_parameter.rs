//! Neutral copied parameter data for one foreign processing segment. Provider
//! metadata/ID validation and actual resource admission stay with its host.

/// Guaranteed authored input in a shared PCM slot. Reserve the complete
/// header, stereo main/key and dense samples, identified notes, clock and
/// timing changes, dense header and grouped editor targets. Each remaining
/// record carries a parameter point and its SDK step count. The transport
/// and native packet both assert the fit against their actual wire layouts.
pub const MAX_FOREIGN_PARAMETER_POINTS: usize =
    (16 * 1024 - 64 - 3 * 256 * 8 - 160 * 12 - 40 - 7 * 48 - 8 - 16 - 32 * 16) / 20;
/// Additional SDK timing slices in one hosted block, after its opening slice.
pub const MAX_FOREIGN_TIMING_CHANGES: usize = 7;

/// Every armed target may require its own canonical base in the same block.
pub const MAX_FOREIGN_AUTOMATION_TARGETS: usize = MAX_FOREIGN_PARAMETER_POINTS;

/// Sample-relative normalized value using the provider's raw stable ID. Zero
/// is valid for providers such as VST3; this is not a native-device ParameterId
/// or an authored project edit. Offsets are relative to the supplied segment.
/// The host validates finite0..1 values, ordering, capacity and provider flags
/// before admitting them through the same final callback acceptance as PCM.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ForeignParameterPoint {
    pub frame: u16,
    pub id: u32,
    pub normalized: f64,
}
