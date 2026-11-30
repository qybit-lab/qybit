//! 输入窗口：解码器只消耗一部分输入、其余留到下次时，剩余字节在窗口中的保留与搬移。
//!
//! 核心在解码之后只前移读取起点，到发出读取之前才把剩余数据移到窗口开头。这里核对：
//! - 解码器每次看到的输入都从它认为所在的文件位置开始（字节不丢、不重、不乱序）；
//! - 每次读取的 `max` 等于窗口容量减去剩余数据（与每次解码后都搬移时相同）；
//! - 剩余数据恰好填满窗口时仍报输入窗口错误（不因延迟搬移而漏判）。

use qy_core::{
    Action, Core, DecodeError, Decoder, Event, Fault, INPUT_WINDOW_BYTES, Progress, SourceFormat,
    Status,
};

/// 每 `unit` 字节为一个解码单元：输入够一个单元时消耗它并产出一帧（样本为单元的第一个字节），
/// 不够时返回 `NeedInput` 且不消耗（剩余字节留在窗口）。核对每次看到的输入与文件位置一致。
struct Units {
    file: &'static [u8],
    unit: usize,
    /// 解完这么多个单元之后，单元改为 `big` 字节（模拟文件中途出现的超大解码单元）。
    big_after: Option<(usize, usize)>,
    units: usize,
    /// 已消耗的字节数（下一次输入应从这里开始）。
    pos: usize,
    pcm: [i32; 1],
    pending: bool,
    mismatch: bool,
    /// 每次 `NeedInput` 时剩在输入中的字节数。
    leftovers: Vec<usize>,
}

impl Units {
    fn new(file: &'static [u8], unit: usize) -> Self {
        Self {
            file,
            unit,
            big_after: None,
            units: 0,
            pos: 0,
            pcm: [0],
            pending: false,
            mismatch: false,
            leftovers: Vec::new(),
        }
    }
}

impl Decoder for Units {
    fn reset(&mut self) {
        self.pos = 0;
        self.units = 0;
        self.pending = false;
    }

    fn format(&self) -> Option<SourceFormat> {
        SourceFormat::new(8_000, 1, 8).ok()
    }

    fn decode(&mut self, input: &[u8], eof: bool) -> Result<Progress, DecodeError> {
        if self.pending {
            return Ok(Progress {
                consumed: 0,
                status: Status::NeedOutput,
            });
        }
        if !self.file[self.pos..].starts_with(input) {
            self.mismatch = true;
        }
        if self.pos == self.file.len() {
            return Ok(Progress {
                consumed: 0,
                status: Status::End,
            });
        }
        let unit = match self.big_after {
            Some((n, big)) if self.units >= n => big,
            _ => self.unit,
        };
        if input.len() < unit {
            if eof {
                return Err(DecodeError::Truncated);
            }
            self.leftovers.push(input.len());
            return Ok(Progress {
                consumed: 0,
                status: Status::NeedInput,
            });
        }
        self.pcm[0] = i32::from(input[0]);
        self.pos += unit;
        self.units += 1;
        self.pending = true;
        Ok(Progress {
            consumed: unit,
            status: Status::Frames(1),
        })
    }

    fn pcm(&self) -> &[i32] {
        if self.pending { &self.pcm } else { &[] }
    }

    fn release(&mut self, frames: usize) {
        if frames > 0 {
            self.pending = false;
        }
    }
}

fn leak<T: Clone>(value: T, n: usize) -> &'static mut [T] {
    Box::leak(vec![value; n].into_boxed_slice())
}

/// 按核心的动作执行：读取时每次只给 `chunk` 字节（短读）。返回送出的样本、每次读取的 `max`
/// 与最后的动作。
fn run(core: &mut Core<Units>, file: &[u8], chunk: usize) -> (Vec<i32>, Vec<usize>, Action) {
    let (mut out, mut maxes) = (Vec::new(), Vec::new());
    let mut pos = 0;
    core.play(0, 1);
    for _ in 0..1_000_000 {
        let Some(action) = core.poll() else {
            panic!("核心停在等待回报");
        };
        let r = match action {
            Action::Open { generation, .. } => core.handle(Event::Opened { generation }),
            Action::Read {
                generation,
                request,
                max,
            } => {
                maxes.push(max);
                let n = max.min(chunk).min(file.len() - pos);
                if n == 0 {
                    core.handle(Event::ReadEof {
                        generation,
                        request,
                    })
                } else {
                    let Some(dst) = core.read_target(generation, request) else {
                        panic!("读取目标");
                    };
                    dst[..n].copy_from_slice(&file[pos..pos + n]);
                    pos += n;
                    core.handle(Event::ReadDone {
                        generation,
                        request,
                        len: n,
                    })
                }
            }
            Action::Configure { generation, .. } => core.handle(Event::Configured { generation }),
            Action::Output { generation, frames } => {
                if let Some(p) = core.pcm() {
                    out.extend_from_slice(p.samples());
                }
                core.handle(Event::Output { generation, frames })
            }
            Action::Close { .. } => Ok(()),
            Action::Finished { .. } | Action::Failed { .. } => return (out, maxes, action),
            Action::Seek { .. } => panic!("不应定位"),
        };
        assert_eq!(r, Ok(()), "{action:?}");
    }
    panic!("没有结束");
}

/// 文件内容：按位置变化的字节，任何错位都会改变样本。
fn file(len: usize) -> &'static [u8] {
    let v: Vec<u8> = (0..len).map(|i| (i * 7 + i / 251) as u8).collect();
    Box::leak(v.into_boxed_slice())
}

/// 解码单元不整除窗口、读取有长有短：样本与文件逐个对应，每次读取的 `max` 都是窗口减去当时
/// 剩余的不足一个单元的字节。
#[test]
fn leftover_bytes_survive_compaction_in_order() {
    let all = file(200_003);
    for (unit, chunk) in [(5, usize::MAX), (5, 3), (7, 1000), (4093, 8192), (1, 17)] {
        // 文件取整数个单元（解码器在文件末尾结束）。
        let data = &all[..all.len() / unit * unit];
        let Ok(mut core) = Core::new(leak(0u8, INPUT_WINDOW_BYTES), Units::new(data, unit)) else {
            panic!("核心");
        };
        let (out, maxes, last) = run(&mut core, data, chunk);
        let what = format!("单元 {unit} 字节，每次读 {chunk} 字节");
        assert!(matches!(last, Action::Finished { .. }), "{what}：{last:?}");
        assert!(
            !core.decoder().mismatch,
            "{what}：解码器看到的输入与文件位置不符"
        );
        let want: Vec<i32> = data.chunks_exact(unit).map(|c| i32::from(c[0])).collect();
        assert!(out == want, "{what}：样本与文件不符");
        // 每次读取之前，窗口中只剩解码器还不能处理的不足一个单元的字节，`max` 即窗口减去它们。
        let leftovers = &core.decoder().leftovers;
        assert_eq!(maxes.len(), leftovers.len(), "{what}");
        for (k, (&max, &left)) in maxes.iter().zip(leftovers).enumerate() {
            assert!(left < unit, "{what}：第 {k} 次");
            assert_eq!(max, INPUT_WINDOW_BYTES - left, "{what}：第 {k} 次读取");
        }
    }
}

/// 剩余数据恰好填满窗口而解码器仍缺输入：是输入窗口错误（窗口中有已消耗的前缀时先搬移再判断，
/// 不会把能腾出的空间误判为满，也不会漏判真正的满）。
#[test]
fn window_full_of_live_data_is_still_an_input_window_fault() {
    // 单元比窗口大：永远凑不齐。
    let data = file(3 * INPUT_WINDOW_BYTES);
    let Ok(mut core) = Core::new(
        leak(0u8, INPUT_WINDOW_BYTES),
        Units::new(data, INPUT_WINDOW_BYTES + 1),
    ) else {
        panic!("核心");
    };
    let (_, _, last) = run(&mut core, data, 1000);
    assert!(
        matches!(
            last,
            Action::Failed {
                fault: Fault::InputWindow,
                ..
            }
        ),
        "{last:?}"
    );

    // 先解 1000 个 3 字节的单元（窗口前部成为已消耗的字节，读取起点不在开头），再遇到比窗口大
    // 的单元：读取之前的搬移腾出了前部的空间，窗口随后被剩余数据填满，同样报错。
    let mut d = Units::new(data, 3);
    d.big_after = Some((1000, INPUT_WINDOW_BYTES + 1));
    let Ok(mut core) = Core::new(leak(0u8, INPUT_WINDOW_BYTES), d) else {
        panic!("核心");
    };
    let (out, _, last) = run(&mut core, data, 1000);
    assert_eq!(out.len(), 1000);
    assert!(
        matches!(
            last,
            Action::Failed {
                fault: Fault::InputWindow,
                ..
            }
        ),
        "{last:?}"
    );
    assert!(!core.decoder().mismatch);
}
