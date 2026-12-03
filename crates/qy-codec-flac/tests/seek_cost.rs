//! S1 定位的代价：在长文件上定位，检查结果精确，并限定跳转次数与落点离目标的距离。
//!
//! 契约测试（`contract.rs`）只用很短的夹具，目标都在“离下界不到 1 秒”之内，解码器直接顺序解码，
//! 二分与定位表的路径走不到；也只检查结果精确，不检查代价。定位退化（多跳、或落到离目标很远处
//! 再顺序解码）不改变输出，在 MCU 上却是换曲与拖动的卡顿（每次跳转都要重新读存储）。
//!
//! 文件由 `qy-gen-fixtures` 的基准编码器按固定种子生成（与 libFLAC 交叉核对过，见
//! docs/r1-reliability.md §6.2），因此数值确定。上限取 2026-12-03 实测的最大值：
//!
//! | 文件 | 修改前 最多跳转 | 现在 最多跳转 |
//! | --- | ---: | ---: |
//! | 均匀，无定位表 | 2 | 1 |
//! | 均匀，定位表每 10 秒一点 | 4 | 3 |
//! | 静音与噪声每 7 秒交替，无表 | 10 | 9 |
//! | 静音与噪声每 7 秒交替，有表 | 11 | 10 |
//! | 静音与噪声每 30 秒交替，无表 | 12 | 11 |
//!
//! 跳转次数含 `Decoder::seek` 本身。改进定位算法后可以收紧上限；变差则测试失败。

use qy_codec_flac::{Capacity, FlacDecoder};
use qy_core::{Decoder, Status};
use qy_gen_fixtures::bench::{self, Predictor};

const RATE: u32 = 44_100;
const SECONDS: usize = 60;
const CHANNELS: usize = 2;
/// 每个文件定位的目标数（均匀分布，另加不与帧边界对齐的偏移）。
const TARGETS: u64 = 60;

fn leak<T: Copy + Default>(n: usize) -> &'static mut [T] {
    Box::leak(vec![T::default(); n].into_boxed_slice())
}

fn decoder() -> FlacDecoder {
    let c = Capacity::DESKTOP;
    match FlacDecoder::new(c, leak(c.workspace_len()), leak(c.pcm_len())) {
        Ok(d) => d,
        Err(e) => panic!("{e:?}"),
    }
}

/// 一次定位的结果。
struct Seek {
    /// 跳转次数（含 `seek` 本身）。
    jumps: u32,
    /// 最后一次跳转之后、送出目标帧之前解码器消耗的字节（落点离目标多远；跳转时被丢弃的输入
    /// 不计）。
    landing: u64,
}

/// 像核心那样驱动解码器：首次产出之后调用 `seek`，按解码器的要求跳转，直到送出样本；核对送出的
/// 第一批样本从目标帧开始、与源相同。`file` 一次给到文件末尾（`eof` 为真），解码器自己按容量截取。
fn seek(d: &mut FlacDecoder, file: &[u8], target: u64, source: &[i32]) -> Seek {
    d.reset();
    let mut pos = 0usize;
    loop {
        match d.decode(&file[pos..], true) {
            Ok(p) => {
                pos += p.consumed;
                if matches!(p.status, Status::Frames(_)) {
                    break;
                }
            }
            Err(e) => panic!("文件头：{e:?}"),
        }
    }
    pos = match d.seek(target) {
        Ok(at) => at as usize,
        Err(e) => panic!("定位到 {target}：{e:?}"),
    };
    let (mut jumps, mut landing) = (1u32, 0u64);
    for _ in 0..10_000 {
        let p = match d.decode(&file[pos.min(file.len())..], true) {
            Ok(p) => p,
            Err(e) => panic!("定位到 {target}：{e:?}"),
        };
        if let Some(at) = d.seek_request() {
            pos = at as usize;
            jumps += 1;
            landing = 0;
            continue;
        }
        pos += p.consumed;
        landing += p.consumed as u64;
        match p.status {
            Status::Frames(n) => {
                let got = &d.pcm()[..n * CHANNELS];
                let at = target as usize * CHANNELS;
                let want = &source[at..(at + got.len()).min(source.len())];
                assert!(
                    got.len() >= want.len() && got[..want.len()] == *want,
                    "定位到 {target}：送出的样本不是从目标帧开始的源样本"
                );
                return Seek { jumps, landing };
            }
            Status::End => panic!("定位到 {target}：没有送出样本就结束"),
            Status::NeedInput | Status::NeedOutput => {}
        }
    }
    panic!("定位到 {target}：没有结束");
}

/// 对 `TARGETS` 个目标定位，返回最多跳转次数、平均跳转次数与落点最远的字节数。
fn run(name: &str, file: &[u8], source: &[i32]) -> (u32, f64, u64) {
    let total = (source.len() / CHANNELS) as u64;
    let mut d = decoder();
    let (mut max, mut sum, mut landing) = (0u32, 0u64, 0u64);
    for k in 0..TARGETS {
        let target = (total * k / TARGETS + k * 997 % 4096).min(total - 1);
        let r = seek(&mut d, file, target, source);
        max = max.max(r.jumps);
        sum += u64::from(r.jumps);
        landing = landing.max(r.landing);
    }
    let mean = sum as f64 / TARGETS as f64;
    println!("{name}：最多跳转 {max} 次，平均 {mean:.2} 次，落点最远 {landing} 字节");
    (max, mean, landing)
}

/// 每 `every` 个样本一个定位点的 SEEKTABLE（§8.5），插在 STREAMINFO 之后。点的偏移相对第一帧，
/// 按完整解码时每帧的位置算出。`lie` 时把每个点的偏移换成别的点的（表写错）。
fn with_table(file: &[u8], every: u64, lie: bool) -> Vec<u8> {
    // 基准编码器的文件：`fLaC` + 一个 STREAMINFO 块（4 + 34 字节）+ 帧。
    const META: usize = 4 + 4 + 34;
    assert_eq!(file[4] & 0x7F, 0, "第一个块是 STREAMINFO");
    assert_ne!(file[4] & 0x80, 0, "STREAMINFO 是唯一的元数据块");
    let mut d = decoder();
    let (mut pos, mut sample, mut next) = (0usize, 0u64, 0u64);
    let mut points: Vec<(u64, u64, u16)> = Vec::new();
    loop {
        let p = match d.decode(&file[pos..], true) {
            Ok(p) => p,
            Err(e) => panic!("{e:?}"),
        };
        if let Status::Frames(n) = p.status {
            // 本帧从 `pos`（第一帧时为元数据之后）开始。
            let offset = (pos.max(META) - META) as u64;
            if sample >= next {
                points.push((sample, offset, n as u16));
                next += every;
            }
            sample += n as u64;
            d.release(n);
        }
        if p.status == Status::End {
            break;
        }
        pos += p.consumed;
    }
    if lie {
        let offsets: Vec<u64> = points.iter().map(|p| p.1).collect();
        for (k, p) in points.iter_mut().enumerate() {
            p.1 = offsets[(k * 7 + 3) % offsets.len()];
        }
    }
    let mut out = file[..4].to_vec();
    out.push(0x00); // STREAMINFO 不再是最后一块
    out.extend_from_slice(&file[5..META]);
    out.push(0x80 | 3);
    out.extend_from_slice(&((points.len() * 18) as u32).to_be_bytes()[1..]);
    for (s, o, n) in &points {
        out.extend_from_slice(&s.to_be_bytes());
        out.extend_from_slice(&o.to_be_bytes());
        out.extend_from_slice(&n.to_be_bytes());
    }
    out.extend_from_slice(&file[META..]);
    out
}

fn source(silence_every: Option<usize>) -> Vec<i32> {
    let mut s = bench::samples(7, RATE as usize * SECONDS, CHANNELS as u16, 16);
    if let Some(seg) = silence_every {
        // 每 `seg` 秒一段，奇数段为静音：码率剧烈变化，按样本号估计的位置会偏。
        for (k, c) in s.chunks_mut(RATE as usize * CHANNELS * seg).enumerate() {
            if k % 2 == 1 {
                c.fill(0);
            }
        }
    }
    s
}

fn encode(s: &[i32]) -> Vec<u8> {
    bench::flac(s, RATE, CHANNELS as u16, 16, 4096, Predictor::Fixed(2))
}

/// 落点离目标最远不超过约 1 秒的音频（离目标 1 秒之内时从确认的帧顺序解码）加几帧。
fn landing_limit(file: &[u8]) -> u64 {
    let per_second = file.len() as u64 / SECONDS as u64;
    per_second + 4 * 16 * 1024
}

#[test]
fn uniform_bitrate() {
    let s = source(None);
    let f = encode(&s);
    let (max, mean, landing) = run("均匀，无表", &f, &s);
    assert!(max <= 1, "最多跳转 {max} 次");
    assert!(mean <= 1.0, "平均跳转 {mean:.2} 次");
    assert!(landing <= landing_limit(&f), "落点最远 {landing} 字节");

    let t = with_table(&f, 10 * u64::from(RATE), false);
    let (max, mean, landing) = run("均匀，定位表每 10 秒", &t, &s);
    assert!(max <= 3, "最多跳转 {max} 次");
    // 目标前后都有点时读表一次、落点一次；最后一个点之后的目标多一次。
    assert!(mean <= 2.2, "平均跳转 {mean:.2} 次");
    assert!(landing <= landing_limit(&t), "落点最远 {landing} 字节");
}

#[test]
fn varying_bitrate() {
    for (seg, no_table, table) in [(7, 9, 10), (30, 11, 9)] {
        let s = source(Some(seg));
        let f = encode(&s);
        let (max, _, landing) = run(&format!("静音与噪声每 {seg} 秒交替，无表"), &f, &s);
        assert!(max <= no_table, "每 {seg} 秒交替，无表：最多跳转 {max} 次");
        assert!(landing <= landing_limit(&f), "落点最远 {landing} 字节");
        let t = with_table(&f, 10 * u64::from(RATE), false);
        let (max, _, landing) = run(&format!("静音与噪声每 {seg} 秒交替，有表"), &t, &s);
        assert!(max <= table, "每 {seg} 秒交替，有表：最多跳转 {max} 次");
        assert!(landing <= landing_limit(&t), "落点最远 {landing} 字节");
    }
}

/// 定位表写错（各点的偏移互相错位）：表不可信，只决定到哪里试探，送出的样本仍从目标帧开始；
/// 代价受跳转上限约束。
#[test]
fn wrong_table_still_lands_exactly() {
    let s = source(Some(7));
    let f = encode(&s);
    let t = with_table(&f, 10 * u64::from(RATE), true);
    let (max, _, _) = run("定位表写错", &t, &s);
    // 跳转上限 32（`MAX_SEEK_JUMPS`），加读表一次与落点一次。
    assert!(max <= 34, "最多跳转 {max} 次");
}

/// 解码到首次产出后调用 `seek`，返回它的结果（不继续解码）。
fn seek_result(file: &[u8], target: u64) -> Result<u64, qy_core::SeekError> {
    let mut d = decoder();
    let mut pos = 0usize;
    loop {
        match d.decode(&file[pos..], true) {
            Ok(p) => {
                pos += p.consumed;
                if matches!(p.status, Status::Frames(_)) {
                    break;
                }
            }
            Err(e) => panic!("文件头：{e:?}"),
        }
    }
    d.seek(target)
}

/// STREAMINFO（第一个元数据块的 34 字节）中的字段（RFC 9639 §8.2）。
fn set_min_block(file: &mut [u8], min: u16) {
    file[8..10].copy_from_slice(&min.to_be_bytes());
}

fn set_total(file: &mut [u8], total: u64) {
    file[8 + 13] = (file[8 + 13] & 0xF0) | ((total >> 32) as u8 & 0x0F);
    file[8 + 14..8 + 18].copy_from_slice(&(total as u32).to_be_bytes());
}

/// 能否定位（docs/s1-seek.md “能否定位”）：目标等于或超过总样本数为 `PastEnd`；总样本数未知且
/// 无定位表、或固定块策略但块大小不一（帧号不能换算样本号，§9.1.5）为 `Unsupported`，由核心
/// 顺序解码。
#[test]
fn seek_preconditions() {
    use qy_core::SeekError;
    let s = source(None);
    let f = encode(&s);
    let total = (s.len() / CHANNELS) as u64;
    assert!(seek_result(&f, total - 1).is_ok());
    assert_eq!(seek_result(&f, total), Err(SeekError::PastEnd));
    assert_eq!(seek_result(&f, total + 12_345), Err(SeekError::PastEnd));

    // 总样本数未知、无定位表：不能二分。
    let mut unknown = f.clone();
    set_total(&mut unknown, 0);
    assert_eq!(
        seek_result(&unknown, total / 2),
        Err(SeekError::Unsupported)
    );
    // 总样本数未知、有定位表：可以按表定位，且结果精确。
    let mut table = with_table(&f, 10 * u64::from(RATE), false);
    set_total(&mut table, 0);
    assert!(seek_result(&table, total / 2).is_ok());
    let r = seek(&mut decoder(), &table, total / 2, &s);
    assert!(r.jumps <= 34, "最多跳转 {} 次", r.jumps);

    // 固定块策略，但声明的最小块与最大块不同（块大小不一）：帧号乘块大小不是样本号。
    let mut uneven = f.clone();
    set_min_block(&mut uneven, 1024);
    assert_eq!(seek_result(&uneven, total / 2), Err(SeekError::Unsupported));
}
