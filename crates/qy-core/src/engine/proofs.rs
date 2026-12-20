//! FV-15。只验证核心已收到 Finished 后的宿主握手，不模拟 PCM 或设备。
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
