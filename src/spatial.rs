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
//! The tone corrections (data/spatial) were measured for exactly this graph:
//! the head models, the room and the bass crossover below go with them.

use log::{info, warn};
use std::path::{Path, PathBuf};
use std::time::Duration;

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

/// How many times a filter that stopped by itself is started again
const RESTARTS: u32 = 3;

/// The running filter for one pair of AirPods
pub struct Runner {
    pub model: &'static str,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    task: tokio::task::JoinHandle<()>,
}

impl Runner {
    pub fn start(address: &str, model: HeadModel) -> Runner {
        let (stop, mut stopped) = tokio::sync::oneshot::channel::<()>();
        let address = address.to_string();
        let name = model.name;
        let task = tokio::spawn(async move {
            let conf = match prepare(&address, &model) {
                Ok(conf) => conf,
                Err(e) => {
                    warn!("{}: spatial audio: writing its files failed: {}", address, e);
                    return;
                }
            };
            for attempt in 0..=RESTARTS {
                let mut child = match spawn(&conf) {
                    Ok(child) => child,
                    Err(e) => {
                        warn!("{}: spatial audio: starting PipeWire's filter failed: {}", address, e);
                        return;
                    }
                };
                if attempt == 0 {
                    info!("{}: spatial audio on ({})", address, model.name);
                }
                let ended = tokio::select! {
                    status = child.wait() => Some(status),
                    _ = &mut stopped => None,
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
        Runner { model: name, stop: Some(stop), task }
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

    #[test]
    fn wireplumbers_version_is_read() {
        let out = "wireplumber\nCompiled with libwireplumber 0.5.21\nLinked with libwireplumber 0.5.21\n";
        assert_eq!(wireplumber_version(out), Some((0, 5)));
        assert_eq!(wireplumber_version("Linked with libwireplumber 0.4.17"), Some((0, 4)));
        assert_eq!(wireplumber_version("nonsense"), None);
    }
}
