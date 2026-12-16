//! Each outer call has its own mailbox. Reentrant calls use the same
//! mailbox and return in stack order while the import holds its Caller.
use super::{
    guest::{Action, Guest, Outcome},
    Clock,
};
use std::{
    sync::{Arc, Condvar, Mutex},
    time::Duration,
};
use wasmtime::Val;

pub(super) enum Event {
    Call(Action),
    Return(Result<Option<Val>, ()>),
    Import(usize, Vec<Val>),
    Done(Outcome, Option<Box<Guest>>),
}
impl Event {
    fn to_owner(&self) -> bool {
        matches!(self, Self::Import(..) | Self::Done(..))
    }
}
#[derive(Default)]
pub(super) struct Transfer {
    pub observed: bool,
    pub bytes: Vec<u8>,
}
impl Transfer {
    pub fn copy(&mut self, src: &[u8]) -> Option<()> {
        if src.len() > 16 << 20 {
            return None;
        }
        self.bytes.clear();
        self.bytes.try_reserve_exact(src.len()).ok()?;
        self.bytes.extend_from_slice(src);
        self.observed = true;
        Some(())
    }
}
type Packet = (usize, Event, Transfer);
#[derive(Default)]
struct Slot {
    packet: Option<Packet>,
    closed: bool,
}
pub(super) struct Mailbox {
    pub clock: Clock,
    slot: Mutex<Slot>,
    ready: Condvar,
}
impl Mailbox {
    pub fn new(clock: Clock) -> Arc<Self> {
        Arc::new(Self {
            clock,
            slot: Mutex::default(),
            ready: Condvar::new(),
        })
    }
    pub fn send(&self, depth: usize, event: Event, data: Transfer) -> Option<()> {
        let mut slot = self.slot.lock().ok()?;
        if slot.closed || slot.packet.is_some() || !self.clock.live() {
            return None;
        }
        slot.packet = Some((depth, event, data));
        self.ready.notify_all();
        Some(())
    }
    pub fn receive(&self, owner: bool) -> Option<Packet> {
        let mut slot = self.slot.lock().ok()?;
        while !slot.closed && self.clock.live() {
            if slot
                .packet
                .as_ref()
                .is_some_and(|(_, e, _)| e.to_owner() == owner)
            {
                return slot.packet.take();
            }
            slot = self
                .ready
                .wait_timeout(slot, Duration::from_millis(5))
                .ok()?
                .0;
        }
        None
    }
    pub fn close(&self) {
        let mut slot = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        slot.closed = true;
        let pending = slot.packet.take();
        self.ready.notify_all();
        drop(slot);
        drop(pending);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::atomic::{AtomicBool, Ordering},
        time::Instant,
    };
    #[test]
    fn cancellation_wakes_both_sides_of_a_callback() {
        for consumed in [false, true] {
            let clock = Clock {
                cancel: Arc::new(AtomicBool::new(false)),
                deadline: Instant::now() + Duration::from_secs(1),
            };
            let pipe = Mailbox::new(clock);
            pipe.send(2, Event::Import(0, vec![]), Transfer::default())
                .unwrap();
            if consumed {
                assert!(pipe.receive(true).is_some())
            }
            let peer = pipe.clone();
            let thread = std::thread::spawn(move || assert!(peer.receive(false).is_none()));
            pipe.clock.cancel.store(true, Ordering::Release);
            assert!(pipe.receive(true).is_none());
            pipe.close();
            thread.join().unwrap();
        }
    }
}
