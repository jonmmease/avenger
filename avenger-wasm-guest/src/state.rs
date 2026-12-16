use super::*;
use abi::Op;
use input::Call;

/// Encode one group. Implement this trait directly for custom state formats.
pub trait State: Sized {
    fn encode(&self) -> Result<Vec<u8>>;
    fn decode(bytes: &[u8]) -> Result<Self>;
}

/// Field encoding used by the State derive.
pub trait Codec: Sized {
    fn write(&self, b: &mut Vec<u8>);
    fn read(b: &mut &[u8]) -> Result<Self>;
}
macro_rules! fixed{
 ($($t:ty),*)=>{$(
 impl Codec for $t{
    fn write(&self,b:&mut Vec<u8>){b.extend_from_slice(&self.to_le_bytes())}
    fn read(b:&mut &[u8])->Result<Self>{
       let (start,end)=b.split_at_checked(size_of::<Self>()).ok_or("truncated state")?;
       *b=end;
       Ok(Self::from_le_bytes(start.try_into().unwrap()))
    }
 }
 )*}
}
fixed!(u8, u16, u32, u64, i8, i16, i32, i64, f32, f64);
impl Codec for bool {
    fn write(&self, b: &mut Vec<u8>) {
        b.push(*self as u8)
    }
    fn read(b: &mut &[u8]) -> Result<Self> {
        match u8::read(b)? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err("invalid state flag".into()),
        }
    }
}
impl<T: Codec> Codec for Option<T> {
    fn write(&self, b: &mut Vec<u8>) {
        self.is_some().write(b);
        if let Some(v) = self {
            v.write(b)
        }
    }
    fn read(b: &mut &[u8]) -> Result<Self> {
        bool::read(b)?.then(|| T::read(b)).transpose()
    }
}

/// For a constant argument declare `type Options = Option<i64>`, for
/// example, and accept it as the last argument of all four methods.
/// The aggregate attribute supplies the default unit option.
pub trait Aggregate: State {
    type Input<'a>;
    type Output;
    type Options;
    fn initial(options: Self::Options) -> Self;
    fn update(&mut self, input: Self::Input<'_>, options: Self::Options) -> Result<()>;
    fn merge(&mut self, other: Self, options: Self::Options) -> Result<()>;
    fn finalize(self, options: Self::Options) -> Result<Self::Output>;
}
#[doc(hidden)]
pub fn run<T: Aggregate>(
    call: &Call,
    n: usize,
    options: T::Options,
    inputs: impl for<'a> Fn(&'a [ArrayRef]) -> T::Input<'a>,
    finish: impl Fn(T::Output) -> ArrayRef,
) -> Result<Answer>
where
    T::Options: Clone,
{
    let mut states = vec![];
    let mut output = vec![];
    let mut used = abi::REPLY + 4 * (call.groups + 1);
    for i in 0..call.groups {
        let mut state = match call.op {
            Op::Initialize | Op::Merge => T::initial(options.clone()),
            _ => T::decode(&call.states[i])?,
        };
        match call.op {
            Op::Update => {
                let start = call.ranges[i];
                let len = call.ranges[i + 1] - start;
                let columns = call
                    .columns
                    .iter()
                    .take(n)
                    .flatten()
                    .map(|a| a.slice(start, len))
                    .collect::<Vec<_>>();
                state.update(inputs(&columns), options.clone())?;
            }
            Op::Merge => {
                for partial in &call.states[call.ranges[i]..call.ranges[i + 1]] {
                    state.merge(T::decode(partial)?, options.clone())?;
                }
            }
            Op::Finalize => {
                let value = finish(state.finalize(options.clone())?);
                if value.len() != 1 {
                    return Err("expected one result per group".into());
                }
                output.push(value);
                continue;
            }
            Op::Initialize => {}
            _ => return Err("unexpected aggregate operation".into()),
        }
        let bytes = state.encode()?;
        if bytes.len() > abi::STATE_LIMIT || bytes.len() > abi::FRAME_LIMIT - used {
            return Err("aggregate state exceeds limit".into());
        }
        used += bytes.len();
        states.push(bytes);
    }
    Ok(if call.op == Op::Finalize {
        Answer::Columns(output)
    } else {
        Answer::States(states)
    })
}
