//! Spatial audio, as iOS's "Spatialize Stereo": the two stereo channels play
//! as two virtual speakers 30° to either side in front of the listener, in a
//! light room, through a head model (HRTF). PipeWire does the work: podsd
//! writes a filter-chain config and runs it with `pipewire -c`, as a
//! WirePlumber smart filter in front of the AirPods' A2DP output. Apps' sound
//! goes through it while the AirPods stay the default output (the volume keys
//! act on them as usual); calls (the headset profile) don't. Without the
//! AirPods' output the filter is idle, and it goes back in front of them when
//! they return.
//!
//! Head tracked, `track()` turns the sources against the head's turn from
//! its own straight ahead (HeadTracker::subscribe), while sound plays here,
//! and slowly moves straight ahead to where the head rests (Drift).
//!
//! The tone corrections (data/spatial) were measured for exactly this graph:
//! the head models, the room and the bass crossover below go with them.

use crate::headtracking::{Motion, conj, mul, rotate};
use log::{info, warn};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The modes, as on iOS
pub const MODES: [&str; 3] = ["off", "fixed", "head-tracked"];
/// Its key among a device's remembered values (utils::remember_setting)
pub const SETTING: &str = "spatial-audio";

const EQ_KU100: &[u8] = include_bytes!("../data/spatial/eq-ku100.wav");
const EQ_KEMAR: &[u8] = include_bytes!("../data/spatial/eq-kemar.wav");
const REVERB_LEFT: &[u8] = include_bytes!("../data/spatial/reverb-left.wav");
const REVERB_RIGHT: &[u8] = include_bytes!("../data/spatial/reverb-right.wav");

/// SADIE II's KU100 head model, as `install.sh` installs it (podsd's data
/// folder, hrtf/)
pub const KU100_FILE: &str = "D1_48K_24bit_256tap_FIR_SOFA.sofa";
/// MIT KEMAR, as libmysofa ships it
const KEMAR_FILES: [&str; 2] = [
    "/usr/share/libmysofa/MIT_KEMAR_normal_pinna.sofa",
    "/usr/local/share/libmysofa/MIT_KEMAR_normal_pinna.sofa",
];

/// Below this the sound goes around the head model: a real head barely
/// changes bass, and the head models' measurements lost theirs
const CROSSOVER_HZ: f64 = 120.0;
/// The speakers: the left channel 30° to the left, the right 30° to the
/// right (azimuth counter-clockwise from straight ahead, as in SOFA files)
const SPEAKERS: [(&str, f64); 2] = [("L", 30.0), ("R", 330.0)];
/// The light room's early reflections of the left speaker (the right one's
/// are their mirror image): azimuth from the speaker, elevation, delay (s),
/// level (dB). Without a room the sound sits inside the head.
const REFLECTIONS: [(f64, f64, f64, f64); 4] = [
    (0.0, -30.0, 0.003, -10.0),  // the desk
    (0.0, 40.0, 0.005, -7.0),    // the ceiling
    (50.0, 0.0, 0.006, -6.0),    // the wall on its side
    (-100.0, 0.0, 0.011, -9.0),  // the far wall
];
/// How much of the reflections and of the late reverb is mixed in
const EARLY: f64 = 0.5;
const LATE: f64 = 0.15;

/// A head model and the tone correction measured for it
#[derive(Clone, Debug, PartialEq)]
pub struct HeadModel {
    /// "ku100" or "kemar"
    pub name: &'static str,
    pub path: PathBuf,
    eq: &'static [u8],
}

/// One virtual sound source: its filter-chain node and where it sits with the
/// head straight ahead
#[derive(Clone, Debug, PartialEq)]
pub struct Source {
    pub node: String,
    pub azimuth: f64,
    pub elevation: f64,
}

fn wrap(deg: f64) -> f64 {
    deg.rem_euclid(360.0)
}

/// The speakers and their reflections, straight ahead
pub fn sources() -> Vec<Source> {
    let mut out: Vec<Source> = SPEAKERS
        .iter()
        .map(|(ch, az)| Source { node: format!("sp{ch}"), azimuth: *az, elevation: 0.0 })
        .collect();
    for (ch, az) in SPEAKERS {
        let sign = if ch == "L" { 1.0 } else { -1.0 };
        for (i, (offset, elevation, _, _)) in REFLECTIONS.iter().enumerate() {
            out.push(Source {
                node: format!("r{ch}{i}"),
                azimuth: wrap(az + sign * offset),
                elevation: *elevation,
            });
        }
    }
    out
}

pub fn ku100_path() -> PathBuf {
    crate::utils::data_dir().join("hrtf").join(KU100_FILE)
}

/// The KU100 when it's installed, else libmysofa's KEMAR
fn head_model() -> Option<HeadModel> {
    let ku100 = ku100_path();
    if ku100.is_file() {
        return Some(HeadModel { name: "ku100", path: ku100, eq: EQ_KU100 });
    }
    KEMAR_FILES
        .iter()
        .map(PathBuf::from)
        .find(|p| p.is_file())
        .map(|path| HeadModel { name: "kemar", path, eq: EQ_KEMAR })
}

fn runtime_dir() -> Result<PathBuf, String> {
    match std::env::var("XDG_RUNTIME_DIR") {
        Ok(dir) if !dir.is_empty() => Ok(PathBuf::from(dir).join("podsd").join("spatial")),
        _ => Err("XDG_RUNTIME_DIR isn't set".into()),
    }
}

fn on_path(program: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|paths| std::env::split_paths(&paths).any(|dir| dir.join(program).is_file()))
}

/// PipeWire's sofa plugin (the spatializer), in this or an older layout
fn has_sofa_plugin() -> bool {
    let mut dirs: Vec<PathBuf> = std::env::var_os("SPA_PLUGIN_DIR")
        .map(|v| std::env::split_paths(&v).collect())
        .unwrap_or_default();
    for lib in ["/usr/lib", "/usr/lib64", "/usr/lib/x86_64-linux-gnu", "/usr/lib/aarch64-linux-gnu", "/usr/local/lib", "/usr/local/lib64"] {
        dirs.push(Path::new(lib).join("spa-0.2"));
        if Path::new(lib).join("pipewire-0.3/libpipewire-module-filter-chain-sofa.so").is_file() {
            return true;
        }
    }
    dirs.iter().any(|d| d.join("filter-graph/libspa-filter-graph-plugin-sofa.so").is_file())
}

/// (major, minor) from `wireplumber --version`'s "Linked with libwireplumber 0.5.21"
fn wireplumber_version(text: &str) -> Option<(u32, u32)> {
    let line = text.lines().find(|l| l.contains("Linked with libwireplumber"))?;
    let version = line.split_whitespace().last()?;
    let mut parts = version.split('.').map(|p| p.parse::<u32>().ok());
    Some((parts.next()??, parts.next()??))
}

fn check_sync() -> Result<HeadModel, String> {
    runtime_dir()?;
    if !on_path("pipewire") {
        return Err("PipeWire's `pipewire` program isn't installed".into());
    }
    if !has_sofa_plugin() {
        return Err("PipeWire's sofa (spatializer) plugin isn't installed; it comes with libmysofa".into());
    }
    let version = std::process::Command::new("wireplumber")
        .arg("--version")
        .output()
        .map_err(|_| "WirePlumber 0.5 or newer is needed (it puts the effect in front of the AirPods)".to_string())?;
    match wireplumber_version(&String::from_utf8_lossy(&version.stdout)) {
        Some((major, minor)) if (major, minor) >= (0, 5) => {}
        Some((major, minor)) => {
            return Err(format!("WirePlumber 0.5 or newer is needed (found {major}.{minor})"));
        }
        None => return Err("WirePlumber's version couldn't be read (0.5 or newer is needed)".into()),
    }
    head_model().ok_or_else(|| {
        "No head model: libmysofa's MIT KEMAR file is missing, and the KU100 isn't installed (install.sh offers it)".into()
    })
}

/// Whether spatial audio can run here, and with which head model; else why not
pub async fn check() -> Result<HeadModel, String> {
    tokio::task::spawn_blocking(check_sync)
        .await
        .unwrap_or_else(|e| Err(format!("checking failed: {e}")))
}

/// The files the config points at
struct Files {
    eq: PathBuf,
    reverb_left: PathBuf,
    reverb_right: PathBuf,
}

fn node(kind: &str, label: &str, name: &str, extra: &str) -> String {
    format!("{{ type = {kind} label = {label} name = {name} {extra} }}")
}

fn spatializer(head: &Path, s: &Source) -> String {
    node(
        "sofa",
        "spatializer",
        &s.node,
        &format!(
            "config = {{ filename = \"{}\" }} control = {{ \"Azimuth\" = {:.1} \"Elevation\" = {:.1} \"Radius\" = 1.0 }}",
            head.display(),
            s.azimuth,
            s.elevation
        ),
    )
}

/// The filter's sink, where apps' sound goes in
fn node_name(address: &str) -> String {
    format!("podsd_spatial_{}", address.replace(':', "_"))
}

/// The filter graph for one pair of AirPods (`address`, as BlueZ writes it)
fn config(address: &str, head: &Path, files: &Files) -> String {
    let biquad = |label: &str, name: &str| {
        node("builtin", label, name, &format!("control = {{ \"Freq\" = {CROSSOVER_HZ:.1} \"Q\" = 0.7071 }}"))
    };
    let mut nodes: Vec<String> = Vec::new();
    let mut links: Vec<(String, String)> = Vec::new();
    let mut link = |o: &str, i: &str| links.push((o.to_string(), i.to_string()));
    let sources = sources();
    for ch in ["L", "R"] {
        // Bass: the input, low-passed, straight to the output. The rest: the
        // speakers and reflections mixed for this ear, high-passed and
        // tone-corrected; the late reverb on top.
        nodes.push(node("builtin", "copy", &format!("in{ch}"), ""));
        nodes.push(biquad("bq_highpass", &format!("hp{ch}1")));
        nodes.push(biquad("bq_highpass", &format!("hp{ch}2")));
        nodes.push(node("builtin", "convolver", &format!("eq{ch}"), &format!("config = {{ filename = \"{}\" }}", files.eq.display())));
        nodes.push(biquad("bq_lowpass", &format!("lp{ch}1")));
        nodes.push(biquad("bq_lowpass", &format!("lp{ch}2")));
        nodes.push(node("builtin", "mixer", &format!("out{ch}"), &format!("control = {{ \"Gain 3\" = {LATE} }}")));
        nodes.push(node("builtin", "mixer", &format!("mix{ch}"), &format!("control = {{ \"Gain 3\" = {EARLY} }}")));
        link(&format!("mix{ch}:Out"), &format!("hp{ch}1:In"));
        link(&format!("hp{ch}1:Out"), &format!("hp{ch}2:In"));
        link(&format!("hp{ch}2:Out"), &format!("eq{ch}:In"));
        link(&format!("eq{ch}:Out"), &format!("out{ch}:In 1"));
        link(&format!("in{ch}:Out"), &format!("lp{ch}1:In"));
        link(&format!("lp{ch}1:Out"), &format!("lp{ch}2:In"));
        link(&format!("lp{ch}2:Out"), &format!("out{ch}:In 2"));
    }
    // The speakers into both ears' mixes
    for (i, s) in sources.iter().take(2).enumerate() {
        let ch = &s.node[2..];
        nodes.push(spatializer(head, s));
        link(&format!("in{ch}:Out"), &format!("{}:In", s.node));
        link(&format!("{}:Out L", s.node), &format!("mixL:In {}", i + 1));
        link(&format!("{}:Out R", s.node), &format!("mixR:In {}", i + 1));
    }
    link("refL:Out", "mixL:In 3");
    link("refR:Out", "mixR:In 3");
    // The reflections: delayed, each from its own direction, into one mix per ear
    let mut gains: Vec<String> = Vec::new();
    for (n, s) in sources.iter().skip(2).enumerate() {
        let ch = &s.node[1..2];
        let (_, _, delay, db) = REFLECTIONS[n % REFLECTIONS.len()];
        let d = format!("d{}", &s.node[1..]);
        nodes.push(node("builtin", "delay", &d, &format!("config = {{ \"max-delay\" = 0.05 }} control = {{ \"Delay (s)\" = {delay} }}")));
        nodes.push(spatializer(head, s));
        link(&format!("in{ch}:Out"), &format!("{d}:In"));
        link(&format!("{d}:Out"), &format!("{}:In", s.node));
        link(&format!("{}:Out L", s.node), &format!("refL:In {}", n + 1));
        link(&format!("{}:Out R", s.node), &format!("refR:In {}", n + 1));
        gains.push(format!("\"Gain {}\" = {:.4}", n + 1, 10f64.powf(db / 20.0)));
    }
    for ear in ["L", "R"] {
        nodes.push(node("builtin", "mixer", &format!("ref{ear}"), &format!("control = {{ {} }}", gains.join(" "))));
    }
    // The late reverb, from the mono sum, a different tail per ear
    nodes.push(node("builtin", "mixer", "rvin", "control = { \"Gain 1\" = 0.5 \"Gain 2\" = 0.5 }"));
    link("inL:Out", "rvin:In 1");
    link("inR:Out", "rvin:In 2");
    for (ear, file) in [("L", &files.reverb_left), ("R", &files.reverb_right)] {
        nodes.push(node("builtin", "convolver", &format!("rv{ear}"), &format!("config = {{ filename = \"{}\" }}", file.display())));
        link("rvin:Out", &format!("rv{ear}:In"));
        link(&format!("rv{ear}:Out"), &format!("out{ear}:In 3"));
    }
    let id = node_name(address);
    let links = links
        .iter()
        .map(|(o, i)| format!("                    {{ output = \"{o}\" input = \"{i}\" }}"))
        .collect::<Vec<_>>()
        .join("\n");
    let nodes = nodes.iter().map(|n| format!("                    {n}")).collect::<Vec<_>>().join("\n");
    format!(
        r#"# Written by podsd (spatial audio) for {address}; podsd runs it while it's on
context.properties = {{ log.level = 1 }}
context.spa-libs = {{
    audio.convert.* = audioconvert/libspa-audioconvert
    support.*       = support/libspa-support
}}
context.modules = [
    {{ name = libpipewire-module-rt args = {{ }} flags = [ ifexists nofail ] }}
    {{ name = libpipewire-module-protocol-native }}
    {{ name = libpipewire-module-client-node }}
    {{ name = libpipewire-module-adapter }}
    {{ name = libpipewire-module-filter-chain
        args = {{
            node.description = "Spatial audio"
            media.name       = "Spatial audio"
            filter.graph = {{
                nodes = [
{nodes}
                ]
                links = [
{links}
                ]
                inputs  = [ "inL:In" "inR:In" ]
                outputs = [ "outL:Out" "outR:Out" ]
            }}
            capture.props = {{
                node.name      = "{id}"
                media.class    = Audio/Sink
                audio.channels = 2
                audio.position = [ FL FR ]
                filter.smart = true
                filter.smart.name = "{id}"
                filter.smart.target = {{ media.class = "Audio/Sink" api.bluez5.address = "{address}" api.bluez5.profile = "a2dp-sink" }}
            }}
            playback.props = {{
                node.name      = "{id}.output"
                node.passive   = true
                stream.dont-remix = true
                audio.channels = 2
                audio.position = [ FL FR ]
            }}
        }}
    }}
]
"#
    )
}

/// Writes the filter's files; the config's path
fn prepare(address: &str, model: &HeadModel) -> std::io::Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    let dir = runtime_dir().map_err(std::io::Error::other)?;
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
    let files = Files {
        eq: dir.join(format!("eq-{}.wav", model.name)),
        reverb_left: dir.join("reverb-left.wav"),
        reverb_right: dir.join("reverb-right.wav"),
    };
    std::fs::write(&files.eq, model.eq)?;
    std::fs::write(&files.reverb_left, REVERB_LEFT)?;
    std::fs::write(&files.reverb_right, REVERB_RIGHT)?;
    let conf = dir.join(format!("{}.conf", address.replace(':', "_")));
    std::fs::write(&conf, config(address, &model.path, &files))?;
    Ok(conf)
}

fn spawn(conf: &Path) -> std::io::Result<tokio::process::Child> {
    let mut cmd = tokio::process::Command::new("pipewire");
    cmd.arg("-c")
        .arg(conf)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::inherit())
        .kill_on_drop(true);
    // Ends with podsd, even if podsd is killed: the kernel signals it when
    // the thread that started it exits (one of the runtime's workers, which
    // live as long as podsd)
    unsafe {
        cmd.pre_exec(|| {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    cmd.spawn()
}

async fn terminate(child: &mut tokio::process::Child) {
    if let Some(pid) = child.id() {
        unsafe {
            libc::kill(pid as i32, libc::SIGTERM);
        }
        if tokio::time::timeout(Duration::from_secs(2), child.wait()).await.is_ok() {
            return;
        }
    }
    let _ = child.kill().await;
}

/// The filter's sink in PipeWire: its id, and how many links go into it (the
/// apps playing through it)
async fn find_node(name: &str) -> Option<(u32, usize)> {
    let out = tokio::process::Command::new("pw-dump").stdin(std::process::Stdio::null()).output().await.ok()?;
    let objects: Vec<serde_json::Value> = serde_json::from_slice(&out.stdout).ok()?;
    let id = objects.iter().find_map(|o| {
        (o["type"] == "PipeWire:Interface:Node" && o["info"]["props"]["node.name"] == name)
            .then(|| o["id"].as_u64())
            .flatten()
    })?;
    let inputs = objects
        .iter()
        .filter(|o| o["type"] == "PipeWire:Interface:Link" && o["info"]["input-node-id"].as_u64() == Some(id))
        .count();
    Some((id as u32, inputs))
}

/// Sets or (value None) removes the filter's smart.disabled entry in
/// WirePlumber's "filters" metadata
async fn set_disabled(id: u32, value: Option<&str>) {
    let mut cmd = tokio::process::Command::new("pw-metadata");
    cmd.args(["-n", "filters"]);
    match value {
        Some(v) => cmd.args([&id.to_string(), "filter.smart.disabled", v, "Spa:String:JSON"]),
        None => cmd.args(["-d", &id.to_string(), "filter.smart.disabled"]),
    };
    let _ = cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().await;
}

/// Moves the apps off the filter before it goes. Taking it away under them
/// pauses some players (Spotify): disabled, WirePlumber links them straight
/// to the AirPods instead, as when the filter wasn't there. The id it
/// disabled, for clearing that afterwards.
async fn move_apps_off(name: &str) -> Option<u32> {
    let (id, inputs) = find_node(name).await?;
    set_disabled(id, Some("true")).await;
    if inputs > 0 {
        let start = std::time::Instant::now();
        while start.elapsed() < Duration::from_secs(2) {
            tokio::time::sleep(Duration::from_millis(100)).await;
            if find_node(name).await.is_none_or(|(_, n)| n == 0) {
                break;
            }
        }
    }
    Some(id)
}

// Head tracked: the speakers and the room stay where they were as the head
// turns. Each source's direction from the head is the room's direction
// turned back by the head's turn from straight ahead; the filter's
// spatializers are set to those, all in one `pw-cli set-param` (~6 ms).

const IDENTITY: [f64; 4] = [1.0, 0.0, 0.0, 0.0];
/// Updates at most this often (≤30 a second, as tested 12-22)
const TICK: Duration = Duration::from_millis(33);
/// The smallest turn worth an update: each one rebuilds the filters
const STEP_DEG: f64 = 1.0;
/// Without the head's motion, the sound glides back to straight ahead at
/// this much per update (~180°/s)
const GLIDE_DEG: f64 = 6.0;
/// The head's stream keeps running this long after playback stops: a pause
/// or a gap between tracks doesn't stop it (nor re-center at the next start)
const IDLE_HOLD: Duration = Duration::from_secs(10);
/// No head motion for this long while playing: the AirPods are asked again,
/// then after twice as long each time, up to STALL_MAX. Once (12-24) they
/// ignored every request until they reconnected.
const STALL: Duration = Duration::from_secs(2);
const STALL_MAX: Duration = Duration::from_secs(60);
/// After a failed subscription
const RETRY: Duration = Duration::from_secs(5);

/// The angle between two turns, degrees
fn angle_between(a: [f64; 4], b: [f64; 4]) -> f64 {
    let dot: f64 = a.iter().zip(b).map(|(x, y)| x * y).sum();
    2.0 * dot.abs().min(1.0).acos().to_degrees()
}

/// From a toward b, at most `deg`
fn toward(a: [f64; 4], b: [f64; 4], deg: f64) -> [f64; 4] {
    let total = angle_between(a, b);
    if total <= deg {
        return b;
    }
    let t = deg / total;
    let mut dot: f64 = a.iter().zip(b).map(|(x, y)| x * y).sum();
    let b = if dot < 0.0 {
        dot = -dot;
        b.map(|v| -v)
    } else {
        b
    };
    let theta = dot.min(1.0).acos();
    let (wa, wb) = (((1.0 - t) * theta).sin() / theta.sin(), (t * theta).sin() / theta.sin());
    [0, 1, 2, 3].map(|i| wa * a[i] + wb * b[i])
}

/// Where a source at (azimuth, elevation) from straight ahead is from the
/// head, turned by `turn` (head frame: x forward, y left, z up; azimuth
/// counter-clockwise, as in SOFA files)
pub fn direction(turn: [f64; 4], azimuth: f64, elevation: f64) -> (f64, f64) {
    let (a, e) = (azimuth.to_radians(), elevation.to_radians());
    let [x, y, z] = rotate(conj(turn), [e.cos() * a.cos(), e.cos() * a.sin(), e.sin()]);
    let round = |v: f64| (v * 10.0).round() / 10.0;
    (round(wrap(y.atan2(x).to_degrees())) % 360.0, round(z.clamp(-1.0, 1.0).asin().to_degrees()))
}

/// Every spatializer's controls for the head turned by `turn`
fn controls(turn: [f64; 4]) -> String {
    sources()
        .iter()
        .map(|s| {
            let (az, el) = direction(turn, s.azimuth, s.elevation);
            format!("\"{n}:Azimuth\" {az:.1} \"{n}:Elevation\" {el:.1}", n = s.node)
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// pw-cli exits 0 even for a node that isn't there: only a failure to run
/// it shows. The node lives as long as the filter's process, and track()
/// starts again with each process.
async fn apply(node: u32, turn: [f64; 4]) -> bool {
    tokio::process::Command::new("pw-cli")
        .args(["set-param", &node.to_string(), "Props", &format!("{{ params = [ {} ] }}", controls(turn))])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .await
        .is_ok_and(|s| s.success())
}

/// Where the head rests a while is taken to be straight ahead, slowly: the
/// AirPods' heading creeps (2.8°/min to the left, measured 12-30: it comes
/// from their gyro alone) and the listener's posture changes (the chair
/// turned, leaning back). A look elsewhere for a few seconds changes nothing.
const SETTLE: Duration = Duration::from_secs(8);
/// The head rests while it stays this close to where it settled
const SETTLE_DEG: f64 = 8.0;
/// Easing speed, slower within EASE_SOFT_DEG of the end (so it lands softly)
const EASE_DEG_S: f64 = 2.0;
const EASE_SOFT_DEG: f64 = 5.0;

/// The drift correction on top of the stream's straight ahead (the whole
/// turn: heading, pitch and roll)
#[derive(Clone, Copy)]
struct Drift {
    /// Where straight ahead has moved to, from the stream's own
    offset: [f64; 4],
    /// Where the head settled (it moves along as it eases), and since when
    rest: Option<([f64; 4], Instant)>,
}

impl Drift {
    fn new() -> Self {
        Drift { offset: IDENTITY, rest: None }
    }

    /// The head's turn from the corrected straight ahead, for the stream's
    /// `turn`. Eases only while `live` (motion coming in, no hold); otherwise
    /// the rest starts over. Returns how far off the head rests as easing
    /// starts (for the log).
    fn step(&mut self, turn: [f64; 4], live: bool, now: Instant, dt: f64) -> ([f64; 4], Option<f64>) {
        let mut started = None;
        if !live {
            self.rest = None;
        } else {
            match self.rest {
                Some((at, _)) if angle_between(at, turn) <= SETTLE_DEG => {}
                _ => self.rest = Some((turn, now)),
            }
            if let Some((at, since)) = self.rest
                && now.duration_since(since) >= SETTLE
            {
                let left = angle_between(self.offset, turn);
                if now.duration_since(since).as_secs_f64() - dt < SETTLE.as_secs_f64() {
                    started = Some(left);
                }
                let step = EASE_DEG_S * dt * (left / EASE_SOFT_DEG).min(1.0);
                self.offset = toward(self.offset, turn, step);
                self.rest = Some((toward(at, turn, step), since));
            }
        }
        (mul(conj(self.offset), turn), started)
    }

    fn pause(&mut self) {
        self.rest = None;
    }
}

/// What the hub asks of a running filter
#[derive(Clone, Copy, Default)]
struct Control {
    /// Head tracked (else fixed)
    tracked: bool,
    /// Counts manual centerings
    center: u32,
}

/// After this long holding the pose (the main AirPod out, no other taking
/// over), the sound glides to straight ahead, and following starts afresh
/// (straight ahead: where the head points then)
const LONG_HOLD: Duration = Duration::from_secs(30);

/// Spatial audio's hold on the head's stream: letting it go stops the
/// stream (unless clients use it) right away
struct Subscription {
    head: crate::headtracking::HeadTracker,
    rx: tokio::sync::watch::Receiver<Option<Motion>>,
}

impl Drop for Subscription {
    fn drop(&mut self) {
        let head = self.head.clone();
        // The receiver goes first, so the tracker sees it closed
        let (_, closed) = tokio::sync::watch::channel(None);
        drop(std::mem::replace(&mut self.rx, closed));
        // (Without a runtime, podsd is exiting: the stream is stopped anyway)
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn(async move { head.unsubscribe().await });
        }
    }
}

/// What spatial audio is doing (SpatialAudioState): "off" (not applied:
/// the mode is off, or the filter isn't running), "fixed", and while head
/// tracked: "following" the head, "holding" (the main AirPod is out; the
/// sound keeps its place until another takes over or it's back), "waiting"
/// (nothing plays here, the AirPods aren't worn or the audio is elsewhere;
/// the sound is straight ahead). The last three are head tracked's own.
pub const STATES: [&str; 5] = ["off", "fixed", "following", "holding", "waiting"];

async fn report(hub: &crate::hub::Hub, address: &str, state: &'static str) {
    hub.update(address, |s| s.spatial_state = state.to_string()).await;
}

/// Head tracked: follows the head while sound goes through the filter (and
/// the AirPods have the audio and are worn), glides back to straight ahead
/// otherwise. Each start of the head's stream is straight ahead; from there
/// it eases to where the head rests (Drift).
async fn track(hub: crate::hub::Hub, address: String, mut ctl: tokio::sync::watch::Receiver<Control>) -> std::convert::Infallible {
    let name = node_name(&address);
    let mut node: Option<u32> = None;
    let mut next_lookup = Instant::now();
    let mut sub: Option<Subscription> = None;
    let mut subscribed_at = Instant::now();
    // Asking again after a stall: when last, and how long until the next
    let mut nudged_at: Option<Instant> = None;
    let mut nudge_wait = STALL;
    let mut applied = IDENTITY;
    let mut playing_checks = 0u32;
    let mut idle_since: Option<Instant> = None;
    let mut retry_at: Option<Instant> = None;
    let mut centered = ctl.borrow().center;
    // Motion from before this is stale (a centering was asked for)
    let mut fresh_after: Option<Instant> = None;
    let mut hold_since: Option<Instant> = None;
    let mut long_hold = false;
    let mut reported: Option<&'static str> = None;
    let mut drift = Drift::new();
    let mut last_tick = Instant::now();
    let mut next_check = Instant::now();
    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        let now = Instant::now();
        let dt = now.duration_since(last_tick).as_secs_f64().min(0.1);
        last_tick = now;
        // The stream ended (not worn, the audio moved, the link dropped...):
        // the checks below start it again when they can
        if sub.as_ref().is_some_and(|s| s.rx.has_changed().is_err()) {
            sub = None;
            info!("{}: spatial audio: the head's motion stopped", address);
        }
        let control = *ctl.borrow_and_update();
        if now >= next_check {
            next_check = now + Duration::from_secs(1);
            let playing = control.tracked && {
                let name = name.clone();
                tokio::task::spawn_blocking(move || crate::media_controller::sink_running_sync(&name))
                    .await
                    .unwrap_or(false)
            };
            // Two checks in a row: not for a notification's ding
            playing_checks = if playing { playing_checks + 1 } else { 0 };
            if playing {
                idle_since = None;
            } else {
                idle_since.get_or_insert(now);
            }
            let ready = control.tracked
                && hub.state(&address).await.is_some_and(|s| s.connected && s.owns_audio && s.in_ear());
            let held = sub.is_some() && idle_since.is_none_or(|t| now.duration_since(t) < IDLE_HOLD);
            let want = ready && (playing_checks >= 2 || held);
            if want && sub.is_none() && retry_at.is_none_or(|t| now >= t) {
                if let Some(head) = hub.head(&address).await {
                    match head.subscribe().await {
                        Ok(rx) => {
                            sub = Some(Subscription { head, rx });
                            subscribed_at = now;
                            nudged_at = None;
                            nudge_wait = STALL;
                            fresh_after = None;
                            retry_at = None;
                            drift = Drift::new();
                            info!("{}: spatial audio follows the head (straight ahead: where it points now)", address);
                        }
                        Err(e) => {
                            warn!("{}: spatial audio: starting the head's motion failed: {}", address, e);
                            retry_at = Some(now + RETRY);
                        }
                    }
                }
            } else if !want && sub.take().is_some() {
                // The tracker stops the stream unless clients use it
                info!("{}: spatial audio stops following the head", address);
            }
            // The AirPods went quiet without a word (during a hold the
            // samples are podsd's to skip): ask them again, less and less often
            if let Some(s) = &sub {
                let last_motion = s.rx.borrow().map(|m| m.at).unwrap_or(subscribed_at);
                if nudged_at.is_some_and(|t| last_motion > t) {
                    info!("{}: spatial audio: head motion is back", address);
                    nudged_at = None;
                    nudge_wait = STALL;
                }
                let since = last_motion.max(nudged_at.unwrap_or(subscribed_at));
                if playing && !s.head.holding() && now.duration_since(since) > nudge_wait {
                    if nudged_at.is_none() {
                        warn!("{}: spatial audio: no head motion for {} s; asking again (then less often)", address, STALL.as_secs());
                    } else {
                        log::debug!("{}: spatial audio: still no head motion; asking again", address);
                    }
                    s.head.nudge().await;
                    nudged_at = Some(now);
                    nudge_wait = (nudge_wait * 2).min(STALL_MAX);
                }
            }
        }
        // The main AirPod out: hold; held long, straight ahead, and afresh
        // once it ends (a centering asked for now applies at its first sample)
        let holding = sub.as_ref().is_some_and(|s| s.head.holding());
        if holding {
            let since = *hold_since.get_or_insert(now);
            if !long_hold && now.duration_since(since) >= LONG_HOLD {
                long_hold = true;
                if let Some(s) = &sub {
                    s.head.center_spatial();
                }
                fresh_after = Some(now);
                drift = Drift::new();
                info!("{}: spatial audio: held {} s; straight ahead until the AirPods follow again", address, LONG_HOLD.as_secs());
            }
        } else {
            hold_since = None;
            long_hold = false;
        }
        if control.center != centered {
            centered = control.center;
            if let Some(s) = &sub
                && s.head.center_spatial()
            {
                fresh_after = Some(now);
                drift = Drift::new();
            }
        }
        // Following only while the head's motion comes in
        let moving = sub.as_ref().is_some_and(|s| {
            let last = s.rx.borrow().map(|m| m.at).unwrap_or(subscribed_at);
            now.duration_since(last) <= STALL
        });
        let target = if long_hold && holding {
            None
        } else {
            sub.as_ref()
                .and_then(|s| *s.rx.borrow())
                .filter(|m| fresh_after.is_none_or(|t| m.at > t))
                .map(|m| m.turn)
        };
        let target = match target {
            Some(turn) => {
                let (turn, started) = drift.step(turn, moving && !holding, now, dt);
                if let Some(off) = started.filter(|&off| off >= 2.0) {
                    log::debug!("{}: spatial audio: the head rests {:.0}° off straight ahead; easing it there", address, off);
                }
                Some(turn)
            }
            None => {
                drift.pause();
                None
            }
        };
        // Stale motion after a centering: stay put until the new straight
        // ahead's first sample
        let stale = target.is_none() && sub.is_some() && !(long_hold && holding);
        let next = match target {
            Some(turn) => turn,
            None if stale => applied,
            None => toward(applied, IDENTITY, GLIDE_DEG),
        };
        let delta = angle_between(applied, next);
        if delta >= STEP_DEG || (target.is_none() && delta > 0.0) {
            if node.is_none() && now >= next_lookup {
                next_lookup = now + Duration::from_secs(1);
                node = find_node(&name).await.map(|(id, _)| id);
            }
            if let Some(id) = node
                && apply(id, next).await
            {
                applied = next;
            }
        }
        let state = match () {
            _ if !control.tracked => "fixed",
            _ if holding => "holding",
            _ if moving => "following",
            _ => "waiting",
        };
        if reported != Some(state) {
            reported = Some(state);
            report(&hub, &address, state).await;
        }
    }
}

/// How many times a filter that stopped by itself is started again
const RESTARTS: u32 = 3;

/// The running filter for one pair of AirPods
pub struct Runner {
    pub model: &'static str,
    ctl: tokio::sync::watch::Sender<Control>,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    task: tokio::task::JoinHandle<()>,
}

impl Runner {
    /// `tracked`: head tracked, else fixed
    pub fn start(address: &str, model: HeadModel, hub: crate::hub::Hub, tracked: bool) -> Runner {
        let (stop, mut stopped) = tokio::sync::oneshot::channel::<()>();
        let (ctl, ctl_rx) = tokio::sync::watch::channel(Control { tracked, center: 0 });
        let address = address.to_string();
        let name = model.name;
        let task = tokio::spawn(async move {
            let conf = match prepare(&address, &model) {
                Ok(conf) => conf,
                Err(e) => {
                    warn!("{}: spatial audio: writing its files failed: {}", address, e);
                    report(&hub, &address, "off").await;
                    return;
                }
            };
            for attempt in 0..=RESTARTS {
                let mut child = match spawn(&conf) {
                    Ok(child) => child,
                    Err(e) => {
                        warn!("{}: spatial audio: starting PipeWire's filter failed: {}", address, e);
                        report(&hub, &address, "off").await;
                        return;
                    }
                };
                if attempt == 0 {
                    info!("{}: spatial audio on ({})", address, model.name);
                }
                let ended = tokio::select! {
                    status = child.wait() => Some(status),
                    _ = &mut stopped => None,
                    never = track(hub.clone(), address.clone(), ctl_rx.clone()) => match never {},
                };
                match ended {
                    None => {
                        let disabled = move_apps_off(&node_name(&address)).await;
                        terminate(&mut child).await;
                        // PipeWire reuses ids: the entry would disable whatever gets this one
                        if let Some(id) = disabled {
                            set_disabled(id, None).await;
                        }
                        info!("{}: spatial audio off", address);
                        return;
                    }
                    Some(status) => {
                        let status = status.map(|s| s.to_string()).unwrap_or_else(|e| e.to_string());
                        if attempt == RESTARTS {
                            warn!("{}: spatial audio's filter stopped ({}); giving up", address, status);
                            report(&hub, &address, "off").await;
                            return;
                        }
                        warn!("{}: spatial audio's filter stopped ({}); starting it again", address, status);
                    }
                }
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(2)) => {}
                    _ = &mut stopped => return,
                }
            }
        });
        Runner { model: name, ctl, stop: Some(stop), task }
    }

    /// Head tracked or fixed, without restarting the filter
    pub fn set_tracked(&self, tracked: bool) {
        self.ctl.send_if_modified(|c| std::mem::replace(&mut c.tracked, tracked) != tracked);
    }

    /// Straight ahead is where the head points now (head tracked)
    pub fn center(&self) {
        self.ctl.send_modify(|c| c.center = c.center.wrapping_add(1));
    }

    pub async fn stop(mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        // Moving the apps off (up to ~2.5 s), then the process (up to 2 s)
        let _ = tokio::time::timeout(Duration::from_secs(6), &mut self.task).await;
    }
}

impl Drop for Runner {
    /// Dropped without stop(): the filter goes with the task (kill_on_drop)
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Filters a podsd before this one left running (it couldn't have, short of
/// the kernel not delivering the parent-death signal; cheap to make sure)
pub fn stop_leftovers() {
    let Ok(dir) = runtime_dir() else {
        return;
    };
    let dir = dir.to_string_lossy().to_string();
    let Ok(procs) = std::fs::read_dir("/proc") else {
        return;
    };
    for p in procs.flatten() {
        let Ok(pid) = p.file_name().to_string_lossy().parse::<i32>() else {
            continue;
        };
        let Ok(cmdline) = std::fs::read(p.path().join("cmdline")) else {
            continue;
        };
        let args: Vec<String> = cmdline
            .split(|b| *b == 0)
            .map(|a| String::from_utf8_lossy(a).to_string())
            .collect();
        if args.len() >= 3 && args[0].ends_with("pipewire") && args[1] == "-c" && args[2].starts_with(&dir) {
            info!("Stopping a spatial audio filter left running ({})", pid);
            unsafe {
                libc::kill(pid, libc::SIGTERM);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sources_are_the_experiments() {
        let s = sources();
        let at = |n: &str| s.iter().find(|x| x.node == n).map(|x| (x.azimuth, x.elevation)).unwrap();
        assert_eq!(s.len(), 10);
        assert_eq!(at("spL"), (30.0, 0.0));
        assert_eq!(at("spR"), (330.0, 0.0));
        // The right speaker's reflections mirror the left's
        assert_eq!(at("rL0"), (30.0, -30.0));
        assert_eq!(at("rR0"), (330.0, -30.0));
        assert_eq!(at("rL2"), (80.0, 0.0));
        assert_eq!(at("rR2"), (280.0, 0.0));
        assert_eq!(at("rL3"), (290.0, 0.0));
        assert_eq!(at("rR3"), (70.0, 0.0));
    }

    #[test]
    fn the_config_is_a_smart_filter_for_these_airpods_only() {
        let files = Files {
            eq: "/run/eq-ku100.wav".into(),
            reverb_left: "/run/reverb-left.wav".into(),
            reverb_right: "/run/reverb-right.wav".into(),
        };
        let c = config("AA:BB:CC:DD:EE:FF", Path::new("/hrtf.sofa"), &files);
        assert!(c.contains("filter.smart = true"));
        assert!(c.contains(r#"api.bluez5.address = "AA:BB:CC:DD:EE:FF" api.bluez5.profile = "a2dp-sink""#));
        assert!(c.contains("node.name      = \"podsd_spatial_AA_BB_CC_DD_EE_FF\""));
        // WirePlumber places it: no fixed target
        assert!(!c.contains("target.object"));
        // 10 spatializers, 8 delays, 4 biquads per ear, all linked
        assert_eq!(c.matches("label = spatializer").count(), 10);
        assert_eq!(c.matches("label = delay").count(), 8);
        assert_eq!(c.matches("label = bq_").count(), 8);
        assert_eq!(c.matches("{ output = ").count(), 60);
        // The reflections' levels, as measured with
        assert!(c.contains(r#""Gain 1" = 0.3162 "Gain 2" = 0.4467 "Gain 3" = 0.5012 "Gain 4" = 0.3548"#));
        assert!(c.contains(r#""Delay (s)" = 0.011"#));
        assert!(c.contains(r#"name = rR3 config = { filename = "/hrtf.sofa" } control = { "Azimuth" = 70.0"#));
    }

    #[test]
    fn the_data_files_are_48k_float_wavs() {
        for (data, samples) in [(EQ_KU100, 2048), (EQ_KEMAR, 2048), (REVERB_LEFT, 29663), (REVERB_RIGHT, 29663)] {
            assert_eq!(&data[0..4], b"RIFF");
            assert_eq!(&data[8..12], b"WAVE");
            let u16_at = |i: usize| u16::from_le_bytes([data[i], data[i + 1]]);
            let u32_at = |i: usize| u32::from_le_bytes(data[i..i + 4].try_into().unwrap());
            assert_eq!(u16_at(20), 3, "IEEE float");
            assert_eq!(u16_at(22), 1, "mono");
            assert_eq!(u32_at(24), 48000);
            // RIFF, fmt, fact and data headers: 56 bytes
            assert_eq!(data.len(), 56 + samples * 4);
        }
    }

    fn close(a: (f64, f64), b: (f64, f64)) -> bool {
        let daz = ((a.0 - b.0 + 540.0) % 360.0 - 180.0).abs();
        daz < 0.11 && (a.1 - b.1).abs() < 0.11
    }

    fn about(axis: [f64; 3], deg: f64) -> [f64; 4] {
        let h = deg.to_radians() / 2.0;
        [h.cos(), axis[0] * h.sin(), axis[1] * h.sin(), axis[2] * h.sin()]
    }

    #[test]
    fn sources_stay_put_as_the_head_turns() {
        // Straight ahead: unchanged
        assert!(close(direction(IDENTITY, 30.0, 0.0), (30.0, 0.0)));
        assert!(close(direction(IDENTITY, 330.0, -30.0), (330.0, -30.0)));
        // Turned 90° left (yaw left positive): the left speaker 60° to the
        // right, the right one 120° to the right (behind)
        let left = about([0.0, 0.0, 1.0], 90.0);
        assert!(close(direction(left, 30.0, 0.0), (300.0, 0.0)));
        assert!(close(direction(left, 330.0, 0.0), (240.0, 0.0)));
        // Looking up 20° (nose up: about +y by -20°): what was level is below
        let up = about([0.0, 1.0, 0.0], -20.0);
        assert!(close(direction(up, 0.0, 0.0), (0.0, -20.0)));
        assert!(close(direction(up, 0.0, 40.0), (0.0, 20.0)));
        // Head tilted toward the right shoulder (about +x, the left ear up):
        // a source to the left is now below the ears' level, one to the
        // right above it
        let tilt = about([1.0, 0.0, 0.0], 30.0);
        assert!(close(direction(tilt, 90.0, 0.0), (90.0, -30.0)));
        assert!(close(direction(tilt, 270.0, 0.0), (270.0, 30.0)));
    }

    /// The head held at `turn` for `secs` seconds, at 30 updates a second
    fn rest(d: &mut Drift, now: &mut Instant, turn: [f64; 4], secs: f64) -> [f64; 4] {
        let mut out = IDENTITY;
        for _ in 0..(secs * 30.0) as usize {
            *now += Duration::from_millis(33);
            out = d.step(turn, true, *now, 0.033).0;
        }
        out
    }

    #[test]
    fn drift_eases_only_where_the_head_rests() {
        let up = [0.0, 0.0, 1.0];
        let mut now = Instant::now();
        // A look aside for 5 s, then back: nothing moves
        let mut d = Drift::new();
        rest(&mut d, &mut now, about(up, 30.0), 5.0);
        assert!(angle_between(rest(&mut d, &mut now, IDENTITY, 5.0), IDENTITY) < 0.01);
        // Turned 30° for good: straight ahead follows, softly, within ~25 s
        let mut d = Drift::new();
        let off = |d: &mut Drift, now: &mut Instant, secs| angle_between(rest(d, now, about(up, 30.0), secs), IDENTITY);
        assert!((off(&mut d, &mut now, 8.0) - 30.0).abs() < 0.1, "nothing before 8 s");
        let after_10 = off(&mut d, &mut now, 10.0);
        assert!((8.0..13.0).contains(&after_10), "2°/s: {after_10}");
        assert!(off(&mut d, &mut now, 10.0) < 1.5);
        // Moving away mid-ease stops it, until the head rests again
        let mut d = Drift::new();
        rest(&mut d, &mut now, about(up, 30.0), 12.0);
        let eased = angle_between(d.offset, IDENTITY);
        rest(&mut d, &mut now, about(up, 60.0), 7.0);
        assert!((angle_between(d.offset, IDENTITY) - eased).abs() < 0.01);
        // Not live (a hold, no motion): no easing
        let mut d = Drift::new();
        for _ in 0..600 {
            now += Duration::from_millis(33);
            d.step(about(up, 30.0), false, now, 0.033);
        }
        assert_eq!(d.offset, IDENTITY);
    }

    #[test]
    fn drift_keeps_up_with_the_airpods_creep() {
        // Still, facing the screen, the heading creeping 2.8°/min (12-30) for
        // 30 min, with a tilt down at the screen: stays within a degree
        let mut d = Drift::new();
        let mut now = Instant::now();
        let mut worst: f64 = 0.0;
        for i in 0..(30 * 60 * 30) {
            now += Duration::from_millis(33);
            let yaw = 2.8 / 60.0 * i as f64 * 0.033;
            let turn = mul(about([0.0, 0.0, 1.0], yaw), about([0.0, 1.0, 0.0], 5.0));
            let out = d.step(turn, true, now, 0.033).0;
            if i > 30 * 30 {
                worst = worst.max(angle_between(out, IDENTITY));
            }
        }
        assert!(worst < 1.0, "{worst}");
    }

    #[test]
    fn the_glide_and_the_threshold() {
        let left = about([0.0, 0.0, 1.0], 40.0);
        assert!((angle_between(IDENTITY, left) - 40.0).abs() < 1e-9);
        let step = toward(left, IDENTITY, GLIDE_DEG);
        assert!((angle_between(left, step) - GLIDE_DEG).abs() < 1e-6);
        assert!((angle_between(step, IDENTITY) - 34.0).abs() < 1e-6);
        assert_eq!(toward(about([0.0, 0.0, 1.0], 3.0), IDENTITY, GLIDE_DEG), IDENTITY);
        // q and -q are the same turn
        assert!(angle_between(left, left.map(|v| -v)) < 1e-6);
        let c = controls(left);
        assert!(c.contains(r#""spL:Azimuth" 350.0 "spL:Elevation" 0.0"#), "{c}");
        assert_eq!(c.matches("Azimuth").count(), 10);
    }

    #[test]
    fn wireplumbers_version_is_read() {
        let out = "wireplumber\nCompiled with libwireplumber 0.5.21\nLinked with libwireplumber 0.5.21\n";
        assert_eq!(wireplumber_version(out), Some((0, 5)));
        assert_eq!(wireplumber_version("Linked with libwireplumber 0.4.17"), Some((0, 4)));
        assert_eq!(wireplumber_version("nonsense"), None);
    }
}
