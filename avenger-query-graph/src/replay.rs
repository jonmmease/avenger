//! Time and randomness for a host that replays frame by frame. The host advances the
//! clock only between passes, so every graph of a frame reads the same timestamp.

use std::sync::{Arc, Mutex};

use avenger_chart_datafusion::random::Random;
use chrono::{DateTime, Utc};
use datafusion::{execution::SessionState, prelude::SessionConfig};

#[derive(Debug)]
pub struct Replay {
    now: Mutex<DateTime<Utc>>,
    seed: u64,
}

impl Replay {
    pub fn new(start: DateTime<Utc>, seed: u64) -> Arc<Self> {
        Arc::new(Self {
            now: Mutex::new(start),
            seed,
        })
    }

    /// Use one partition so the order of evaluation doesn't depend on the host's CPUs.
    pub fn config(self: &Arc<Self>) -> SessionConfig {
        let mut config = SessionConfig::new()
            .with_target_partitions(1)
            .with_extension(self.clone())
            .with_extension(Arc::new(avenger_chart_datafusion::ReplayStart(self.time())));
        // Statements evaluated while the project is opening precede the graph.
        config
            .options_mut()
            .extensions
            .insert(Random::new(self.stream(Part::Open, 0)));
        config
    }

    pub fn set_time(&self, time: DateTime<Utc>) {
        *self.now.lock().unwrap() = time;
    }

    pub fn time(&self) -> DateTime<Utc> {
        *self.now.lock().unwrap()
    }

    pub(crate) fn of(state: &SessionState) -> Option<Arc<Self>> {
        state.config().get_extension::<Self>()
    }

    /// These positions are part of a document, unlike provider addresses or store IDs.
    pub(crate) fn stream(&self, part: Part, node: usize) -> Seed {
        let position = match part {
            Part::Open => 0,
            Part::Charts => 1,
            Part::Value(i) => 2 + 2 * i as u64,
            Part::Table(i) => 3 + 2 * i as u64,
        };
        let mut bytes = [0; 32];
        let words = [
            self.seed,
            self.time().timestamp_micros() as u64,
            position,
            node as u64,
        ];
        for (chunk, word) in bytes.chunks_exact_mut(8).zip(words) {
            chunk.copy_from_slice(&word.to_le_bytes());
        }
        bytes
    }
}

pub(crate) type Seed = [u8; 32];

#[derive(Clone, Copy)]
pub(crate) enum Part {
    Open,
    Charts,
    Value(usize),
    Table(usize),
}

/// Give a new physical plan its own stream. Expressions can read either the session
/// config or the snapshot in its execution properties. Preserve the start time.
pub(crate) fn seeded(state: &SessionState, seed: Seed) -> SessionState {
    let mut state = state.clone();
    state
        .config_mut()
        .options_mut()
        .extensions
        .insert(Random::new(seed));
    state.execution_props_mut().config_options = Some(state.config_options().clone());
    state
}
