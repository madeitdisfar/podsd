//! Head tracking: the AirPods' head motion (SensorDataWX service 16,
//! "devmotion6") streamed to clients as JSON lines.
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
use log::{info, warn};
use std::io::Write;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};

/// The head motion service
pub const DEVMOTION: u8 = 16;
/// What podsd asks for: a sample every 10 ms
const INTERVAL_US: u32 = 10_000;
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
fn mul([aw, ax, ay, az]: [f64; 4], [bw, bx, by, bz]: [f64; 4]) -> [f64; 4] {
    [
        aw * bw - ax * bx - ay * by - az * bz,
        aw * bx + ax * bw + ay * bz - az * by,
        aw * by - ax * bz + ay * bw + az * bx,
        aw * bz + ax * by - ay * bx + az * bw,
    ]
}

fn conj([w, x, y, z]: [f64; 4]) -> [f64; 4] {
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

impl Center {
    fn at(quat: [f64; 4]) -> Self {
        Center { quat, heading: angles(quat)[0] }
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

/// One sample as a JSON line, relative to `center`, `t` in ms since `start_ns`
fn line(s: &Sample, center: &Center, start_ns: u64) -> String {
    let (q, [yaw, pitch, roll]) = center.relative(s.quat);
    let r = |v: f64| (v * 100.0).round() / 100.0;
    serde_json::json!({
        "kind": "sample",
        "t": s.t_ns.saturating_sub(start_ns) / 1_000_000,
        "yaw": r(yaw),
        "pitch": r(pitch),
        "roll": r(roll),
        "quat": q.map(|v| (v * 10000.0).round() / 10000.0),
        "gyro": s.gyro.map(r),
        "state": state_name(s.state),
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

#[derive(Default)]
struct Inner {
    clients: Vec<Client>,
    running: bool,
    /// The next sample becomes straight ahead
    recenter: bool,
    center: Option<Center>,
    start_ns: Option<u64>,
    seq: u32,
    /// When a stream nobody asked for was last stopped
    stray_stop: Option<std::time::Instant>,
}

/// One session's head tracking: the AirPods' stream runs while a client
/// holds a descriptor from `open`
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

    /// A new client: the descriptor it reads samples from, at most `rate` a
    /// second (0: all). Starts the AirPods' stream for the first one.
    pub async fn open(&self, rate: u32) -> std::io::Result<std::os::fd::OwnedFd> {
        let (ours, theirs) = UnixStream::pair()?;
        ours.set_nonblocking(true)?;
        theirs.shutdown(std::net::Shutdown::Write)?;
        let start = {
            let mut inner = self.lock();
            inner.clients.push(Client {
                stream: ours,
                every_ns: if rate == 0 { 0 } else { 1_000_000_000 / rate as u64 },
                last_ns: None,
                out: Vec::new(),
            });
            !inner.running
        };
        if start {
            {
                let mut inner = self.lock();
                inner.recenter = true;
                inner.start_ns = None;
            }
            if !self.ask(INTERVAL_US).await {
                self.lock().clients.clear();
                return Err(std::io::Error::other("sending to the AirPods failed"));
            }
            info!("{}: head tracking started", self.address);
            self.set_running(true).await;
        }
        Ok(theirs.into())
    }

    /// Straight ahead is wherever the head is at the next sample. False if
    /// nothing is running.
    pub fn center(&self) -> bool {
        let mut inner = self.lock();
        inner.recenter = inner.running;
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
        let stop = {
            let mut inner = self.lock();
            if !inner.running {
                return;
            }
            for s in samples.iter().filter(|s| !blank(s)) {
                if inner.recenter || inner.center.is_none() {
                    inner.center = Some(Center::at(s.quat));
                    inner.recenter = false;
                }
                let start_ns = *inner.start_ns.get_or_insert(s.t_ns);
                let center = inner.center.expect("set above");
                let mut text: Option<String> = None;
                inner.clients.retain_mut(|c| {
                    if c.last_ns.is_some_and(|last| s.t_ns.saturating_sub(last) < c.every_ns) {
                        return true;
                    }
                    c.last_ns = Some(s.t_ns);
                    let text = text.get_or_insert_with(|| line(s, &center, start_ns));
                    c.send(text.as_bytes())
                });
            }
            inner.clients.is_empty()
        };
        if stop {
            self.lock().stray_stop = Some(std::time::Instant::now());
            self.ask(0).await;
            info!("{}: head tracking stopped: no clients left", self.address);
            self.set_running(false).await;
        }
    }

    /// The stream ends: clients get a last line and are closed. `stop`: ask
    /// the AirPods to stop (they end it themselves when the audio moves away
    /// or the link drops).
    pub async fn end(&self, reason: &str, stop: bool) {
        let (running, clients) = {
            let mut inner = self.lock();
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

    #[test]
    fn centered_angles_are_the_heads_turn() {
        let turned = |yaw: f64| Sample { t_ns: 5_000_000, state: 0x43, quat: about_z(yaw), gyro: [0.0; 3] };
        let get = |center: &Center, s: &Sample| -> serde_json::Value { serde_json::from_str(&line(s, center, 0)).unwrap() };
        let center = Center::at(about_z(30.0));
        let v = get(&center, &turned(30.0));
        assert_eq!(v["yaw"], 0.0);
        assert_eq!(v["t"], 5);
        assert_eq!(v["state"], "still");
        assert!((get(&center, &turned(45.0))["yaw"].as_f64().unwrap() - 15.0).abs() < 0.01);
        // Across ±180
        let center = Center::at(about_z(170.0));
        assert!((get(&center, &turned(-170.0))["yaw"].as_f64().unwrap() - 20.0).abs() < 0.01);
        // Looking up is a negative turn about the sensor's y: pitch positive
        let h = (-20f64).to_radians() / 2.0;
        let up = Sample { quat: [h.cos(), 0.0, h.sin(), 0.0], ..turned(0.0) };
        let v = get(&Center::at([1.0, 0.0, 0.0, 0.0]), &up);
        assert!((v["pitch"].as_f64().unwrap() - 20.0).abs() < 0.01);
        assert!(v["yaw"].as_f64().unwrap().abs() < 0.01);
        // Turning about the vertical stays yaw whatever the heading
        let center = Center::at(about_z(90.0));
        let v = get(&center, &turned(100.0));
        assert!((v["yaw"].as_f64().unwrap() - 10.0).abs() < 0.01 && v["pitch"].as_f64().unwrap().abs() < 0.01);
        // A blank sample isn't one
        assert!(blank(&Sample { quat: [1.0, 0.0, 0.0, 0.0], ..turned(0.0) }));
    }
}
