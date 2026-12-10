//! The AirPods settings podsd exposes, and where each lives on the AirPods
//! (`Via`). Clients read the table through `DescribeSettings`, so a setting added
//! here shows up in every client without changes there.
//!
//! Encodings follow LibrePods' Android app (AirPodsViewModel / *SettingsScreen):
//! booleans are 0x01 on / 0x02 off.
//!
//! The AirPods report every setting when the control channel opens, but don't
//! confirm a change (only listening mode changes come back), so a setting is
//! taken as changed once the write is sent, as the Android app does.

use crate::bluetooth::aacp::ControlCommandIdentifiers as Id;
use crate::bluetooth::att::ATTHandles;
use serde::{Deserialize, Serialize};

/// Settings the AirPods take but never report, not even when connecting (seen
/// on AirPods Pro 3). podsd remembers the last value set per pair; until one is
/// set, the default here, as the byte the AirPods would report (None: unknown).
pub const UNREPORTED: &[(&str, Option<u8>)] = &[
    ("allow-off-mode", None),
    // On from the factory
    ("ear-detection", Some(0x01)),
    // Automatic from the factory
    ("microphone", Some(0x00)),
    // The whole byte: Transparency and Noise Cancellation
    ("cycle-off", Some(0x06)),
    ("cycle-transparency", Some(0x06)),
    ("cycle-adaptive", Some(0x06)),
    ("cycle-noise-cancellation", Some(0x06)),
];

/// Not written back by `reapplySettings`: a microphone change disconnects the
/// other devices, which write their own back as they reconnect
const NOT_REAPPLIED: &[&str] = &["microphone"];

/// The default an unreported setting shows until one is set here
pub fn unreported_default(key: &str) -> Option<SettingValue> {
    let raw = UNREPORTED.iter().find(|(k, _)| *k == key)?.1?;
    by_key(key)?.decode(&[raw])
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SettingValue {
    Bool(bool),
    Str(String),
    Int(i32),
}

pub enum Kind {
    Bool,
    /// (raw value, name). Several raw values may share a name; writing uses the first.
    Choice(&'static [(u8, &'static str)]),
    Int { min: i32, max: i32 },
}

/// Where a setting lives on the AirPods
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Via {
    /// An AACP control command: reported when the channel opens. Booleans are
    /// 0x01 on / 0x02 off.
    Control(Id),
    /// An ATT handle (bluetooth/att.rs): read by podsd, at connect and on
    /// Refresh; a change made on another device isn't announced. Booleans
    /// are 0x01 on / 0x00 off.
    Att(ATTHandles),
    /// A part of the custom equalizer, which the AirPods keep as one message
    /// (`0x63`: mode, low, mid, high) and report on every change, from any
    /// device. Writing one part sends all four.
    Eq(EqPart),
    /// One bit of a control command's byte (the listening modes press and
    /// hold cycles through). Writing one sends the whole byte.
    ControlBit(Id, u8),
}

/// Press and hold cycles through at least this many listening modes (iOS)
const CYCLE_MIN: u32 = 2;

/// The custom equalizer's parts, in the message's order
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum EqPart {
    Mode,
    Low,
    Mid,
    High,
}

pub struct SettingDef {
    pub key: &'static str,
    pub via: Via,
    pub kind: Kind,
    pub label: &'static str,
}

/// In the order iOS's AirPods settings show them.
pub const LISTENING_MODES: &[(u8, &str)] = &[
    (0x01, "off"),
    (0x03, "transparency"),
    (0x04, "adaptive"),
    (0x02, "noise-cancellation"),
];

/// Which AirPod's microphone is used, in iOS's order (LibrePods: 01 is
/// right, 02 left)
const MIC_MODES: &[(u8, &str)] = &[(0x00, "automatic"), (0x02, "left"), (0x01, "right")];

/// Recommended is the AirPods' own tuning; the bands apply only in Custom
const EQ_MODES: &[(u8, &str)] = &[(0x01, "recommended"), (0x02, "custom")];

const SPEEDS: &[(u8, &str)] = &[(0x00, "default"), (0x01, "slower"), (0x02, "slowest")];
// Press and hold duration, named as iOS names it
const DURATIONS: &[(u8, &str)] = &[(0x00, "default"), (0x01, "shorter"), (0x02, "shortest")];

// Android sends 1 for "default"; AirPods Pro 3 report 0 until it's changed.
const SWIPE_LENGTHS: &[(u8, &str)] = &[
    (0x01, "default"),
    (0x02, "longer"),
    (0x03, "longest"),
    (0x00, "default"),
];

pub const SETTINGS: &[SettingDef] = &[
    SettingDef {
        key: "listening-mode",
        via: Via::Control(Id::ListeningMode),
        kind: Kind::Choice(LISTENING_MODES),
        label: "Listening mode",
    },
    SettingDef {
        key: "allow-off-mode",
        via: Via::Control(Id::AllowOffOption),
        kind: Kind::Bool,
        label: "Off listening mode",
    },
    SettingDef {
        key: "conversation-awareness",
        via: Via::Control(Id::ConversationDetectConfig),
        kind: Kind::Bool,
        label: "Conversation Awareness",
    },
    SettingDef {
        key: "personalized-volume",
        via: Via::Control(Id::AdaptiveVolumeConfig),
        kind: Kind::Bool,
        label: "Personalized Volume",
    },
    SettingDef {
        key: "adaptive-audio-level",
        via: Via::Control(Id::AutoAncStrength),
        kind: Kind::Int { min: 0, max: 100 },
        label: "Adaptive Audio level",
    },
    SettingDef {
        key: "one-bud-anc",
        via: Via::Control(Id::OneBudAncMode),
        kind: Kind::Bool,
        label: "Noise Cancellation with one AirPod",
    },
    // Setting it makes the AirPods drop the other devices
    SettingDef {
        key: "microphone",
        via: Via::Control(Id::MicMode),
        kind: Kind::Choice(MIC_MODES),
        label: "Microphone",
    },
    SettingDef {
        key: "loud-sound-reduction",
        via: Via::Att(ATTHandles::LoudSoundReduction),
        kind: Kind::Bool,
        label: "Loud Sound Reduction",
    },
    SettingDef {
        key: "eq",
        via: Via::Eq(EqPart::Mode),
        kind: Kind::Choice(EQ_MODES),
        label: "Equalizer",
    },
    // 0-100, 50 flat (the dB behind them unknown)
    SettingDef {
        key: "eq-low",
        via: Via::Eq(EqPart::Low),
        kind: Kind::Int { min: 0, max: 100 },
        label: "Equalizer: low",
    },
    SettingDef {
        key: "eq-mid",
        via: Via::Eq(EqPart::Mid),
        kind: Kind::Int { min: 0, max: 100 },
        label: "Equalizer: mid",
    },
    SettingDef {
        key: "eq-high",
        via: Via::Eq(EqPart::High),
        kind: Kind::Int { min: 0, max: 100 },
        label: "Equalizer: high",
    },
    SettingDef {
        key: "ear-detection",
        via: Via::Control(Id::EarDetectionConfig),
        kind: Kind::Bool,
        label: "Automatic ear detection",
    },
    SettingDef {
        key: "sleep-detection",
        via: Via::Control(Id::SleepDetectionConfig),
        kind: Kind::Bool,
        label: "Pause media when falling asleep",
    },
    SettingDef {
        key: "volume-swipe",
        via: Via::Control(Id::VolumeSwipeMode),
        kind: Kind::Bool,
        label: "Volume control (swipe)",
    },
    SettingDef {
        key: "volume-swipe-length",
        via: Via::Control(Id::VolumeSwipeInterval),
        kind: Kind::Choice(SWIPE_LENGTHS),
        label: "Volume swipe length",
    },
    // 0x1A bits (LibrePods): 01 Off, 02 Noise Cancellation, 04
    // Transparency, 08 Adaptive
    SettingDef {
        key: "cycle-off",
        via: Via::ControlBit(Id::ListeningModeConfigs, 0x01),
        kind: Kind::Bool,
        label: "Press and hold cycles: Off",
    },
    SettingDef {
        key: "cycle-transparency",
        via: Via::ControlBit(Id::ListeningModeConfigs, 0x04),
        kind: Kind::Bool,
        label: "Press and hold cycles: Transparency",
    },
    SettingDef {
        key: "cycle-adaptive",
        via: Via::ControlBit(Id::ListeningModeConfigs, 0x08),
        kind: Kind::Bool,
        label: "Press and hold cycles: Adaptive",
    },
    SettingDef {
        key: "cycle-noise-cancellation",
        via: Via::ControlBit(Id::ListeningModeConfigs, 0x02),
        kind: Kind::Bool,
        label: "Press and hold cycles: Noise Cancellation",
    },
    SettingDef {
        key: "press-speed",
        via: Via::Control(Id::DoubleClickInterval),
        kind: Kind::Choice(SPEEDS),
        label: "Press speed",
    },
    SettingDef {
        key: "press-hold-duration",
        via: Via::Control(Id::ClickHoldInterval),
        kind: Kind::Choice(DURATIONS),
        label: "Press and hold duration",
    },
];

pub fn by_key(key: &str) -> Option<&'static SettingDef> {
    SETTINGS.iter().find(|d| d.key == key)
}

/// A control command's value (as reported) as the settings it holds
pub fn decode_control(id: Id, value: &[u8]) -> Vec<(&'static str, SettingValue)> {
    SETTINGS
        .iter()
        .filter_map(|d| {
            let v = match d.via {
                Via::Control(i) | Via::ControlBit(i, _) if i == id => d.decode(value),
                _ => None,
            }?;
            Some((d.key, v))
        })
        .collect()
}

/// The control command's value to send with `key` set to `value`, the other
/// settings it holds as `current` has them
pub fn encode_control(
    current: &std::collections::BTreeMap<String, SettingValue>,
    key: &str,
    value: &SettingValue,
) -> Result<Vec<u8>, String> {
    let def = by_key(key).ok_or_else(|| format!("Unknown setting {key:?}"))?;
    let get = |d: &SettingDef| -> Result<SettingValue, String> {
        if d.key == key {
            Ok(value.clone())
        } else {
            current.get(d.key).cloned().ok_or_else(|| format!("{key}: {} isn't known yet", d.key))
        }
    };
    match def.via {
        Via::Control(_) => def.encode(value),
        Via::ControlBit(id, _) => {
            def.encode(value)?;
            let mut byte = 0u8;
            for d in SETTINGS {
                if let Via::ControlBit(i, mask) = d.via
                    && i == id
                    && get(d)? == SettingValue::Bool(true)
                {
                    byte |= mask;
                }
            }
            if id == Id::ListeningModeConfigs && byte.count_ones() < CYCLE_MIN {
                return Err(format!("{key}: press and hold needs at least {CYCLE_MIN} listening modes to cycle"));
            }
            Ok(vec![byte])
        }
        _ => Err(format!("{key} isn't a control command")),
    }
}

/// Off Listening Mode turned off: Off leaves the cycle too, as on iOS. If one
/// mode would be left, iOS adds Transparency to it, or Noise Cancellation
/// when that one is Transparency. The cycle settings that change, none if Off
/// wasn't in it.
pub fn cycle_without_off(
    current: &std::collections::BTreeMap<String, SettingValue>,
) -> Vec<(&'static str, SettingValue)> {
    let on = |k: &str| current.get(k) == Some(&SettingValue::Bool(true));
    if !on("cycle-off") {
        return Vec::new();
    }
    let mut changes = vec![("cycle-off", SettingValue::Bool(false))];
    let left = ["cycle-transparency", "cycle-adaptive", "cycle-noise-cancellation"]
        .iter()
        .filter(|k| on(k))
        .count() as u32;
    if left < CYCLE_MIN {
        let add = if on("cycle-transparency") { "cycle-noise-cancellation" } else { "cycle-transparency" };
        changes.push((add, SettingValue::Bool(true)));
    }
    changes
}

/// What `reapplySettings` writes at connect: each control command holding a
/// setting that was set here (`set`, as remembered), once, its other parts
/// as set here or at their defaults
pub fn reapply(set: &std::collections::HashMap<String, SettingValue>) -> Vec<(Id, Vec<u8>)> {
    let current: std::collections::BTreeMap<String, SettingValue> = UNREPORTED
        .iter()
        .filter_map(|(k, _)| Some((k.to_string(), set.get(*k).cloned().or_else(|| unreported_default(k))?)))
        .collect();
    let mut out: Vec<(Id, Vec<u8>)> = Vec::new();
    for (key, _) in UNREPORTED {
        let (Some(value), Some(def)) = (set.get(*key), by_key(key)) else {
            continue;
        };
        let (Via::Control(id) | Via::ControlBit(id, _)) = def.via else {
            continue;
        };
        if NOT_REAPPLIED.contains(key) || out.iter().any(|(i, _)| *i == id) {
            continue;
        }
        if let Ok(bytes) = encode_control(&current, key, value) {
            out.push((id, bytes));
        }
    }
    out
}

/// The settings podsd reads over ATT
pub fn over_att() -> impl Iterator<Item = (&'static SettingDef, ATTHandles)> {
    SETTINGS.iter().filter_map(|d| match d.via {
        Via::Att(handle) => Some((d, handle)),
        _ => None,
    })
}

/// The equalizer's settings, in the message's order
fn eq_parts() -> impl Iterator<Item = &'static SettingDef> {
    [EqPart::Mode, EqPart::Low, EqPart::Mid, EqPart::High]
        .into_iter()
        .filter_map(|part| SETTINGS.iter().find(|d| d.via == Via::Eq(part)))
}

/// The equalizer the AirPods reported (mode, low, mid, high) as settings
pub fn decode_eq(raw: [u8; 4]) -> Vec<(&'static str, SettingValue)> {
    eq_parts()
        .zip(raw)
        .filter_map(|(d, byte)| d.decode(&[byte]).map(|v| (d.key, v)))
        .collect()
}

/// The equalizer to send with `key` set to `value`, the other parts as
/// `current` has them (as last reported)
pub fn encode_eq(
    current: &std::collections::BTreeMap<String, SettingValue>,
    key: &str,
    value: &SettingValue,
) -> Result<[u8; 4], String> {
    let mut raw = [0u8; 4];
    for (byte, d) in raw.iter_mut().zip(eq_parts()) {
        let v = if d.key == key {
            value
        } else {
            current
                .get(d.key)
                .ok_or_else(|| format!("{key}: the AirPods haven't reported their equalizer"))?
        };
        *byte = d.encode(v)?[0];
    }
    Ok(raw)
}

impl SettingDef {
    /// A boolean's (on, off) bytes
    fn bool_bytes(&self) -> (u8, u8) {
        match self.via {
            Via::Att(_) => (0x01, 0x00),
            _ => (0x01, 0x02),
        }
    }

    /// The value the AirPods reported.
    pub fn decode(&self, raw: &[u8]) -> Option<SettingValue> {
        let first = *raw.first()?;
        if let Via::ControlBit(_, mask) = self.via {
            return Some(SettingValue::Bool(first & mask != 0));
        }
        let (on, off) = self.bool_bytes();
        match self.kind {
            Kind::Bool if first == on => Some(SettingValue::Bool(true)),
            Kind::Bool if first == off => Some(SettingValue::Bool(false)),
            Kind::Bool => None,
            Kind::Choice(choices) => choices
                .iter()
                .find(|(v, _)| *v == first)
                .map(|(_, name)| SettingValue::Str(name.to_string())),
            Kind::Int { .. } => Some(SettingValue::Int(first as i32)),
        }
    }

    pub fn encode(&self, value: &SettingValue) -> Result<Vec<u8>, String> {
        match (&self.kind, value) {
            (Kind::Bool, SettingValue::Bool(b)) => {
                let (on, off) = self.bool_bytes();
                Ok(vec![if *b { on } else { off }])
            }
            (Kind::Choice(choices), SettingValue::Str(s)) => choices
                .iter()
                .find(|(_, name)| name == s)
                .map(|(v, _)| vec![*v])
                .ok_or_else(|| {
                    format!("{}: expected one of {}", self.key, self.choice_names().join(", "))
                }),
            (Kind::Int { min, max }, SettingValue::Int(i)) => {
                if i < min || i > max {
                    Err(format!("{}: {} is outside {}..{}", self.key, i, min, max))
                } else {
                    Ok(vec![*i as u8])
                }
            }
            _ => Err(format!("{}: expected a {}", self.key, self.type_name())),
        }
    }

    pub fn type_name(&self) -> &'static str {
        match self.kind {
            Kind::Bool => "bool",
            Kind::Choice(_) => "choice",
            Kind::Int { .. } => "int",
        }
    }

    pub fn choice_names(&self) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        if let Kind::Choice(choices) = self.kind {
            for (_, name) in choices {
                if !names.iter().any(|n| n == name) {
                    names.push(name.to_string());
                }
            }
        }
        names
    }

    pub fn range(&self) -> (i32, i32) {
        match self.kind {
            Kind::Int { min, max } => (min, max),
            _ => (0, 0),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn booleans_use_each_channels_bytes() {
        let aacp = by_key("conversation-awareness").unwrap();
        assert_eq!(aacp.encode(&SettingValue::Bool(false)).unwrap(), [0x02]);
        assert_eq!(aacp.decode(&[0x02]), Some(SettingValue::Bool(false)));
        let att = by_key("loud-sound-reduction").unwrap();
        assert_eq!(att.via, Via::Att(ATTHandles::LoudSoundReduction));
        assert_eq!(att.encode(&SettingValue::Bool(true)).unwrap(), [0x01]);
        assert_eq!(att.encode(&SettingValue::Bool(false)).unwrap(), [0x00]);
        assert_eq!(att.decode(&[0x01]), Some(SettingValue::Bool(true)));
        assert_eq!(att.decode(&[0x00]), Some(SettingValue::Bool(false)));
        // 02 means nothing over ATT
        assert_eq!(att.decode(&[0x02]), None);
    }

    #[test]
    fn unreported_settings_have_their_factory_defaults() {
        assert_eq!(unreported_default("ear-detection"), Some(SettingValue::Bool(true)));
        assert_eq!(unreported_default("microphone"), Some(SettingValue::Str("automatic".into())));
        assert_eq!(unreported_default("allow-off-mode"), None);
        assert!(UNREPORTED.iter().all(|(k, _)| by_key(k).is_some()));
        let mic = by_key("microphone").unwrap();
        assert_eq!(mic.encode(&SettingValue::Str("left".into())).unwrap(), [0x02]);
        assert_eq!(mic.encode(&SettingValue::Str("right".into())).unwrap(), [0x01]);
    }

    #[test]
    fn the_cycle_is_one_byte() {
        let current: std::collections::BTreeMap<String, SettingValue> = SETTINGS
            .iter()
            .filter_map(|d| Some((d.key.to_string(), unreported_default(d.key)?)))
            .collect();
        assert_eq!(current["cycle-transparency"], SettingValue::Bool(true));
        assert_eq!(current["cycle-adaptive"], SettingValue::Bool(false));
        // Adaptive added: 02 | 04 | 08
        assert_eq!(encode_control(&current, "cycle-adaptive", &SettingValue::Bool(true)), Ok(vec![0x0e]));
        // One left is too few
        assert!(encode_control(&current, "cycle-transparency", &SettingValue::Bool(false)).is_err());
        let got = decode_control(Id::ListeningModeConfigs, &[0x09]);
        assert!(got.contains(&("cycle-off", SettingValue::Bool(true))));
        assert!(got.contains(&("cycle-noise-cancellation", SettingValue::Bool(false))));
        // Plain control commands decode as before
        assert_eq!(decode_control(Id::ConversationDetectConfig, &[0x02]), [("conversation-awareness", SettingValue::Bool(false))]);
    }

    #[test]
    fn turning_off_mode_off_takes_off_out_of_the_cycle() {
        let b = SettingValue::Bool;
        let with = |pairs: &[(&str, bool)]| -> std::collections::BTreeMap<String, SettingValue> {
            pairs.iter().map(|(k, v)| (k.to_string(), b(*v))).collect()
        };
        // Off not in the cycle: nothing to do
        assert!(cycle_without_off(&with(&[("cycle-off", false), ("cycle-transparency", true)])).is_empty());
        // Off with two others: Off just goes
        let got = cycle_without_off(&with(&[
            ("cycle-off", true),
            ("cycle-transparency", true),
            ("cycle-adaptive", true),
            ("cycle-noise-cancellation", false),
        ]));
        assert_eq!(got, [("cycle-off", b(false))]);
        // Off and one other (the user's iOS tests): Transparency joins it,
        // or Noise Cancellation when it's Transparency
        let only = |mode: &str| {
            let mut m = with(&[
                ("cycle-off", true),
                ("cycle-transparency", false),
                ("cycle-adaptive", false),
                ("cycle-noise-cancellation", false),
            ]);
            m.insert(mode.to_string(), b(true));
            cycle_without_off(&m)
        };
        assert_eq!(only("cycle-adaptive"), [("cycle-off", b(false)), ("cycle-transparency", b(true))]);
        assert_eq!(only("cycle-noise-cancellation"), [("cycle-off", b(false)), ("cycle-transparency", b(true))]);
        assert_eq!(only("cycle-transparency"), [("cycle-off", b(false)), ("cycle-noise-cancellation", b(true))]);
    }

    #[test]
    fn reapplying_writes_what_was_set_here() {
        let set = |pairs: &[(&str, SettingValue)]| pairs.iter().map(|(k, v)| (k.to_string(), v.clone())).collect();
        // Nothing set here: nothing written
        assert!(reapply(&set(&[])).is_empty());
        // Two cycle settings: one write of the whole byte (Off and Adaptive
        // added to the defaults, Transparency and Noise Cancellation)
        let got = reapply(&set(&[
            ("cycle-adaptive", SettingValue::Bool(true)),
            ("cycle-off", SettingValue::Bool(true)),
            ("allow-off-mode", SettingValue::Bool(true)),
        ]));
        assert_eq!(got, [(Id::AllowOffOption, vec![0x01]), (Id::ListeningModeConfigs, vec![0x0f])]);
        // Never the microphone
        assert!(reapply(&set(&[("microphone", SettingValue::Str("left".into()))])).is_empty());
    }

    #[test]
    fn the_equalizer_is_one_message() {
        // As the AirPods report it: Custom, low 92, mid 50, high 40
        let got = decode_eq([0x02, 0x5c, 0x32, 0x28]);
        assert_eq!(
            got,
            [
                ("eq", SettingValue::Str("custom".into())),
                ("eq-low", SettingValue::Int(92)),
                ("eq-mid", SettingValue::Int(50)),
                ("eq-high", SettingValue::Int(40)),
            ]
        );
        let current = got.into_iter().map(|(k, v)| (k.to_string(), v)).collect();
        assert_eq!(encode_eq(&current, "eq-mid", &SettingValue::Int(0)), Ok([0x02, 0x5c, 0x00, 0x28]));
        assert_eq!(
            encode_eq(&current, "eq", &SettingValue::Str("recommended".into())),
            Ok([0x01, 0x5c, 0x32, 0x28])
        );
        assert!(encode_eq(&current, "eq-low", &SettingValue::Int(101)).is_err());
        // Nothing reported: nothing to send the other parts with
        assert!(encode_eq(&Default::default(), "eq-low", &SettingValue::Int(50)).is_err());
    }

    #[test]
    fn only_att_settings_are_read_over_att() {
        let keys: Vec<_> = over_att().map(|(d, _)| d.key).collect();
        assert_eq!(keys, ["loud-sound-reduction"]);
    }
}
