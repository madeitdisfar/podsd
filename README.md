# podsd

An AirPods daemon for Linux. It talks to AirPods over Bluetooth and puts their state on the
session bus (battery, ear detection, listening mode, settings), so any shell, bar or widget
can show and control them without its own Bluetooth code.

- `podsd`: the daemon, a systemd user service
- `podsctl`: the command-line client; `podsctl watch` streams the state as JSON lines for
  shells (Quickshell, AGS, Waybar scripts)

The AirPods protocol code (AACP) comes from [LibrePods](https://github.com/librepods-org/librepods)'
Rust rewrite (`linux/rust` branch), whose history this repo keeps. podsd removes its GUI
and tray and adds the D-Bus API and the fixes listed below.

## Status

Tested with AirPods Pro 3 (A3064, firmware 91.3431046004000000.29) on CachyOS, BlueZ 5.88,
PipeWire 1.6 + WirePlumber.

### Available

| Feature | Notes |
|---|---|
| Battery: left, right, case, headset, charging | The case reports through a bud in it, or by itself while charging or just handled if it has its own radio (AirPods Pro 3; with `bleMonitor`); otherwise its last reading is kept, with its time |
| Ear detection state | Per bud (primary / secondary): in ear, out of ear, in case |
| Listening mode: Off, Transparency, Adaptive, Noise Cancellation | `ListeningModes` follows iOS: Off needs Off Listening Mode; with one bud in an ear, Adaptive and Noise Cancellation need Noise Cancellation with One AirPod |
| Settings | Off Listening Mode, Noise Cancellation with One AirPod, Adaptive Audio level, Conversation Awareness, Personalized Volume, Loud Sound Reduction, Automatic Ear Detection, Pause Media When Falling Asleep, Press Speed, Press and Hold Duration, Volume Swipe and its wait, Equalizer, Microphone, the listening modes press and hold cycles through. See [Settings](#settings) |
| Name | Renames the AirPods (every device sees it); the BlueZ alias follows, dropping " - Find My" |
| Connect, disconnect, forget | Through BlueZ; forgetting (here or in any Bluetooth settings) also deletes what podsd keeps about the pair |
| Case opened nearby (`CaseOpen`) | From BLE adverts (`bleMonitor`, needs BlueZ's experimental mode); clients show a popup |
| Battery while connected elsewhere | From BLE adverts, decrypted with the pair's key |
| Pause / resume media when a bud comes out / goes back | `earPause`; LibrePods' logic |
| Pause media when you fall asleep | The AirPods' `sleep-detection` setting. They detect it and tell podsd, which pauses the players playing here, as an iPhone does; nothing resumes when you wake. Not while another device has the audio |
| Lower the volume while you speak (Conversation Awareness) | `conversationVolume`. The music follows the AirPods' levels: down 15 dB as you speak (and to no more than 35%), partly back as you pause, faded back when the conversation is over. A volume you set meanwhile stays; calls aren't touched. Clients can hide these changes from their volume OSD (`ConversationVolume`) |
| Switching with an Apple device: shared connection, automatic takeover on playback, Move back | Needs Apple's Device ID; see [Switching between devices](#switching-between-devices) |
| Stem presses: play / pause, next, previous | The AirPods do it themselves over AVRCP, given `mpris-proxy` (see Install). `stemControl` instead has them report double / triple presses to podsd (`StemPress` signal), which skips tracks itself |
| Keep the audio codec | Turns a switched-off audio profile back on, preferring AAC |
| Head tracking | Head orientation and acceleration from the buds' motion sensor, ~100 samples a second, as a stream any client can read. See [Head tracking](#head-tracking) |
| Spatial audio: Fixed, Head Tracked (WIP) | Stereo as two speakers in front of you in a room, as iOS's Spatialize Stereo, through a PipeWire filter in front of the AirPods; head tracked keeps them in place as you turn, and slowly re-centers where you rest. An iPhone also connected can take the head motion away. See [Spatial audio](#spatial-audio-wip) |

Rows marked "LibrePods' logic" work but haven't been re-tested in every case here.

### Not available

Grouped as iOS's AirPods settings group them. "Control command" is the AACP command that holds
the setting; "(reported)" means the AirPods report its value, so adding it is mostly a matter
of working out its encoding.

| Feature | Notes |
|---|---|
| **Audio & Routing** | |
| Personalized Volume adjusting the volume here | The setting works (`personalized-volume`), and with it on the AirPods send Adaptive Volume messages (`0x4C`), which no project has decoded yet. On an iPhone the host seems to do the adjusting; podsd doesn't, so the volume here stays as set |
| Personalized Spatial Audio | Needs a head model measured from your own ears (iOS scans them); podsd uses a dummy head's |
| Charging Case Sounds | Untested. Control command `0x31` is named "In-Case Tone" (LibrePods' tables), never reported and never sent by any project; iOS seems to set it on the case itself, over the case's own radio, and only while the case is awake |
| **Controls & Gestures** | |
| Press and hold action per bud (Listening Mode or Siri) | Control command `0x16` ("Click and Hold" in the apple-wireshark dissector): writing it from here changed nothing, and the AirPods use each Apple device's own choice. Siri has no counterpart here. The modes to cycle work (see Settings) |
| Call controls (answer, mute, end) | Control command `0x24` (reported) |
| Head Gestures | Not yet: nod and shake show clearly in the head tracking stream |
| Camera Remote | iOS only |
| **Accessibility** | |
| Headphone Accommodations | The AirPods send it at connect (`0x53`: 140 bytes, four sets of eight filter values, as in LibrePods' Android app); not parsed |
| Transparency mode customization (amplification, balance, tone, Conversation Boost, ambient noise reduction) | ATT handle `0x18`, on the channel podsd opens for Loud Sound Reduction; LibrePods' Android app writes it |
| Tone Volume | Control command `0x1F` (reported) |
| **Hearing Health** | |
| Hearing Assistance, hearing test, Hearing Aid | Control command `0x2C` (reported) and ATT handle `0x2A` (the channel podsd opens for Loud Sound Reduction), as in LibrePods' Android app |
| **Battery** | |
| Optimized Charge Limit | Control command `0x3B` (reported) |
| Charging notifications | Not in podsd; a client can notify (the dots shell warns at 10 %) |
| **Others** | |
| Find My | Needs Apple's network |
| Heart rate | Control command `0x30` (reported); LibrePods has it as experimental |
| Fit test (Acoustic Seal) | Not implemented |
| High-quality two-way audio (microphone) | Work in progress in LibrePods (PRs #655, #888) |

## Install

Needs Rust, BlueZ, and PipeWire with its PulseAudio server (libpulse). Pair the AirPods with
BlueZ, before or after installing: podsd picks them up either way. Pair once they show up as
"<name> - Find My" (the name they give over classic Bluetooth): found only by their Bluetooth
LE advert (the name without it), BlueZ pairs over LE, and that times out.

`install.sh` also enables BlueZ's `mpris-proxy` (bluez-utils), which tells the AirPods whether
something is playing here (over AVRCP) and passes their commands to the media player. The
AirPods skip tracks on a double or triple press only while they know something is playing;
otherwise any press means "play". So without `mpris-proxy` they act on whatever state they
last heard, often none, and every press just resumes or pauses. While paused, any press
resumes, as on an iPhone.

```sh
./install.sh             # build, install to ~/.local/bin, enable the user service
podsctl status
./install.sh --uninstall
```

For spatial audio, `install.sh` asks whether to download a better head model (the KU100, 38 MB
from zenodo.org; see [Spatial audio](#spatial-audio-wip)); `--ku100` or `--no-ku100` answers
ahead, and without a terminal it doesn't download. It checks the download against fixed
checksums and installs only that one file.

Logs: `journalctl --user -u podsd`. `podsd --debug` also logs the bytes of packets podsd doesn't
understand, and the ATT channel's traffic.

## podsctl

```
podsctl status [--json]          state of every known pair
podsctl watch                    JSON lines: the state now, then on every change
podsctl mode <off|transparency|adaptive|anc>
podsctl settings [--json]        every setting, its value and what it accepts
podsctl set <key> <value>        e.g. podsctl set conversation-awareness on
podsctl connect | disconnect
podsctl rename <name>
podsctl move-here               take the AirPods over from the other device
podsctl forget                  unpair the AirPods and delete what podsd keeps about them
podsctl headtracking [--rate N]  head motion as JSON lines until stopped (see Head tracking)
podsctl headtracking --center    straight ahead is now
podsctl headtracking --opentrack [HOST:PORT]   send it to opentrack (see Head tracking)
podsctl spatial [off|fixed|head-tracked]       spatial audio, saved for the pair (see Spatial audio)
podsctl spatial center           head tracked: straight ahead is now
```

`-d <address or name>` picks the AirPods; the default is the connected pair. `forget` takes
no default while several pairs are known.

### `watch` output

One object per line; each `state` line is the complete state (no deltas), so a client only
keeps the last one. A new `state` line comes on every change, and when podsd starts or stops
(`running`). `watch` doesn't start podsd; the other commands do (D-Bus activation).

```json
{"kind":"state","running":true,"devices":[{
  "address":"AA:BB:CC:DD:EE:FF","name":"AirPods Pro","model":"A3064","firmware":"…",
  "connected":true,"ready":true,
  "battery":{"left":{"level":100,"charging":true},"right":{"level":100,"charging":true},
             "case":{"level":99,"charging":false},"headphone":{"level":null,"charging":false}},
  "batterySource":"aacp",
  "ear":{"primary":"in-case","primaryBud":"left","secondary":"in-case","inEar":false},
  "listeningMode":"noise-cancellation","ownsAudio":false,"headTracking":false,
  "spatialAudio":{"mode":"head-tracked","state":"following","available":true,"reason":"","model":"ku100"},
  "settings":{"conversation-awareness":false,"one-bud-anc":false,"press-speed":"default","…":"…"}}]}
{"kind":"stemPress","address":"AA:BB:CC:DD:EE:FF","press":"double","bud":"left"}
{"kind":"movedTo","address":"AA:BB:CC:DD:EE:FF","name":"another device","reversed":false}
{"kind":"conversationVolume","address":"AA:BB:CC:DD:EE:FF","ms":750}
```

`level` is `null` when unknown. `connected`: BlueZ has them; `ready`: the control channel is up
(everything else is only live while it is). `ear.primary`/`secondary` are the primary and
secondary bud, not left and right (`ear.primaryBud` says which the primary is): `in-ear`,
`out-of-ear`, `in-case`, `disconnected` or `""`.

[`examples/quickshell/Pods.qml`](examples/quickshell/Pods.qml) is a ready Quickshell service
built on it.

## D-Bus API

Session bus, service `io.github.madeitdisfar.Podsd`.

- `/io/github/madeitdisfar/Podsd`: `org.freedesktop.DBus.ObjectManager` (lists the devices,
  announces new and forgotten ones), `io.github.madeitdisfar.Podsd.Manager1` (`Version` property)
- `/io/github/madeitdisfar/Podsd/dev_XX_XX_XX_XX_XX_XX`: `io.github.madeitdisfar.Podsd.Device1`

`Device1` properties are read-only and announce changes with `PropertiesChanged`:

| Property | Type | |
|---|---|---|
| `Address`, `Name`, `Model`, `Firmware` | s | `Model` is Apple's model number, e.g. A3064 |
| `Connected` | b | BlueZ has the device connected |
| `Ready` | b | the control channel is up; the properties below are live only then |
| `BatteryLeft`, `BatteryRight`, `BatteryCase`, `BatteryHeadphone` | i | percent, -1 unknown |
| `ChargingLeft`, `ChargingRight`, `ChargingCase`, `ChargingHeadphone` | b | |
| `BatteryCaseLive`, `BatteryCaseTime` | b, x | the case reports while a bud is in it, or by itself while charging or for a moment after the lid or a bud moves (a case with its own radio, `bleMonitor`; read from AirPods Pro 3); otherwise `BatteryCase` is the last reading (kept across restarts), taken at `BatteryCaseTime` (Unix seconds) |
| `CaseOpen` | b | the case's lid is open nearby (BLE adverts, see `bleMonitor`) |
| `BatterySource` | s | `aacp`, `ble` (from adverts, while connected elsewhere) or `""` |
| `EarPrimary`, `EarSecondary` | s | see above |
| `PrimaryBud` | s | which AirPod is the main (primary) one: `left`, `right` or `""`; `EarPrimary` is its ear (`primaryBud` in `watch`'s `ear`) |
| `InEar` | b | at least one bud in an ear |
| `ListeningMode` | s | `off`, `transparency`, `adaptive`, `noise-cancellation` |
| `ListeningModes` | as | the modes `SetListeningMode` takes now: Off only with `allow-off-mode`; with one bud in an ear, noise cancellation and Adaptive only with `one-bud-anc` (as on iOS) |
| `OtherDevice` | s | the other device sharing the AirPods, `""` when none. `iPhone`, `iPad` or `Mac` only when that device says what it is (smart routing messages); when it does not, it shows as `another device`. `MovedTo`'s name is the same |
| `OwnsAudio` | b | this computer has the AirPods' audio (not the phone) |
| `HeadTrackingActive` | b | the head motion stream runs, for a client or for spatial audio (`headTracking` in `podsctl watch`) |
| `SpatialAudio` | s | the mode, saved per pair: `off`, `fixed`, `head-tracked` (`spatialAudio.mode` in `watch`) |
| `SpatialAudioState` | s | what it's doing now: `off` (not applied: off, disconnected, or it can't run), `fixed`, and while head tracked `following`, `holding` (the main AirPod is out) or `waiting` (nothing plays here, not worn, the audio is elsewhere, or no head motion comes); see [Spatial audio](#spatial-audio-wip) |
| `SpatialAudioAvailable`, `SpatialAudioReason` | b, s | it can run here; if not, why (a missing package, WirePlumber older than 0.5, no head model) |
| `SpatialAudioModel` | s | the head model it uses: `ku100` or `kemar` (`""` when unavailable) |
| `Reconnecting` | b | the AirPods let this computer go while another device had the audio (they do when the main bud leaves an ear) and podsd is connecting again, a few seconds; set in the same change that ends `Ready`, so a shell can keep showing the AirPods as they were. Clears once they're ready again or podsd gives up |
| `Settings` | a{sv} | every setting podsd knows, by key (how it knows each: [Settings](#settings)) |

Methods, which return once the request is sent; the new value arrives as a property change
when the AirPods apply it:

| Method | |
|---|---|
| `SetListeningMode(s mode)` | `off` needs the `allow-off-mode` setting on |
| `SetSetting(s key, v value)` | value: `b` for bool settings, `s` for choices, `i` for ints |
| `DescribeSettings() → a(sssasii)` | (key, type `bool`/`choice`/`int`, label, choices, min, max) |
| `Rename(s name)` | |
| `Refresh()` | asks the AirPods to report their settings again, and reads the ATT settings again (podsd also asks by itself 3, 10 and 30 s after connecting while settings or notifications are missing). Right after a switch from another device, AirPods Pro 3 report nothing for about 30 s whatever is sent; `ListeningMode` is `""` meanwhile |
| `Connect()`, `Disconnect()` | through BlueZ |
| `MoveHere()` | takes the AirPods over from the other device (see [Switching between devices](#switching-between-devices)) |
| `Forget()` | unpairs the AirPods in BlueZ and deletes what podsd keeps about them; the object goes (`InterfacesRemoved`). They need pairing again |
| `HeadTracking(u rate) → h` | a file descriptor streaming head motion, at most `rate` samples a second (`0`: all); see [Head tracking](#head-tracking) |
| `CenterHeadTracking()` | straight ahead is wherever the head is now (fails if no stream runs) |
| `SetSpatialAudio(s mode)` | `off`, `fixed` or `head-tracked`; fails if it can't run here (`SpatialAudioReason`) |
| `CenterSpatialAudio()` | head tracked: straight ahead is wherever the head is now, for spatial audio only (apps' head tracking keeps its own); fails unless head tracked spatial audio is running (on and connected) |

Signal `MovedTo(s name, b reversed)`: another device took the AirPods; `reversed` when its
user moved them back from this computer ("Move back" on its notice). Clients show a notice
with Move back (`MoveHere`).

Signal `StemPress(s press, s bud)`: press `double`/`triple` (`single`/`long` are defined but
not asked for), bud `left`/`right`. The AirPods report presses only when asked to
(`stemControl` in the config).

Signal `ConversationVolume(u ms)`: podsd is about to change the volume for Conversation
Awareness, over the next `ms` milliseconds (`0`: at once). It comes 30 ms before the change,
so a shell can leave it out of its volume OSD.

From a shell:

```sh
busctl --user get-property io.github.madeitdisfar.Podsd \
  /io/github/madeitdisfar/Podsd/dev_AA_BB_CC_DD_EE_FF io.github.madeitdisfar.Podsd.Device1 BatteryCase
busctl --user call io.github.madeitdisfar.Podsd \
  /io/github/madeitdisfar/Podsd/dev_AA_BB_CC_DD_EE_FF io.github.madeitdisfar.Podsd.Device1 \
  SetSetting sv conversation-awareness b true
```

### Settings

| Key | Type | Known by podsd | |
|---|---|---|---|
| `listening-mode` | choice | reported | also the `ListeningMode` property |
| `allow-off-mode` | bool | set here | offer Off among the listening modes |
| `conversation-awareness` | bool | reported | |
| `personalized-volume` | bool | reported | the AirPods' setting; podsd doesn't adjust the volume from it yet (see Not available) |
| `adaptive-audio-level` | int 0–100 | reported | the raw value the AirPods report (50 by default) |
| `one-bud-anc` | bool | reported | noise cancellation with one AirPod |
| `loud-sound-reduction` | bool | read | over ATT (see below): needs Apple's Device ID |
| `eq` | choice | reported, live | `recommended` (the AirPods' own tuning) or `custom` |
| `eq-low`, `eq-mid`, `eq-high` | int 0–100 | reported, live | the custom equalizer's bands, 50 flat; they apply only in `custom` |
| `ear-detection` | bool | set here | the AirPods' automatic ear detection |
| `sleep-detection` | bool | reported | pause media when falling asleep |
| `microphone` | choice | set here | `automatic`, `left`, `right`: which AirPod's microphone is used. Changing it makes the AirPods disconnect your other devices (they reconnect as usual) |
| `cycle-off`, `cycle-transparency`, `cycle-adaptive`, `cycle-noise-cancellation` | bool | set here | the listening modes pressing and holding a stem cycles through; at least two |
| `volume-swipe` | bool | reported | volume control by swiping the stem |
| `volume-swipe-length` | choice | reported | `default`, `longer`, `longest` |
| `press-speed` | choice | reported | `default`, `slower`, `slowest` |
| `press-hold-duration` | choice | reported | `default`, `shorter`, `shortest` (as iOS names them) |

How podsd knows each value:

- **reported**: the AirPods report it when the control channel opens. They don't confirm a
  change (only listening mode changes come back), so `SetSetting` updates `Settings` once the
  write is sent, as LibrePods' Android app does.
- **reported, live**: also reported whenever another device changes it.
- **read**: podsd asks for it, at connect and on `Refresh()`.
- **set here**: never reported (AirPods Pro 3). podsd shows the value last set from this
  computer (`~/.local/share/podsd/remembered.json`), or until then the factory setting
  (`ear-detection` on, `microphone` `automatic`, the cycle Transparency and Noise
  Cancellation; `allow-off-mode` missing). Apple devices keep these settings themselves and
  write theirs to the AirPods whenever they connect, reconnects included, so a value set here
  lasts until then. `reapplySettings` (see Config) writes the values set here back at each
  connect, except `microphone`.

`loud-sound-reduction` isn't an AACP control command: the AirPods keep it on a second
channel, ATT (L2CAP PSM 31), which they open only to a host with Apple's Device ID
(see [Switching between devices](#switching-between-devices)). podsd reads it when the
channel opens and on `Refresh()`, since the AirPods don't announce a change made on another
device; without the Device ID it's missing, and setting it fails. The equalizer is one
message of its own (`0x63`: mode and the three bands), which the AirPods report at connect
and when another device changes it (not back to the device that set it; one change was
missed in testing, so a value can lag until the next connect). Setting one part sends all
four, so it needs the AirPods to have reported the equalizer first. Encodings follow
LibrePods' Android app. Adding one
is an entry in [`src/settings.rs`](src/settings.rs); clients pick it up from
`DescribeSettings`.

## Head tracking

The buds' motion sensor gives the head's orientation, computed by the buds, about 100 times a
second (AirPods Pro 3; the Pro 2 is said to work the same way). podsd turns it into a stream
of JSON lines that any program can read: `HeadTracking(u rate)` returns a file descriptor,
and `podsctl headtracking` prints the same stream.

```json
{"kind":"sample","t":1520,"yaw":24.6,"pitch":1.2,"roll":2.0,"quat":[0.977,0.012,0.009,0.213],"gyro":[1.1,-0.4,38.2],"accel":0.05,"accelHead":[0.04,-0.01,0.02],"energy":0.003,"state":"moving"}
{"kind":"handoff","reason":"main AirPod changed"}
{"kind":"stopped","reason":"audio moved"}
```

- `yaw`, `pitch`, `roll`: degrees from straight ahead, in the head's own frame. Yaw: left
  positive; pitch: up positive; roll: toward the right shoulder positive. `quat` is the same
  turn as a quaternion (w, x, y, z); `gyro` the turn rate in °/s; `state` `still`,
  `small-motion` or `moving` (another value as its raw byte, e.g. `0x02`); `t` milliseconds
  since the stream started. `accel`: how hard the head moves, the acceleration with gravity
  taken out, in g (about 0.02 still, 0.5-0.9 for a sharp nod or standing up); `accelHead`:
  the same acceleration as forward, left, up in the head's own frame, positive the way the head
  moves (leaning forward, then stopping: forward, then backward); `energy`: the buds' own
  measure of how much the head moves (0 still).
- The samples come from the main AirPod (`PrimaryBud`); podsd turns either bud's into the
  head's frame (the two are mirror images).
- When the main AirPod comes out of an ear while the other stays in, the other one takes over:
  a `handoff` line, a pause with no samples (usually 1-2 s, up to 11 s seen), then samples
  again from the head's pose before the AirPod started coming out (pitch and roll carry over
  closely; yaw assumes the head held still, so it may be a few degrees off: recenter). The
  AirPods notice the bud is out about a second late, so the samples move with the hand for that
  second. If the same AirPod goes back in first, its samples resume once both report being in
  an ear. No samples come in between, however long it takes; a recenter asked for meanwhile
  applies at the first sample after. Taking out the other AirPod changes nothing.
- Straight ahead is where the head is when the stream starts; `CenterHeadTracking()` (or
  `podsctl headtracking --center`) sets it again.
- The heading (yaw) drifts: the AirPods get it from their gyro alone, and it crept about 3° a
  minute on AirPods Pro 3 (76° to the left in 30 min, facing a screen). Pitch and roll hold
  (gravity). The stream gives it as the AirPods do; recenter now and then (opentrack's center
  key does the same).
- `rate` caps the samples a client gets; clients with different rates share one stream.
- The buds stream only while a client holds a descriptor (or head tracked spatial audio
  follows the head): closing it (or exiting) is enough. podsd stops them when the last one goes
  and when it stops; if it crashes, the restarted podsd stops a stream it finds. A client
  joining a stream spatial audio already runs gets its own straight ahead and `t` from then.
- Only the device that has the AirPods' audio can start it. While another device has it,
  `HeadTracking()` fails (`MoveHere()` takes it; podsd doesn't by itself). The stream ends when
  the audio moves away (`"reason":"audio moved"`; a moment away, as when the main AirPod comes
  out, doesn't count), no AirPod is in an ear (`"not worn"`) or the link drops
  (`"disconnected"`), with a last `stopped` line; then the descriptor closes. It also closes
  without that line if podsd goes away.
- With an iPhone also connected, a change of main AirPod can hand the motion sensor to the
  iPhone: when the iPhone rejoins right after it, the AirPods ignore this computer's requests,
  and the samples stop without a `stopped` line, until the iPhone disconnects or the AirPods
  reconnect (seen twice on AirPods Pro 3; podsd keeps asking and goes on by itself then).

### Games, through opentrack

[opentrack](https://github.com/opentrack/opentrack) (AUR `opentrack`) takes head tracking in
and gives it to games: TrackIR / FreeTrack for flight, racing and space sims (through its
Wine output for games run with Proton or Wine), or a virtual joystick. It also smooths,
curves and centers the motion. To use the AirPods with it:

1. In opentrack, set the input to "UDP over network" (port 4242), pick an output, and start it.
2. With this computer playing (it needs the audio), run `podsctl headtracking --opentrack`
   (or `--opentrack HOST:PORT`).

When the game itself listens on UDP 4242 for opentrack's UDP output (as some mods do), give
opentrack's input another port, e.g. 4243, set its output to UDP 127.0.0.1:4242, and run
`podsctl headtracking --opentrack 127.0.0.1:4243`. Pointing podsctl straight at the game
works too, without opentrack's smoothing.

podsctl sends each sample as opentrack's 6 doubles (position 0, 0, 0: the AirPods give
rotation only; then yaw, pitch, roll in opentrack's directions: yaw and roll are the other way
round from podsd's), about 100 a second, until Ctrl+C or the stream ends. opentrack's preview
head faces you, like a mirror image, so check directions in a game.

Found with the help of [MousePods](https://github.com/starman-tech/mousepods) (the sensor
service and its data layout) and LibrePods.

## Spatial audio (WIP)

As iOS's Spatialize Stereo: the two stereo channels play as two speakers 30° to either side in
front of you, in a light room (early reflections and a short tail), through a head model
(HRTF). Fixed keeps them in front of your face; head tracked keeps them where they are as you
turn, tilt and roll, from the AirPods' head motion. `podsctl spatial fixed` (or
`SetSpatialAudio`) turns it on; the mode is saved per pair.

podsd runs it as a PipeWire filter (`pipewire -c`, a filter-chain with the sofa spatializer)
that WirePlumber puts in front of the AirPods' A2DP output while they're connected. Apps go
through it while the AirPods stay the default output, so the volume keys act on them as usual;
calls (the headset profile) and other outputs stay plain. Turning it off or stopping podsd
moves the apps straight to the AirPods without pausing them; if podsd crashes, the filter goes
with it.

- **Needs** PipeWire with its sofa plugin (Arch: `pipewire-audio` and `libmysofa`), WirePlumber
  0.5 or newer, and a head model: libmysofa's MIT KEMAR, or the KU100 `install.sh` offers
  (more realistic as the head turns). `SpatialAudioAvailable` / `SpatialAudioReason` say what's
  missing. CPU: the filter about 4-9 % of one core while playing (more while turning), none
  while paused; podsd itself about 2-3 % while head tracked follows the head.
- **Tone:** each head model comes with a correction, measured from PipeWire's real output, so
  spatial sounds at plain's level and close to its tone; sound below 120 Hz goes around the head
  model. The corrections fit exactly the graph podsd builds.
- **Head tracked:** it follows the head while sound plays here and the AirPods are worn and have
  the audio. Straight ahead is where you look when it starts following: when it's turned on,
  when playback starts after more than 10 s without, and on `podsctl spatial center`. It stops
  following 10 s after playback stops; while not following, the sound glides back to straight
  ahead. It has its own straight ahead: `podsctl headtracking --center` doesn't move it.
- **Drift:** where the head rests for 8 s (within 8°) becomes straight ahead, slowly: about 2° a
  second, softer at the end (30° in about 20 s once it starts). That takes up the AirPods'
  heading drift (see [Head tracking](#head-tracking)) while you face the screen, and a turned
  chair or leaning back; a look elsewhere for a few seconds changes nothing. Moving again stops
  it.
- **Main AirPod out:** as in [Head tracking](#head-tracking), the pose is held until the other
  AirPod takes over or the same one is back; after 30 s held, the sound glides to straight ahead
  and follows afresh once the AirPods do (`SpatialAudioState` `holding`).

Work in progress:
- With an iPhone also connected, the AirPods can stop sending head motion here after a change of
  main AirPod (see [Head tracking](#head-tracking)); `SpatialAudioState` then reads `waiting`
  while music plays, and the sound stays straight ahead until the iPhone disconnects or the
  AirPods reconnect.
- Not personalized (a dummy head's ears, not yours), and no Dolby Atmos / multichannel: stereo
  only.

Head models: SADIE II, subject D1 (Neumann KU 100), AudioLab, University of York, Apache License
2.0 ([zenodo.org/records/12092466](https://zenodo.org/records/12092466)); MIT KEMAR (normal
pinna), Bill Gardner and Keith Martin, MIT Media Lab, as shipped with libmysofa. The tone
corrections in [`data/spatial`](data/spatial) are derived from them.

## Switching between devices

With Apple's Device ID on this computer (`DeviceID = bluetooth:004C:0000:0000` under
`[General]` in `/etc/bluetooth/main.conf`), the AirPods stay connected to this computer and
an Apple device (an iPhone) at once, and one of them at a time owns the audio, as between
Apple devices. Without it they drop the other device when this computer connects.

podsd follows LibrePods' Android app here:

- **Taking over**: when audio starts playing here (a real playback stream; a player that only
  reports Playing, like Spotify Connect playing on the phone, doesn't count) with an AirPod in
  an ear, podsd claims the audio, tells the other device through the AirPods (smart routing:
  media information, its "moved" UI, a hijack request), turns the audio profile on, and
  resumes playback, which the AirPods pause while switching. Automatic only with
  `takeoverOnPlay` and Apple's Device ID; `MoveHere()` does it by hand either way.
- **Losing them**: when the other device takes them, podsd pauses media here, turns the audio
  profile off (so sound doesn't go to AirPods in use elsewhere) and emits `MovedTo`. It doesn't
  take them back by itself for 3 s, and not at all after the other device's user tapped "Move
  back", until `MoveHere()`.
- **Taking back what the AirPods hand over by themselves**: when an AirPod goes in with none
  worn, or the other device rejoins within 15 s of being let go, the AirPods give it the audio
  whatever this computer says. podsd takes it back if that happens within 3 s.
- podsd tells the other device whenever playback here starts or stops, and gives up the
  audio when the AirPods report the other device playing (only until they first report who
  owns it; after that, a real takeover always comes with that report).
- Pausing (when an AirPod comes out, or another device takes them) and resuming after a
  takeover only touch players that play audio here (their process, or one it started, has an
  audio stream). A remote control such as Spotify Connect reports Playing while the phone
  plays: resuming it resumed the phone, which took the AirPods straight back.
- **Staying connected**: the AirPods keep a priority list of the hosts to hold together, and
  drop a host that isn't on it when they run short (another device joining, or the main role
  moving to the other AirPod as one goes into the case). A Mac sharing them with an iPhone
  puts itself on it; podsd does the same (opcode `0x14`, the device playing first) whenever
  another device is connected and this computer isn't listed, and again when the AirPod
  taking over the main role has forgotten it. Without it the AirPods dropped this computer
  ("Low Resources") every time the iPhone joined or rejoined. The message's layout comes from
  [EarPort](https://github.com/Anoryth/earport) and matches the
  [apple-wireshark](https://github.com/pabloaul/apple-wireshark) dissector.
- The phone switches silently: unlike what LibrePods saw on Android, the iPhone sends no smart
  routing messages to this computer (tested with iOS on an iPhone, AirPods Pro 3), so no
  "Moved to" notice appears on it.

## Config

`~/.config/podsd/config.json`, read at start (`systemctl --user restart podsd` after a change).
Every key is optional:

```json
{
  "earPause": true,
  "disconnectWhenNotWearing": false,
  "takeoverOnPlay": true,
  "conversationVolume": true,
  "conversationCut": 15,
  "conversationCeiling": 35,
  "stemControl": false,
  "restartWireplumber": false,
  "bleMonitor": true,
  "autoConnect": false,
  "caseOpenRssi": -70,
  "reapplySettings": false
}
```

| Key | |
|---|---|
| `earPause` | pause media when an AirPod comes out, resume when it goes back. Also off while the AirPods' `ear-detection` setting is off, as on iOS (podsd knows the value set through it; the AirPods don't report changes made elsewhere) |
| `disconnectWhenNotWearing` | switch the AirPods' audio profile off while neither is worn |
| `takeoverOnPlay` | when audio starts playing here with an AirPod in, take the AirPods over from the other device (needs Apple's Device ID; see [Switching between devices](#switching-between-devices)) |
| `conversationVolume` | lower the volume while Conversation Awareness hears you speak |
| `conversationCut` | how far, in dB (the volume percent is cubic: 50% is −18 dB) |
| `conversationCeiling` | the most the volume may then be, in percent, however loud it was |
| `stemControl` | double press: next track, triple press: previous track |
| `restartWireplumber` | restart WirePlumber when the AirPods have no A2DP profile (cuts all audio for a moment) |
| `bleMonitor` | watch the AirPods' BLE adverts: `CaseOpen`, the case's battery, battery while connected elsewhere. Needs `Experimental = true` under `[General]` in `/etc/bluetooth/main.conf` (then `systemctl restart bluetooth`); BlueZ filters for Apple's adverts, so nothing scans actively. Without it, nothing happens |
| `autoConnect` | with `bleMonitor`: connect by itself when the lid opens, while the AirPods are free or, with Apple's Device ID, also next to another device that has them (off: clients offer Connect) |
| `caseOpenRssi` | `CaseOpen` only for adverts at least this strong (dBm), so a case across the room doesn't count |
| `reapplySettings` | write the settings set here ("set here" in [Settings](#settings), not `microphone`) back at each connect, as an Apple device does with its own; off: they last until another device connects |

Known AirPods and their BLE keys are kept in `~/.local/share/podsd/devices.json` (mode 0600:
the keys identify the AirPods and decrypt their adverts), next to `remembered.json` (the
settings the AirPods never report) and `case-battery.json` (the case's last reading). When
a pair is unpaired, from `podsctl forget`, any Bluetooth settings or `bluetoothctl remove`,
podsd deletes its entries 3 s later, or at its next start. (BlueZ also removes every device as
it stops or restarts, so podsd forgets a pair only if BlueZ is still running, with its adapter,
and no longer has it paired.) Paired again, it gets the keys anew.

## Changes from LibrePods' `linux/rust`

Found by running it against AirPods Pro 3 and reading the code:

- **The audio profile was switched off at startup.** The first ear detection report was treated
  as a removal, so with the buds in their case it paused media and set the card profile to
  `off`, which WirePlumber then remembers: the AirPods came back silent next time. The first
  report is now only a baseline and `disconnectWhenNotWearing` is off by default. A session
  sets the profile once it knows who has the audio (`off` only while another device has it),
  and the daemon turns an `off` profile back on as it exits.
- **The codec was downgraded when audio came back.** It picked SBC-XQ before `a2dp-sink`
  (AAC on AirPods); AAC now comes first, and the profile in use before switching off is restored.
- **Deadlock with a phone connected** (librepods PR #896 by smoothxhale): the playback listener
  held the AACP state lock across sends that take the same lock. Sending also no longer holds
  that lock while waiting on a full queue.
- **BLE keys were dropped.** The keys arrive before the device information, which wiped them
  (as described in librepods PR #877); both orders now keep them.
- **Keys in logs** (librepods PR #897 by smoothxhale): the proximity keys were logged at info
  level, and as raw packets with `--debug`. Neither is logged now.
- **Crashes on short packets:** ear detection, information and connected-devices packets were
  indexed without length checks (and `panic = "abort"` ends the process).
- **Sessions leaked across reconnects:** the AACP tasks and the playback listener ran forever
  after a disconnect; they now stop with the session.
- **WirePlumber restarts** are opt-in (`restartWireplumber`).
- **Adaptive read as Off.** The feature flags went on a timer after the handshake, and on a
  fresh link the AirPods answer it late and drop them; without them they report Adaptive as
  Off. The flags now go again as the answer arrives, and the answer's own listening mode
  (read before the flags apply) waits for the one after it.
- **Conversation Awareness's volume** treated the AirPods' levels as events: it lowered to a
  fixed 25% / 15%, ignored some levels and could leave the volume low. It now follows them as
  targets (see Available).
- **Forgotten AirPods stayed.** A pair removed from BlueZ kept its keys in `devices.json` and
  came back at every start, and a pair paired while the daemon ran only showed after a
  restart (it connects before BlueZ has read its services). Both follow BlueZ now, and the
  keys are asked for again when the first request is lost on a fresh link.
- BLE monitor: a failed `bluetoothctl connect` no longer blocks later attempts (as in PR #877),
  and a duplicate attempt no longer ends the advert watcher.

## License

GPL-3.0-or-later (see [LICENSE](LICENSE)).

AirPods, AirPods Pro, AirPods Max, iPhone, iPad, Mac, iOS, Siri and Find My are trademarks of
Apple Inc. podsd is an independent project, not affiliated with or endorsed by Apple Inc.
