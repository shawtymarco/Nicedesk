use std::{
    collections::{HashMap, VecDeque},
    time::{Duration, Instant},
};

// How much longer than on an idle network the frames under way may take before it counts as
// backed up. About the time from a picture on the screen to its encoded frame, so that the next
// frame is ready when the last one is through.
const TOLERANCE: Duration = Duration::from_millis(20);
// See `has_some_room`: how much more may be in front of a single picture, which part of the
// network these pictures may use, and how many of the last frames tell their size.
const EXTRA: Duration = Duration::from_millis(100);
const EXTRA_SHARE: f64 = 0.5;
const RECENT_FRAMES: usize = 8;
// Smaller ones only say that nothing changed.
const MIN_FRAME_SIZE: usize = 1024;
const WINDOW: Duration = Duration::from_secs(2);
// Shorter gaps between confirmations say more about the operating system than about the network.
const MIN_RATE_SAMPLE: Duration = Duration::from_millis(4);
const FIRST_LIMIT: f64 = 64.0 * 1024.0;
// A network that backs up gets this part of what it delivers, then less until it keeps up, then
// slowly more.
const BITRATE_SHARE: f64 = 0.7;
const MIN_BITRATE_SHARE: f64 = 0.2;
// With less than this of its capacity in use, a delay is a hiccup that a lower bitrate cannot help.
const BUSY_SHARE: f64 = 0.5;
const BITRATE_CUT: f64 = 0.85;
const BITRATE_CUT_INTERVAL: Duration = Duration::from_millis(500);
const BITRATE_GROWTH: f64 = 1.1;
const BITRATE_GROWTH_INTERVAL: Duration = Duration::from_secs(1);

/// Tells whether the network has room for another frame. `seq` starts at 1 and only grows.
///
/// Encoding faster than the network delivers only makes the picture older, so the encoder should
/// pause while the frames under way take noticeably longer than on an idle network.
///
/// Viewers announce with `seq` 0 that they confirm frames. Stock RustDesk does not, and is ignored.
#[derive(Default)]
pub struct FlowGate {
    viewers: HashMap<i32, Viewer>,
}

struct Frame {
    seq: u32,
    size: usize,
    sent: Instant,
}

struct Viewer {
    under_way: VecDeque<Frame>,
    recent_sizes: VecDeque<usize>,
    last_sent: Option<Instant>,
    // A confirmation can overtake the call of `sent` for the same frame.
    last_arrived: u32,
    last_answer: Option<Instant>,
    window_start: Option<Instant>,
    // The best of the running window and of the one before it.
    best: [Best; 2],
    // How many bytes may be under way.
    limit: f64,
    // What the encoder may produce per second. None until the network backed up once.
    bytes_per_sec: Option<f64>,
    bytes_per_sec_set: Instant,
}

#[derive(Clone, Copy, Default)]
struct Best {
    // The fastest confirmation, and the size of that frame.
    round_trip: Option<(Duration, usize)>,
    // Bytes per second. The network may be faster if there was not enough to send.
    rate: f64,
    bytes: usize,
}

impl FlowGate {
    pub fn sent(
        &mut self,
        viewers: impl IntoIterator<Item = i32>,
        seq: u32,
        size: usize,
        now: Instant,
    ) {
        for id in viewers {
            let Some(viewer) = self.viewers.get_mut(&id) else {
                continue;
            };
            viewer.last_sent = Some(now);
            if size >= MIN_FRAME_SIZE {
                viewer.recent_sizes.push_back(size);
                if viewer.recent_sizes.len() > RECENT_FRAMES {
                    viewer.recent_sizes.pop_front();
                }
            }
            if seq > viewer.last_arrived {
                viewer.under_way.push_back(Frame {
                    seq,
                    size,
                    sent: now,
                });
            }
        }
    }

    pub fn arrived(&mut self, id: i32, seq: u32, now: Instant) {
        self.viewers
            .entry(id)
            .or_insert_with(|| Viewer {
                under_way: Default::default(),
                recent_sizes: Default::default(),
                last_sent: None,
                last_arrived: 0,
                last_answer: None,
                window_start: None,
                best: Default::default(),
                limit: FIRST_LIMIT,
                bytes_per_sec: None,
                bytes_per_sec_set: now,
            })
            .arrived(seq, now);
    }

    pub fn left(&mut self, id: i32) {
        self.viewers.remove(&id);
    }

    /// The bitrate in kbit/s that the slowest viewer can take, if the network is a limit at all.
    pub fn bitrate(&self) -> Option<u32> {
        self.viewers
            .values()
            .filter_map(|viewer| viewer.bytes_per_sec)
            .reduce(f64::min)
            .map(|bytes| (bytes * 8.0 / 1000.0) as u32)
    }

    /// `waiting` is the size of the frames that are encoded and not sent yet.
    pub fn has_room(&self, waiting: usize, now: Instant) -> bool {
        self.viewers
            .values()
            .all(|viewer| viewer.has_room(waiting, Duration::ZERO, now))
    }

    /// Whether a paused encoder may take one picture all the same. After a long pause everything
    /// has moved, the next frame is large and causes the next pause. A picture now and then keeps
    /// the frames small.
    pub fn has_some_room(&self, waiting: usize, now: Instant) -> bool {
        self.viewers.values().all(|viewer| {
            viewer.has_room(waiting, EXTRA, now) && viewer.is_time_for_a_picture(now)
        })
    }
}

impl Viewer {
    fn arrived(&mut self, seq: u32, now: Instant) {
        self.last_arrived = self.last_arrived.max(seq);
        let (mut size, mut sent) = (0, None);
        while self.under_way.front().map_or(false, |f| f.seq <= seq) {
            let Some(frame) = self.under_way.pop_front() else {
                break;
            };
            size += frame.size;
            sent = Some(frame.sent);
        }
        let Some(sent) = sent else {
            return;
        };
        let start = *self.window_start.get_or_insert(now);
        if now.saturating_duration_since(start) > WINDOW {
            self.window_start = Some(now);
            self.best = [Best::default(), self.best[0]];
        }
        let best = &mut self.best[0];
        let took = now.saturating_duration_since(sent);
        if best.round_trip.map_or(true, |(fastest, _)| took < fastest) {
            best.round_trip = Some((took, size));
        }
        // The network worked on this frame since it was sent, or since the one before was through.
        let begin = self.last_answer.map_or(sent, |last| last.max(sent));
        let busy = now.saturating_duration_since(begin).max(MIN_RATE_SAMPLE);
        best.rate = best.rate.max(size as f64 / busy.as_secs_f64());
        best.bytes += size;
        self.last_answer = Some(now);

        let Some((round_trip, first_size)) = self.round_trip() else {
            return;
        };
        if took > round_trip + TOLERANCE {
            let rate = self.rate();
            // Without the time the frame itself took.
            let way = (round_trip.as_secs_f64() - first_size as f64 / rate).max(0.0);
            self.limit = rate * (way + TOLERANCE.as_secs_f64());
            if self.throughput(now) < rate * BUSY_SHARE {
                return;
            }
            let bitrate_age = now.saturating_duration_since(self.bytes_per_sec_set);
            let share = rate * BITRATE_SHARE;
            match self.bytes_per_sec.as_mut() {
                Some(bytes_per_sec) if bitrate_age > BITRATE_CUT_INTERVAL => {
                    let cut = (*bytes_per_sec * BITRATE_CUT).max(rate * MIN_BITRATE_SHARE);
                    *bytes_per_sec = cut.min(share);
                    self.bytes_per_sec_set = now;
                }
                Some(_) => {}
                None => {
                    self.bytes_per_sec = Some(share);
                    self.bytes_per_sec_set = now;
                }
            }
        } else if let Some(bytes_per_sec) = self.bytes_per_sec.as_mut() {
            // Feel for more, a little at a time.
            self.limit += self.limit.min(size as f64) / 8.0;
            if now.saturating_duration_since(self.bytes_per_sec_set) > BITRATE_GROWTH_INTERVAL {
                *bytes_per_sec *= BITRATE_GROWTH;
                self.bytes_per_sec_set = now;
            }
        } else {
            self.limit += size as f64;
        }
    }

    fn throughput(&self, now: Instant) -> f64 {
        let mut time = self
            .window_start
            .map_or(WINDOW, |start| now.saturating_duration_since(start));
        if self.best[1].bytes > 0 {
            time += WINDOW;
        }
        let bytes = self.best[0].bytes + self.best[1].bytes;
        bytes as f64 / time.max(MIN_RATE_SAMPLE).as_secs_f64()
    }

    fn round_trip(&self) -> Option<(Duration, usize)> {
        self.best.iter().filter_map(|best| best.round_trip).min()
    }

    fn rate(&self) -> f64 {
        self.best[0].rate.max(self.best[1].rate)
    }

    fn is_time_for_a_picture(&self, now: Instant) -> bool {
        let (Some(last_sent), Some(size)) = (self.last_sent, self.recent_sizes.iter().min()) else {
            return true;
        };
        // `TOLERANCE` stands for the time the next one spends in the encoder.
        let since = now.saturating_duration_since(last_sent) + TOLERANCE;
        *size as f64 <= self.rate() * EXTRA_SHARE * since.as_secs_f64()
    }

    fn has_room(&self, waiting: usize, extra: Duration, now: Instant) -> bool {
        let ahead = waiting + self.under_way.iter().map(|f| f.size).sum::<usize>();
        if ahead == 0 {
            return true;
        }
        let late = match (self.under_way.front(), self.round_trip()) {
            (Some(oldest), Some((round_trip, _))) => {
                now.saturating_duration_since(oldest.sent) > round_trip + TOLERANCE + extra
            }
            _ => false,
        };
        !late && (ahead as f64) < self.limit + self.rate() * extra.as_secs_f64()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    const ENCODE: u64 = 20;

    struct Outcome {
        fps: f64,
        median_age: u64,
        worst_age: u64,
        bitrate: Option<u32>,
    }

    struct Network {
        mbit: f64,
        one_way: u64,
        // Every second it stands still for so many ms.
        stall: u64,
    }

    /// A screen that changes 60 times a second for 10 s and an encoder that takes `ENCODE` ms.
    /// `kbytes` gives the size of a frame from the number of screen changes since the last one. The
    /// first second is not counted.
    fn stream(mbit: f64, one_way: u64, kbytes: impl Fn(u64) -> f64) -> Outcome {
        let network = Network {
            mbit,
            one_way,
            stall: 0,
        };
        stream_at(f64::INFINITY, network, kbytes)
    }

    /// The same with an encoder that keeps to `target` Mbit/s and to what the gate asks for.
    fn stream_at(target: f64, network: Network, kbytes: impl Fn(u64) -> f64) -> Outcome {
        let Network {
            mbit,
            one_way,
            stall,
        } = network;
        let start = Instant::now();
        let mut gate = FlowGate::default();
        gate.arrived(1, 0, start);
        let (mut encoding, mut delivering, mut answers) =
            (VecDeque::new(), VecDeque::new(), VecDeque::new());
        let (mut paused, mut last_picture, mut seq, mut free_at) = (None, 0, 0, 0.0f64);
        let mut ages = vec![];
        for t in 0..10_000u64 {
            let now = start + ms(t);
            while answers.front().map_or(false, |(at, _)| *at <= t) {
                let (_, seq) = answers.pop_front().unwrap();
                gate.arrived(1, seq, now);
                paused = paused.filter(|_| !gate.has_room(0, now));
            }
            while delivering.front().map_or(false, |(at, _, _)| *at <= t) {
                let (at, seq, drawn): (u64, u32, u64) = delivering.pop_front().unwrap();
                answers.push_back((at + one_way, seq));
                if drawn > 1000 {
                    ages.push(t - drawn);
                }
            }
            while encoding.front().map_or(false, |(at, _, _)| *at <= t) {
                let (_, drawn, size): (u64, u64, f64) = encoding.pop_front().unwrap();
                seq += 1;
                free_at = free_at.max((t / 1000 * 1000 + stall) as f64);
                free_at = free_at.max(t as f64) + size * 8.0 / mbit;
                delivering.push_back((free_at as u64 + one_way, seq, drawn));
                gate.sent([1], seq, (size * 1000.0) as usize, now);
                if paused.is_none() && !gate.has_room(0, now) {
                    paused = Some(t);
                }
            }
            if t % 50 == 0 || t % 50 == 17 || t % 50 == 33 {
                paused = paused.filter(|since| t - since < 30 || !gate.has_some_room(0, now));
                if paused.is_none() {
                    let mut size = kbytes((t - last_picture) / 16);
                    if target.is_finite() {
                        let mbit = gate.bitrate().map_or(target, |k| target.min(k as f64 / 1000.0));
                        size = size.min(mbit / 8.0 * (t - last_picture).min(500) as f64);
                    }
                    encoding.push_back((t + ENCODE, t, size));
                    last_picture = t;
                }
            }
        }
        ages.sort();
        Outcome {
            fps: ages.len() as f64 / 9.0,
            median_age: ages[ages.len() / 2],
            worst_age: *ages.last().unwrap(),
            bitrate: gate.bitrate(),
        }
    }

    #[test]
    fn full_speed_while_the_network_keeps_up() {
        for (mbit, one_way) in [(100.0, 1), (30.0, 10), (30.0, 60), (20.0, 150)] {
            let out = stream(mbit, one_way, |_| 20.0);
            assert!(out.fps > 58.0, "{mbit} Mbit/s, {one_way} ms: {} fps", out.fps);
            assert!(out.worst_age <= ENCODE + one_way + 12, "{}", out.worst_age);
        }
    }

    #[test]
    fn a_slow_network_gets_fewer_pictures_instead_of_old_ones() {
        // 40 KB take 53 ms here, so 60 fps would need three times the bandwidth.
        let out = stream(6.0, 5, |_| 40.0);
        assert!(out.fps > 12.0, "{} fps", out.fps);
        assert!(out.median_age <= 120, "median {}", out.median_age);
        assert!(out.worst_age <= 190, "worst {}", out.worst_age);
        // The more changed since the last picture, the larger the next one.
        let out = stream(6.0, 5, |changes| 30.0 + 12.0 * changes.min(14) as f64);
        assert!(out.worst_age <= 400, "worst {}", out.worst_age);
        // 200 KB take 267 ms by themselves.
        let out = stream(6.0, 5, |_| 200.0);
        assert!(out.worst_age <= 600, "worst {}", out.worst_age);
    }

    #[test]
    fn the_bitrate_follows_a_slow_network_and_only_that() {
        let size = |changes: u64| 30.0 + 12.0 * changes.min(14) as f64;
        let network = |mbit, one_way, stall| Network {
            mbit,
            one_way,
            stall,
        };
        let out = stream_at(7.0, network(6.0, 5, 0), size);
        assert!(out.fps > 40.0, "{} fps", out.fps);
        assert!(out.median_age <= 70, "median {}", out.median_age);
        let out = stream_at(7.0, network(2.0, 30, 0), size);
        assert!(out.fps > 25.0, "{} fps", out.fps);
        assert!(out.median_age <= 130, "median {}", out.median_age);
        let out = stream_at(7.0, network(50.0, 30, 0), size);
        assert!(out.fps > 58.0, "{} fps", out.fps);
        // A fast network that hiccups.
        let out = stream_at(7.0, network(50.0, 3, 60), size);
        assert!(out.fps > 50.0, "{} fps", out.fps);
        assert!(out.bitrate.map_or(true, |kbit| kbit > 7000), "{:?}", out.bitrate);
    }

    #[test]
    fn a_pause_does_not_cause_the_next_one() {
        // The encoder finds what moved a little, but not what moved far.
        let out = stream(6.0, 5, |changes| match changes {
            0..=2 => 20.0,
            3 => 24.0,
            4 => 35.0,
            _ => 120.0,
        });
        assert!(out.fps > 25.0, "{} fps", out.fps);
        assert!(out.median_age <= 100, "median {}", out.median_age);
    }

    #[test]
    fn scrolling_after_typing_is_smooth_on_a_long_way() {
        let count = std::cell::Cell::new(0);
        let out = stream(30.0, 60, |_| {
            count.set(count.get() + 1);
            if count.get() < 200 { 2.0 } else { 20.0 }
        });
        assert!(out.fps > 50.0, "{} fps", out.fps);
    }

    #[test]
    fn one_large_frame_does_not_start_a_queue() {
        let count = std::cell::Cell::new(0);
        let out = stream(20.0, 5, |_| {
            count.set(count.get() + 1);
            if count.get() % 100 == 0 { 300.0 } else { 15.0 }
        });
        assert!(out.fps > 50.0, "{} fps", out.fps);
        // 300 KB take 120 ms by themselves.
        assert!(out.worst_age <= 180, "worst {}", out.worst_age);
    }

    #[test]
    fn a_viewer_that_never_confirms_does_not_hold_anything_back() {
        let start = Instant::now();
        let mut gate = FlowGate::default();
        for i in 1..1000 {
            gate.sent([1], i, 100_000, start + ms(i as u64));
        }
        assert!(gate.has_room(0, start + ms(5000)));
    }

    #[test]
    fn the_slowest_viewer_decides_until_it_leaves() {
        let start = Instant::now();
        let mut gate = FlowGate::default();
        gate.arrived(1, 0, start);
        gate.arrived(2, 0, start);
        gate.sent([1, 2], 1, 1000, start);
        gate.arrived(1, 1, start + ms(5));
        gate.arrived(2, 1, start + ms(5));
        gate.sent([1, 2], 2, 1000, start + ms(16));
        gate.arrived(1, 2, start + ms(21));
        assert!(!gate.has_room(0, start + ms(100)));
        gate.left(2);
        assert!(gate.has_room(0, start + ms(100)));
    }

    #[test]
    fn a_confirmation_may_overtake_the_record_of_its_frame() {
        let start = Instant::now();
        let mut gate = FlowGate::default();
        gate.arrived(1, 0, start);
        gate.sent([1], 1, 1000, start);
        gate.arrived(1, 1, start + ms(5));
        gate.arrived(1, 2, start + ms(20));
        gate.sent([1], 2, 1000, start + ms(21));
        assert!(gate.has_room(0, start + ms(500)));
    }
}
