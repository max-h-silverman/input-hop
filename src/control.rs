#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::Held::*;
    const SHIFT: Held = Key(0x2a);
    const LEFT: Held = Button(0);

    #[test]
    fn blackhole_expires_both_ends_and_releases_only_owned_inputs() {
        for held in [SHIFT, LEFT] {
            let mut lease = Lease::new(0);
            let mut receiver = Receiver::default();
            assert!(receiver.start(7));
            assert!(receiver.apply(7, 1, Input::Transition(held, true), |_| true));
            let challenge = lease.challenge(500).unwrap();
            assert!(lease.receive(550, challenge));
            assert!(lease.alive(2549));
            assert!(!lease.alive(2550));
            let mut released = Vec::new();
            assert!(receiver.stop(|event| {
                released.push(event);
                true
            }));
            assert_eq!(released, vec![Input::Transition(held, false)]);
            assert!(receiver.stop(|_| panic!("cleanup replayed")));
            assert!(
                !receiver.apply(7, 2, Input::Transition(held, true), |_| panic!(
                    "stale input"
                ))
            );
        }
    }

    #[test]
    fn failed_release_blocks_the_next_handoff_until_retried() {
        let mut receiver = Receiver::default();
        assert!(receiver.start(7));
        assert!(receiver.apply(7, 1, Input::Transition(SHIFT, true), |_| true));
        assert!(!receiver.apply(7, 2, Input::Transition(LEFT, true), |_| false));
        assert!(!receiver.stop(|_| false));
        assert!(!receiver.start(8));
        assert!(receiver.stop(|event| event == Input::Transition(SHIFT, false)));
        assert!(receiver.start(8));
        assert!(!receiver.apply(7, 1, Input::Motion(1, 2), |_| panic!("obsolete control")));
    }

    #[test]
    fn late_or_replayed_heartbeat_cannot_restore_an_expired_lease() {
        let mut lease = Lease::new(0);
        let challenge = lease.challenge(500).unwrap();
        assert!(!lease.receive(600, challenge.wrapping_add(1)));
        assert!(lease.receive(700, challenge));
        assert!(!lease.receive(750, challenge));
        let next = lease.challenge(1000).unwrap();
        assert!(!lease.receive(2700, next));
    }

    #[test]
    fn windows_rejects_retransmitted_input_after_its_local_deadline() {
        let mut freshness = FreshInput::default();
        let token = freshness.issue(100).unwrap();
        assert!(freshness.accepts(349, token));
        assert!(!freshness.accepts(350, token));
        let next = freshness.issue(350).unwrap();
        assert!(freshness.accepts(350, next));
        assert!(!freshness.accepts(350, token));
    }

    #[test]
    fn a_fresher_token_leaves_room_for_network_delay() {
        let mut freshness = FreshInput::default();
        let old = freshness.issue(100).unwrap();
        assert!(freshness.issue(124).is_none());
        let fresh = freshness.issue(125).expect("refresh after 25 ms");
        assert!(!freshness.accepts(350, old));
        assert!(freshness.accepts(350, fresh));
        assert!(!freshness.accepts(375, fresh));
    }

    #[test]
    fn unacknowledged_input_expires_at_250_ms() {
        let mut outstanding = Outstanding::default();
        assert_eq!(outstanding.sent(10), 1);
        assert_eq!(outstanding.sent(30), 2);
        assert!(!outstanding.expired(259));
        assert!(outstanding.expired(260));
        assert!(!outstanding.ack(3));
        assert!(outstanding.ack(1));
        assert!(!outstanding.expired(279));
        assert!(outstanding.expired(280));
    }
}

use crate::protocol::{Held, Input, nonce};
use std::collections::{HashSet, VecDeque};

pub const LEASE_MS: u64 = 2000;
pub const INPUT_MS: u64 = 250;
const INPUT_TOKEN_REFRESH_MS: u64 = 25;

pub struct Lease {
    fresh: u64,
    next: u64,
    pending: VecDeque<u64>,
}

impl Lease {
    pub fn new(now: u64) -> Self {
        Self {
            fresh: now,
            next: now,
            pending: VecDeque::new(),
        }
    }
    pub fn alive(&self, now: u64) -> bool {
        now.saturating_sub(self.fresh) < LEASE_MS
    }
    pub fn challenge(&mut self, now: u64) -> Option<u64> {
        if !self.alive(now) || now < self.next {
            return None;
        }
        self.next = now + 500;
        let challenge = u64::from_ne_bytes(nonce());
        self.pending.push_back(challenge);
        Some(challenge)
    }
    pub fn receive(&mut self, now: u64, challenge: u64) -> bool {
        if !self.alive(now) {
            return false;
        }
        let Some(index) = self.pending.iter().position(|value| *value == challenge) else {
            return false;
        };
        self.pending.drain(..=index);
        self.fresh = now;
        true
    }
}

#[derive(Default)]
pub struct FreshInput {
    issued: VecDeque<(u64, u64)>,
    next: u64,
}
impl FreshInput {
    pub fn issue(&mut self, now: u64) -> Option<u64> {
        while self
            .issued
            .front()
            .is_some_and(|(_, time)| now.saturating_sub(*time) >= INPUT_MS)
        {
            self.issued.pop_front();
        }
        if now < self.next {
            return None;
        }
        self.next = now + INPUT_TOKEN_REFRESH_MS;
        let token = u64::from_ne_bytes(nonce());
        self.issued.push_back((token, now));
        Some(token)
    }
    pub fn accepts(&self, now: u64, token: u64) -> bool {
        self.issued
            .iter()
            .any(|(issued, time)| *issued == token && now.saturating_sub(*time) < INPUT_MS)
    }
}

#[derive(Default)]
pub struct Outstanding {
    sequence: u64,
    applied: u64,
    pending: VecDeque<(u64, u64)>,
}
impl Outstanding {
    pub fn new(base: u64) -> Self {
        Self {
            sequence: base,
            applied: 0,
            pending: VecDeque::new(),
        }
    }
    pub fn sent(&mut self, now: u64) -> u64 {
        self.sequence += 1;
        self.pending.push_back((self.sequence, now));
        self.sequence
    }
    pub fn ack(&mut self, sequence: u64) -> bool {
        if sequence > self.sequence {
            return false;
        }
        if sequence > self.applied {
            self.applied = sequence;
            while self
                .pending
                .front()
                .is_some_and(|(pending, _)| *pending <= sequence)
            {
                self.pending.pop_front();
            }
        }
        true
    }
    pub fn expired(&self, now: u64) -> bool {
        self.pending
            .front()
            .is_some_and(|(_, sent)| now.saturating_sub(*sent) >= INPUT_MS)
    }
    pub fn queued(&self, sequence: u64) -> Option<u64> {
        self.pending
            .iter()
            .find_map(|(id, queued)| (*id == sequence).then_some(*queued))
    }
    pub fn deadline(&self) -> u64 {
        self.pending
            .front()
            .map_or(u64::MAX, |(_, sent)| sent + INPUT_MS)
    }
    pub fn applied(&self) -> u64 {
        self.applied
    }
    pub fn clear(&mut self) {
        self.pending.clear();
    }
}

#[derive(Default)]
pub struct Receiver {
    control: Option<u64>,
    applied: u64,
    held: HashSet<Held>,
}

impl Receiver {
    pub fn reset_sequence(&mut self) {
        self.applied = 0;
    }

    pub fn start(&mut self, control: u64) -> bool {
        if self.control.is_some() || !self.held.is_empty() {
            return false;
        }
        self.control = Some(control);
        true
    }
    pub fn apply(
        &mut self,
        control: u64,
        sequence: u64,
        event: Input,
        inject: impl FnOnce(Input) -> bool,
    ) -> bool {
        if self.control != Some(control) || sequence <= self.applied {
            return false;
        }
        if !inject(event.clone()) {
            return false;
        }
        if let Input::Transition(held, down) = event {
            if down {
                self.held.insert(held);
            } else {
                self.held.remove(&held);
            }
        }
        self.applied = sequence;
        true
    }
    pub fn stop(&mut self, mut inject: impl FnMut(Input) -> bool) -> bool {
        self.control = None;
        self.held
            .retain(|held| !inject(Input::Transition(*held, false)));
        self.held.is_empty()
    }
    pub fn control(&self) -> Option<u64> {
        self.control
    }
    pub fn empty(&self) -> bool {
        self.held.is_empty()
    }
    pub fn applied(&self) -> u64 {
        self.applied
    }
}
