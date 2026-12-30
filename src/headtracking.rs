//! Head tracking: the AirPods' head motion (SensorDataWX service 16,
//! "devmotion6") streamed to clients as JSON lines, and to spatial audio
//! (`subscribe`), each with its own straight ahead.
//!
//! The AirPods carry it in AACP opcode `0x17` messages addressed to
//! `0x100000`, with a protobuf body: we ask with `f1` seq, `f8{f1 service,
//! f2 2, f3 01 + u32 interval µs}` (interval 0 stops); samples come as `f7{f1
//! service, f3 <58-byte block>}`, several to a message at times. The block
//! (MousePods' layout, checked on AirPods Pro 3): [1..9] timestamp (ns),
//! [11] motion state, [20..26] the vector part of the orientation quaternion
//! (Q15), [26..32] gyro (~0.122 °/s per unit).
//!
//! Only the device that has the audio can start the stream; it ends by
//! itself when the audio moves away or the link drops, but not when podsd
//! dies, so podsd stops it at every session start.

use crate::bluetooth::aacp::AACPManager;
use crate::hub::Hub;
use log::{debug, info, warn};
use std::io::Write;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};

/// The head motion service
pub const DEVMOTION: u8 = 16;
/// What podsd asks for: a sample every 10 ms
const INTERVAL_US: u32 = 10_000;
/// The ear sensor reports the main AirPod out about 1.2 s after it starts
/// moving (12-20): the head's pose is taken from this long before the report
const EAR_LAG: std::time::Duration = std::time::Duration::from_millis(1600);
/// Poses kept for that
const HISTORY: std::time::Duration = std::time::Duration::from_secs(3);
/// How long the audio may be away before a stream counts as ended
const AUDIO_GRACE: std::time::Duration = std::time::Duration::from_secs(2);
/// Undelivered output kept per client; beyond it, samples are skipped
const OUT_CAP: usize = 64 * 1024;

/// The message asking `service` for a sample every `interval_us` (0 stops),
/// from the opcode on (the AACP header is added when sending)
pub fn request(seq: u32, service: u8, interval_us: u32) -> Vec<u8> {
    let mut body = vec![0x08];
    let mut v = seq;
    while v >= 0x80 {
        body.push((v as u8 & 0x7f) | 0x80);
        v >>= 7;
    }
    body.push(v as u8);
    body.extend_from_slice(&[0x42, 0x0B, 0x08, service, 0x10, 0x02, 0x1A, 0x05, 0x01]);
    body.extend_from_slice(&interval_us.to_le_bytes());
    let mut packet = vec![0x17, 0x00, 0x00, 0x00, 0x10, 0x00, body.len() as u8, 0x00];
    packet.extend_from_slice(&body);
    packet
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sample {
    /// The AirPods' clock, ns
    pub t_ns: u64,
    pub state: u8,
    /// w, x, y, z
    pub quat: [f64; 4],
    /// °/s
    pub gyro: [f64; 3],
    /// How hard the head moves: the size of the acceleration with gravity
    /// taken out, g (the vector is in the bud's own axes, which differ
    /// between the buds and with fit, so only its size is used)
    pub accel: f64,
    /// How much the head moves, one number
    pub energy: f32,
    /// The same acceleration as reported, in the bud's own axes (g; the
    /// AirPods give it the other way round from the head's movement)
    pub accel_raw: [f64; 3],
}

fn varint(b: &[u8], i: &mut usize) -> Option<u64> {
    let mut v = 0u64;
    for shift in (0..64).step_by(7) {
        let c = *b.get(*i)?;
        *i += 1;
        v |= ((c & 0x7f) as u64) << shift;
        if c < 0x80 {
            return Some(v);
        }
    }
    None
}

/// Each (field, bytes) of a protobuf message's length-delimited fields; None
/// if it doesn't parse
fn fields(b: &[u8]) -> Option<Vec<(u64, &[u8])>> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let key = varint(b, &mut i)?;
        match key & 7 {
            0 => {
                varint(b, &mut i)?;
            }
            2 => {
                let len = varint(b, &mut i)? as usize;
                out.push((key >> 3, b.get(i..i + len)?));
                i += len;
            }
            5 => i += 4,
            1 => i += 8,
            _ => return None,
        }
    }
    Some(out)
}

fn varint_field(b: &[u8], field: u64) -> Option<u64> {
    let mut i = 0;
    while i < b.len() {
        let key = varint(b, &mut i)?;
        match key & 7 {
            0 => {
                let v = varint(b, &mut i)?;
                if key >> 3 == field {
                    return Some(v);
                }
            }
            2 => i += varint(b, &mut i)? as usize,
            5 => i += 4,
            1 => i += 8,
            _ => return None,
        }
    }
    None
}

fn block(b: &[u8]) -> Option<Sample> {
    if b.len() != 58 || b[0] != 0x01 {
        return None;
    }
    let i16_at = |o: usize| i16::from_le_bytes([b[o], b[o + 1]]) as f64;
    let (x, y, z) = (i16_at(20) / 32768.0, i16_at(22) / 32768.0, i16_at(24) / 32768.0);
    let w = (1.0 - x * x - y * y - z * z).max(0.0).sqrt();
    Some(Sample {
        t_ns: u64::from_le_bytes(b[1..9].try_into().ok()?),
        state: b[11],
        quat: [w, x, y, z],
        gyro: [i16_at(26) * 0.122, i16_at(28) * 0.122, i16_at(30) * 0.122],
        // ~1000 per g ([44..50], gravity, read 1.00 g at rest, 12-20)
        accel: (i16_at(38).powi(2) + i16_at(40).powi(2) + i16_at(42).powi(2)).sqrt() / 1000.0,
        energy: f32::from_le_bytes(b[50..54].try_into().ok()?),
        accel_raw: [i16_at(38) / 1000.0, i16_at(40) / 1000.0, i16_at(42) / 1000.0],
    })
}

/// Whether an AACP packet is the AirPods announcing the head motion service:
/// at connect, and again when the main AirPod changes, which cancels a stream
/// (MousePods: re-ask after each announcement)
pub fn announces(packet: &[u8]) -> bool {
    let Some(body) = packet.get(12..) else {
        return false;
    };
    if packet[4] != 0x17 || packet[6..10] != [0x00, 0x00, 0x10, 0x00] {
        return false;
    }
    fields(body).is_some_and(|top| {
        top.iter()
            .any(|(f, msg)| *f == 5 && varint_field(msg, 1) == Some(DEVMOTION as u64))
    })
}

/// The motion samples in an AACP packet (header and opcode included), none
/// for any other `0x17` message
pub fn parse(packet: &[u8]) -> Vec<Sample> {
    let Some(body) = packet.get(12..) else {
        return Vec::new();
    };
    if packet[4] != 0x17 || packet[6..10] != [0x00, 0x00, 0x10, 0x00] {
        return Vec::new();
    }
    let Some(top) = fields(body) else {
        return Vec::new();
    };
    top.into_iter()
        .filter(|(f, _)| *f == 7)
        .filter_map(|(_, msg)| {
            if varint_field(msg, 1)? != DEVMOTION as u64 {
                return None;
            }
            let data = fields(msg)?.into_iter().find(|(f, _)| *f == 3)?.1;
            block(data)
        })
        .collect()
}

/// Yaw (about the vertical), pitch, roll of a quaternion, in degrees
fn angles([w, x, y, z]: [f64; 4]) -> [f64; 3] {
    let yaw = (2.0 * (w * z + x * y)).atan2(1.0 - 2.0 * (y * y + z * z));
    let pitch = (2.0 * (w * y - z * x)).clamp(-1.0, 1.0).asin();
    let roll = (2.0 * (w * x + y * z)).atan2(1.0 - 2.0 * (x * x + y * y));
    [yaw.to_degrees(), pitch.to_degrees(), roll.to_degrees()]
}

/// a × b
pub fn mul([aw, ax, ay, az]: [f64; 4], [bw, bx, by, bz]: [f64; 4]) -> [f64; 4] {
    [
        aw * bw - ax * bx - ay * by - az * bz,
        aw * bx + ax * bw + ay * bz - az * by,
        aw * by - ax * bz + ay * bw + az * bx,
        aw * bz + ax * by - ay * bx + az * bw,
    ]
}

pub fn conj([w, x, y, z]: [f64; 4]) -> [f64; 4] {
    [w, -x, -y, -z]
}

/// A turn about the vertical
fn about_z(deg: f64) -> [f64; 4] {
    let h = deg.to_radians() / 2.0;
    [h.cos(), 0.0, 0.0, h.sin()]
}

/// Straight ahead: the orientation then, and its heading
#[derive(Clone, Copy)]
struct Center {
    quat: [f64; 4],
    heading: f64,
}

/// Where the head faces along the streaming bud's sensor: the right AirPod
/// is the left one's mirror image, so it faces the other way (with the right
/// one streaming, pitch and roll read reversed otherwise, 12-20)
fn facing(right: bool) -> f64 {
    if right { 180.0 } else { 0.0 }
}

impl Center {
    fn at(quat: [f64; 4], right: bool) -> Self {
        Center { quat, heading: angles(quat)[0] + facing(right) }
    }

    /// A new bud taking over mid-stream: the center that makes `quat` read as
    /// `turn`, the head's last turn from the old bud (taking the head to have
    /// held still over the handover). Pitch and roll carry over exactly (both
    /// buds measure them against gravity); yaw, by that assumption.
    fn carried(quat: [f64; 4], turn: [f64; 4], right: bool) -> Self {
        let mut heading = angles(quat)[0] + facing(right);
        let mut center = Center { quat, heading };
        for _ in 0..10 {
            let q = mul(mul(mul(about_z(heading), conj(turn)), about_z(-heading)), quat);
            center = Center { quat: q, heading };
            heading = angles(q)[0] + facing(right);
        }
        center
    }

    /// The head's turn since straight ahead, in the head's own frame. The
    /// buds' sensor sits at an angle (roll about -110° on AirPods Pro 3), so
    /// subtracting angles would mix them: take the rotation since the center
    /// (world frame), then turn the world so its x points where the head
    /// faced. Angles: yaw left positive, pitch up positive, roll toward the
    /// right shoulder positive (checked by cues 12-20).
    fn relative(&self, quat: [f64; 4]) -> ([f64; 4], [f64; 3]) {
        let since = mul(quat, conj(self.quat));
        let q = mul(mul(about_z(-self.heading), since), about_z(self.heading));
        let [yaw, pitch, roll] = angles(q);
        (q, [yaw, -pitch, roll])
    }
}

/// v turned by q
pub fn rotate(q: [f64; 4], [x, y, z]: [f64; 3]) -> [f64; 3] {
    let [_, a, b, c] = mul(mul(q, [0.0, x, y, z]), conj(q));
    [a, b, c]
}

impl Center {
    /// The head's acceleration in its own frame: forward, left, up (g). The
    /// orientation turns the bud's axes into the world's, whose z is up
    /// (gravity turned that way reads (0, 0, -1), 12-20); the center's
    /// heading and the head's turn since then give the head's directions.
    /// The AirPods report acceleration the other way round from the motion
    /// (leaning forward read negative first, with either bud main): flipped.
    fn accel_head(&self, s: &Sample, turn: [f64; 4]) -> [f64; 3] {
        let world = rotate(s.quat, s.accel_raw);
        let level = rotate(about_z(-self.heading), world);
        rotate(conj(turn), level).map(|v| -v)
    }
}

/// The first samples after a start carry no orientation
fn blank(s: &Sample) -> bool {
    s.quat[1] == 0.0 && s.quat[2] == 0.0 && s.quat[3] == 0.0
}

fn state_name(state: u8) -> String {
    match state {
        0x43 => "still".into(),
        0x83 => "small-motion".into(),
        0x03 => "moving".into(),
        other => format!("{other:#04x}"),
    }
}

/// One sample as a JSON line: `q` and the angles relative to the center, `t`
/// in ms since `start_ns`
fn line(s: &Sample, q: [f64; 4], [yaw, pitch, roll]: [f64; 3], accel_head: [f64; 3], start_ns: u64) -> String {
    let r = |v: f64| (v * 100.0).round() / 100.0;
    serde_json::json!({
        "kind": "sample",
        "t": s.t_ns.saturating_sub(start_ns) / 1_000_000,
        "yaw": r(yaw),
        "pitch": r(pitch),
        "roll": r(roll),
        "quat": q.map(|v| (v * 10000.0).round() / 10000.0),
        "gyro": s.gyro.map(r),
        "accel": (s.accel * 1000.0).round() / 1000.0,
        "energy": (s.energy as f64 * 1000.0).round() / 1000.0,
        "state": state_name(s.state),
        "accelHead": accel_head.map(|v| (v * 1000.0).round() / 1000.0),
    })
    .to_string()
        + "\n"
}

struct Client {
    stream: UnixStream,
    /// Samples at most this often (ns); 0: every one
    every_ns: u64,
    last_ns: Option<u64>,
    out: Vec<u8>,
}

impl Client {
    /// Queues a line and writes what the client takes now; false once it's gone
    fn send(&mut self, line: &[u8]) -> bool {
        if self.out.len() + line.len() <= OUT_CAP {
            self.out.extend_from_slice(line);
        }
        while !self.out.is_empty() {
            match self.stream.write(&self.out) {
                Ok(0) => return false,
                Ok(n) => {
                    self.out.drain(..n);
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(_) => return false,
            }
        }
        true
    }
}

/// One "straight ahead" and the head's turn from it. Clients share one;
/// spatial audio has its own, so neither one's centering moves the other's.
#[derive(Default)]
struct Frame {
    /// The next sample becomes straight ahead
    recenter: bool,
    center: Option<Center>,
    /// The head's last turn from straight ahead
    last_turn: Option<[f64; 4]>,
    /// Recent turns, to find the head's pose from before the main AirPod
    /// started coming out
    history: std::collections::VecDeque<(std::time::Instant, [f64; 4])>,
}

impl Frame {
    fn reset(&mut self) {
        *self = Frame { recenter: true, ..Default::default() };
    }

    /// The center for this sample (carried over to a new bud on a handoff),
    /// and the head's turn from it
    fn step(&mut self, quat: [f64; 4], handoff: bool, right: bool) -> (Center, [f64; 4], [f64; 3]) {
        // A centering asked for during a hold is newer than the pose a
        // handoff would carry over: it wins
        if self.recenter || self.center.is_none() {
            self.center = Some(Center::at(quat, right));
            self.recenter = false;
        } else if handoff {
            self.center = Some(match self.last_turn {
                Some(turn) => Center::carried(quat, turn, right),
                None => Center::at(quat, right),
            });
        }
        let center = self.center.expect("set above");
        let (q, angles) = center.relative(quat);
        self.last_turn = Some(q);
        let now = std::time::Instant::now();
        self.history.push_back((now, q));
        while self.history.front().is_some_and(|(t, _)| now.duration_since(*t) > HISTORY) {
            self.history.pop_front();
        }
        (center, q, angles)
    }

    fn center_due(&self) -> bool {
        self.recenter || self.center.is_none()
    }

    /// The pose from before the main AirPod started coming out (`now`)
    fn hold(&mut self, now: std::time::Instant) {
        let before = self
            .history
            .iter()
            .rev()
            .find(|(t, _)| now.duration_since(*t) >= EAR_LAG)
            .or(self.history.front())
            .map(|(_, q)| *q);
        if before.is_some() {
            self.last_turn = before;
        }
    }
}

/// The head's turn from spatial audio's straight ahead, as of `at`
#[derive(Clone, Copy, Debug)]
pub struct Motion {
    /// w, x, y, z in the head's frame (x forward, y left, z up)
    pub turn: [f64; 4],
    pub at: std::time::Instant,
}

#[derive(Default)]
struct Inner {
    clients: Vec<Client>,
    running: bool,
    /// The clients' straight ahead
    apps: Frame,
    /// Spatial audio's subscription (subscribe) and its straight ahead
    spatial: Option<tokio::sync::watch::Sender<Option<Motion>>>,
    spatial_frame: Frame,
    /// The right AirPod streams (PrimaryBud), as of the last center
    right: bool,
    /// The next sample comes from a new bud: carry the pose over
    handoff: bool,
    /// A sample came since the stream started (an announcement before the
    /// first one is the AirPods setting the stream up, not a handoff)
    sampled: bool,
    /// The main AirPod is out of its ear: its samples are a hand's, not the
    /// head's, so none go out until the next one takes over
    frozen: Option<std::time::Instant>,
    start_ns: Option<u64>,
    seq: u32,
    /// When a stream nobody asked for was last stopped
    stray_stop: Option<std::time::Instant>,
}

/// One session's head tracking: the AirPods' stream runs while a client
/// holds a descriptor from `open`, or spatial audio a subscription
#[derive(Clone)]
pub struct HeadTracker {
    inner: Arc<Mutex<Inner>>,
    aacp: AACPManager,
    hub: Hub,
    address: String,
}

impl HeadTracker {
    pub fn new(hub: Hub, address: String, aacp: AACPManager) -> Self {
        HeadTracker { inner: Arc::default(), aacp, hub, address }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    async fn ask(&self, interval_us: u32) -> bool {
        let seq = {
            let mut inner = self.lock();
            inner.seq = inner.seq.wrapping_add(1);
            inner.seq
        };
        match self.aacp.send_data(&request(seq, DEVMOTION, interval_us)).await {
            Ok(()) => true,
            Err(e) => {
                warn!("{}: head tracking request failed: {}", self.address, e);
                false
            }
        }
    }

    /// A leftover stream from a podsd that died (it outlives the channel)
    pub async fn stop_leftover(&self) {
        self.ask(0).await;
    }

    async fn set_running(&self, running: bool) {
        self.lock().running = running;
        self.hub.update(&self.address, |s| s.head_tracking = running).await;
    }

    /// Starts the AirPods' stream with everything fresh
    async fn start(&self) -> std::io::Result<()> {
        {
            let mut inner = self.lock();
            inner.apps.reset();
            inner.spatial_frame.reset();
            inner.handoff = false;
            inner.sampled = false;
            inner.frozen = None;
            inner.start_ns = None;
        }
        if !self.ask(INTERVAL_US).await {
            let mut inner = self.lock();
            inner.clients.clear();
            inner.spatial = None;
            return Err(std::io::Error::other("sending to the AirPods failed"));
        }
        info!("{}: head tracking started", self.address);
        self.set_running(true).await;
        Ok(())
    }

    /// Spatial audio's subscription: the head's turn from its own straight
    /// ahead, which is where the head points at the next sample. The stream
    /// runs while it holds the receiver (or clients are connected); the
    /// sender drops as the stream ends.
    pub async fn subscribe(&self) -> std::io::Result<tokio::sync::watch::Receiver<Option<Motion>>> {
        let (tx, rx) = tokio::sync::watch::channel(None);
        let start = {
            let mut inner = self.lock();
            inner.spatial = Some(tx);
            inner.spatial_frame.reset();
            !inner.running
        };
        if start {
            self.start().await?;
        }
        Ok(rx)
    }

    /// Spatial audio let its subscription go: without clients the stream
    /// stops now, not at the next sample (none may come: the AirPods can
    /// stop sending without a word, 12-24). A newer subscription is kept.
    pub async fn unsubscribe(&self) {
        let stop = {
            let mut inner = self.lock();
            if inner.spatial.as_ref().is_some_and(|tx| tx.is_closed()) {
                inner.spatial = None;
            }
            inner.running && inner.spatial.is_none() && inner.clients.is_empty()
        };
        if stop {
            self.lock().stray_stop = Some(std::time::Instant::now());
            self.ask(0).await;
            info!("{}: head tracking stopped: no clients left", self.address);
            self.set_running(false).await;
        }
    }

    /// Asks the AirPods for the stream again (it went quiet without a word)
    pub async fn nudge(&self) {
        if self.lock().running {
            self.ask(INTERVAL_US).await;
        }
    }

    /// Spatial audio's straight ahead is wherever the head is at the next
    /// sample. False if it isn't subscribed.
    pub fn center_spatial(&self) -> bool {
        let mut inner = self.lock();
        let on = inner.running && inner.spatial.is_some();
        if on {
            inner.spatial_frame.recenter = true;
        }
        on
    }

    /// A new client: the descriptor it reads samples from, at most `rate` a
    /// second (0: all). Starts the AirPods' stream for the first one.
    pub async fn open(&self, rate: u32) -> std::io::Result<std::os::fd::OwnedFd> {
        let (ours, theirs) = UnixStream::pair()?;
        ours.set_nonblocking(true)?;
        theirs.shutdown(std::net::Shutdown::Write)?;
        let start = {
            let mut inner = self.lock();
            // The first client while spatial audio alone runs the stream:
            // straight ahead and `t` start now for it, as with a new stream
            if inner.running && inner.clients.is_empty() {
                inner.apps.reset();
                inner.start_ns = None;
            }
            inner.clients.push(Client {
                stream: ours,
                every_ns: if rate == 0 { 0 } else { 1_000_000_000 / rate as u64 },
                last_ns: None,
                out: Vec::new(),
            });
            !inner.running
        };
        if start {
            self.start().await?;
        }
        Ok(theirs.into())
    }

    /// Straight ahead is wherever the head is at the next sample. False if
    /// nothing is running.
    pub fn center(&self) -> bool {
        let mut inner = self.lock();
        inner.apps.recenter = inner.running;
        inner.running
    }

    pub async fn on_samples(&self, samples: Vec<Sample>) {
        // A stream nobody here asked for (a stop got lost): stop it, asking
        // again at most every 2 s
        let stray = {
            let mut inner = self.lock();
            if inner.running {
                None
            } else {
                let due = inner.stray_stop.is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(2));
                if due {
                    inner.stray_stop = Some(std::time::Instant::now());
                }
                Some(due)
            }
        };
        if let Some(due) = stray {
            if due {
                info!("{}: head motion with no clients here; stopping it", self.address);
                self.ask(0).await;
            }
            return;
        }
        // Which bud streams sets the frame: looked up when a center is due
        let center_due = {
            let inner = self.lock();
            inner.handoff || inner.apps.center_due() || (inner.spatial.is_some() && inner.spatial_frame.center_due())
        };
        if center_due {
            let right = self.hub.state(&self.address).await.is_some_and(|s| s.primary_bud == "right");
            self.lock().right = right;
        }
        let stop = {
            let mut inner = self.lock();
            if !inner.running {
                return;
            }
            for s in samples.iter().filter(|s| !blank(s)) {
                if inner.frozen.is_some() && !inner.handoff {
                    continue;
                }
                inner.sampled = true;
                let handoff = inner.handoff;
                if handoff {
                    inner.frozen = None;
                    inner.handoff = false;
                }
                let right = inner.right;
                if inner.spatial.is_some() {
                    let (_, turn, _) = inner.spatial_frame.step(s.quat, handoff, right);
                    let motion = Motion { turn, at: std::time::Instant::now() };
                    // Its receiver dropped: unsubscribed
                    if inner.spatial.as_ref().is_some_and(|tx| tx.send(Some(motion)).is_err()) {
                        inner.spatial = None;
                    }
                }
                let start_ns = *inner.start_ns.get_or_insert(s.t_ns);
                let (center, q, angles) = inner.apps.step(s.quat, handoff, right);
                let accel_head = center.accel_head(s, q);
                let mut text: Option<String> = None;
                inner.clients.retain_mut(|c| {
                    if c.last_ns.is_some_and(|last| s.t_ns.saturating_sub(last) < c.every_ns) {
                        return true;
                    }
                    c.last_ns = Some(s.t_ns);
                    let text = text.get_or_insert_with(|| line(s, q, angles, accel_head, start_ns));
                    c.send(text.as_bytes())
                });
            }
            if inner.spatial.as_ref().is_some_and(|tx| tx.is_closed()) {
                inner.spatial = None;
            }
            inner.clients.is_empty() && inner.spatial.is_none()
        };
        if stop {
            self.lock().stray_stop = Some(std::time::Instant::now());
            self.ask(0).await;
            info!("{}: head tracking stopped: no clients left", self.address);
            self.set_running(false).await;
        }
    }

    /// The AirPods announced their sensors again: the main AirPod changed, and
    /// the stream with it. Ask again; the new bud's samples carry the pose on.
    /// Before the first sample it isn't a handoff: the AirPods announce as a
    /// stream starts right after the audio came here (12-30), and that
    /// announcement cancels the request too.
    pub async fn on_announce(&self) {
        // None: the stream is setting up, Some(first handoff line sent)
        let handoff = {
            let mut inner = self.lock();
            if !inner.running {
                return;
            }
            if inner.sampled {
                let first = !inner.handoff;
                inner.handoff = true;
                if first {
                    let line = serde_json::json!({ "kind": "handoff", "reason": "main AirPod changed" }).to_string() + "\n";
                    inner.clients.retain_mut(|c| c.send(line.as_bytes()));
                }
                Some(first)
            } else {
                None
            }
        };
        match handoff {
            Some(true) => info!("{}: the AirPods announced their sensors again; asking the new main AirPod", self.address),
            Some(false) => {}
            None => debug!("{}: the AirPods announced their sensors as the stream started; asking again", self.address),
        }
        self.ask(INTERVAL_US).await;
    }

    /// The main AirPod left its ear (another still in): until the next one
    /// takes over, its samples are a hand's. Hold the stream, and take the
    /// head's pose from before it started coming out.
    pub fn main_out(&self) {
        let mut inner = self.lock();
        if !inner.running || inner.frozen.is_some() {
            return;
        }
        let now = std::time::Instant::now();
        inner.frozen = Some(now);
        inner.apps.hold(now);
        inner.spatial_frame.hold(now);
        info!("{}: the main AirPod is out of its ear; holding the head's pose", self.address);
    }

    /// Both AirPods report being in an ear: if the main one was out (and no
    /// other took over), the same one is back, and its samples go on. The
    /// hold ends only on this or a handoff: until then the main AirPod's
    /// samples are a hand's or a desk's, however long the AirPods take to
    /// switch (11 s on 12-24).
    pub fn both_in(&self) {
        let mut inner = self.lock();
        if inner.frozen.take().is_some() {
            info!("{}: the main AirPod is back in its ear; its samples go on", self.address);
        }
    }

    /// The main AirPod is out and its samples are held (main_out)
    pub fn holding(&self) -> bool {
        let inner = self.lock();
        inner.running && inner.frozen.is_some()
    }

    /// This computer was told it lost the audio. Removing the main AirPod
    /// does that for a moment (back within 0.1 s, 12-20), so wait: if the
    /// audio is back, ask again (the stream may have been cut); if not, it
    /// moved, and the AirPods ended the stream.
    pub fn audio_lost(&self) {
        let me = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(AUDIO_GRACE).await;
            let owns = me.hub.state(&me.address).await.is_some_and(|s| s.owns_audio);
            if !owns {
                me.end("audio moved", false).await;
            } else if me.lock().running {
                me.ask(INTERVAL_US).await;
            }
        });
    }

    /// The stream ends: clients get a last line and are closed. `stop`: ask
    /// the AirPods to stop (they end it themselves when the audio moves away
    /// or the link drops).
    pub async fn end(&self, reason: &str, stop: bool) {
        let (running, clients) = {
            let mut inner = self.lock();
            // Spatial audio sees its channel close
            inner.spatial = None;
            (inner.running, std::mem::take(&mut inner.clients))
        };
        if !running && clients.is_empty() {
            return;
        }
        let last = serde_json::json!({ "kind": "stopped", "reason": reason }).to_string() + "\n";
        for mut c in clients {
            c.send(last.as_bytes());
        }
        if running && stop {
            self.lock().stray_stop = Some(std::time::Instant::now());
            self.ask(0).await;
        }
        if running {
            info!("{}: head tracking ended: {}", self.address, reason);
            self.set_running(false).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_centering_during_a_hold_beats_the_carry_over() {
        let turned = about_z(30.0);
        // Following: the head turned 30° left from straight ahead
        let mut frame = Frame::default();
        frame.reset();
        frame.step([1.0, 0.0, 0.0, 0.0], false, false);
        let (_, q, _) = frame.step(turned, false, false);
        assert!((angles(q)[0] - 30.0).abs() < 1e-6);
        // A handoff carries that turn over to the new bud
        let mut carried = Frame { recenter: false, center: frame.center, last_turn: frame.last_turn, history: Default::default() };
        let (_, q, _) = carried.step(about_z(-70.0), true, true);
        assert!((angles(q)[0] - 30.0).abs() < 0.5, "{:?}", angles(q));
        // Centered during the hold: the first sample after it is straight ahead
        frame.recenter = true;
        let (_, q, _) = frame.step(about_z(-70.0), true, true);
        assert!(angles(q)[0].abs() < 1e-6, "{:?}", angles(q));
    }

    /// A sample from AirPods Pro 3 (12-20), as received
    const PACKET: &str = "040004001700000010004500088b0110033a3e08101a3a0158bab9df540400000300021e613f63000000000000000000000000000000006210030000001cfe690315051ffe6f031901000080bf01000000";

    #[test]
    fn requests_match_the_captured_ones() {
        // LibrePods' alternate start, with our seq
        let start = request(0x73, DEVMOTION, 40_000);
        assert_eq!(hex::encode(&start), "1700000010000f000873420b081010021a0501409c0000");
        let stop = request(0x75, DEVMOTION, 0);
        assert_eq!(&stop[stop.len() - 5..], [0x01, 0, 0, 0, 0]);
        // A seq past 127 takes two bytes, and the length follows
        let long = request(300, DEVMOTION, 10_000);
        assert_eq!(long[6] as usize, long.len() - 8);
    }

    #[test]
    fn a_captured_packet_decodes() {
        let p = hex::decode(PACKET).unwrap();
        let got = parse(&p);
        assert_eq!(got.len(), 1);
        let s = got[0];
        assert_eq!(s.state, 0x02);
        let n = s.quat.iter().map(|v| v * v).sum::<f64>();
        assert!((n - 1.0).abs() < 1e-6);
        // Two samples in one packet (as when the link catches up)
        let f7 = &p[12..];
        let mut two = p[..12].to_vec();
        two.extend_from_slice(f7);
        two.extend_from_slice(&f7[5..]); // the second f7 alone (skips f1, f2)
        assert_eq!(parse(&two).len(), 2);
        // Not a motion message: the ack, and another service's samples
        assert!(parse(&hex::decode("040004001700000010000800081f10034a02080e").unwrap()).is_empty());
        let mut other = p.clone();
        other[20] = 0x0e;
        assert!(parse(&other).is_empty());
    }

    fn sample(quat: [f64; 4]) -> Sample {
        Sample { t_ns: 5_000_000, state: 0x43, quat, gyro: [0.0; 3], accel: 0.0, energy: 0.0, accel_raw: [0.0; 3] }
    }

    fn read(center: &Center, s: &Sample) -> serde_json::Value {
        let (q, a) = center.relative(s.quat);
        serde_json::from_str(&line(s, q, a, center.accel_head(s, q), 0)).unwrap()
    }

    fn about_y(deg: f64) -> [f64; 4] {
        let h = deg.to_radians() / 2.0;
        [h.cos(), 0.0, h.sin(), 0.0]
    }

    #[test]
    fn centered_angles_are_the_heads_turn() {
        let center = Center::at(about_z(30.0), false);
        let v = read(&center, &sample(about_z(30.0)));
        assert_eq!(v["yaw"], 0.0);
        assert_eq!(v["t"], 5);
        assert_eq!(v["state"], "still");
        assert!((read(&center, &sample(about_z(45.0)))["yaw"].as_f64().unwrap() - 15.0).abs() < 0.01);
        // Across ±180
        let center = Center::at(about_z(170.0), false);
        assert!((read(&center, &sample(about_z(-170.0)))["yaw"].as_f64().unwrap() - 20.0).abs() < 0.01);
        // Looking up is a negative turn about the left bud's y: pitch positive
        let v = read(&Center::at([1.0, 0.0, 0.0, 0.0], false), &sample(about_y(-20.0)));
        assert!((v["pitch"].as_f64().unwrap() - 20.0).abs() < 0.01);
        assert!(v["yaw"].as_f64().unwrap().abs() < 0.01);
        // Turning about the vertical stays yaw whatever the heading
        let v = read(&Center::at(about_z(90.0), false), &sample(about_z(100.0)));
        assert!((v["yaw"].as_f64().unwrap() - 10.0).abs() < 0.01 && v["pitch"].as_f64().unwrap().abs() < 0.01);
        // A blank sample isn't one
        assert!(blank(&sample([1.0, 0.0, 0.0, 0.0])));
    }

    #[test]
    fn the_right_bud_is_a_mirror_image() {
        // The same sensor turn reads as pitch the other way, yaw the same
        let left = read(&Center::at([1.0, 0.0, 0.0, 0.0], false), &sample(about_y(-20.0)));
        let right = read(&Center::at([1.0, 0.0, 0.0, 0.0], true), &sample(about_y(-20.0)));
        assert!((left["pitch"].as_f64().unwrap() + right["pitch"].as_f64().unwrap()).abs() < 0.01);
        let right = read(&Center::at(about_z(10.0), true), &sample(about_z(40.0)));
        assert!((right["yaw"].as_f64().unwrap() - 30.0).abs() < 0.01);
    }

    #[test]
    fn acceleration_comes_out_in_the_heads_directions() {
        let near = |v: &serde_json::Value, want: [f64; 3]| {
            let got: Vec<f64> = v["accelHead"].as_array().unwrap().iter().map(|x| x.as_f64().unwrap()).collect();
            (0..3).all(|k| (got[k] - want[k]).abs() < 0.01)
        };
        // Left bud, facing along its x: moving forward reads -x
        let s = Sample { accel_raw: [-0.5, 0.0, 0.0], ..sample([1.0, 0.0, 0.0, 0.0]) };
        assert!(near(&read(&Center::at([1.0, 0.0, 0.0, 0.0], false), &s), [0.5, 0.0, 0.0]));
        // Right bud, its mirror image: forward along its -x reads +x
        let s = Sample { accel_raw: [0.5, 0.0, 0.0], ..sample([1.0, 0.0, 0.0, 0.0]) };
        assert!(near(&read(&Center::at([1.0, 0.0, 0.0, 0.0], true), &s), [0.5, 0.0, 0.0]));
        // Head turned 90° left: the world's +y is now ahead
        let s = Sample { accel_raw: [0.0, 0.0, 0.0], ..sample(about_z(90.0)) };
        let center = Center::at([1.0, 0.0, 0.0, 0.0], false);
        let (q, _) = center.relative(s.quat);
        let world_y = rotate(conj(s.quat), [0.0, -0.5, 0.0]); // reads -y for moving toward +y
        let s = Sample { accel_raw: world_y, ..s };
        let a = center.accel_head(&s, q);
        assert!((a[0] - 0.5).abs() < 0.01 && a[1].abs() < 0.01, "{a:?}");
        // Up is up whatever the bud's tilt
        let tilted = mul(about_z(30.0), about_y(40.0));
        let s = Sample { accel_raw: rotate(conj(tilted), [0.0, 0.0, -0.3]), ..sample(tilted) };
        let center = Center::at(tilted, false);
        let (q, _) = center.relative(s.quat);
        let a = center.accel_head(&s, q);
        assert!((a[2] - 0.3).abs() < 0.01, "{a:?}");
    }

    #[test]
    fn a_new_bud_carries_the_pose_on() {
        // The old (left) bud: the head turned 30° left and 10° up
        let old = Center::at(about_z(5.0), false);
        let (turn, before) = old.relative(mul(mul(about_z(35.0), about_y(-10.0)), [1.0, 0.0, 0.0, 0.0]));
        // The new (right) bud starts from its own, unrelated reference
        let new_quat = mul(about_z(-120.0), about_y(25.0));
        let center = Center::carried(new_quat, turn, true);
        let (_, after) = center.relative(new_quat);
        for k in 0..3 {
            assert!((before[k] - after[k]).abs() < 0.05, "{before:?} vs {after:?}");
        }
        // And it moves on from there: 10° more to the left reads 10° more
        let (_, later) = center.relative(mul(about_z(10.0), new_quat));
        assert!((later[0] - before[0] - 10.0).abs() < 0.5, "{later:?}");
    }

    #[test]
    fn announcements_are_told_apart() {
        let packet = |service: u8| {
            let body = [0x08, 0x01, 0x10, 0x03, 0x2a, 0x06, 0x08, service, 0x12, 0x02, 0xaa, 0xbb];
            let mut p = vec![0x04, 0x00, 0x04, 0x00, 0x17, 0x00, 0x00, 0x00, 0x10, 0x00, body.len() as u8, 0x00];
            p.extend_from_slice(&body);
            p
        };
        assert!(announces(&packet(DEVMOTION)));
        assert!(!announces(&packet(0x0e)));
        assert!(!announces(&hex::decode(PACKET).unwrap()));
    }
}
