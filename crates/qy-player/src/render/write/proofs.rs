//! FV-15/17/18。真实 SPSC 队列和短写循环，单线程顺序调用，只有设备由测试提供。
use super::*;
use crate::render::PriorityRecord;
use qy_core::DeviceFormat;
use qy_pcm_format::ring::{FrameProducer, frame_ring, reconfigure_for};

fn format() -> DeviceFormat {
    let Ok(f) = DeviceFormat::wasapi(48_000, 2, 16, 16) else {
        panic!()
    };
    f
}

fn queue(capacity: usize) -> (FrameProducer, FrameConsumer) {
    let (mut p, mut c) = frame_ring(capacity);
    assert!(reconfigure_for(&mut p, &mut c, &format(), 0, 1).is_ok());
    (p, c)
}

// 13 字节容纳三帧。先出两帧再入两帧，第四帧必被回绕点切开。
#[cfg(kani)]
#[kani::proof]
#[kani::unwind(16)]
fn ring_wrap() {
    let (mut p, mut c) = queue(13);
    let a: [u8; 12] = kani::any();
    let b: [u8; 12] = kani::any();
    assert!(p.push_frames(&a) == Ok(3));
    assert!(p.push_frames(&b) == Ok(0));
    let mut head = [99; 9];
    assert!(c.pop_frames(&mut head) == Ok(2));
    assert!(head[..8] == a[..8] && head[8] == 99);
    assert!(p.push_frames(&b) == Ok(2));
    assert!(c.available_frames() == 3 && p.free_frames() == 0);
    let mut tail = [0; 12];
    assert!(c.pop_frames(&mut tail) == Ok(3));
    assert!(tail[..4] == a[8..] && tail[4..] == b[..8]);
    assert!(c.available_frames() == 0 && p.free_frames() == 3);
}

// 设备记录每一次被提供的字节。软队列之外只有此处知道设备接受了多少帧。
struct Device {
    source: [u8; 8],
    first: Result<Written, ApiError>,
    calls: usize,
    accepted: usize,
    started: bool,
    drained: bool,
}
impl Device {
    fn new(source: [u8; 8], first: Result<Written, ApiError>) -> Self {
        Self {
            source,
            first,
            calls: 0,
            accepted: 0,
            started: false,
            drained: false,
        }
    }
}

impl WriteApi for Device {
    fn start(&mut self) -> Result<(), ApiError> {
        assert!(!self.started && self.accepted > 0);
        self.started = true;
        Ok(())
    }
    fn stop(&mut self) -> Result<(), ApiError> {
        panic!()
    }
    fn drain(&mut self) -> Result<(), ApiError> {
        assert!(self.started && self.accepted == 2 && !self.drained);
        self.drained = true;
        Ok(())
    }
    fn wait(&mut self, _: u32) -> Result<WaitResult, ApiError> {
        assert!(self.started && !self.drained);
        Ok(WaitResult::Signaled)
    }
    fn avail(&mut self) -> Result<Avail, ApiError> {
        Ok(Avail::Ready(2))
    }
    fn write(&mut self, frames: &[u8]) -> Result<Written, ApiError> {
        assert!(!self.drained && self.accepted < 2);
        assert!(frames == &self.source[self.accepted * 4..]);
        let result = if self.calls == 0 {
            self.first
        } else {
            Ok(Written::Frames(1))
        };
        self.calls += 1;
        if let Ok(Written::Frames(n)) = result {
            self.accepted += (n as usize).min(2 - self.accepted);
        }
        result
    }
    fn recover(&mut self) -> Result<(), ApiError> {
        panic!()
    }
}

fn report() -> RenderReport {
    RenderReport::new(PriorityRecord {
        label: "",
        registered: Ok(()),
        reverted: None,
    })
}

fn driver<'a>(
    api: &'a mut Device,
    consumer: &'a mut FrameConsumer,
    ctl: &'a RenderControl,
) -> Loop<'a, Device> {
    Loop {
        api,
        consumer,
        ctl,
        cfg: WriteConfig {
            block_align: 4,
            period_frames: 1,
            event_timeout_ms: 1,
            idle_sleep: Duration::ZERO,
            silence: format().silence_frame(),
        },
        silence: SILENCE,
    }
}

// FV-18。设备可以接受 0、1、2 帧，超报、欠载或者返回错误。
#[cfg(kani)]
#[kani::proof]
#[kani::unwind(10)]
fn short_commit() {
    let data: [u8; 8] = kani::any();
    let (mut p, mut c) = queue(8);
    assert!(p.push_frames(&data) == Ok(2));
    let n: u32 = kani::any();
    let response = match kani::any::<u8>() {
        0 => Err(ApiError {
            op: ApiOp::Write,
            code: ErrorCode::Errno(5),
        }),
        1 => Ok(Written::Xrun { missing_frames: 1 }),
        _ => Ok(Written::Frames(n)),
    };
    let mut api = Device::new(data, response);
    let ctl = RenderControl::default();
    let mut r = report();
    let mut left = 2;
    let mut f = Fill {
        frames: 0,
        full: false,
        xrun: None,
    };
    let result = driver(&mut api, &mut c, &ctl).write_once(&mut r, &mut f, &mut left);
    let done = match response {
        Err(e) => {
            assert!(result.err() == Some(e));
            0
        }
        Ok(Written::Xrun { .. }) => {
            assert!(result == Ok(false));
            assert!(f.frames == 0 && f.xrun == Some(1));
            0
        }
        Ok(Written::Frames(k)) => {
            assert!(result == Ok(k >= 2));
            assert!(f.frames == u64::from(k.min(2)) && f.full == (k < 2) && f.xrun.is_none());
            k.min(2) as usize
        }
    };
    assert!(left == 2 - done);
    assert!(api.calls == 1 && r.packets == 1 && r.valid_frames == done as u64);
    assert!(ctl.valid_frames.load(Ordering::Acquire) == done as u64);
    let mut rest = [0; 8];
    assert!(c.pop_frames(&mut rest) == Ok(2 - done));
    assert!(rest[..8 - 4 * done] == data[4 * done..]);
    assert!(c.available_frames() == 0);
}

// FV-15。EOF 已发布，首次可能短写或返回零。排空不能早于最后一帧。
#[test]
fn drain_tail() {
    for first in 0..=2 {
        let data = [0x01, 2, 3, 4, 5, 6, 7, 8];
        let (mut p, mut c) = queue(8);
        assert!(p.push_frames(&data) == Ok(2));
        let mut api = Device::new(data, Ok(Written::Frames(first)));
        let ctl = RenderControl::default();
        ctl.eof.store(true, Ordering::Release);
        let mut r = report();
        assert!(driver(&mut api, &mut c, &ctl).run(&mut r) == Ok(RenderEnd::Drained));
        assert!(api.drained && api.accepted == 2 && c.available_frames() == 0);
        assert!(r.valid_frames == 2 && r.packets == u64::from(3 - first));
        assert!(r.underrun_events == 0 && r.paused_frames == 0 && r.tail_fill_frames == 0);
    }
}

// 连续借出时必须拼好被环尾切开的首帧。第一次拒收，第二次必须重交完全相同的一帧。
#[test]
fn split_frame_retry() {
    for bits in [16, 24, 32] {
        let Ok(f) = DeviceFormat::wasapi(48_000, 2, bits, bits) else {
            panic!()
        };
        let width = usize::from(f.block_align());
        for split in 1..width {
            let (mut p, mut c) = frame_ring(2 * width + split);
            assert!(reconfigure_for(&mut p, &mut c, &f, 0, 1).is_ok());
            assert_eq!(p.push_frames(&[0; 16][..2 * width]), Ok(2));
            assert_eq!(c.pop_frames(&mut [0; 16]), Ok(2));
            let bytes = core::array::from_fn::<_, 16, _>(|i| i as u8 + 1);
            assert_eq!(p.push_frames(&bytes[..2 * width]), Ok(2));
            for accepted in [0, 1] {
                let mut called = false;
                let done = c.consume_contiguous(2, |offered| {
                    called = true;
                    assert_eq!(offered, &bytes[..width]);
                    accepted
                });
                assert!(called);
                assert_eq!(done, Ok(accepted));
                assert_eq!(c.available_frames(), 2 - accepted);
            }
            let mut rest = [0; 8];
            assert_eq!(c.pop_frames(&mut rest), Ok(1));
            assert_eq!(&rest[..width], &bytes[width..2 * width]);
            assert_eq!(c.available_frames(), 0);
        }
    }
}

// FV-22。归还消费端后从 16 位切换至 24 位。新帧跨越队尾。
#[cfg(kani)]
#[kani::proof]
#[kani::unwind(10)]
fn device_epoch() {
    use qy_pcm_format::ring::RingError;
    let (mut p, mut c) = queue(8);
    let old: [u8; 4] = kani::any();
    let new: [u8; 6] = kani::any();
    assert!(p.push_frames(&old) == Ok(1));
    let Ok(next) = DeviceFormat::wasapi(96_000, 2, 24, 24) else {
        panic!()
    };
    let stale = u64::from(kani::any::<bool>());
    assert!(reconfigure_for(&mut p, &mut c, &next, 0, stale) == Err(RingError::StaleGeneration));
    assert!(c.available_frames() == 1 && c.frame_bytes() == 4 && p.frame_bytes() == 4);
    assert!(c.generation() == 1 && p.generation() == 1);
    assert!(reconfigure_for(&mut p, &mut c, &next, 0, 2).is_ok());
    assert!(c.available_frames() == 0 && c.frame_bytes() == 6 && p.frame_bytes() == 6);
    assert!(c.generation() == 2 && p.generation() == 2);
    assert!(p.push_frames(&new) == Ok(1));
    let mut actual = [0; 6];
    assert!(c.pop_frames(&mut actual) == Ok(1));
    assert!(actual == new && c.available_frames() == 0);
}
