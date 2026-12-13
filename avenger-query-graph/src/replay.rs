//! The host advances the clock between passes. Every query of a frame sees the same time.

use std::sync::{Arc, Mutex};

use chrono::{DateTime, Utc};
use datafusion::{execution::SessionState, prelude::SessionConfig};

#[derive(Debug)]
pub struct ReplayClock(Mutex<DateTime<Utc>>);

impl ReplayClock {
    pub fn new(start: DateTime<Utc>) -> Arc<Self> {
        Arc::new(Self(Mutex::new(start)))
    }

    pub fn config(self: &Arc<Self>) -> SessionConfig {
        SessionConfig::new()
            .with_extension(self.clone())
            .with_extension(Arc::new(avenger_chart_datafusion::ReplayStart(self.time())))
    }

    pub fn set_time(&self, time: DateTime<Utc>) {
        *self.0.lock().unwrap() = time;
    }

    pub fn time(&self) -> DateTime<Utc> {
        *self.0.lock().unwrap()
    }

    pub(crate) fn of(state: &SessionState) -> Option<Arc<Self>> {
        state.config().get_extension::<Self>()
    }
}
