//! FV-07：以 64 位大端整数独立描述 MSB 位窗口，不依赖生产端的五字节加载。
use super::*;

#[kani::proof]
#[kani::unwind(7)]
fn read_window() {
    let data: [u8; 8] = kani::any();
    let len: usize = kani::any();
    let pos: usize = kani::any();
    let n: u32 = kani::any();
    kani::assume(len <= 8 && pos <= len * 8 && n <= 33);
    let mut b = Bits {
        data: &data[..len],
        pos,
    };
    let end = pos + n as usize;
    let value = if end > len * 8 {
        Err(Incomplete)
    } else if n == 0 {
        Ok(0)
    } else {
        let bits = u64::from_be_bytes(data);
        Ok(((bits >> (64 - end)) & ((1u64 << n) - 1)) as i64)
    };
    if n <= 32 {
        let mut model = Bits {
            data: &data[..len],
            pos,
        };
        assert!(model.field(n).map(i64::from) == value);
        assert!(model.bit_pos() == end.min(len * 8));
        assert!(b.read(n).map(i64::from) == value);
        assert!(b.bit_pos() == end.min(len * 8));
        b.pos = pos;
    }
    let signed = value.map(|v| {
        if n > 0 && v >= (1i64 << (n - 1)) {
            v - (1i64 << n)
        } else {
            v
        }
    });
    assert!(b.read_signed(n) == signed);
    assert!(b.bit_pos() == end.min(len * 8));
}

#[kani::proof]
#[kani::unwind(9)]
fn unary_and_padding() {
    let data: [u8; 4] = kani::any();
    let offset: usize = kani::any();
    kani::assume(offset < 8);
    let mut b = Bits::new(&data);
    b.pos = offset;
    let word = u32::from_be_bytes(data) << offset;
    if word == 0 {
        assert!(b.unary() == Err(Incomplete));
        assert!(b.bit_pos() == 32);
    } else {
        let zeros = word.leading_zeros();
        assert!(b.unary() == Ok(u64::from(zeros)));
        assert!(b.bit_pos() == offset + zeros as usize + 1);
    }
    b.pos = offset;
    let pad = if offset == 0 { 0 } else { 8 - offset };
    assert!(b.align() == Ok(u32::from(data[0]) & ((1 << pad) - 1)));
    assert!(b.bit_pos() == offset + pad);
}

// 同一读取契约的逐字节规格。只取当前字段覆盖的字节，避免相邻符号字段影响控制流。
impl<'a> Bits<'a> {
    pub(crate) fn field(&mut self, mut n: u32) -> Result<u32, Incomplete> {
        let b = self;
        assert!(n <= 32);
        let mut value = 0u32;
        while n > 0 {
            let Some(&byte) = b.data.get(b.pos / 8) else {
                return Err(Incomplete);
            };
            let left = 8 - (b.pos % 8) as u32;
            let take = if n < left { n } else { left };
            let part = u32::from(byte) >> (left - take);
            value = (value << take) | (part & ((1 << take) - 1));
            b.pos += take as usize;
            n -= take;
        }
        Ok(value)
    }
}
