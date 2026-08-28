use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One direct observation from the recorder. The recorder deliberately does
/// not infer document mutations or retain document contents.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Event {
    pub id: u64,
    pub time_ns: u64,
    #[serde(rename = "type")]
    pub kind: EventType,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(default)]
    pub data: Value,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EventType {
    RecorderStarted,
    RecorderStopped,
    KeyDown,
    FocusChanged,
    Paste,
    ClipboardChanged,
    ObservationFailed,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct KeyData {
    /// Hardware key code. Useful for editing/navigation keys and auditing.
    pub keycode: u16,
    /// Raw CGEventFlags bits.
    pub flags: u64,
    /// Unicode produced under the active keyboard layout, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Stable label for non-text keys that matter to the analyzer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ClipboardData {
    pub clipboard_id: String,
    pub text: String,
    /// True when this was the pasteboard value at recorder startup rather than
    /// a change observed during the session.
    #[serde(default)]
    pub initial: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct PasteData {
    pub clipboard_id: String,
    pub text: String,
    /// The Command-V key event that caused this clipboard read.
    pub trigger_event_id: u64,
}
