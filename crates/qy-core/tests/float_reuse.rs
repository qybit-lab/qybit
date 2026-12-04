//! F3：明确开启浮点转整数、设备不接受浮点时，已改为转换的浮点格式在之后的曲目中续用已打开的整数
//! 设备（[`ReusePolicy::Accepts`]，真实后端的复用策略），不再重新协商；每首仍报告“样本已改变”。
//!
//! 相邻曲目格式相同时核心根本不重新配置，自然续用；需要“记住被拒绝的浮点格式”
//! （`Options::reuse_converted`）的是中间夹了别的格式的情形，见 `integer_track_between_float_tracks`
//! （手工去掉续用时它失败）。模拟宿主用 [`ReusePolicy::Identical`]（每首都选择设备格式），走不到这条
//! 路径。

use qy_core::engine::{
    Capabilities, ChannelPolicy, Engine, EngineConfig, ErrorPolicy, FloatPolicy, FrameSink,
    HostAction, HostEvent, PACK_SCRATCH_BYTES, Poll, Resources, ReusePolicy,
};
use qy_core::{
    ChannelLayout, Core, DecodeError, Decoder, DeviceFormat, Endian, INPUT_WINDOW_BYTES, Pcm,
    Progress, SampleEncoding, SourceFormat, Status,
};
use qy_pcm_format::Placement;
use qy_pcm_format::pack::{ChannelMode, Fidelity};

/// 每首曲目：读到一个字节后产出 4 帧立体声 binary32（有限值），然后结束。格式由 `encoding` 给出。
struct Tracks {
    encodings: &'static [SampleEncoding],
    track: usize,
    opened: bool,
    words: [i32; 16],
    pending: usize,
}

impl Tracks {
    fn new(encodings: &'static [SampleEncoding]) -> Self {
        Self {
            encodings,
            track: 0,
            opened: false,
            words: [0.25f32.to_bits().cast_signed(); 16],
            pending: 0,
        }
    }

    fn encoding(&self) -> SampleEncoding {
        self.encodings[self.track.min(self.encodings.len() - 1)]
    }
}

impl Decoder for Tracks {
    fn reset(&mut self) {
        if self.opened {
            self.track += 1;
        }
        self.opened = false;
        self.pending = 0;
    }

    fn format(&self) -> Option<SourceFormat> {
        if !self.opened {
            return None;
        }
        match self.encoding() {
            SampleEncoding::Int => SourceFormat::new(48_000, 2, 24).ok(),
            e => SourceFormat::float(48_000, ChannelLayout::STEREO, e).ok(),
        }
    }

    fn decode(&mut self, input: &[u8], eof: bool) -> Result<Progress, DecodeError> {
        if self.opened {
            return Ok(Progress {
                consumed: 0,
                status: Status::End,
            });
        }
        if input.is_empty() {
            if eof {
                return Err(DecodeError::Truncated);
            }
            return Ok(Progress {
                consumed: 0,
                status: Status::NeedInput,
            });
        }
        self.opened = true;
        // 4 帧立体声：binary32 每样本 1 字，整数每样本 1 字。
        self.pending = 8;
        Ok(Progress {
            consumed: input.len(),
            status: Status::Frames(4),
        })
    }

    fn pcm(&self) -> &[i32] {
        &self.words[..self.pending]
    }

    fn release(&mut self, frames: usize) {
        self.pending = self.pending.saturating_sub(frames * 2);
    }
}

impl Resources for Tracks {}

struct Sink;

impl FrameSink for Sink {
    type Error = ();

    fn push<M: Fidelity>(
        &mut self,
        pcm: &Pcm<'_, M>,
        _: &DeviceFormat,
        _: ChannelMode,
        _: &mut [u8],
    ) -> Result<usize, ()> {
        Ok(pcm.frames())
    }

    fn queued_frames(&self) -> usize {
        0
    }
}

fn leak<T: Clone>(value: T, n: usize) -> &'static mut [T] {
    Box::leak(vec![value; n].into_boxed_slice())
}

/// 设备：只接受 32 位整数（V = 24，左对齐），拒绝浮点。
fn int_device(source: &SourceFormat) -> Option<DeviceFormat> {
    if source.encoding().is_float() {
        return None;
    }
    DeviceFormat::new(48_000, 2, 32, 24, Endian::Little, Placement::MsbAligned).ok()
}

/// 播放 `encodings` 中的曲目，返回全部动作与每次报告“样本已改变”（`FloatConverted`）时引擎报告的
/// 转换位数（[`Engine::converting`]，宿主据此写协商记录）。
fn play(encodings: &'static [SampleEncoding]) -> (Vec<HostAction>, Vec<Option<u8>>) {
    let Ok(core) = Core::new(leak(0u8, INPUT_WINDOW_BYTES), Tracks::new(encodings)) else {
        panic!("核心");
    };
    let cfg = EngineConfig {
        caps: Capabilities {
            max_rate: 192_000,
            max_channels: 2,
            max_bits: 32,
            queue_bytes: 1 << 20,
            prefill_ms: 0,
        },
        reuse: ReusePolicy::Accepts,
        on_error: ErrorPolicy::Stop,
    };
    let mut e = Engine::new(core, Sink, leak(0u8, PACK_SCRATCH_BYTES), cfg);
    e.set_float_policy(FloatPolicy::ToInt);
    e.set_channel_policy(ChannelPolicy::Strict);
    e.set_convert_workspace(leak(0i32, 64));
    e.play(0, encodings.len() as u32);
    let (mut seen, mut converting) = (Vec::new(), Vec::new());
    for _ in 0..1000 {
        let action = match e.poll() {
            Poll::Action(a) => a,
            Poll::Yield => continue,
            other => panic!("{other:?}：{seen:?}"),
        };
        seen.push(action);
        let r = match action {
            HostAction::Open { generation, .. } => e.handle(HostEvent::Opened { generation }),
            HostAction::Read {
                generation,
                request,
                ..
            } => {
                let Some(t) = e.read_target(generation, request) else {
                    panic!("读取目标");
                };
                t[0] = 1;
                e.handle(HostEvent::ReadDone {
                    generation,
                    request,
                    len: 1,
                })
            }
            HostAction::FloatConverted { .. } => {
                converting.push(e.converting());
                Ok(())
            }
            HostAction::OpenDevice { source, .. } => match int_device(&source) {
                Some(format) => e.handle(HostEvent::DeviceOpened { format }),
                None => e.handle(HostEvent::DeviceOpenFailed),
            },
            HostAction::DrainDevice => e.handle(HostEvent::DeviceDrained),
            HostAction::Finished | HostAction::Failed { .. } => break,
            _ => Ok(()),
        };
        assert_eq!(r, Ok(()), "{action:?}");
    }
    (seen, converting)
}

fn opens(seen: &[HostAction]) -> Vec<SourceFormat> {
    seen.iter()
        .filter_map(|a| match a {
            HostAction::OpenDevice { source, .. } => Some(*source),
            _ => None,
        })
        .collect()
}

#[test]
fn consecutive_float_tracks_reuse_the_integer_device() {
    const F32: SampleEncoding = SampleEncoding::Float32;
    let (seen, converting) = play(&[F32, F32, F32]);
    assert!(
        matches!(seen.last(), Some(HostAction::Finished)),
        "{seen:?}"
    );
    // 只在第一首协商：先请求浮点（设备拒绝），再请求 32 位整数；之后两首续用，不再打开设备。
    let o = opens(&seen);
    assert_eq!(o.len(), 2, "{seen:?}");
    assert!(o[0].encoding().is_float());
    assert_eq!(
        (o[1].encoding(), o[1].bits()),
        (SampleEncoding::Int, 32),
        "{o:?}"
    );
    // 没有换设备：只在播放列表结束时排空一次。
    assert_eq!(
        seen.iter()
            .filter(|a| matches!(a, HostAction::DrainDevice))
            .count(),
        1,
        "{seen:?}"
    );
    // 每首都报告“样本已改变”（转为设备的有效位 24），按曲目各一次。
    let converted: Vec<(u32, u8)> = seen
        .iter()
        .filter_map(|a| match a {
            HostAction::FloatConverted { track, bits } => Some((*track, *bits)),
            _ => None,
        })
        .collect();
    assert_eq!(converted, [(0, 24), (1, 24), (2, 24)], "{seen:?}");
    assert_eq!(converting, [Some(24); 3]);
}

/// 浮点曲目之间夹一首整数曲目：整数曲目按严格路径续用同一个设备（N = 24 ≤ V = 24），之后的浮点
/// 曲目仍续用、仍转换。
#[test]
fn integer_track_between_float_tracks() {
    const F32: SampleEncoding = SampleEncoding::Float32;
    const INT: SampleEncoding = SampleEncoding::Int;
    let (seen, converting) = play(&[F32, INT, F32]);
    assert!(
        matches!(seen.last(), Some(HostAction::Finished)),
        "{seen:?}"
    );
    assert_eq!(opens(&seen).len(), 2, "{seen:?}");
    assert_eq!(converting, [Some(24); 2]);
    let converted: Vec<u32> = seen
        .iter()
        .filter_map(|a| match a {
            HostAction::FloatConverted { track, .. } => Some(*track),
            _ => None,
        })
        .collect();
    assert_eq!(converted, [0, 2], "{seen:?}");
}
