//! FV-23/24。设备内存预填非零，检查整包覆盖及有效时钟。
use super::*;
use crate::render::PriorityRecord;
use qy_core::DeviceFormat;
use qy_pcm_format::ring::{frame_ring, reconfigure_for};

struct Endpoint {
    bytes: [u8; 8],
    calls: u8,
}

impl PacketApi for Endpoint {
    fn start(&mut self) -> Result<(), ApiError> {
        panic!()
    }
    fn stop(&mut self) -> Result<(), ApiError> {
        panic!()
    }
    fn wait(&mut self, _: u32) -> Result<WaitResult, ApiError> {
        panic!()
    }
    fn get_buffer(&mut self, frames: u32) -> Result<&mut [u8], ApiError> {
        assert!(frames == 2 && self.calls == 0);
        self.calls = 1;
        Ok(&mut self.bytes)
    }
    fn release_buffer(&mut self, frames: u32, flags: u32) -> Result<(), ApiError> {
        assert!(frames == 2 && flags == 0 && self.calls == 1);
        self.calls = 2;
        Ok(())
    }
}

#[kani::proof]
#[kani::unwind(10)]
fn packet_tail() {
    let Ok(fmt) = DeviceFormat::wasapi(48_000, 2, 16, 16) else {
        panic!()
    };
    let (mut p, mut c) = frame_ring(8);
    assert!(reconfigure_for(&mut p, &mut c, &fmt, 0, 1).is_ok());
    let data: [u8; 4] = kani::any();
    assert!(p.push_frames(&data) == Ok(1));
    let ctl = RenderControl::default();
    let paused = kani::any();
    let eof = kani::any();
    ctl.pause.store(paused, Ordering::Release);
    ctl.eof.store(eof, Ordering::Release);
    let mut api = Endpoint {
        bytes: [0xcc; 8],
        calls: 0,
    };
    let mut report = RenderReport::new(PriorityRecord {
        label: "",
        registered: Ok(()),
        reverted: None,
    });
    let mut driver = Loop {
        api: &mut api,
        consumer: &mut c,
        ctl: &ctl,
        cfg: PacketConfig {
            block_align: 4,
            buffer_frames: 2,
            silence: fmt.silence_frame(),
            drain_packets: 2,
            event_timeout_ms: 1,
        },
        drain_left: None,
    };
    assert!(driver.packet(&mut report).is_ok());
    assert!(driver.drain_left == (eof && !paused).then_some(2));
    assert!(api.calls == 2 && report.packets == 1);
    assert!(api.bytes[..4] == if paused { [0; 4] } else { data });
    assert!(api.bytes[4..] == [0; 4]);
    assert!(c.available_frames() == usize::from(paused));
    assert!(report.valid_frames == u64::from(!paused));
    assert!(ctl.valid_frames.load(Ordering::Acquire) == report.valid_frames);
    assert!(report.paused_frames == 2 * u64::from(paused));
    assert!(report.tail_fill_frames == u64::from(!paused && eof));
    assert!(report.underrun_events == u64::from(!paused && !eof));
    assert!(report.underrun_frames == report.underrun_events);
    assert!(
        report.valid_frames
            + report.paused_frames
            + report.tail_fill_frames
            + report.underrun_frames
            == 2
    );
}
