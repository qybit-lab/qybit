//! FV-15、19、24。直接验证调度和进度，不生成 PCM。
extern crate alloc;
use super::*;
use crate::{DecodeError, INPUT_WINDOW_BYTES, Progress};
use alloc::boxed::Box;
use qy_pcm_format::pack::{ChannelMode, Fidelity, Pcm};

// 在这个状态下任何继续解码、投递或查询队列的行为都会导致证明失败。
struct Inactive;
impl Resources for Inactive {}
impl Decoder for Inactive {
    fn reset(&mut self) {
        panic!()
    }
    fn format(&self) -> Option<SourceFormat> {
        panic!()
    }
    fn decode(&mut self, _: &[u8], _: bool) -> Result<Progress, DecodeError> {
        panic!()
    }
    fn pcm(&self) -> &[i32] {
        panic!()
    }
    fn release(&mut self, _: usize) {
        panic!()
    }
}
impl FrameSink for Inactive {
    type Error = ();
    fn push<M: Fidelity>(
        &mut self,
        _: &Pcm<'_, M>,
        _: &DeviceFormat,
        _: ChannelMode,
        _: &mut [u8],
    ) -> Result<usize, ()> {
        panic!()
    }
    fn queued_frames(&self) -> usize {
        panic!()
    }
}

#[kani::proof]
#[kani::unwind(4)]
fn drain_handshake() {
    let input = Box::leak(alloc::vec![0; INPUT_WINDOW_BYTES].into_boxed_slice());
    let core = Core::new(input, Inactive).unwrap();
    let cfg = EngineConfig {
        caps: Capabilities {
            max_rate: 48000,
            max_channels: 2,
            max_bits: 16,
            queue_bytes: 96000,
            prefill_ms: 500,
        },
        reuse: ReusePolicy::Accepts,
        on_error: ErrorPolicy::Stop,
    };
    let mut e = Engine::new(core, Inactive, &mut [], cfg);
    e.mode = Mode::Run;
    let running: bool = kani::any();
    let paused: bool = kani::any();
    let opened: bool = kani::any();
    e.paused = paused;
    if opened {
        e.device = Some(Dev {
            format: DeviceFormat::wasapi(48000, 2, 16, 16).unwrap(),
            running,
        });
    }
    assert!(e.handle(HostEvent::DeviceDrained) == Err(CoreError::Protocol));
    e.begin_drain(After::Finish);
    // 保留已发布的控制消息，直接检查顺序，不把宿主取走消息的切片搬运引入证明。
    if opened {
        assert!(e.is_active() && matches!(e.mode, Mode::Drain(After::Finish)));
        if paused && !running {
            assert!(e.out_len == 0);
            e.resume();
        }
        assert!(e.out_len == 1 && matches!(e.outbox[0], Some(HostAction::DrainDevice)));
        assert!(e.is_active() && e.handle(HostEvent::DeviceDrained).is_ok());
        assert!(e.out_len == 2 && matches!(e.outbox[1], Some(HostAction::Finished)));
    } else {
        assert!(e.out_len == 1 && matches!(e.outbox[0], Some(HostAction::Finished)));
    }
    assert!(!e.is_active());
    assert!(e.handle(HostEvent::DeviceDrained) == Err(CoreError::Protocol));
    assert!(e.out_len == 1 + usize::from(opened) && e.stats().protocol_errors == 0);
}

// FV-19。只允许重置解码器。旧代次不可再向解码器取 PCM 或释放新一代的样本。
struct ResetOnly(u8);
impl Resources for ResetOnly {}
impl Decoder for ResetOnly {
    fn reset(&mut self) {
        self.0 += 1;
    }
    fn format(&self) -> Option<SourceFormat> {
        panic!()
    }
    fn decode(&mut self, _: &[u8], _: bool) -> Result<Progress, DecodeError> {
        panic!()
    }
    fn pcm(&self) -> &[i32] {
        panic!()
    }
    fn release(&mut self, _: usize) {
        panic!()
    }
}

#[kani::proof]
#[kani::unwind(3)]
fn generation_barrier() {
    use crate::State;
    let input = Box::leak(alloc::vec![0; INPUT_WINDOW_BYTES].into_boxed_slice());
    let mut c = Core::new(input, ResetOnly(0)).unwrap();
    let old = Generation(kani::any());
    c.generation = old;
    c.state = State::Output { frames: 2 };
    c.source_open = true;
    c.start = 3;
    c.filled = 10;
    c.source_eof = true;
    assert!(matches!(c.stop(), Some(Action::Close { generation }) if generation == old));
    assert!(c.generation() != old && c.is_idle() && c.pcm().is_none());
    let seek: bool = kani::any();
    let frame = if seek { kani::any::<u64>() } else { 0 };
    let track = if seek { 0 } else { 1 };
    c.play_at(track, 2, frame);
    assert!(c.track() == track);
    let current = c.generation();
    assert!(current != old && c.pcm().is_none() && c.decoder().0 == 2);
    assert!(c.start == 0 && c.filled == 0 && !c.source_eof && !c.source_open);
    assert!(c.seek == (frame != 0).then_some(frame));
    // 模拟新操作正在等待同一请求号，只有代次能区分它们。
    let request = kani::any();
    c.state = State::Reading { request, max: 8 };
    assert!(c.read_target(old, request).is_none());
    assert!(c.read_target(current, request).is_some());
    let generation = old;
    let event = match kani::any::<u8>() {
        0 => Event::Opened { generation },
        1 => Event::OpenFailed { generation },
        2 => Event::ReadDone {
            generation,
            request,
            len: kani::any(),
        },
        3 => Event::ReadEof {
            generation,
            request,
        },
        4 => Event::ReadFailed {
            generation,
            request,
        },
        5 => Event::SeekDone {
            generation,
            request,
        },
        6 => Event::SeekFailed {
            generation,
            request,
        },
        7 => Event::Configured { generation },
        8 => Event::ConfigureFailed { generation },
        _ => Event::Output {
            generation,
            frames: kani::any(),
        },
    };
    assert!(c.handle(event) == Err(CoreError::Stale));
    assert!(c.generation() == current && c.state == State::Reading { request, max: 8 });
    assert!(c.filled == 0 && !c.source_eof && c.decoder().0 == 2);
    c.state = State::Output { frames: 2 };
    assert!(
        c.handle(Event::Output {
            generation,
            frames: 1
        }) == Err(CoreError::Stale)
    );
    assert!(c.state == State::Output { frames: 2 });
}

// FV-24。由宿主报告实际排队帧数，查询进度不得投递新 PCM。
struct Depth(usize);
impl FrameSink for Depth {
    type Error = ();
    fn push<M: Fidelity>(
        &mut self,
        _: &Pcm<'_, M>,
        _: &DeviceFormat,
        _: ChannelMode,
        _: &mut [u8],
    ) -> Result<usize, ()> {
        panic!()
    }
    fn queued_frames(&self) -> usize {
        self.0
    }
}

#[kani::proof]
#[kani::unwind(5)]
fn media_clock() {
    let input = Box::leak(alloc::vec![0; INPUT_WINDOW_BYTES].into_boxed_slice());
    let core = Core::new(input, ResetOnly(0)).unwrap();
    let cfg = EngineConfig {
        caps: Capabilities {
            max_rate: 48000,
            max_channels: 2,
            max_bits: 16,
            queue_bytes: 96000,
            prefill_ms: 500,
        },
        reuse: ReusePolicy::Accepts,
        on_error: ErrorPolicy::Stop,
    };
    let mut e = Engine::new(core, Depth(0), &mut [], cfg);
    let base: u64 = kani::any();
    e.start(2, 4, base);
    assert!(e.playing_progress() == (2, base));
    let first = u64::from(kani::any::<u32>()) + 1;
    let second = u64::from(kani::any::<u32>()) + 1;
    e.marks[0] = (2, 0, base);
    e.marks[1] = (3, first, 0);
    e.marks_len = 2;
    e.stats.frames_pushed = first + second;
    let queued: u64 = kani::any();
    kani::assume(queued <= first + second);
    e.sink.0 = queued as usize;
    let expected = if queued <= second {
        (3, second - queued)
    } else {
        let delta = first - (queued - second);
        (
            2,
            (u128::from(base) + u128::from(delta)).min(u128::from(u64::MAX)) as u64,
        )
    };
    assert!(e.playing_progress() == expected);
    // 队列消费量不变，暂停不得推进时钟。
    e.pause();
    assert!(e.playing_progress() == expected);
}
