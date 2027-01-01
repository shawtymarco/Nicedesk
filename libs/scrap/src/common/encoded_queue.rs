use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

// About 50 ms at 60 fps. Anything older is not worth showing on a live screen.
const MAX_QUEUED_FRAMES: usize = 3;
const KEY_FRAME_RETRY: Duration = Duration::from_secs(1);

pub struct EncodedFrame {
    pub data: Vec<u8>,
    pub key: bool,
    pub pts_us: i64,
}

/// Frames a hardware encoder produced and the network has not taken yet.
///
/// A delta frame is useless once a frame before it is gone, so an overflow drops the whole
/// backlog and waits for the next key frame.
#[derive(Default)]
pub struct EncodedQueue {
    frames: VecDeque<EncodedFrame>,
    config: Vec<u8>,
    key_requested: Option<Instant>,
}

impl EncodedQueue {
    pub fn set_config(&mut self, config: &[u8]) {
        self.config = config.to_vec();
    }

    /// Returns true if the encoder has to be asked for a key frame.
    pub fn push(&mut self, data: &[u8], key: bool, pts_us: i64, now: Instant) -> bool {
        if key {
            self.frames.clear();
            self.key_requested = None;
            let mut full = Vec::with_capacity(self.config.len() + data.len());
            if !data.starts_with(&self.config) {
                full.extend_from_slice(&self.config);
            }
            full.extend_from_slice(data);
            self.frames.push_back(EncodedFrame {
                data: full,
                key,
                pts_us,
            });
            return false;
        }
        if let Some(requested) = self.key_requested {
            if now.duration_since(requested) < KEY_FRAME_RETRY {
                return false;
            }
            self.key_requested = Some(now);
            return true;
        }
        if self.frames.len() >= MAX_QUEUED_FRAMES {
            self.frames.clear();
            self.key_requested = Some(now);
            return true;
        }
        self.frames.push_back(EncodedFrame {
            data: data.to_vec(),
            key,
            pts_us,
        });
        false
    }

    pub fn pop(&mut self) -> Option<EncodedFrame> {
        self.frames.pop_front()
    }

    pub fn len(&self) -> usize {
        self.frames.len()
    }

    pub fn bytes(&self) -> usize {
        self.frames.iter().map(|frame| frame.data.len()).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn datas(q: &mut EncodedQueue) -> Vec<Vec<u8>> {
        std::iter::from_fn(|| q.pop()).map(|f| f.data).collect()
    }

    #[test]
    fn key_frame_carries_codec_config_once() {
        let now = Instant::now();
        let mut q = EncodedQueue::default();
        q.set_config(b"cfg");
        assert!(!q.push(b"key", true, 0, now));
        assert_eq!(datas(&mut q), vec![b"cfgkey".to_vec()]);
        assert!(!q.push(b"cfgkey", true, 0, now));
        assert_eq!(datas(&mut q), vec![b"cfgkey".to_vec()]);
    }

    #[test]
    fn overflow_drops_backlog_until_next_key_frame() {
        let now = Instant::now();
        let mut q = EncodedQueue::default();
        assert!(!q.push(b"k", true, 0, now));
        assert!(!q.push(b"1", false, 1, now));
        assert!(!q.push(b"2", false, 2, now));
        assert!(q.push(b"3", false, 3, now));
        assert!(q.pop().is_none());
        assert!(!q.push(b"4", false, 4, now));
        assert!(q.pop().is_none());
        assert!(!q.push(b"K", true, 5, now));
        assert!(!q.push(b"6", false, 6, now));
        assert_eq!(datas(&mut q), vec![b"K".to_vec(), b"6".to_vec()]);
    }

    #[test]
    fn key_frame_request_is_repeated_when_ignored() {
        let now = Instant::now();
        let mut q = EncodedQueue::default();
        for i in 0..MAX_QUEUED_FRAMES {
            assert!(!q.push(b"d", false, i as _, now));
        }
        assert!(q.push(b"d", false, 9, now));
        assert!(!q.push(b"d", false, 10, now + KEY_FRAME_RETRY / 2));
        assert!(q.push(b"d", false, 11, now + KEY_FRAME_RETRY));
    }

    #[test]
    fn key_frame_replaces_frames_still_waiting() {
        let now = Instant::now();
        let mut q = EncodedQueue::default();
        q.push(b"k", true, 0, now);
        q.push(b"1", false, 1, now);
        q.push(b"K", true, 2, now);
        assert_eq!(datas(&mut q), vec![b"K".to_vec()]);
    }
}
