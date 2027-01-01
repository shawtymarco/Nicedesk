//! Thins out mouse moves for phones.
//!
//! Every event the controlled side injects costs a phone noticeable CPU time, and its apps see at
//! most one position per screen refresh. A mouse that reports 1000 times a second would keep more
//! than one core of it busy, so only the newest position goes out, at most once per `INTERVAL`.

use super::Data;
use crate::common::input::{MOUSE_TYPE_MASK, MOUSE_TYPE_MOVE};
use base::message_proto::message;
use hbb_common::tokio::time::Instant;
use std::time::Duration;

const INTERVAL: Duration = Duration::from_millis(4);

#[derive(Default)]
pub struct MouseMoves {
    waiting: Option<Data>,
    last_sent: Option<Instant>,
}

impl MouseMoves {
    /// Returns what has to be sent now, in this order.
    pub fn pass(&mut self, data: Data, now: Instant) -> [Option<Data>; 2] {
        if !is_move(&data) {
            return [self.waiting.take(), Some(data)];
        }
        if self.last_sent.map_or(false, |sent| now < sent + INTERVAL) {
            self.waiting = Some(data);
            return [None, None];
        }
        self.waiting = None;
        self.last_sent = Some(now);
        [None, Some(data)]
    }

    /// The position the mouse stopped at, once it is due.
    pub async fn next_due(&mut self) -> Data {
        match (self.waiting.is_some(), self.last_sent) {
            (true, Some(sent)) => hbb_common::tokio::time::sleep_until(sent + INTERVAL).await,
            _ => std::future::pending().await,
        }
        self.last_sent = Some(Instant::now());
        match self.waiting.take() {
            Some(data) => data,
            None => std::future::pending().await,
        }
    }
}

fn is_move(data: &Data) -> bool {
    let Data::Message(msg) = data else {
        return false;
    };
    matches!(&msg.union, Some(message::Union::MouseEvent(e)) if e.mask & MOUSE_TYPE_MASK == MOUSE_TYPE_MOVE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use base::message_proto::{Message, MouseEvent};
    use hbb_common::tokio;

    fn mouse(mask: i32, x: i32) -> Data {
        let mut msg = Message::new();
        msg.set_mouse_event(MouseEvent {
            mask,
            x,
            ..Default::default()
        });
        Data::Message(msg)
    }

    fn xs(sent: impl IntoIterator<Item = Option<Data>>) -> Vec<i32> {
        sent.into_iter()
            .flatten()
            .map(|data| match data {
                Data::Message(msg) => msg.mouse_event().x,
                _ => unreachable!(),
            })
            .collect()
    }

    #[test]
    fn sends_the_newest_position_once_per_interval() {
        let start = Instant::now();
        let mut moves = MouseMoves::default();
        let sent: Vec<i32> = (0..12)
            .flat_map(|ms| xs(moves.pass(mouse(0, ms), start + Duration::from_millis(ms as _))))
            .collect();
        assert_eq!(sent, vec![0, 4, 8]);
    }

    #[test]
    fn a_button_keeps_its_place_after_the_last_move() {
        let start = Instant::now();
        let mut moves = MouseMoves::default();
        moves.pass(mouse(0, 1), start);
        moves.pass(mouse(0, 2), start);
        assert_eq!(xs(moves.pass(mouse(9, 3), start)), vec![2, 3]);
        assert_eq!(xs(moves.pass(mouse(10, 4), start)), vec![4]);
    }

    #[tokio::test]
    async fn the_position_the_mouse_stops_at_is_sent() {
        let mut moves = MouseMoves::default();
        moves.pass(mouse(0, 1), Instant::now());
        moves.pass(mouse(0, 2), Instant::now());
        let sent = tokio::time::timeout(Duration::from_secs(1), moves.next_due()).await;
        assert_eq!(xs([sent.ok()]), vec![2]);
        let more = tokio::time::timeout(Duration::from_millis(50), moves.next_due()).await;
        assert!(more.is_err());
    }
}
