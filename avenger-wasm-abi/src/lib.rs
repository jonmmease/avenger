//! Wire types for import-free wasm32 functions. All words are little endian.
use serde::{Deserialize, Serialize};

pub const SECTION: &str = "avenger:function";
pub const ABI: u32 = 0;
pub const MODULE_LIMIT: usize = 8 << 20;
pub const METADATA_LIMIT: usize = 64 << 10;
pub const FRAME_LIMIT: usize = 64 << 20;
pub const STATE_LIMIT: usize = 1 << 20;
pub const MESSAGE_LIMIT: usize = 4096;
pub const MEMORY_PAGES: u64 = 4096;
pub const DESCRIPTOR: usize = 64;
pub const REQUEST: usize = 48;
pub const REPLY: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Lifetime {
    Reusable,
    SingleCall,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Metadata<K, T> {
    pub abi: u32,
    pub lifetime: Lifetime,
    pub functions: Vec<Signature<K, T>>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Signature<K, T> {
    pub name: String,
    pub kind: K,
    pub inputs: Vec<Input<T>>,
    pub output: T,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Input<T> {
    pub ty: T,
    pub constant: bool,
}

#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Scalar = 1,
    Partition = 2,
    Initialize = 3,
    Update = 4,
    Merge = 5,
    Finalize = 6,
}
impl Op {
    pub fn from_word(word: u32) -> Option<Self> {
        use Op::*;
        Some(match word {
            1 => Scalar,
            2 => Partition,
            3 => Initialize,
            4 => Update,
            5 => Merge,
            6 => Finalize,
            _ => return None,
        })
    }
    pub fn returns_states(self) -> bool {
        matches!(self, Self::Initialize | Self::Update | Self::Merge)
    }
    pub fn columns(self) -> bool {
        matches!(self, Self::Scalar | Self::Partition | Self::Update)
    }
}
pub const ARRAY: u32 = 1;
pub const STATES: u32 = 2;
pub const ERROR: u32 = 3;
