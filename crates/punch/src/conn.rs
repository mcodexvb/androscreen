//! A reliable, ordered byte stream over UDP between the two ends of a
//! punched hole. It carries the usual TLS session, so this layer only has to
//! deliver bytes in order.
//!
//! Sliding window with cumulative and selective acknowledgements,
//! retransmission on timeout or three duplicate acks, and a simple AIMD
//! congestion window. When the window is full, `write` blocks, which the
//! video side sees as a slow network and answers by lowering quality.

use std::collections::BTreeMap;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::packet::{Kind, Packet, MAX_PAYLOAD};

const INITIAL_CWND: f64 = 16.0;
/// At most this many packets in flight (~590 KB): more only queues up
/// in slow uplinks and turns into delay.
const MAX_CWND: f64 = 512.0;
/// Delay above the lowest round trip that counts as a queue building up.
const QUEUE_DELAY: f64 = 0.08;
const MIN_RTO: Duration = Duration::from_millis(80);
const MAX_RTO: Duration = Duration::from_secs(3);
const MAX_RETRIES: u32 = 12;
/// Out-of-order packets kept while a gap is repaired.
const MAX_OOO: u32 = 4096;
/// Packets waiting for the reader before new ones are refused.
const DELIVER_QUEUE: usize = 2048;
const KEEPALIVE: Duration = Duration::from_secs(5);
/// Nothing heard for this long: the other side is gone.
const DEAD_AFTER: Duration = Duration::from_secs(20);

struct Seg {
    data: Vec<u8>,
    sent: Instant,
    first_sent: Instant,
    retries: u32,
}

struct State {
    next_seq: u32,
    inflight: BTreeMap<u32, Seg>,
    cwnd: f64,
    ssthresh: f64,
    srtt: Option<f64>,
    /// Lowest round trip seen: the path without queues.
    min_rtt: Option<f64>,
    last_cut: Instant,
    /// A queue is building: hold the window instead of growing it.
    delayed: bool,
    rttvar: f64,
    rto: Duration,
    last_ack: u32,
    dup_acks: u32,
    rcv_next: u32,
    ooo: BTreeMap<u32, Vec<u8>>,
    last_sent: Instant,
    last_heard: Instant,
}

pub(crate) struct Inner {
    sock: Arc<UdpSocket>,
    peer: Mutex<SocketAddr>,
    key: [u8; 32],
    tag: [u8; 8],
    pub(crate) id: u32,
    state: Mutex<State>,
    cv: Condvar,
    deliver: Mutex<Option<SyncSender<Vec<u8>>>>,
    closed: AtomicBool,
}

/// One end of the stream.
#[derive(Clone)]
pub struct Conn {
    pub(crate) inner: Arc<Inner>,
}

impl Conn {
    /// Starts the stream's timer thread. Packets for it must be passed to
    /// `handle` (the hub does that). Returns the stream and its incoming data.
    pub(crate) fn new(
        sock: Arc<UdpSocket>,
        peer: SocketAddr,
        key: [u8; 32],
        tag: [u8; 8],
        id: u32,
    ) -> (Self, Receiver<Vec<u8>>) {
        // Bounded: when the reader falls behind, packets are left unacked
        // and the sender slows down, instead of memory filling up.
        let (tx, rx) = mpsc::sync_channel(DELIVER_QUEUE);
        let now = Instant::now();
        let inner = Arc::new(Inner {
            sock,
            peer: Mutex::new(peer),
            key,
            tag,
            id,
            state: Mutex::new(State {
                next_seq: 1,
                inflight: BTreeMap::new(),
                cwnd: INITIAL_CWND,
                ssthresh: MAX_CWND,
                srtt: None,
                min_rtt: None,
                last_cut: now,
                delayed: false,
                rttvar: 0.0,
                rto: Duration::from_millis(300),
                last_ack: 0,
                dup_acks: 0,
                rcv_next: 1,
                ooo: BTreeMap::new(),
                last_sent: now,
                last_heard: now,
            }),
            cv: Condvar::new(),
            deliver: Mutex::new(Some(tx)),
            closed: AtomicBool::new(false),
        });
        let weak = Arc::downgrade(&inner);
        let _ = std::thread::Builder::new()
            .name("punch-timer".into())
            .spawn(move || loop {
                std::thread::sleep(Duration::from_millis(10));
                match weak.upgrade() {
                    Some(i) if !i.closed.load(Ordering::SeqCst) => i.tick(),
                    _ => return,
                }
            });
        (Self { inner }, rx)
    }

    pub fn id(&self) -> u32 {
        self.inner.id
    }

    pub fn is_closed(&self) -> bool {
        self.inner.closed.load(Ordering::SeqCst)
    }

    /// Sends `data` reliably; blocks while the window is full. Fails once the
    /// stream is closed.
    pub fn write(&self, data: &[u8]) -> std::io::Result<()> {
        for chunk in data.chunks(MAX_PAYLOAD) {
            self.inner.send_data(chunk)?;
        }
        Ok(())
    }

    /// Ends the stream (tells the other side a few times, best effort).
    pub fn close(&self) {
        let i = &self.inner;
        if i.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        for _ in 0..3 {
            i.send(Kind::Close, 0, &[]);
        }
        i.shut();
    }

    /// A packet for this stream arrived from `from`.
    pub(crate) fn handle(&self, p: Packet, from: SocketAddr) {
        self.inner.handle(p, from);
    }
}

impl Inner {
    fn shut(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.deliver.lock().unwrap().take();
        self.cv.notify_all();
    }

    fn ack_fields(st: &State) -> (u32, u64) {
        let ack = st.rcv_next.wrapping_sub(1);
        let mut sack = 0u64;
        for (&s, _) in st.ooo.range(st.rcv_next..st.rcv_next.saturating_add(64)) {
            sack |= 1 << (s - st.rcv_next);
        }
        (ack, sack)
    }

    fn send_raw(&self, kind: Kind, seq: u32, ack: u32, sack: u64, payload: &[u8]) {
        let p = Packet {
            kind,
            tag: self.tag,
            conn: self.id,
            seq,
            ack,
            sack,
            payload: payload.to_vec(),
        };
        let peer = *self.peer.lock().unwrap();
        let _ = self.sock.send_to(&p.encode(&self.key), peer);
    }

    fn send(&self, kind: Kind, seq: u32, payload: &[u8]) {
        let (ack, sack) = {
            let st = self.state.lock().unwrap();
            Self::ack_fields(&st)
        };
        self.send_raw(kind, seq, ack, sack, payload);
    }

    fn send_data(&self, chunk: &[u8]) -> std::io::Result<()> {
        let closed = || std::io::Error::new(std::io::ErrorKind::BrokenPipe, "tunnel closed");
        let mut st = self.state.lock().unwrap();
        loop {
            if self.closed.load(Ordering::SeqCst) {
                return Err(closed());
            }
            if (st.inflight.len() as f64) < st.cwnd {
                break;
            }
            st = self
                .cv
                .wait_timeout(st, Duration::from_millis(100))
                .unwrap()
                .0;
        }
        let seq = st.next_seq;
        st.next_seq += 1;
        let now = Instant::now();
        st.inflight.insert(
            seq,
            Seg {
                data: chunk.to_vec(),
                sent: now,
                first_sent: now,
                retries: 0,
            },
        );
        st.last_sent = now;
        let (ack, sack) = Self::ack_fields(&st);
        drop(st);
        self.send_raw(Kind::Data, seq, ack, sack, chunk);
        Ok(())
    }

    fn handle(&self, p: Packet, from: SocketAddr) {
        if self.closed.load(Ordering::SeqCst) {
            return;
        }
        let from_peer = from == *self.peer.lock().unwrap();
        if p.kind == Kind::Close {
            if from_peer {
                self.shut();
            }
            return;
        }
        let mut st = self.state.lock().unwrap();
        // Only a packet that brings something new may move the stream to a
        // new address (the other side's NAT changed its port). A recorded
        // packet replayed from elsewhere brings nothing new, so it can't
        // divert the stream.
        let mut fresh = false;
        if matches!(p.kind, Kind::Data | Kind::Ack | Kind::Keepalive) {
            fresh |= self.on_ack(&mut st, p.ack, p.sack, from_peer && p.kind == Kind::Ack) > 0;
        }
        if p.kind == Kind::Data {
            let deliver = self.deliver.lock().unwrap().clone();
            if p.seq == st.rcv_next {
                let refused = match &deliver {
                    Some(d) => match d.try_send(p.payload) {
                        Err(TrySendError::Full(data)) => Some(data),
                        _ => None,
                    },
                    None => None,
                };
                if let Some(data) = refused {
                    // The reader is behind: keep the packet (unacknowledged)
                    // and hand it over from `tick` as soon as there's room,
                    // instead of waiting for the sender's backed-off resend.
                    st.ooo.entry(p.seq).or_insert(data);
                } else {
                    fresh = true;
                    st.rcv_next += 1;
                    while let Some(data) = {
                        let next = st.rcv_next;
                        st.ooo.remove(&next)
                    } {
                        if let Some(d) = &deliver {
                            if let Err(TrySendError::Full(data)) = d.try_send(data) {
                                let next = st.rcv_next;
                                st.ooo.insert(next, data);
                                break;
                            }
                        }
                        st.rcv_next += 1;
                    }
                }
            } else if p.seq > st.rcv_next
                && p.seq - st.rcv_next < MAX_OOO
                && !st.ooo.contains_key(&p.seq)
            {
                fresh = true;
                st.ooo.insert(p.seq, p.payload);
            }
            if fresh || from_peer {
                st.last_heard = Instant::now();
            }
            let (ack, sack) = Self::ack_fields(&st);
            drop(st);
            if fresh {
                *self.peer.lock().unwrap() = from;
            }
            self.send_raw(Kind::Ack, 0, ack, sack, &[]);
            return;
        }
        // Replays from elsewhere don't keep a dead stream alive.
        if fresh || from_peer {
            st.last_heard = Instant::now();
        }
        drop(st);
        if fresh {
            *self.peer.lock().unwrap() = from;
        }
    }

    fn on_ack(&self, st: &mut State, ack: u32, sack: u64, pure_ack: bool) -> u32 {
        let now = Instant::now();
        let mut newly = 0u32;
        let mut sample = None;
        let acked: Vec<u32> = st.inflight.range(..=ack).map(|(&s, _)| s).collect();
        for s in acked {
            if let Some(seg) = st.inflight.remove(&s) {
                newly += 1;
                if seg.retries == 0 {
                    sample = Some(now - seg.first_sent);
                }
            }
        }
        for i in 0..64u32 {
            if sack & (1 << i) != 0 {
                if let Some(seg) = st.inflight.remove(&(ack + 1 + i)) {
                    newly += 1;
                    if seg.retries == 0 {
                        sample = Some(now - seg.first_sent);
                    }
                }
            }
        }
        if let Some(rtt) = sample {
            let r = rtt.as_secs_f64();
            match st.srtt {
                None => {
                    st.srtt = Some(r);
                    st.rttvar = r / 2.0;
                }
                Some(s) => {
                    st.rttvar = 0.75 * st.rttvar + 0.25 * (s - r).abs();
                    st.srtt = Some(0.875 * s + 0.125 * r);
                }
            }
            let rto = st.srtt.unwrap() + 4.0 * st.rttvar;
            st.rto = Duration::from_secs_f64(rto).clamp(MIN_RTO, MAX_RTO);
            // Delay-based control: when the round trip climbs well above
            // the path's own, packets are queuing in a slow link (a mobile
            // uplink). Back off at once, at most once per round trip, so
            // the video side sees a slow network and lowers its quality
            // instead of the picture falling seconds behind.
            let min = st.min_rtt.map_or(r, |m| m.min(r));
            st.min_rtt = Some(min);
            st.delayed = r > min * 1.5 + QUEUE_DELAY;
            if st.delayed && now.duration_since(st.last_cut).as_secs_f64() > st.srtt.unwrap() {
                st.cwnd = (st.cwnd * 0.7).max(4.0);
                st.ssthresh = st.cwnd;
                st.last_cut = now;
            }
        }
        if newly > 0 {
            // Progress: the path works, so packets still waiting start their
            // resend timers afresh instead of at a backed-off wait.
            for seg in st.inflight.values_mut() {
                seg.retries = 0;
            }
            for _ in 0..newly {
                if st.delayed {
                    break;
                }
                st.cwnd = if st.cwnd < st.ssthresh {
                    st.cwnd + 1.0
                } else {
                    st.cwnd + 1.0 / st.cwnd
                }
                .min(MAX_CWND);
            }
            st.dup_acks = 0;
            self.cv.notify_all();
        } else if pure_ack && ack == st.last_ack && !st.inflight.is_empty() {
            st.dup_acks += 1;
            if st.dup_acks == 3 {
                // Fast retransmit of the first missing packet.
                st.ssthresh = (st.cwnd / 2.0).max(4.0);
                st.cwnd = st.ssthresh;
                if let Some((&seq, seg)) = st.inflight.iter_mut().next() {
                    seg.retries += 1;
                    seg.sent = now;
                    let data = seg.data.clone();
                    let (a, sk) = Self::ack_fields(st);
                    self.send_raw(Kind::Data, seq, a, sk, &data);
                }
            }
        }
        st.last_ack = ack;
        newly
    }

    fn tick(&self) {
        let now = Instant::now();
        let mut st = self.state.lock().unwrap();
        if now - st.last_heard > DEAD_AFTER {
            drop(st);
            log::info!("tunnel {}: nothing heard for 20 s; closing", self.id);
            self.shut();
            return;
        }
        // Hand over packets the reader had no room for; acknowledge at once
        // so the sender carries on.
        let mut caught_up = false;
        if let Some(d) = self.deliver.lock().unwrap().clone() {
            loop {
                let next = st.rcv_next;
                let Some(data) = st.ooo.remove(&next) else {
                    break;
                };
                match d.try_send(data) {
                    Ok(()) => {
                        st.rcv_next += 1;
                        caught_up = true;
                    }
                    Err(TrySendError::Full(data)) | Err(TrySendError::Disconnected(data)) => {
                        st.ooo.insert(next, data);
                        break;
                    }
                }
            }
        }
        if caught_up {
            let (ack, sack) = Self::ack_fields(&st);
            self.send_raw(Kind::Ack, 0, ack, sack, &[]);
        }
        let rto = st.rto;
        let mut resend = Vec::new();
        let mut timed_out = false;
        let mut dead = false;
        for (&seq, seg) in st.inflight.iter_mut() {
            let wait = rto * 2u32.saturating_pow(seg.retries.min(5));
            if now - seg.sent >= wait.min(MAX_RTO * 2) {
                seg.retries += 1;
                seg.sent = now;
                if seg.retries > MAX_RETRIES {
                    dead = true;
                }
                timed_out = true;
                resend.push((seq, seg.data.clone()));
                if resend.len() >= 64 {
                    break;
                }
            }
        }
        if dead {
            drop(st);
            log::info!("tunnel {}: packets keep getting lost; closing", self.id);
            self.shut();
            return;
        }
        if timed_out {
            st.ssthresh = (st.cwnd / 2.0).max(2.0);
            st.cwnd = st.ssthresh;
        }
        let idle = now - st.last_sent > KEEPALIVE;
        if idle || !resend.is_empty() {
            st.last_sent = now;
        }
        let (ack, sack) = Self::ack_fields(&st);
        drop(st);
        for (seq, data) in resend {
            self.send_raw(Kind::Data, seq, ack, sack, &data);
        }
        if idle {
            self.send_raw(Kind::Keepalive, 0, ack, sack, &[]);
        }
    }
}
