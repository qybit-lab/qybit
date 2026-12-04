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
//! | 静音与噪声每 7 秒交替，有表 | 11 | 10 → 9（12-04） |
//! | 静音与噪声每 30 秒交替，无表 | 12 | 11 |
//! | 静音与噪声每 30 秒交替，有表 | — | 9 → 8（12-04） |
//! | 静音开头，无表 / 有表 | — | 16 → 18 / 17（12-04，平均 9.23 → 5.17 / 5.35 → 4.85） |
//!
//! 2026-12-04：确认了第一帧之后的下界时，无上界的外推改按第一帧到下界的平均码率（见 `quiet_start`）。
//!
//! 跳转次数含 `Decoder::seek` 本身。码率变化的文件另限平均跳转次数（估计变差时最多次数常常不变）。
//! 每个文件都按两种方式读取：一次读到文件末尾，以及像核心的输入窗口那样每次只多读 3000 字节
//! （试探找同步码、帧没读全时等更多输入的路径），两种方式的结论必须都在上限之内。改进定位算法后
//! 可以收紧上限；变差则测试失败。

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

/// 像核心的输入窗口那样给解码器输入：窗口中是文件从 `base` 起的 `have` 个字节；解码器缺输入时
/// 多读 `chunk` 个字节（`usize::MAX` 为一次读到文件末尾），读到文件末尾才是 `eof`；跳转时清空。
/// 与核心相同：窗口装满（桌面配置档的输入窗口）仍缺输入是错误。
struct Feed<'a> {
    file: &'a [u8],
    chunk: usize,
    base: usize,
    have: usize,
}

impl<'a> Feed<'a> {
    fn new(file: &'a [u8], chunk: usize) -> Self {
        let mut f = Self {
            file,
            chunk,
            base: 0,
            have: 0,
        };
        f.grow();
        f
    }

    fn input(&self) -> (&'a [u8], bool) {
        let end = self.base + self.have;
        (&self.file[self.base..end], end == self.file.len())
    }

    fn grow(&mut self) {
        let left = self.file.len() - (self.base + self.have);
        self.have += left.min(self.chunk);
    }

    fn consume(&mut self, n: usize) {
        self.base += n;
        self.have -= n;
    }

    fn jump(&mut self, at: u64) {
        self.base = usize::try_from(at)
            .unwrap_or(usize::MAX)
            .min(self.file.len());
        self.have = 0;
        self.grow();
    }
}

/// 驱动解码器：首次产出之后调用 `seek`，按解码器的要求跳转，直到送出样本；核对送出的第一批样本
/// 从目标帧开始、与源相同。输入按 [`Feed`] 给出。
fn seek(d: &mut FlacDecoder, file: &[u8], chunk: usize, target: u64, source: &[i32]) -> Seek {
    d.reset();
    let mut feed = Feed::new(file, chunk);
    loop {
        let (input, eof) = feed.input();
        match d.decode(input, eof) {
            Ok(p) => {
                feed.consume(p.consumed);
                match p.status {
                    Status::Frames(_) => break,
                    Status::NeedInput => feed.grow(),
                    _ => {}
                }
            }
            Err(e) => panic!("文件头：{e:?}"),
        }
    }
    match d.seek(target) {
        Ok(at) => feed.jump(at),
        Err(e) => panic!("定位到 {target}：{e:?}"),
    }
    let (mut jumps, mut landing) = (1u32, 0u64);
    for _ in 0..1_000_000 {
        let (input, eof) = feed.input();
        let p = match d.decode(input, eof) {
            Ok(p) => p,
            Err(e) => panic!("定位到 {target}（每次读 {chunk} 字节）：{e:?}"),
        };
        if let Some(at) = d.seek_request() {
            feed.jump(at);
            jumps += 1;
            landing = 0;
            continue;
        }
        feed.consume(p.consumed);
        landing += p.consumed as u64;
        match p.status {
            Status::Frames(n) => {
                let got = &d.pcm()[..n * CHANNELS];
                let at = target as usize * CHANNELS;
                let want = &source[at..(at + got.len()).min(source.len())];
                assert!(
                    got.len() >= want.len() && got[..want.len()] == *want,
                    "定位到 {target}（每次读 {chunk} 字节）：送出的样本不是从目标帧开始的源样本"
                );
                return Seek { jumps, landing };
            }
            Status::End => panic!("定位到 {target}：没有送出样本就结束"),
            Status::NeedInput => {
                assert!(!eof, "定位到 {target}：源已结束仍要输入");
                assert!(
                    feed.have < Capacity::DESKTOP.input_window,
                    "定位到 {target}（每次读 {chunk} 字节）：输入窗口已满仍缺输入"
                );
                feed.grow();
            }
            Status::NeedOutput => {}
        }
    }
    panic!("定位到 {target}：没有结束");
}

/// 每次读取的字节数：一次读到文件末尾，以及小块（试探找同步码、帧没读全时等更多输入的路径）。
const CHUNKS: [usize; 2] = [usize::MAX, 3000];

/// 对 `TARGETS` 个目标、按 [`CHUNKS`] 的每种读取方式定位，返回最多跳转次数、平均跳转次数与
/// 落点最远的字节数（各读取方式中最差的）。
fn run(name: &str, file: &[u8], source: &[i32]) -> (u32, f64, u64) {
    let total = (source.len() / CHANNELS) as u64;
    let mut d = decoder();
    let (mut max, mut mean, mut landing) = (0u32, 0f64, 0u64);
    for chunk in CHUNKS {
        let mut sum = 0u64;
        for k in 0..TARGETS {
            let target = (total * k / TARGETS + k * 997 % 4096).min(total - 1);
            let r = seek(&mut d, file, chunk, target, source);
            max = max.max(r.jumps);
            sum += u64::from(r.jumps);
            landing = landing.max(r.landing);
        }
        mean = mean.max(sum as f64 / TARGETS as f64);
    }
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
    // 目标前后都有点时读表一次、落点一次；最后一个点之后的目标多一次（实测平均 2.13）。
    assert!(mean <= 2.135, "平均跳转 {mean:.2} 次");
    assert!(landing <= landing_limit(&t), "落点最远 {landing} 字节");
}

#[test]
fn varying_bitrate() {
    // (每段秒数, 无表 最多 / 平均跳转, 有表 最多 / 平均跳转)。平均次数反映按样本号估计位置的好坏：
    // 估计变差时最多次数常常不变，平均次数会上升。
    for (seg, no_table, table) in [(7, (9, 4.70), (9, 4.05)), (30, (11, 4.73), (8, 3.77))] {
        let s = source(Some(seg));
        let f = encode(&s);
        let (max, mean, landing) = run(&format!("静音与噪声每 {seg} 秒交替，无表"), &f, &s);
        assert!(
            max <= no_table.0,
            "每 {seg} 秒交替，无表：最多跳转 {max} 次"
        );
        assert!(
            mean <= no_table.1 + 0.005,
            "每 {seg} 秒交替，无表：平均跳转 {mean:.2} 次"
        );
        assert!(landing <= landing_limit(&f), "落点最远 {landing} 字节");
        let t = with_table(&f, 10 * u64::from(RATE), false);
        let (max, mean, landing) = run(&format!("静音与噪声每 {seg} 秒交替，有表"), &t, &s);
        assert!(max <= table.0, "每 {seg} 秒交替，有表：最多跳转 {max} 次");
        assert!(
            mean <= table.1 + 0.005,
            "每 {seg} 秒交替，有表：平均跳转 {mean:.2} 次"
        );
        assert!(landing <= landing_limit(&t), "落点最远 {landing} 字节");
    }
}

/// 静音开头（偶数段静音、奇数段噪声，每段 7 秒）：第一帧极短，按它外推的每样本字节数远小于后面
/// 的噪声段。确认了第一帧之后的下界时改按第一帧到下界的平均码率外推（2026-12-04 起；此前无表时
/// 最多 16 次、平均 9.23 次，有表时最多 17 次、平均 5.35 次）。最坏的目标在静音段之后的噪声段
/// 开头：按样本号插值的位置偏前，下界每次只前进一小段。
#[test]
fn quiet_start() {
    let mut s = source(None);
    for (k, c) in s.chunks_mut(RATE as usize * CHANNELS * 7).enumerate() {
        if k % 2 == 0 {
            c.fill(0);
        }
    }
    let f = encode(&s);
    let (max, mean, landing) = run("静音开头，无表", &f, &s);
    assert!(max <= 18, "静音开头，无表：最多跳转 {max} 次");
    assert!(
        mean <= 5.17 + 0.005,
        "静音开头，无表：平均跳转 {mean:.2} 次"
    );
    assert!(landing <= landing_limit(&f), "落点最远 {landing} 字节");
    let t = with_table(&f, 10 * u64::from(RATE), false);
    let (max, mean, landing) = run("静音开头，有表", &t, &s);
    assert!(max <= 17, "静音开头，有表：最多跳转 {max} 次");
    assert!(
        mean <= 4.85 + 0.005,
        "静音开头，有表：平均跳转 {mean:.2} 次"
    );
    assert!(landing <= landing_limit(&t), "落点最远 {landing} 字节");
}

/// 在 STREAMINFO 之后插入 `bytes` 字节的 PADDING 块（§8.3），模拟嵌入封面等大块元数据：第一帧
/// 远离文件开头。
fn with_padding(file: &[u8], bytes: usize) -> Vec<u8> {
    const META: usize = 4 + 4 + 34;
    assert_ne!(file[4] & 0x80, 0, "STREAMINFO 是唯一的元数据块");
    let mut out = file[..4].to_vec();
    out.push(0x00); // STREAMINFO 不再是最后一块
    out.extend_from_slice(&file[5..META]);
    out.push(0x80 | 1);
    out.extend_from_slice(&(bytes as u32).to_be_bytes()[1..]);
    out.resize(out.len() + bytes, 0);
    out.extend_from_slice(&file[META..]);
    out
}

/// 第一帧之前有 1 MiB 元数据（如封面）：位置估计按相对第一帧的偏移计算，跳转次数与没有元数据时
/// 相同。
#[test]
fn large_metadata_before_frames() {
    let mut s = source(None);
    for (k, c) in s.chunks_mut(RATE as usize * CHANNELS * 7).enumerate() {
        if k % 2 == 0 {
            c.fill(0);
        }
    }
    let plain = encode(&s);
    let f = with_padding(&plain, 1 << 20);
    let (max, mean, _) = run("静音开头，1 MiB 元数据", &f, &s);
    let (max0, mean0, _) = run("静音开头", &plain, &s);
    assert_eq!(max, max0, "最多跳转次数与没有元数据时不同");
    assert!(
        (mean - mean0).abs() < 1e-9,
        "平均跳转 {mean:.2} 次，没有元数据时 {mean0:.2} 次"
    );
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
    // 不能二分：读表一次、到目标之前最近的点一次，之后从那里顺序解码（实测 2 次）。目标取在两点
    // 之间，离前一点 5 秒（超过“离目标 1 秒以内”的顺序解码条件，否则二分也会在这里停下）。
    let r = seek(&mut decoder(), &table, 3000, 25 * u64::from(RATE) + 777, &s);
    assert!(r.jumps <= 2, "跳转 {} 次", r.jumps);

    // 固定块策略，但声明的最小块与最大块不同（块大小不一）：帧号乘块大小不是样本号。
    let mut uneven = f.clone();
    set_min_block(&mut uneven, 1024);
    assert_eq!(seek_result(&uneven, total / 2), Err(SeekError::Unsupported));
}

/// 定位表比一次读入的字节多（每秒一个点，每次只多读 7 字节）：表分多次读入，结论与一次读完相同。
#[test]
fn seek_table_read_in_pieces() {
    let s = source(Some(7));
    let f = with_table(&encode(&s), u64::from(RATE), false);
    let total = (s.len() / CHANNELS) as u64;
    let mut d = decoder();
    for k in 0..8u64 {
        let target = total * (2 * k + 1) / 16 + 333;
        let whole = seek(&mut d, &f, usize::MAX, target, &s);
        let pieces = seek(&mut d, &f, 7, target, &s);
        assert_eq!(
            (pieces.jumps, pieces.landing),
            (whole.jumps, whole.landing),
            "定位到 {target}：分块读取的跳转次数或落点与一次读完不同"
        );
        // 每秒一个点：目标前后两点之间插值，读表一次、落点一次。
        assert!(whole.jumps <= 3, "定位到 {target}：跳转 {} 次", whole.jumps);
    }
}

// ---- 边界情形：定位之后一直解码到结束 ----

/// 定位之后一直解码到结束的结果。
struct Played {
    /// 跳转次数（含 `seek` 本身）。
    jumps: u32,
    /// 定位后送出的全部样本（交错）。
    out: Vec<i32>,
    /// 结束方式：`Ok` 为码流正常结束，`Err` 为解码错误。
    end: Result<(), qy_core::DecodeError>,
}

/// 同 [`seek`]，但送出样本后继续解码到码流结束或出错，收集送出的全部样本。源结束后仍要输入、
/// 输入窗口装满仍缺输入（核心会报错）或跳转超过 `MAX_SEEK_JUMPS` 加读表与落点两次时测试失败。
fn play(file: &[u8], chunk: usize, target: u64) -> Played {
    let mut d = decoder();
    let mut feed = Feed::new(file, chunk);
    loop {
        let (input, eof) = feed.input();
        match d.decode(input, eof) {
            Ok(p) => {
                feed.consume(p.consumed);
                match p.status {
                    Status::Frames(_) => break,
                    Status::NeedInput => feed.grow(),
                    _ => {}
                }
            }
            Err(e) => panic!("文件头：{e:?}"),
        }
    }
    match d.seek(target) {
        Ok(at) => feed.jump(at),
        Err(e) => panic!("定位到 {target}：{e:?}"),
    }
    let (mut jumps, mut out) = (1u32, Vec::new());
    for _ in 0..10_000_000 {
        let (input, eof) = feed.input();
        let p = match d.decode(input, eof) {
            Ok(p) => p,
            Err(e) => {
                return Played {
                    jumps,
                    out,
                    end: Err(e),
                };
            }
        };
        if let Some(at) = d.seek_request() {
            feed.jump(at);
            jumps += 1;
            assert!(jumps <= 34, "定位到 {target}：跳转超过上限");
            continue;
        }
        feed.consume(p.consumed);
        match p.status {
            Status::Frames(n) => {
                assert!(n > 0, "定位到 {target}：送出 0 帧");
                out.extend_from_slice(&d.pcm()[..n * CHANNELS]);
                d.release(n);
            }
            Status::End => {
                return Played {
                    jumps,
                    out,
                    end: Ok(()),
                };
            }
            Status::NeedInput => {
                assert!(
                    !eof,
                    "定位到 {target}（每次读 {chunk} 字节）：源已结束仍要输入"
                );
                assert!(
                    feed.have < Capacity::DESKTOP.input_window,
                    "定位到 {target}（每次读 {chunk} 字节）：输入窗口已满仍缺输入"
                );
                feed.grow();
            }
            Status::NeedOutput => {}
        }
    }
    panic!("定位到 {target}：没有结束");
}

/// 基准编码器的块大小。
const BLOCK: u64 = 4096;

/// 最后几秒内的目标，含恰在帧边界上的（帧的第一个样本、前一帧的最后一个样本）：试探落在目标
/// 前一帧上时，那帧不含目标；落在含目标的帧上时就地送出。之后解码到码流结束，送出的样本与源
/// 从目标起完全相同，并正常结束（已解样本数与声明的总数一致）。离末尾近时试探常常越过最后一帧，
/// 上界由“到源末尾也没有帧”确定。跳转次数上限取 2026-12-04 实测值。
#[test]
fn targets_near_the_end_play_to_the_end() {
    for (seg, cap) in [(None, 1), (Some(7), 8)] {
        let s = source(seg);
        let f = encode(&s);
        let total = (s.len() / CHANNELS) as u64;
        let last = total / BLOCK * BLOCK;
        let mut targets = Vec::new();
        for k in 0..8 {
            let b = last - k * BLOCK;
            targets.extend([b, b - 1, b + 1]);
        }
        targets.extend([total - 1, total - 2, total - 3 * u64::from(RATE) + 777]);
        let mut max = 0;
        for chunk in CHUNKS {
            for &target in targets.iter().filter(|&&t| t < total) {
                let p = play(&f, chunk, target);
                assert_eq!(
                    p.end,
                    Ok(()),
                    "{seg:?}：定位到 {target}（每次读 {chunk} 字节）"
                );
                let at = target as usize * CHANNELS;
                assert!(
                    p.out == s[at..],
                    "{seg:?}：定位到 {target}（每次读 {chunk} 字节）：送出 {} 个样本，与源不同",
                    p.out.len()
                );
                max = max.max(p.jumps);
            }
        }
        println!("{seg:?}：末尾附近最多跳转 {max} 次");
        assert!(max <= cap, "{seg:?}：末尾附近最多跳转 {max} 次");
    }
}

/// 送出的样本必须是源从目标起的一段前缀（之后出错时可以较短）。
fn assert_prefix(p: &Played, s: &[i32], target: u64, what: &str) {
    let at = target as usize * CHANNELS;
    assert!(
        p.out.len() <= s.len() - at && p.out == s[at..at + p.out.len()],
        "{what}：定位到 {target}：送出的 {} 个样本不是源从目标起的样本",
        p.out.len()
    );
}

/// 文件在最后一帧中间被截断（声明的总样本数不变）：试探在源末尾读到的不完整帧不是帧（不能等
/// 更多输入），继续向后找。目标在截断处之前时送出的样本与源相同，到截断处报告错误；目标在被截掉
/// 的部分时不送出样本，报告错误。
#[test]
fn truncated_file() {
    // 第二个文件只有第一帧与最后 4 帧是噪声，其余为静音：按第一帧估计的位置远超文件末尾，二分
    // 从文件末尾一侧逼近，有些试探落在倒数第二帧中、从那里找到被截断的最后一帧的同步码，帧在源
    // 末尾不完整（2026-12-04 按尾部长度试出，共 26 次）。
    let mut shaped = source(None);
    let n = shaped.len();
    shaped[BLOCK as usize * CHANNELS..n - 4 * BLOCK as usize * CHANNELS].fill(0);
    for s in [source(Some(7)), shaped] {
        let f = encode(&s);
        let cut = &f[..f.len() - 3000];
        let total = (s.len() / CHANNELS) as u64;
        let mut targets = vec![total / 2, total - 2 * u64::from(RATE), total - 2, total - 1];
        targets.extend((1..=24).map(|k| total - k * 977));
        for chunk in CHUNKS {
            for &target in &targets {
                let what = format!("截断（每次读 {chunk} 字节）");
                let p = play(cut, chunk, target);
                assert!(p.end.is_err(), "{what}：定位到 {target}：没有报告截断");
                assert_prefix(&p, &s, target, &what);
                if target < total - BLOCK {
                    assert!(!p.out.is_empty(), "{what}：定位到 {target}：没有送出样本");
                }
            }
        }
    }
}

/// 每帧的字节（完整解码时每次产出的帧从本次调用的输入开头开始；第一帧在元数据之后）。
fn frames_of(f: &[u8]) -> Vec<&[u8]> {
    const META: usize = 4 + 4 + 34;
    let mut d = decoder();
    let (mut pos, mut starts) = (0usize, Vec::new());
    loop {
        let p = match d.decode(&f[pos..], true) {
            Ok(p) => p,
            Err(e) => panic!("{e:?}"),
        };
        if let Status::Frames(n) = p.status {
            starts.push(pos.max(META));
            d.release(n);
        }
        if p.status == Status::End {
            break;
        }
        pos += p.consumed;
    }
    starts.push(f.len());
    starts.windows(2).map(|w| &f[w[0]..w[1]]).collect()
}

/// 帧顺序错乱（每帧完整、校验和正确，只是帧号不再递增）：中间约 20 秒的帧倒序排列；按固定种子
/// 打乱全部帧；两段相距很远的帧互换。定位不得崩溃或死循环，跳转次数受上限约束；送出的样本只能是
/// 源中目标处的样本，发现帧号不连续时报错。
#[test]
fn frames_out_of_order() {
    const META: usize = 4 + 4 + 34;
    let s = source(Some(7));
    let f = encode(&s);
    let frames = frames_of(&f);
    let n = frames.len();
    let (a, b) = (n / 3, n * 2 / 3);
    let reversed: Vec<usize> = (0..a).chain((a..b).rev()).chain(b..n).collect();
    // 第一帧不动（定位前要先解出它）；其余按线性同余发生器打乱（Fisher–Yates）。
    let mut shuffled: Vec<usize> = (0..n).collect();
    let mut x = 12_345u64;
    for k in (2..n).rev() {
        x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        let j = 1 + (x >> 33) as usize % k;
        shuffled.swap(k, j);
    }
    let mut swapped: Vec<usize> = (0..n).collect();
    for k in 0..20 {
        swapped.swap(n / 10 + k, n * 8 / 10 + k);
    }
    let total = (s.len() / CHANNELS) as u64;
    for (name, order) in [
        ("倒序", reversed),
        ("打乱", shuffled),
        ("远距离互换", swapped),
    ] {
        let mut bad = f[..META].to_vec();
        for &k in &order {
            bad.extend_from_slice(frames[k]);
        }
        assert_eq!(bad.len(), f.len());
        let mut max = 0;
        for chunk in CHUNKS {
            for k in 0..TARGETS {
                let target = (total * k / TARGETS + k * 997 % 4096).min(total - 1);
                let what = format!("帧顺序错乱：{name}（每次读 {chunk} 字节）");
                let p = play(&bad, chunk, target);
                assert_prefix(&p, &s, target, &what);
                max = max.max(p.jumps);
            }
        }
        println!("帧顺序错乱：{name}：最多跳转 {max} 次");
    }
}
