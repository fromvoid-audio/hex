//! Clock domains used by native playback and capture timestamps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OutputClockOrigin {
    CoreAudioHostTime,
    WasapiPerformanceCounter,
    AsioSystemTime,
    Unknown,
}

impl OutputClockOrigin {
    /// CPAL's WASAPI capture and playback positions use QPC. Its ASIO backend
    /// permits one active driver and uses its system time in both callbacks.
    /// These domains are independent, even on the same physical interface.
    pub(crate) fn for_backend(name: &str) -> Self {
        match name {
            "CoreAudio" => Self::CoreAudioHostTime,
            "WASAPI" => Self::WasapiPerformanceCounter,
            "ASIO" => Self::AsioSystemTime,
            _ => Self::Unknown,
        }
    }

    pub(crate) fn shares_clock(self, other: Self) -> bool {
        self != Self::Unknown && self == other
    }
}

#[cfg(test)]
mod tests {
    use super::OutputClockOrigin;

    #[test]
    fn only_matching_known_input_and_playback_clocks_allow_placement() {
        for input in ["CoreAudio", "ASIO", "WASAPI", "unknown"] {
            for output in ["CoreAudio", "ASIO", "WASAPI", "unknown"] {
                assert_eq!(
                    OutputClockOrigin::for_backend(input)
                        .shares_clock(OutputClockOrigin::for_backend(output)),
                    input == output && input != "unknown",
                    "{input} input and {output} playback"
                );
            }
        }
    }
}
