use super::*;

#[derive(Default)]
pub(crate) struct Storage {
    reply: [u32; 8],
    blocks: Vec<Vec<u128>>,
    used: usize,
}
fn bytes<T: arrow_buffer::ArrowNativeType>(v: &[T]) -> &[u8] {
    use arrow_buffer::ToByteSlice;
    v.to_byte_slice()
}
impl Storage {
    pub fn address(&self) -> u32 {
        self.reply.as_ptr() as u32
    }
    fn save(&mut self, data: &[u8]) -> Result<u32> {
        if data.is_empty() {
            return Ok(0);
        }
        self.used = self
            .used
            .checked_add(data.len())
            .filter(|v| *v <= abi::FRAME_LIMIT - abi::REPLY)
            .ok_or("Wasm reply exceeds 64 MiB")?;
        let mut block = vec![0u128; data.len().div_ceil(16)];
        // All bit patterns are valid for u128. The allocation is aligned for decimal values.
        unsafe {
            std::ptr::copy_nonoverlapping(data.as_ptr(), block.as_mut_ptr().cast(), data.len())
        }
        let p = block.as_ptr() as u32;
        self.blocks.push(block);
        Ok(p)
    }
    pub fn error(&mut self, mut message: String) {
        if message.len() > abi::MESSAGE_LIMIT {
            message.truncate(message.floor_char_boundary(abi::MESSAGE_LIMIT));
        }
        *self = Self::default();
        self.reply = [
            abi::ERROR,
            1,
            self.save(message.as_bytes()).expect("bounded error"),
            message.len() as u32,
            0,
            0,
            0,
            0,
        ];
    }
    pub fn states(&mut self, s: Vec<Vec<u8>>) -> Result<()> {
        let limit = abi::FRAME_LIMIT - abi::REPLY - 4 * (s.len() + 1);
        let mut offsets = vec![0u32];
        let mut data = vec![];
        for item in s {
            if item.len() > abi::STATE_LIMIT || data.len() + item.len() > limit {
                return Err("aggregate state exceeds limit".into());
            }
            data.extend(item);
            offsets.push(data.len() as u32);
        }
        self.reply = [
            abi::STATES,
            offsets.len() as u32 - 1,
            self.save(bytes(&offsets))?,
            self.save(&data)?,
            data.len() as u32,
            0,
            0,
            0,
        ];
        Ok(())
    }
    pub fn array(&mut self, arrays: &[ArrayRef], t: &DataType, n: usize) -> Result<()> {
        let ptr = self.node(arrays, t, n, None)?;
        self.reply = [abi::ARRAY, n as u32, ptr, 0, 0, 0, 0, 0];
        Ok(())
    }
    fn node(
        &mut self,
        arrays: &[ArrayRef],
        t: &DataType,
        n: usize,
        parent: Option<&[u8]>,
    ) -> Result<u32> {
        let mut total = 0usize;
        for a in arrays {
            total = total.checked_add(a.len()).ok_or("length overflow")?;
            if a.data_type() != t {
                return Err(format!("expected {t}, got {}", a.data_type()));
            }
        }
        if (matches!(t, DataType::List(_) | DataType::Binary | DataType::Utf8)
            && n >= abi::FRAME_LIMIT / 4)
            || n != total
            || n > abi::FRAME_LIMIT * 8
        {
            return Err("wrong result length".into());
        }
        let mut validity = vec![0u8; n.div_ceil(8)];
        let mut nulls = 0;
        let mut row = 0;
        let mut values = vec![];
        let mut offsets = vec![0i32];
        let mut children = vec![];
        let mut list = vec![];
        use DataType::*;
        let width = match t {
            Int64 | Float64 | Timestamp(..) => 8,
            Date32 => 4,
            Decimal128(..) => 16,
            Decimal256(..) => 32,
            _ => 0,
        };
        if width > 0 {
            values.resize(
                n.checked_mul(width)
                    .filter(|v| *v <= abi::FRAME_LIMIT)
                    .ok_or("oversized column")?,
                0,
            )
        }
        if t == &Boolean {
            values.resize(n.div_ceil(8), 0)
        }
        for a in arrays {
            let data = a.to_data();
            for i in 0..a.len() {
                let bit = 1 << (row % 8);
                let valid = parent.is_none_or(|v| v[row / 8] & bit != 0) && a.is_valid(i);
                if valid {
                    validity[row / 8] |= bit;
                } else {
                    nulls += 1;
                }
                match t {
                    Struct(_) => {}
                    List(_) => {
                        let mut end = *offsets.last().unwrap();
                        if valid {
                            let child = typed::<ListArray>(a).value(i);
                            end = end
                                .checked_add(
                                    i32::try_from(child.len()).map_err(|_| "list too long")?,
                                )
                                .ok_or("list too long")?;
                            if !child.is_empty() {
                                list.push(child)
                            }
                        }
                        offsets.push(end);
                    }
                    Utf8 | Binary => {
                        if valid {
                            let v = if t == &Utf8 {
                                typed::<StringArray>(a).value(i).as_bytes()
                            } else {
                                typed::<BinaryArray>(a).value(i)
                            };
                            if v.len() > abi::FRAME_LIMIT - values.len() {
                                return Err("column too large".into());
                            }
                            values.extend_from_slice(v);
                        }
                        offsets.push(values.len() as i32);
                    }
                    Boolean => {
                        if valid && typed::<BooleanArray>(a).value(i) {
                            values[row / 8] |= bit;
                        }
                    }
                    _ if width > 0 => {
                        if valid {
                            let start = (data.offset() + i) * width;
                            values[row * width..][..width]
                                .copy_from_slice(&data.buffers()[0][start..][..width]);
                        }
                    }
                    _ => return Err("unsupported result type".into()),
                }
                row += 1;
            }
        }
        let mut buffers = vec![if nulls == 0 { 0 } else { self.save(&validity)? }];
        if matches!(t, List(_) | Utf8 | Binary) {
            buffers.push(self.save(bytes(&offsets))?)
        }
        match t {
            Struct(fields) => {
                for (i, field) in fields.iter().enumerate() {
                    let cols = arrays
                        .iter()
                        .map(|a| typed::<StructArray>(a).column(i).clone())
                        .collect::<Vec<_>>();
                    children.push(self.node(&cols, field.data_type(), n, Some(&validity))?);
                }
            }
            List(f) => children.push(self.node(&list, f.data_type(), offsets[n] as usize, None)?),
            _ => buffers.push(self.save(&values)?),
        }
        let mut d = [0u32; 16];
        d[0] = n as u32;
        d[2] = nulls;
        d[6] = buffers.len() as u32;
        d[8] = children.len() as u32;
        d[10] = self.save(bytes(&buffers))?;
        d[11] = self.save(bytes(&children))?;
        self.save(bytes(&d))
    }
}
