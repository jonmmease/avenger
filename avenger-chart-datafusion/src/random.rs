//! The random stream shared by the physical expressions of one node. The SQL function
//! reads the extension installed by the graph without a dependency on the graph.

use std::{any::Any, sync::Mutex};

use datafusion_common::{
    config::{ConfigEntry, ConfigExtension, ExtensionOptions},
    plan_err, Result,
};
use rand_chacha::{
    rand_core::{RngCore, SeedableRng},
    ChaCha8Rng,
};

#[derive(Debug)]
pub struct Random(Mutex<ChaCha8Rng>);

impl Random {
    pub fn new(seed: [u8; 32]) -> Self {
        Self(Mutex::new(ChaCha8Rng::from_seed(seed)))
    }

    /// Only the execution holding the physical plan may reset its stream.
    pub fn reset(&self, seed: [u8; 32]) {
        *self.0.lock().unwrap() = ChaCha8Rng::from_seed(seed);
    }

    pub fn values(&self, rows: usize) -> Vec<f64> {
        let mut stream = self.0.lock().unwrap();
        // A uniform integer with 53 bits is exactly representable and never rounds to 1.
        (0..rows)
            .map(|_| (stream.next_u64() >> 11) as f64 / (1u64 << 53) as f64)
            .collect()
    }
}

impl ConfigExtension for Random {
    const PREFIX: &'static str = "avenger_random";
}

impl ExtensionOptions for Random {
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
    fn cloned(&self) -> Box<dyn ExtensionOptions> {
        Box::new(Self(Mutex::new(self.0.lock().unwrap().clone())))
    }
    fn set(&mut self, key: &str, _: &str) -> Result<()> {
        plan_err!("unknown random stream option {key}")
    }
    fn entries(&self) -> Vec<ConfigEntry> {
        Vec::new()
    }
}
