//! FV-11/12：构造完整码流，从生产入口解码。只在 Kani 中编译。
use super::*;

// 96 kHz、24 位、16 样本、独立立体声、两个常量子帧。
#[kani::proof]
#[kani::stub(crate::bits::Bits::read, crate::bits::Bits::field)]
#[kani::unwind(18)]
fn frame_stereo() {
    let l = kani::any::<i32>() >> 8;
    let r = kani::any::<i32>() >> 8;
    let [_, a, b, c] = l.to_be_bytes();
    let [_, d, e, f] = r.to_be_bytes();
    let tail: u16 = kani::any();
    let [h, t] = tail.to_be_bytes();
    let data = [
        0xff, 0xf8, 0x6b, 0x1c, 0, 15, 0x15, 0, a, b, c, 0, d, e, f, h, t, 0xaa,
    ];
    let params = StreamParams {
        sample_rate: 96_000,
        channels: 2,
        bits: 24,
    };
    let mut out = [123i32; 33];
    let a = decode(&data, &params, 16, &mut [0; 32], &mut out);
    if tail != crc16(&data[..15]) {
        assert!(a.result == Err(FrameError::Bad(FlacError::FrameCrc)));
        let index: usize = kani::any();
        kani::assume(index < 33);
        assert!(out[index] == 123);
        return;
    }
    assert!(
        a.result
            == Ok(Decoded {
                len: 17,
                block_size: 16,
                variable: false,
                number: 0
            })
    );
    assert!(a.bits == 136 && out[32] == 123);
    for i in 0..16 {
        assert!(out[2 * i] == l && out[2 * i + 1] == r);
    }
}

// FV-08：两类 Rice 码的所有非 escape 参数。使用生产位读取器。
#[kani::proof]
#[kani::unwind(7)]
fn rice_payload() {
    let k: u32 = kani::any();
    kani::assume(k <= 30);
    let q = kani::any::<u32>() & 7;
    let low = u64::from(kani::any::<u32>()) & ((1u64 << k) - 1);
    let end = q + 1 + k;
    let encoded = (1u64 << (63 - q)) | (low << (64 - end));
    let word = encoded.to_be_bytes();
    let bytes = &word[..5];
    let mut b = Bits::new(bytes);
    let got = rice_value(&mut b, k);
    let u = u64::from(q) * (1u64 << k) + low;
    assert!(b.bit_pos() == end as usize);
    if u > 0xffff_ffff {
        assert!(got == Err(FrameError::Bad(FlacError::ResidualOverflow)));
    } else {
        let half = (u / 2) as i64;
        assert!(got == Ok(if u % 2 == 0 { half } else { -half - 1 }));
    }
    let short = (end as usize - 1) / 8;
    let mut b = Bits::new(&bytes[..short]);
    assert!(rice_value(&mut b, k) == Err(FrameError::Incomplete));
    assert!(b.bit_pos() == short * 8);
}

// 两区，每区两个样本。首区扣除一个热身值，次区 escape（位宽 0 或 8）。
#[kani::proof]
#[kani::stub(crate::bits::Bits::read, crate::bits::Bits::field)]
#[kani::unwind(7)]
fn partitions() {
    let x: u8 = kani::any();
    let y: u8 = kani::any();
    let raw: bool = kani::any();
    // 00 0001 | 0001 1 1 | 1111 01000 x y
    let data = [
        0x04,
        0x7f,
        (if raw { 0x40 } else { 0 }) | (x >> 5),
        (x << 3) | (y >> 5),
        y << 3,
    ];
    let mut b = Bits::new(&data);
    let warm: i64 = kani::any();
    let mut out = [warm, 91, 92, 93];
    assert!(residual(&mut b, 1, &mut out).is_ok());
    assert!(out[0] == warm && out[1] == -1);
    assert!(out[2] == if raw { i64::from(x as i8) } else { 0 });
    assert!(out[3] == if raw { i64::from(y as i8) } else { 0 });
    assert!(b.bit_pos() == if raw { 37 } else { 21 });
}

// FV-11：完整子帧必须消费到精确边界，并只写出相应数量的样本。
fn check_subframe(data: &[u8], bits: u32, expected: &[i64]) {
    let mut cursor = Bits::new(data);
    let mut ops = 0;
    let mut out = [i64::MAX; 3];
    assert!(subframe(&mut cursor, bits, &mut out, &mut ops).is_ok());
    assert!(cursor.bit_pos() == data.len() * 8);
    assert!(ops == 3);
    for i in 0..3 {
        assert!(out[i] == expected[i]);
    }
}

#[kani::proof]
#[kani::stub(crate::bits::Bits::read, crate::bits::Bits::field)]
#[kani::unwind(7)]
fn constant_wasted() {
    let x: i16 = kani::any();
    let [a, b] = x.to_be_bytes();
    // 8 个低位省略，标志后 7 个零和终止位。
    check_subframe(&[1, 1, a, b], 24, &[i64::from(x) * 256; 3]);
    let mut cursor = Bits::new(&[1, 0, 0, 1]);
    let mut out = [123i64];
    assert!(
        subframe(&mut cursor, 24, &mut out, &mut 0)
            == Err(FrameError::Bad(FlacError::BadWastedBits))
    );
    assert!(out[0] == 123);
}

#[kani::proof]
#[kani::stub(crate::bits::Bits::read, crate::bits::Bits::field)]
#[kani::unwind(7)]
fn verbatim() {
    let [x, y, z]: [i16; 3] = kani::any();
    let [a, b] = x.to_be_bytes();
    let [c, d] = y.to_be_bytes();
    let [e, f] = z.to_be_bytes();
    check_subframe(&[2, a, b, c, d, e, f], 16, &[x.into(), y.into(), z.into()]);
}

#[kani::proof]
#[kani::stub(crate::bits::Bits::read, crate::bits::Bits::field)]
#[kani::unwind(7)]
fn fixed_subframe() {
    let x: i16 = kani::any();
    let y: i8 = kani::any();
    let z: i8 = kani::any();
    let [_, a, b, c] = i32::from(x).to_be_bytes();
    let first = i64::from(x);
    let second = first + i64::from(y);
    // Fixed 1 阶，Rice2 escape 8 位。
    check_subframe(
        &[0x12, a, b, c, 0x43, 0xe8, y as u8, z as u8],
        24,
        &[first, second, second + i64::from(z)],
    );
}

#[kani::proof]
#[kani::stub(crate::bits::Bits::read, crate::bits::Bits::field)]
#[kani::unwind(7)]
fn lpc_subframe() {
    let [x, y, z]: [i8; 3] = kani::any();
    let [a, b] = i16::from(x).to_be_bytes();
    let first = i64::from(x);
    let second = (3 * first).div_euclid(2) + i64::from(y);
    let third = (3 * second).div_euclid(2) + i64::from(z);
    // LPC 1 阶，7 位系数 3，右移 1，Rice2 escape 8 位。
    check_subframe(
        &[0x40, a, b, 0x60, 0x83, 0x43, 0xe8, y as u8, z as u8],
        16,
        &[first, second, third],
    );
}

// FV-12：44.1 kHz/16 位，最后一个短帧。中置用一阶固定预测，差声道为 17 位常量。
// 首样本与差值留足幅度，覆盖所有正负 8 位残差和奇偶差值。
#[kani::proof]
#[kani::stub(crate::bits::Bits::read, crate::bits::Bits::field)]
#[kani::unwind(21)]
fn frame_mid_side() {
    let mid = kani::any::<i16>() >> 1;
    let side = kani::any::<i16>() >> 1;
    let [x, y, z]: [i8; 3] = kani::any();
    let [a, b] = mid.to_be_bytes();
    let [_, d, e, f] = (i32::from(side) << 7).to_be_bytes();
    let pad = kani::any::<u8>() & 127;
    let tail: u16 = kani::any();
    let [h, t] = tail.to_be_bytes();
    let data = [
        0xff,
        0xf8,
        0x69,
        0xa8,
        0,
        3,
        0x5c,
        0x12,
        a,
        b,
        0x43,
        0xe8,
        x as u8,
        y as u8,
        z as u8,
        0,
        d,
        e,
        f | pad,
        h,
        t,
    ];
    let params = StreamParams {
        sample_rate: 44_100,
        channels: 2,
        bits: 16,
    };
    let mut out = [123i32; 8];
    let a = decode(&data, &params, 4, &mut [0; 8], &mut out);
    if pad != 0 {
        assert!(a.result == Err(FrameError::Bad(FlacError::NonZeroPadding)));
        assert!(a.bits == 152);
    } else if tail != crc16(&data[..19]) {
        assert!(a.result == Err(FrameError::Bad(FlacError::FrameCrc)));
        assert!(a.bits == 168);
    } else {
        assert!(
            a.result
                == Ok(Decoded {
                    len: 21,
                    block_size: 4,
                    variable: false,
                    number: 0
                })
        );
        assert!(a.bits == 168);
        let mut m = i32::from(mid);
        let delta = i32::from(side);
        for (i, r) in [0, x, y, z].into_iter().enumerate() {
            m += i32::from(r);
            let right = m - delta.div_euclid(2);
            assert!(out[2 * i] == right + delta && out[2 * i + 1] == right);
        }
        return;
    }
    for sample in out {
        assert!(sample == 123);
    }
}
