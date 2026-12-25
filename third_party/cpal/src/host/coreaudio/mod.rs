//! CoreAudio backend implementation.
//!
//! Default backend on macOS, iOS, and tvOS.

use objc2_core_audio_types::{
    kAudioFormatFlagIsFloat, kAudioFormatFlagIsPacked, kAudioFormatFlagIsSignedInteger,
    kAudioFormatLinearPCM, AudioStreamBasicDescription,
};

use crate::{Error, ErrorKind, SampleFormat, StreamConfig, StreamInstant};

// iOS and tvOS share the same CoreAudio / AudioUnit surface (RemoteIO,
// AVAudioSession), so both target the `ios` submodule.
#[cfg(not(target_os = "macos"))]
mod ios;
#[cfg(target_os = "macos")]
mod macos;

#[cfg(not(target_os = "macos"))]
#[allow(unused_imports)]
pub use self::ios::{
    enumerate::{Devices, SupportedInputConfigs, SupportedOutputConfigs},
    Device, Host, Stream,
};
#[cfg(target_os = "macos")]
pub use self::macos::{
    process_page_ins, thread_cpu_time_ns, Host, OutputRouteListener, OutputTiming, OutputTimingReceipt, Stream,
    WorkerSemaphore, WorkerTimeConstraint, WorkerWorkgroup, WorkerWorkgroupMembership,
};

// Common helper methods used by both macOS and iOS

fn check_os_status(os_status: OSStatus) -> Result<(), Error> {
    coreaudio::Error::from_os_status(os_status).map_err(Error::from)
}

// Create a coreaudio AudioStreamBasicDescription from a CPAL Format.
fn asbd_from_config(
    config: StreamConfig,
    sample_format: SampleFormat,
) -> AudioStreamBasicDescription {
    let n_channels = config.channels as usize;
    let sample_rate = config.sample_rate;
    let bytes_per_channel = sample_format.sample_size();
    let bits_per_channel = bytes_per_channel * 8;
    let bytes_per_frame = n_channels * bytes_per_channel;
    let frames_per_packet = 1;
    let bytes_per_packet = frames_per_packet * bytes_per_frame;
    let format_flags = match sample_format {
        SampleFormat::F32 | SampleFormat::F64 => kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked,
        SampleFormat::I8
        | SampleFormat::I16
        | SampleFormat::I24
        | SampleFormat::I32
        | SampleFormat::I64 => kAudioFormatFlagIsSignedInteger | kAudioFormatFlagIsPacked,
        _ => kAudioFormatFlagIsPacked,
    };
    AudioStreamBasicDescription {
        mBitsPerChannel: bits_per_channel as _,
        mBytesPerFrame: bytes_per_frame as _,
        mChannelsPerFrame: n_channels as _,
        mBytesPerPacket: bytes_per_packet as _,
        mFramesPerPacket: frames_per_packet as _,
        mFormatFlags: format_flags,
        mFormatID: kAudioFormatLinearPCM,
        mSampleRate: sample_rate as _,
        mReserved: 0,
    }
}

fn read_host_timebase() -> Result<mach2::mach_time::mach_timebase_info, Error> {
    let mut info: mach2::mach_time::mach_timebase_info = Default::default();
    // SAFETY: the OS writes the timebase into this initialized local value.
    let res = unsafe { mach2::mach_time::mach_timebase_info(&mut info) };
    check_os_status(res)?;
    Ok(info)
}

#[inline]
fn host_time_to_stream_instant(m_host_time: u64) -> Result<StreamInstant, Error> {
    let info = read_host_timebase()?;
    let nanos = m_host_time as u128 * info.numer as u128 / info.denom as u128;
    let secs = u64::try_from(nanos / 1_000_000_000)
        .map_err(|_| Error::with_message(ErrorKind::Other, "Timestamp conversion overflowed"))?;
    let subsec_nanos = (nanos % 1_000_000_000) as u32;
    Ok(StreamInstant::new(secs, subsec_nanos))
}

/// The boot-wide conversion ratio for timestamps already supplied by Core Audio.
/// Reading the Mach timebase can enter the kernel during initialization. Prepare
/// it before stream startup. This value does not read or advance a clock.
#[cfg(target_os = "macos")]
#[derive(Clone, Copy)]
struct HostTimebase {
    numerator: std::num::NonZeroU32,
    denominator: std::num::NonZeroU32,
}

#[cfg(target_os = "macos")]
impl HostTimebase {
    fn prepare() -> Result<Self, Error> {
        let info = read_host_timebase()?;
        Self::new(info.numer, info.denom).ok_or_else(|| {
            Error::with_message(ErrorKind::BackendError, "invalid Core Audio host timebase")
        })
    }

    fn new(numerator: u32, denominator: u32) -> Option<Self> {
        Some(Self {
            numerator: std::num::NonZeroU32::new(numerator)?,
            denominator: std::num::NonZeroU32::new(denominator)?,
        })
    }

    /// Convert the callback instant and its capture or playback instant in
    /// the same clock domain. Pre-boot and unrepresentable instants refuse.
    fn timestamps(
        self,
        host_ticks: u64,
        endpoint_offset_ns: i128,
    ) -> Option<(StreamInstant, StreamInstant)> {
        // A u64 tick count times a u32 numerator fits in i128. Divide after
        // widening to keep the exact floor when the u64 product would wrap.
        let callback_ns = i128::from(host_ticks) * i128::from(self.numerator.get())
            / i128::from(self.denominator.get());
        let endpoint_ns = callback_ns.checked_add(endpoint_offset_ns)?;
        Some((
            stream_instant_from_nanos_i128(callback_ns)?,
            stream_instant_from_nanos_i128(endpoint_ns)?,
        ))
    }
}

#[cfg(target_os = "macos")]
fn stream_instant_from_nanos_i128(nanos: i128) -> Option<StreamInstant> {
    if nanos < 0 {
        return None;
    }
    let secs = u64::try_from(nanos / 1_000_000_000).ok()?;
    let subsec_nanos = (nanos % 1_000_000_000) as u32;
    Some(StreamInstant::new(secs, subsec_nanos))
}

#[cfg(all(test, target_os = "macos"))]
mod host_timebase_regression {
    use super::HostTimebase;
    use crate::StreamInstant;

    #[test]
    fn native_timebase_preserves_nonzero_device_offsets() {
        let timebase = HostTimebase::prepare().unwrap();
        let (callback, capture) = timebase.timestamps(1_000_000_000, -271).unwrap();
        let (same_callback, playback) = timebase.timestamps(1_000_000_000, 271).unwrap();
        assert_eq!(callback, same_callback);
        assert_eq!(
            callback.checked_duration_since(capture).unwrap().as_nanos(),
            271
        );
        assert_eq!(
            playback
                .checked_duration_since(callback)
                .unwrap()
                .as_nanos(),
            271
        );
    }

    #[test]
    fn host_timebase_preserves_exact_floor_past_u64_product() {
        let timebase = HostTimebase::new(125, 3).unwrap();
        assert_eq!(
            timebase.timestamps(u64::MAX, 0),
            Some((
                StreamInstant::new(768_614_336_404, 564_650_625),
                StreamInstant::new(768_614_336_404, 564_650_625),
            )),
        );
        assert_eq!(
            timebase.timestamps(2, 1),
            Some((StreamInstant::new(0, 83), StreamInstant::new(0, 84))),
        );
    }

    #[test]
    fn host_timebase_rejects_invalid_ratios_and_timestamp_pairs() {
        assert!(HostTimebase::new(0, 1).is_none());
        assert!(HostTimebase::new(1, 0).is_none());
        assert!(HostTimebase::new(1, 1).unwrap().timestamps(3, -4).is_none());
        assert!(HostTimebase::new(u32::MAX, 1)
            .unwrap()
            .timestamps(u64::MAX, 0)
            .is_none());
        let max_ns = i128::from(u64::MAX) * 1_000_000_000 + 999_999_999;
        assert!(HostTimebase::new(1, 1)
            .unwrap()
            .timestamps(1, max_ns)
            .is_none());
    }
}

impl From<coreaudio::Error> for Error {
    fn from(err: coreaudio::Error) -> Self {
        use coreaudio::error::{AudioCodecError, AudioError, AudioFormatError, AudioUnitError};
        let msg = format!("{err}");
        match err {
            coreaudio::Error::RenderCallbackBufferFormatDoesNotMatchAudioUnitStreamFormat
            | coreaudio::Error::NoKnownSubtype
            | coreaudio::Error::UnsupportedSampleRate
            | coreaudio::Error::UnsupportedStreamFormat
            | coreaudio::Error::NonInterleavedInputOnlySupportsMono
            | coreaudio::Error::AudioUnit(AudioUnitError::FormatNotSupported)
            | coreaudio::Error::AudioUnit(AudioUnitError::InvalidPropertyValue)
            | coreaudio::Error::AudioUnit(AudioUnitError::TooManyFramesToProcess)
            | coreaudio::Error::AudioCodec(AudioCodecError::UnsupportedFormat)
            | coreaudio::Error::AudioFormat(AudioFormatError::UnsupportedDataFormat)
            | coreaudio::Error::AudioFormat(AudioFormatError::UnknownFormat) => {
                Error::with_message(ErrorKind::UnsupportedConfig, msg)
            }

            coreaudio::Error::SystemSoundClientMessageTimedOut
            | coreaudio::Error::NoMatchingDefaultAudioUnitFound
            | coreaudio::Error::AudioUnit(AudioUnitError::NoConnection)
            | coreaudio::Error::AudioUnit(AudioUnitError::FailedInitialization)
            | coreaudio::Error::Audio(AudioError::FileNotFound) => {
                Error::with_message(ErrorKind::DeviceNotAvailable, msg)
            }

            coreaudio::Error::AudioUnit(AudioUnitError::Unauthorized)
            | coreaudio::Error::Audio(AudioError::FilePermission) => {
                Error::with_message(ErrorKind::PermissionDenied, msg)
            }

            coreaudio::Error::AudioUnit(AudioUnitError::InvalidProperty)
            | coreaudio::Error::AudioUnit(AudioUnitError::InvalidParameter)
            | coreaudio::Error::AudioUnit(AudioUnitError::InvalidElement)
            | coreaudio::Error::AudioUnit(AudioUnitError::InvalidScope)
            | coreaudio::Error::AudioUnit(AudioUnitError::PropertyNotInUse)
            | coreaudio::Error::AudioCodec(AudioCodecError::UnknownProperty)
            | coreaudio::Error::AudioCodec(AudioCodecError::BadPropertySize)
            | coreaudio::Error::AudioFormat(AudioFormatError::UnsupportedProperty)
            | coreaudio::Error::AudioFormat(AudioFormatError::BadPropertySize)
            | coreaudio::Error::AudioFormat(AudioFormatError::BadSpecifierSize)
            | coreaudio::Error::Audio(AudioError::Param)
            | coreaudio::Error::Audio(AudioError::BadFilePath) => {
                Error::with_message(ErrorKind::InvalidInput, msg)
            }

            coreaudio::Error::Audio(AudioError::Unimplemented)
            | coreaudio::Error::AudioUnit(AudioUnitError::PropertyNotWritable)
            | coreaudio::Error::AudioUnit(AudioUnitError::InvalidOfflineRender)
            | coreaudio::Error::AudioCodec(AudioCodecError::IllegalOperation) => {
                Error::with_message(ErrorKind::UnsupportedOperation, msg)
            }

            _ => Error::with_message(ErrorKind::BackendError, msg),
        }
    }
}

pub(crate) type OSStatus = i32;

// Compile-time assertion that Stream is Send and Sync
crate::assert_stream_send!(Stream);
crate::assert_stream_sync!(Stream);
