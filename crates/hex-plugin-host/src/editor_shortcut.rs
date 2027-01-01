/// A Hex shortcut pressed while a native plug-in editor had focus.
///
/// Space is taken before the plug-in sees it. The solo keys go to the plug-in
/// first and count only when it leaves them unused.
///
/// The editor helper sends one byte per press. The values match
/// `hex_instance::EditorShortcut` in `macos_editor_frame.hpp`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditorShortcut {
    /// Plain Space, when the user lets it control transport.
    TransportToggle,
    /// S
    SoloIsolate,
    /// Shift+S
    SoloToggle,
    /// Option+S
    SoloClearAll,
    /// Shift+Option+S
    SoloToggleLock,
}

impl EditorShortcut {
    /// Decode one helper byte. An unknown value is not a shortcut.
    pub const fn from_wire(byte: u8) -> Option<Self> {
        match byte {
            1 => Some(Self::TransportToggle),
            2 => Some(Self::SoloIsolate),
            3 => Some(Self::SoloToggle),
            4 => Some(Self::SoloClearAll),
            5 => Some(Self::SoloToggleLock),
            _ => None,
        }
    }
}
