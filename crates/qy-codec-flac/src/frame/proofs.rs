//! FV：只在 Kani 中编译。直接调用生产函数，参考侧分别用算术定义、正向编码和有限差分。
use super::*;

// RFC 9639 §9.2.7：预测阶数不超过 32，分区阶数来自 4 位字段。
#[kani::proof]
fn partition_domain() {
    let block = usize::from(kani::any::<u16>());
    let power = kani::any::<u32>();
    let order = kani::any::<usize>();
    kani::assume(block > 0 && power <= 15 && order <= 32 && order <= block);
    let count = 1usize << power;
    let per = block / count;
    let actual = partition_size(block, power, order);
    if per * count != block || per < order {
        assert!(actual == Err(FrameError::Bad(FlacError::BadPartitionOrder)));
    } else if per == order {
        // 兼容区间：标准不允许首分区为空。
        assert!(actual == Ok(order));
    } else {
        assert!(actual == Ok(per));
        assert!((per - order) + (count - 1) * per == block - order);
    }
}

#[kani::proof]
fn residual_domain() {
    let u: u64 = kani::any();
    let actual = unfold(u);
    match u {
        0..=4_294_967_294 => {
            // §9.2.7.3 的合法残差由正向折叠唯一确定。
            let x = actual.unwrap();
            assert!((-2_147_483_647..=2_147_483_647).contains(&x));
            let folded = if x < 0 { -2 * x - 1 } else { 2 * x };
            assert!(folded as u64 == u);
        }
        4_294_967_295 => assert!(actual == Ok(-2_147_483_648)), // 仅兼容
        _ => assert!(actual == Err(FrameError::Bad(FlacError::ResidualOverflow))),
    }
}

// §4.2：从原始有符号样本正向编码，平均数向负无穷取整。差声道容纳 33 位。
fn stereo(assign: Assign) {
    let bits: u32 = kani::any();
    kani::assume((4..=32).contains(&bits));
    let l = i64::from(kani::any::<i32>());
    let r = i64::from(kani::any::<i32>());
    let limit = 1i64 << (bits - 1);
    kani::assume((-limit..limit).contains(&l) && (-limit..limit).contains(&r));
    let ws = match assign {
        Assign::Independent => [l, r],
        Assign::LeftSide => [l, l - r],
        Assign::SideRight => [l - r, r],
        Assign::MidSide => [(l + r).div_euclid(2), l - r],
    };
    let mut pcm = [0i32; 2];
    assert!(interleave(&ws, &mut pcm, 1, 2, assign, bits).is_ok());
    assert!(i64::from(pcm[0]) == l && i64::from(pcm[1]) == r);
}

#[kani::proof]
fn independent() {
    stereo(Assign::Independent);
}

#[kani::proof]
fn left_side() {
    stereo(Assign::LeftSide);
}

#[kani::proof]
fn side_right() {
    stereo(Assign::SideRight);
}

#[kani::proof]
#[kani::solver(kissat)]
fn mid_side() {
    stereo(Assign::MidSide);
}

// §9.2.5：预测是线性运算。在每个单位向量上求各阶差分末项之和，得到独立参考系数。
// 系数按阶数在编译期计算，避免让 SAT 求解器重新展开多层有符号减法。
const fn coefficients(order: usize) -> [i128; 4] {
    let mut weights = [0; 4];
    let mut i = 0;
    while i < order {
        let mut diff = [0i128; 4];
        diff[i] = 1;
        let mut len = order;
        while len > 0 {
            weights[i] += diff[len - 1];
            let mut j = 0;
            while j + 1 < len {
                diff[j] = diff[j + 1] - diff[j];
                j += 1;
            }
            len -= 1;
        }
        i += 1;
    }
    weights
}

// 任意合法历史 + 任意 i32 残差（含兼容值），验证单步恢复及越界拒绝。
fn fixed(order: usize, weights: [i128; 4]) {
    let bits: u32 = kani::any();
    kani::assume((1..=33).contains(&bits));
    let limit = 1i64 << (bits - 1);
    let mut values = [0i64; 5];
    for v in &mut values[..order] {
        *v = kani::any();
        kani::assume((-limit..limit).contains(v));
    }
    values[order] = i64::from(kani::any::<i32>());
    let original = values;
    let mut predicted = 0i128;
    for i in (0..order).rev() {
        let x = i128::from(original[i]);
        let weight = weights[i];
        if weight < 0 {
            predicted -= (-weight) * x;
        } else {
            predicted += weight * x;
        }
    }
    let expected = predicted + i128::from(original[order]);
    let actual = fixed_predict(&mut values[..=order], order, bits);
    for i in 0..order {
        assert!(values[i] == original[i]);
    }
    let limit = i128::from(limit);
    if (-limit..limit).contains(&expected) {
        assert!(actual.is_ok());
        assert!(i128::from(values[order]) == expected);
    } else {
        assert!(actual == Err(FrameError::Bad(FlacError::SampleOverflow)));
    }
}

macro_rules! fixed_orders {
    ($($name:ident: $order:literal;)*) => {$(
        #[kani::proof]
        #[kani::solver(kissat)]
        #[kani::unwind(6)]
        fn $name() {
            const WEIGHTS: [i128; 4] = coefficients($order);
            fixed($order, WEIGHTS);
        }
    )*};
}
fixed_orders! {
    fixed_0: 0;
    fixed_1: 1;
    fixed_2: 2;
    fixed_3: 3;
    fixed_4: 4;
}

mod stream;

// FV-09，RFC 9639 §9.2.6。每项最大绝对值 2^14 × 2^32 = 2^46。
// 任意 0..31 项的合法累加值，加入下一项仍满足界限。Kani 同时检查 i64 溢出。
#[kani::proof]
#[kani::solver(kissat)]
fn lpc_accumulation() {
    let terms = i64::from(kani::any::<u8>() & 31);
    let bound = terms << 46;
    let sum: i64 = kani::any();
    kani::assume((-bound..=bound).contains(&sum));
    let c = i64::from(kani::any::<i16>() >> 1);
    let sample = kani::any::<i64>() >> 31;
    let next = lpc_mac(sum, c, sample);
    let max = (terms + 1) << 46;
    assert!((-max..=max).contains(&next));
    assert!(i128::from(next) == i128::from(sum) + i128::from(c) * i128::from(sample));
}

#[kani::proof]
fn lpc_rounding() {
    let sum: i64 = kani::any();
    kani::assume((-(1i64 << 51)..=(1i64 << 51)).contains(&sum));
    let shift = kani::any::<u32>() & 15;
    let bits: u32 = kani::any();
    kani::assume((1..=33).contains(&bits));
    let residual = i64::from(kani::any::<i32>());
    let limit = 1i64 << (bits - 1);
    // 向下取整的独立规格：先计算可接受的累加值区间，再检验商的上下界。
    let lo = (-limit - residual) << shift;
    let hi = (limit - residual) << shift;
    let actual = lpc_restore(sum, shift, residual, bits);
    if (lo..hi).contains(&sum) {
        let value = actual.unwrap();
        assert!((-limit..limit).contains(&value));
        let q = value - residual;
        assert!((q << shift) <= sum && sum < ((q + 1) << shift));
    } else {
        assert!(actual == Err(FrameError::Bad(FlacError::SampleOverflow)));
    }
}

// 系数为唯一的位置编号。源端任意位置施加单位脉冲，结果应为对应的延迟，窗口外为零。
#[kani::proof]
#[kani::unwind(34)]
#[kani::solver(kissat)]
fn lpc_lags() {
    let order = usize::from(kani::any::<u8>() & 31) + 1;
    let pos = usize::from(kani::any::<u8>() & 31);
    let mut s = [0i64; 32];
    s[pos] = 1;
    let mut coefs = [0i64; 32];
    for (i, c) in coefs.iter_mut().enumerate() {
        *c = (i + 1) as i64;
    }
    let actual = lpc_sum(&s, &coefs[..order]);
    let lag = 32 - pos;
    assert!(actual == if lag <= order { lag as i64 } else { 0 });
}

// FV-10：包括差声道 33 位、零丢位、仅剩一个有效位的极值。
#[kani::proof]
#[kani::unwind(4)]
fn wasted_samples() {
    let bits: u32 = kani::any();
    let k: u32 = kani::any();
    kani::assume((1..=33).contains(&bits) && k < bits);
    let input: [i64; 2] = kani::any();
    let limit = 1i64 << (bits - k - 1);
    for x in input {
        kani::assume((-limit..limit).contains(&x));
    }
    let mut out = input;
    restore_low_bits(&mut out, k);
    for i in 0..2 {
        assert!(out[i] >> k == input[i]);
        assert!(out[i] & ((1i64 << k) - 1) == 0);
        assert!(fits(out[i], bits));
    }
}
