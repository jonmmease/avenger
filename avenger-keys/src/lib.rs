//! Key names shared by chart validation, window events and replay.

#[derive(Debug, Hash, Eq, PartialEq, Clone, Copy, strum::EnumString, strum::Display)]
pub enum NamedKey {
    // Function keys
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
    F10,
    F11,
    F12,
    // Navigation
    ArrowDown,
    ArrowLeft,
    ArrowRight,
    ArrowUp,
    End,
    Home,
    PageDown,
    PageUp,
    // UI control
    Backspace,
    Delete,
    Enter,
    Escape,
    Tab,
    Space,
    // Modifiers
    Alt,
    CapsLock,
    Control,
    Shift,
    Super,

    // Media
    MediaPlayPause,
    MediaStop,
    MediaTrackNext,
    MediaTrackPrevious,
    // Volume
    AudioVolumeDown,
    AudioVolumeMute,
    AudioVolumeUp,
}
