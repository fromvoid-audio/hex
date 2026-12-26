//! Display-side slope, smoothing, range, and peak presets for the project spectrum analyzer.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::editor) enum SlopePreset {
    Flat,
    Pink,
    #[default]
    Balanced,
    Steep,
}

impl SlopePreset {
    pub(super) fn db_per_octave(self) -> f32 {
        match self {
            Self::Flat => 0.0,
            Self::Pink => 3.0,
            Self::Balanced => 4.5,
            Self::Steep => 6.0,
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Flat => "0 db",
            Self::Pink => "3 db",
            Self::Balanced => "4.5 db",
            Self::Steep => "6 db",
        }
    }

    pub(super) fn next(self) -> Self {
        match self {
            Self::Flat => Self::Pink,
            Self::Pink => Self::Balanced,
            Self::Balanced => Self::Steep,
            Self::Steep => Self::Flat,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::editor) enum SmoothingPreset {
    Human,
    #[default]
    Fine,
    Twelfth,
    Sixth,
    Third,
}

impl SmoothingPreset {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Human => "erb",
            Self::Fine => "1/24",
            Self::Twelfth => "1/12",
            Self::Sixth => "1/6",
            Self::Third => "1/3",
        }
    }

    pub(super) fn next(self) -> Self {
        match self {
            Self::Human => Self::Fine,
            Self::Fine => Self::Twelfth,
            Self::Twelfth => Self::Sixth,
            Self::Sixth => Self::Third,
            Self::Third => Self::Human,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::editor) enum RangePreset {
    Tight60,
    #[default]
    Mix78,
    Wide96,
}

impl RangePreset {
    pub(in crate::editor) fn bounds_dbfs(self) -> (f32, f32) {
        match self {
            Self::Tight60 => (-54.0, 6.0),
            Self::Mix78 => (-72.0, 6.0),
            Self::Wide96 => (-96.0, 0.0),
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Tight60 => "60 db",
            Self::Mix78 => "78 db",
            Self::Wide96 => "96 db",
        }
    }

    pub(super) fn next(self) -> Self {
        match self {
            Self::Tight60 => Self::Mix78,
            Self::Mix78 => Self::Wide96,
            Self::Wide96 => Self::Tight60,
        }
    }

    pub(super) fn zoom_in(self) -> Self {
        match self {
            Self::Wide96 => Self::Mix78,
            Self::Mix78 | Self::Tight60 => Self::Tight60,
        }
    }

    pub(super) fn zoom_out(self) -> Self {
        match self {
            Self::Tight60 => Self::Mix78,
            Self::Mix78 | Self::Wide96 => Self::Wide96,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::editor) enum PeakMode {
    #[default]
    Rms,
    Decay,
    Hold,
    Off,
}

impl PeakMode {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Rms => "rms",
            Self::Decay => "pk",
            Self::Hold => "max",
            Self::Off => "off",
        }
    }

    pub(super) fn next(self) -> Self {
        match self {
            Self::Rms => Self::Hold,
            Self::Decay => Self::Rms,
            Self::Hold => Self::Off,
            Self::Off => Self::Decay,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct DisplayOptions {
    pub(super) view: super::bass::View,
    pub(super) slope: SlopePreset,
    pub(super) smoothing: SmoothingPreset,
    pub(super) range: RangePreset,
    pub(super) peak_mode: PeakMode,
    pub(super) frozen: bool,
    pub(super) compare_reference: bool,
}
