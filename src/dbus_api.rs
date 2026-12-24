//! The D-Bus interfaces. Properties are read-only views of `DeviceState`; changes
//! are requested with methods, and the new values arrive as PropertiesChanged once
//! the AirPods confirm them.

use crate::bluetooth::aacp::ControlCommandIdentifiers;
use crate::devices::airpods::{open_att, read_att_settings};
use crate::hub::Hub;
use crate::settings::{self, LISTENING_MODES, SETTINGS, SettingValue, Via};
use crate::state::{DeviceState, settings_dict};
use log::info;
use std::collections::HashMap;
use zbus::fdo;
use zbus::interface;
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

pub struct ManagerIface;

#[interface(name = "io.github.madeitdisfar.Podsd.Manager1")]
impl ManagerIface {
    #[zbus(property)]
    fn version(&self) -> String {
        env!("CARGO_PKG_VERSION").to_string()
    }
}

pub struct DeviceIface {
    hub: Hub,
    address: String,
}

impl DeviceIface {
    pub fn new(hub: Hub, address: String) -> Self {
        DeviceIface { hub, address }
    }

    async fn st(&self) -> DeviceState {
        self.hub.state(&self.address).await.unwrap_or_default()
    }

    async fn send(&self, id: ControlCommandIdentifiers, value: &[u8]) -> fdo::Result<()> {
        let aacp = self
            .hub
            .aacp(&self.address)
            .await
            .ok_or_else(|| fdo::Error::Failed("AirPods are not connected".into()))?;
        aacp.send_control_command(id, value)
            .await
            .map_err(|e| fdo::Error::Failed(format!("Sending to the AirPods failed: {e}")))
    }

    /// Off Listening Mode turned off: Off leaves the press-and-hold cycle too,
    /// as on iOS (settings::cycle_without_off)
    async fn drop_off_from_cycle(&self) -> fdo::Result<()> {
        let mut current = self.st().await.settings;
        let changes = settings::cycle_without_off(&current);
        if changes.is_empty() {
            return Ok(());
        }
        for (k, v) in &changes {
            current.insert(k.to_string(), v.clone());
        }
        let byte = settings::encode_control(&current, "cycle-off", &SettingValue::Bool(false))
            .map_err(fdo::Error::Failed)?;
        info!("{}: Off leaves the listening mode cycle", self.address);
        self.send(ControlCommandIdentifiers::ListeningModeConfigs, &byte).await?;
        for (k, v) in &changes {
            crate::utils::remember_setting(&self.address, k, v);
        }
        self.hub
            .update(&self.address, |s| {
                for (k, v) in changes {
                    s.settings.insert(k.to_string(), v);
                }
            })
            .await;
        Ok(())
    }

    async fn bluez_call(&self, method: &str) -> fdo::Result<()> {
        let path = self
            .hub
            .bluez_path(&self.address)
            .await
            .ok_or_else(|| fdo::Error::Failed("BlueZ doesn't know this device".into()))?;
        self.hub
            .system()
            .call_method(Some("org.bluez"), path.as_str(), Some("org.bluez.Device1"), method, &())
            .await
            .map(|_| ())
            .map_err(|e| fdo::Error::Failed(format!("BlueZ {method} failed: {e}")))
    }
}

fn to_setting_value(value: &Value<'_>) -> Option<SettingValue> {
    match value {
        Value::Bool(b) => Some(SettingValue::Bool(*b)),
        Value::Str(s) => Some(SettingValue::Str(s.to_string())),
        Value::I32(i) => Some(SettingValue::Int(*i)),
        Value::U8(i) => Some(SettingValue::Int(*i as i32)),
        Value::I16(i) => Some(SettingValue::Int(*i as i32)),
        Value::U16(i) => Some(SettingValue::Int(*i as i32)),
        Value::U32(i) => i32::try_from(*i).ok().map(SettingValue::Int),
        Value::I64(i) => i32::try_from(*i).ok().map(SettingValue::Int),
        Value::U64(i) => i32::try_from(*i).ok().map(SettingValue::Int),
        Value::Value(inner) => to_setting_value(inner),
        _ => None,
    }
}

#[interface(name = "io.github.madeitdisfar.Podsd.Device1")]
impl DeviceIface {
    #[zbus(property)]
    async fn address(&self) -> String {
        self.address.clone()
    }
    #[zbus(property)]
    async fn name(&self) -> String {
        self.st().await.name
    }
    #[zbus(property)]
    async fn model(&self) -> String {
        self.st().await.model
    }
    #[zbus(property)]
    async fn firmware(&self) -> String {
        self.st().await.firmware
    }
    #[zbus(property)]
    async fn connected(&self) -> bool {
        self.st().await.connected
    }
    #[zbus(property)]
    async fn ready(&self) -> bool {
        self.st().await.ready
    }
    #[zbus(property)]
    async fn battery_left(&self) -> i32 {
        self.st().await.battery_left.level
    }
    #[zbus(property)]
    async fn battery_right(&self) -> i32 {
        self.st().await.battery_right.level
    }
    #[zbus(property)]
    async fn battery_case(&self) -> i32 {
        self.st().await.battery_case.level
    }
    #[zbus(property)]
    async fn battery_headphone(&self) -> i32 {
        self.st().await.battery_headphone.level
    }
    #[zbus(property)]
    async fn charging_left(&self) -> bool {
        self.st().await.battery_left.charging
    }
    #[zbus(property)]
    async fn charging_right(&self) -> bool {
        self.st().await.battery_right.charging
    }
    #[zbus(property)]
    async fn charging_case(&self) -> bool {
        self.st().await.battery_case.charging
    }
    #[zbus(property)]
    async fn charging_headphone(&self) -> bool {
        self.st().await.battery_headphone.charging
    }
    /// The case's battery is the last reading while no bud is in it
    #[zbus(property)]
    async fn battery_case_live(&self) -> bool {
        self.st().await.battery_case.live
    }
    /// When BatteryCase was read (Unix seconds, 0 unknown)
    #[zbus(property)]
    async fn battery_case_time(&self) -> i64 {
        self.st().await.battery_case.time
    }
    /// The case's lid is open nearby (BLE adverts; needs bleMonitor)
    #[zbus(property)]
    async fn case_open(&self) -> bool {
        self.st().await.case_open
    }
    #[zbus(property)]
    async fn battery_source(&self) -> String {
        self.st().await.battery_source
    }
    #[zbus(property)]
    async fn ear_primary(&self) -> String {
        self.st().await.ear_primary
    }
    #[zbus(property)]
    async fn ear_secondary(&self) -> String {
        self.st().await.ear_secondary
    }
    /// The main AirPod, "left" or "right" ("" unknown): EarPrimary is its ear
    #[zbus(property)]
    async fn primary_bud(&self) -> String {
        self.st().await.primary_bud
    }
    #[zbus(property)]
    async fn in_ear(&self) -> bool {
        self.st().await.in_ear()
    }
    #[zbus(property)]
    async fn listening_mode(&self) -> String {
        self.st().await.listening_mode
    }
    /// The modes SetListeningMode takes now (see DeviceState::listening_modes)
    #[zbus(property)]
    async fn listening_modes(&self) -> Vec<String> {
        self.st().await.listening_modes()
    }
    #[zbus(property)]
    async fn owns_audio(&self) -> bool {
        self.st().await.owns_audio
    }
    /// The other device sharing the AirPods ("iPhone", …), "" when none
    #[zbus(property)]
    async fn other_device(&self) -> String {
        self.st().await.other_device
    }
    #[zbus(property)]
    async fn reconnecting(&self) -> bool {
        self.st().await.reconnecting
    }
    /// The AirPods' head motion stream runs for a client (HeadTracking())
    #[zbus(property)]
    async fn head_tracking_active(&self) -> bool {
        self.st().await.head_tracking
    }
    /// Spatial audio: "off", "fixed" or "head-tracked" (SetSpatialAudio)
    #[zbus(property)]
    async fn spatial_audio(&self) -> String {
        self.st().await.spatial_audio
    }
    /// Spatial audio can run here; if not, SpatialAudioReason says why
    #[zbus(property)]
    async fn spatial_audio_available(&self) -> bool {
        self.st().await.spatial_available
    }
    #[zbus(property)]
    async fn spatial_audio_reason(&self) -> String {
        self.st().await.spatial_reason
    }
    /// The head model it uses: "ku100" or "kemar" ("" when unavailable)
    #[zbus(property)]
    async fn spatial_audio_model(&self) -> String {
        self.st().await.spatial_model
    }
    /// What it's doing now: "off" (not applied), "fixed", or while head
    /// tracked "following", "holding" (the main AirPod is out) or "waiting"
    /// (nothing plays here, not worn, or the audio is elsewhere)
    #[zbus(property)]
    async fn spatial_audio_state(&self) -> String {
        self.st().await.spatial_state
    }

    /// Takes the AirPods over from the other device (Move back, "Use here")
    async fn move_here(&self) -> fdo::Result<()> {
        info!("{}: asked to move the AirPods here", self.address);
        if self.hub.move_here(&self.address).await {
            Ok(())
        } else {
            Err(fdo::Error::Failed("AirPods are not connected".into()))
        }
    }

    /// Another device took the AirPods: its name, and whether its user moved
    /// them back from this computer ("Move back" on its notice)
    #[zbus(signal)]
    pub async fn moved_to(emitter: &SignalEmitter<'_>, name: &str, reversed: bool) -> zbus::Result<()>;
    #[zbus(property)]
    async fn settings(&self) -> HashMap<String, Value<'static>> {
        settings_dict(&self.st().await.settings)
    }

    /// "off", "noise-cancellation", "transparency" or "adaptive". "off" needs the
    /// allow-off-mode setting on.
    async fn set_listening_mode(&self, mode: String) -> fdo::Result<()> {
        let raw = LISTENING_MODES
            .iter()
            .find(|(_, name)| *name == mode)
            .map(|(v, _)| *v)
            .ok_or_else(|| {
                fdo::Error::InvalidArgs(format!(
                    "Unknown listening mode {mode:?}; expected one of {}",
                    LISTENING_MODES.iter().map(|(_, n)| *n).collect::<Vec<_>>().join(", ")
                ))
            })?;
        let state = self.st().await;
        if state.ready && !state.listening_modes().contains(&mode) {
            return Err(fdo::Error::Failed(format!(
                "{mode} isn't available now (one AirPod in an ear needs \"Noise Cancellation with one AirPod\"; Off needs \"Off listening mode\")"
            )));
        }
        info!("{}: listening mode -> {}", self.address, mode);
        self.send(ControlCommandIdentifiers::ListeningMode, &[raw]).await
    }

    /// Sets one of the settings listed by DescribeSettings.
    async fn set_setting(&self, key: String, value: OwnedValue) -> fdo::Result<()> {
        let def = settings::by_key(&key)
            .ok_or_else(|| fdo::Error::InvalidArgs(format!("Unknown setting {key:?}")))?;
        let value = to_setting_value(&value)
            .ok_or_else(|| fdo::Error::InvalidArgs(format!("{key}: unsupported value type")))?;
        let raw = def.encode(&value).map_err(fdo::Error::InvalidArgs)?;
        info!("{}: {} -> {:?}", self.address, key, value);
        match def.via {
            Via::Control(id) => self.send(id, &raw).await?,
            // One mode of the cycle: the whole byte goes
            Via::ControlBit(id, _) => {
                let value = settings::encode_control(&self.st().await.settings, &key, &value)
                    .map_err(fdo::Error::Failed)?;
                self.send(id, &value).await?
            }
            // ATT confirms the write: an error here is the AirPods refusing it
            Via::Att(handle) => {
                let att = match self.hub.att(&self.address).await {
                    Some(att) if open_att(&self.hub, &att, &self.address).await => att,
                    _ => {
                        return Err(fdo::Error::Failed(format!(
                            "{key}: the AirPods' ATT channel doesn't open (it needs Apple's Device ID)"
                        )));
                    }
                };
                att.write(handle, &raw)
                    .await
                    .map_err(|e| fdo::Error::Failed(format!("Writing {key} failed: {e}")))?;
            }
            // The whole equalizer goes; the AirPods report it back
            Via::Eq(_) => {
                let eq = settings::encode_eq(&self.st().await.settings, &key, &value)
                    .map_err(fdo::Error::Failed)?;
                let aacp = self
                    .hub
                    .aacp(&self.address)
                    .await
                    .ok_or_else(|| fdo::Error::Failed("AirPods are not connected".into()))?;
                aacp.send_custom_eq(eq)
                    .await
                    .map_err(|e| fdo::Error::Failed(format!("Sending to the AirPods failed: {e}")))?;
            }
        }
        // The AirPods don't confirm it, and send no levels while it's off
        if def.via == Via::Control(ControlCommandIdentifiers::ConversationDetectConfig)
            && value == settings::SettingValue::Bool(false)
            && let Some(media) = self.hub.media(&self.address).await
        {
            media.end_conversation("Conversation Awareness turned off").await;
        }
        let off_disallowed = key == "allow-off-mode" && value == SettingValue::Bool(false);
        // The AirPods don't confirm settings, only listening mode changes (which
        // they may refuse, e.g. Off while it isn't allowed): take the rest as set.
        if def.via != Via::Control(ControlCommandIdentifiers::ListeningMode) {
            if settings::UNREPORTED.iter().any(|(k, _)| *k == key) {
                crate::utils::remember_setting(&self.address, &key, &value);
            }
            self.hub
                .update(&self.address, |s| {
                    s.settings.insert(key, value);
                })
                .await;
        }
        if off_disallowed {
            self.drop_off_from_cycle().await?;
        }
        Ok(())
    }

    /// Every setting: (key, type "bool" | "choice" | "int", label, choices, min, max).
    async fn describe_settings(&self) -> Vec<(String, String, String, Vec<String>, i32, i32)> {
        SETTINGS
            .iter()
            .map(|d| {
                let (min, max) = d.range();
                (
                    d.key.to_string(),
                    d.type_name().to_string(),
                    d.label.to_string(),
                    d.choice_names(),
                    min,
                    max,
                )
            })
            .collect()
    }

    /// Renames the AirPods (as shown on every device they pair with).
    async fn rename(&self, name: String) -> fdo::Result<()> {
        if name.is_empty() || name.len() > 32 {
            return Err(fdo::Error::InvalidArgs("Name must be 1 to 32 bytes".into()));
        }
        let aacp = self
            .hub
            .aacp(&self.address)
            .await
            .ok_or_else(|| fdo::Error::Failed("AirPods are not connected".into()))?;
        aacp.send_rename_packet(&name)
            .await
            .map_err(|e| fdo::Error::Failed(format!("Rename failed: {e}")))?;
        self.hub.sync_alias(&self.address, &name, true).await;
        self.hub.update(&self.address, |s| s.name = name).await;
        Ok(())
    }

    /// Asks the AirPods to report their settings and information again.
    async fn refresh(&self) -> fdo::Result<()> {
        let aacp = self
            .hub
            .aacp(&self.address)
            .await
            .ok_or_else(|| fdo::Error::Failed("AirPods are not connected".into()))?;
        info!("{}: asking for the state again", self.address);
        // The settings kept over ATT are read, not reported; a closed
        // channel is opened again (and read as it opens)
        if let Some(att) = self.hub.att(&self.address).await {
            if att.is_connected().await {
                read_att_settings(&self.hub, &att, &self.address).await;
            } else {
                open_att(&self.hub, &att, &self.address).await;
            }
        }
        aacp.request_state()
            .await
            .map_err(|e| fdo::Error::Failed(format!("Sending to the AirPods failed: {e}")))
    }

    /// Head motion: a descriptor to read JSON lines from (see README), at
    /// most `rate` samples a second (0: all, ~100). Only while this computer
    /// has the audio. The AirPods' stream runs while a client holds one.
    async fn head_tracking(&self, rate: u32) -> fdo::Result<zbus::zvariant::OwnedFd> {
        let head = self
            .hub
            .head(&self.address)
            .await
            .ok_or_else(|| fdo::Error::Failed("AirPods are not connected".into()))?;
        if !self.st().await.owns_audio {
            return Err(fdo::Error::Failed(
                "Another device has the AirPods' audio; head tracking needs it here (MoveHere() takes it)".into(),
            ));
        }
        let fd = head
            .open(rate)
            .await
            .map_err(|e| fdo::Error::Failed(format!("Head tracking failed: {e}")))?;
        Ok(fd.into())
    }

    /// Straight ahead is wherever the head is now
    async fn center_head_tracking(&self) -> fdo::Result<()> {
        let running = match self.hub.head(&self.address).await {
            Some(head) => head.center(),
            None => false,
        };
        if running {
            Ok(())
        } else {
            Err(fdo::Error::Failed("Head tracking isn't running".into()))
        }
    }

    /// Spatial audio: "off", "fixed" or "head-tracked". Saved for this pair;
    /// it runs while they're connected.
    async fn set_spatial_audio(&self, mode: String) -> fdo::Result<()> {
        if !crate::spatial::MODES.contains(&mode.as_str()) {
            return Err(fdo::Error::InvalidArgs(format!(
                "Unknown spatial audio mode {mode:?}; expected one of {}",
                crate::spatial::MODES.join(", ")
            )));
        }
        if mode != "off"
            && let Err(reason) = crate::spatial::check().await
        {
            return Err(fdo::Error::Failed(format!("Spatial audio can't run here: {reason}")));
        }
        info!("{}: spatial audio -> {}", self.address, mode);
        crate::utils::remember_setting(&self.address, crate::spatial::SETTING, &SettingValue::Str(mode.clone()));
        self.hub.update(&self.address, |s| s.spatial_audio = mode).await;
        self.hub.spatial_sync(&self.address).await;
        Ok(())
    }

    /// Head tracked spatial audio: straight ahead is where the head points
    /// now (it also is at every start of playback, after 10 s without).
    async fn center_spatial_audio(&self) -> fdo::Result<()> {
        if self.hub.spatial_center(&self.address).await {
            Ok(())
        } else {
            Err(fdo::Error::Failed("Spatial audio isn't running head tracked".into()))
        }
    }

    /// Asks BlueZ to connect the AirPods.
    async fn connect(&self) -> fdo::Result<()> {
        self.bluez_call("Connect").await
    }

    /// Asks BlueZ to disconnect the AirPods.
    async fn disconnect(&self) -> fdo::Result<()> {
        self.bluez_call("Disconnect").await
    }

    /// Unpairs the AirPods (BlueZ's RemoveDevice) and forgets them here, as
    /// the removal is followed (Hub::forget). They need pairing again.
    async fn forget(&self) -> fdo::Result<()> {
        info!("{}: asked to forget the AirPods", self.address);
        let removed = match self.hub.bluez_path(&self.address).await {
            Some(path) => {
                let adapter = path.rsplit_once('/').map(|(a, _)| a.to_string()).unwrap_or_default();
                let device = OwnedObjectPath::try_from(path)
                    .map_err(|e| fdo::Error::Failed(format!("Bad BlueZ path: {e}")))?;
                match self
                    .hub
                    .system()
                    .call_method(Some("org.bluez"), adapter.as_str(), Some("org.bluez.Adapter1"), "RemoveDevice", &(device,))
                    .await
                {
                    Ok(_) => true,
                    // Gone from BlueZ already: nothing will follow
                    Err(zbus::Error::MethodError(name, _, _)) if name.as_str() == "org.bluez.Error.DoesNotExist" => false,
                    Err(e) => return Err(fdo::Error::Failed(format!("BlueZ RemoveDevice failed: {e}"))),
                }
            }
            None => false,
        };
        if !removed {
            // From another task: this object is among what goes
            let hub = self.hub.clone();
            let address = self.address.clone();
            tokio::spawn(async move { hub.forget(&address).await });
        }
        Ok(())
    }

    /// podsd is about to change the volume for Conversation Awareness, over
    /// the next `ms` milliseconds (0: at once): not the user's change
    #[zbus(signal)]
    pub async fn conversation_volume(emitter: &SignalEmitter<'_>, ms: u32) -> zbus::Result<()>;

    /// A stem press: press "single" | "double" | "triple" | "long", bud "left" | "right".
    /// The AirPods only report presses podsd asked for (stemControl in the config).
    #[zbus(signal)]
    pub async fn stem_press(emitter: &SignalEmitter<'_>, press: &str, bud: &str) -> zbus::Result<()>;
}
