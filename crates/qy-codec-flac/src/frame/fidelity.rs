//! FV-07～12 的交叉回归。全程使用生产读取器和帧解码器，无 Kani 替换。
use super::*;

// 对整个帧做严格前缀、CRC 错误、末尾带下一帧前缀的检查。
fn check_frame(data: &mut [u8], p: StreamParams, expected: &[i32]) {
    let n = data.len();
    let size = expected.len() / 2;
    let mut work = [0i64; 32];
    let mut pcm = [123i32; 33];
    let crc = crc16(&data[..n - 2]);
    data[n - 2..].copy_from_slice(&crc.to_be_bytes());
    for end in 0..n {
        let a = decode(&data[..end], &p, size, &mut work, &mut pcm);
        assert_eq!(a.result, Err(FrameError::Incomplete), "prefix {end}");
        assert_eq!(a.bits, end as u64 * 8);
        assert_eq!(pcm, [123; 33]);
    }
    for (index, error) in [(6, FlacError::HeaderCrc), (n - 1, FlacError::FrameCrc)] {
        data[index] ^= 1;
        let a = decode(data, &p, size, &mut work, &mut pcm);
        assert_eq!(a.result, Err(FrameError::Bad(error)));
        assert_eq!(pcm, [123; 33]);
        data[index] ^= 1;
    }
    let mut joined = [0u8; 23];
    joined[..n].copy_from_slice(data);
    joined[n..n + 2].copy_from_slice(&[0xff, 0xf8]);
    let a = decode(&joined[..n + 2], &p, size, &mut work, &mut pcm);
    assert_eq!(
        a.result,
        Ok(Decoded {
            len: n,
            block_size: size,
            variable: false,
            number: 0
        })
    );
    assert_eq!(a.bits, n as u64 * 8);
    assert_eq!(&pcm[..expected.len()], expected);
    assert_eq!(pcm[expected.len()], 123);
}

#[test]
fn complete_frames_and_all_byte_prefixes() {
    let mut data = [
        0xff, 0xf8, 0x6b, 0x1c, 0, 15, 0x15, 0, 0x80, 0, 0, 0, 0x7f, 0xff, 0xff, 0, 0,
    ];
    let expected =
        core::array::from_fn::<_, 32, _>(|i| if i % 2 == 0 { -8_388_608 } else { 8_388_607 });
    check_frame(
        &mut data,
        StreamParams {
            sample_rate: 96_000,
            channels: 2,
            bits: 24,
        },
        &expected,
    );
    let p = StreamParams {
        sample_rate: 44_100,
        channels: 2,
        bits: 16,
    };
    for delta in [-16_384i32, -17, -1, 0, 1, 1365, 16383] {
        let [_, a, b, c] = (delta << 7).to_be_bytes();
        let mut data = [
            0xff, 0xf8, 0x69, 0xa8, 0, 3, 0x5c, 0x12, 0xff, 0xfe, 0x43, 0xe8, 127, 128, 3, 0, a, b,
            c, 0, 0,
        ];
        let mut expected = [0i32; 8];
        for (pair, mid) in expected.chunks_exact_mut(2).zip([-2, 125, -3, 0]) {
            let right = mid - delta.div_euclid(2);
            pair.copy_from_slice(&[right + delta, right]);
        }
        check_frame(&mut data, p, &expected);
        data[18] |= 1;
        let mut pcm = [123; 8];
        let a = decode(&data, &p, 4, &mut [0; 8], &mut pcm);
        assert_eq!(a.result, Err(FrameError::Bad(FlacError::NonZeroPadding)));
        assert_eq!(pcm, [123; 8]);
    }
}

#[test]
fn lpc_all_orders_multiple_steps() {
    // 非对称历史与系数，独立使用 i128 点积和欧几里得除法。覆盖负数取整和多步依赖。
    for order in 1..=32 {
        for shift in 0..=15 {
            let mut s = [0i64; 36];
            let mut c = [0i64; 32];
            for i in 0..order {
                s[i] = (i as i64 * 179 + 47) % 521 - 260;
                c[i] = ((i as i64 * 5 + 2) % 7 - 3) * (1 << shift.min(12));
            }
            s[order..order + 4].copy_from_slice(&[7, -31, 32, -1]);
            let mut expected = s.map(i128::from);
            for i in order..order + 4 {
                let dot: i128 = expected[i - order..i]
                    .iter()
                    .zip(c[..order].iter().rev())
                    .map(|(&v, &coef)| v * i128::from(coef))
                    .sum();
                expected[i] += dot.div_euclid(1i128 << shift);
            }
            assert_eq!(
                lpc_predict(&mut s[..order + 4], &c[..order], shift, 33),
                Ok(())
            );
            assert_eq!(s.map(i128::from), expected, "order {order}, shift {shift}");
        }
    }
}

#[test]
fn lpc_subframe_and_wasted_bits() {
    let mut ops = 0;
    let mut out = [0i64; 3];
    for (data, bits, samples) in [
        (
            &[0x40, 0xff, 0xfd, 0x60, 0x83, 0x43, 0xe8, 1, 0xff][..],
            16,
            [-3, -4, -7],
        ),
        (&[1, 1, 0x80, 1][..], 24, [-8_388_352; 3]),
        (&[2, 0, 1, 0xff, 0xff, 0x80, 0][..], 16, [1, -1, -32_768]),
    ] {
        let mut b = Bits::new(data);
        assert_eq!(subframe(&mut b, bits, &mut out, &mut ops), Ok(()));
        assert_eq!(out, samples);
        assert_eq!(b.bit_pos(), data.len() * 8);
    }
}

#[test]
fn rice_across_bytes_and_long_zero_runs() {
    // 超出符号窗口的长商。从每个位偏移读入，紧邻的下一位不得被消耗。
    for offset in 0..8usize {
        for q in [0usize, 7, 8, 15, 31, 255, 1024] {
            for k in 0..=30usize {
                let stop = offset + q;
                let end = stop + 1 + k;
                let mut data = [0u8; 134];
                // 一元码终止位、k 位全 1 余数、下一字段的第一位。
                for pos in stop..=end {
                    data[pos / 8] |= 0x80 >> (pos % 8);
                }
                let mut b = Bits::new(&data);
                assert_eq!(b.read(offset as u32), Ok(0));
                let u = ((q as u64 + 1) << k) - 1;
                let expected = if u > u64::from(u32::MAX) {
                    Err(FrameError::Bad(FlacError::ResidualOverflow))
                } else if u.is_multiple_of(2) {
                    Ok((u / 2) as i64)
                } else {
                    Ok(-((u / 2) as i64) - 1)
                };
                assert_eq!(rice_value(&mut b, k as u32), expected);
                assert_eq!(b.bit_pos(), end);
                assert_eq!(b.read(1), Ok(1));
            }
        }
    }
}
