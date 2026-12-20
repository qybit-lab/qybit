//! 通过 verify.py 运行。队列、控制对象和整包循环均来自当前生产源码。
#![forbid(unsafe_code)]

use loom::sync::Arc;
use loom::sync::atomic::{AtomicUsize, Ordering::*};
use loom::thread;
use qy_core::DeviceFormat;
use qy_fv_loom::render::packet::{PacketApi, PacketConfig, render};
use qy_fv_loom::render::{
    ApiError, ErrorCode, RenderControl, RenderEnd, ThreadPriority, WaitResult,
};
use qy_pcm_format::ring::{FrameConsumer, FrameProducer, frame_ring, reconfigure_for};

// 只汇总各轮结束后的结果，不参与线程间同步。关键分支没有实际走到也要失败。
fn explore(required: usize, scenario: impl Fn() -> usize + Sync + Send + 'static) {
    let seen = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let record = seen.clone();
    loom::model(move || {
        let outcome = scenario();
        record.fetch_or(1 << outcome, Relaxed);
    });
    assert_eq!(seen.load(Relaxed), (1 << required) - 1);
}

const A: [u8; 4] = [1, 2, 3, 4];
const B: [u8; 4] = [5, 6, 7, 8];

fn format() -> DeviceFormat {
    DeviceFormat::wasapi(48_000, 2, 16, 16).unwrap()
}

fn queue() -> (FrameProducer, FrameConsumer) {
    let (mut p, mut c) = frame_ring(4);
    reconfigure_for(&mut p, &mut c, &format(), 0, 1).unwrap();
    (p, c)
}

// FV-20。标记自身不建立同步，读到一帧就必须看到发布前的写入。
// 即使尚未观察到 EOF 也成立。读到 EOF 时则不允许错过末帧。
#[test]
fn publish_before_eof() {
    explore(3, || {
        let (mut p, mut c) = queue();
        let ctl = Arc::new(RenderControl::default());
        let mark = Arc::new(AtomicUsize::new(0));
        let (signal, published) = (ctl.clone(), mark.clone());
        let producer = thread::spawn(move || {
            published.store(7, Relaxed);
            assert_eq!(p.push_frames(&A), Ok(1));
            signal.eof.store(true, Release);
            p
        });
        let eof = ctl.eof.load(Acquire);
        let mut buf = [0xcc; 4];
        let got = c.pop_frames(&mut buf).unwrap();
        assert!(!eof || got == 1);
        if got == 1 {
            assert_eq!(mark.load(Relaxed), 7);
            assert_eq!(buf, A);
        } else {
            assert_eq!(buf, [0xcc; 4]);
        }
        let _p = producer.join().unwrap();
        assert_eq!(c.pop_frames(&mut buf), Ok(1 - got));
        assert_eq!(buf, A);
        assert_eq!(c.available_frames(), 0);
        got + usize::from(eof)
    });
}

// FV-20。反向同步，消费者归还唯一槽位后才允许覆盖。
#[test]
fn reuse_after_read() {
    explore(2, || {
        let (mut p, mut c) = queue();
        assert_eq!(p.push_frames(&A), Ok(1));
        let mark = Arc::new(AtomicUsize::new(0));
        let read = mark.clone();
        let consumer = thread::spawn(move || {
            assert_eq!(
                c.consume_contiguous(1, |bytes| {
                    assert_eq!(bytes, A);
                    read.store(9, Relaxed);
                    1
                }),
                Ok(1)
            );
            c
        });
        let sent = p.push_frames(&B).unwrap();
        if sent == 1 {
            assert_eq!(mark.load(Relaxed), 9);
        }
        let mut c = consumer.join().unwrap();
        if sent == 0 {
            assert_eq!(p.push_frames(&B), Ok(1));
        }
        let mut buf = [0; 4];
        assert_eq!(c.pop_frames(&mut buf), Ok(1));
        assert_eq!(buf, B);
        assert_eq!(c.available_frames(), 0);
        sent
    });
}

struct Priority;
impl ThreadPriority for Priority {
    fn label(&self) -> &'static str {
        "loom"
    }
    fn register(&mut self) -> Result<(), ErrorCode> {
        Ok(())
    }
    fn revert(&mut self) -> Result<(), ErrorCode> {
        Ok(())
    }
}

#[derive(Default)]
struct Endpoint {
    // 第一包与控制线程竞争，首次设备事件前完成恢复，保证有界。
    resume: Option<thread::JoinHandle<()>>,
    packet: [u8; 8],
    sent: Vec<[u8; 8]>,
    started: bool,
    stopped: bool,
}

impl PacketApi for Endpoint {
    fn start(&mut self) -> Result<(), ApiError> {
        assert!(!self.started && self.sent.len() == 1);
        self.started = true;
        Ok(())
    }
    fn stop(&mut self) -> Result<(), ApiError> {
        assert!(self.started && !self.stopped);
        self.stopped = true;
        Ok(())
    }
    fn wait(&mut self, _: u32) -> Result<WaitResult, ApiError> {
        if let Some(t) = self.resume.take() {
            t.join().unwrap();
        }
        Ok(WaitResult::Signaled)
    }
    fn get_buffer(&mut self, frames: u32) -> Result<&mut [u8], ApiError> {
        assert!(!self.stopped && self.sent.len() < 3 && frames == 2);
        self.packet.fill(0xcc);
        Ok(&mut self.packet)
    }
    fn release_buffer(&mut self, frames: u32, flags: u32) -> Result<(), ApiError> {
        assert_eq!((frames, flags), (2, 0));
        self.sent.push(self.packet);
        Ok(())
    }
}

fn cfg() -> PacketConfig {
    PacketConfig {
        buffer_frames: 2,
        block_align: 4,
        drain_packets: 1,
        event_timeout_ms: 1,
        silence: format().silence_frame(),
    }
}

const TAIL: [u8; 8] = [1, 2, 3, 4, 0, 0, 0, 0];

// FV-21。EOF 前后都可能读到暂停，看到恢复后必须只提交一次音乐。
#[test]
fn pause_resume_eof() {
    explore(3, || {
        let (mut p, mut c) = queue();
        assert_eq!(p.push_frames(&A), Ok(1));
        let ctl = Arc::new(RenderControl::default());
        let signal = ctl.clone();
        let resume = thread::spawn(move || {
            signal.pause.store(true, Release);
            signal.eof.store(true, Release);
            signal.pause.store(false, Release);
        });
        let mut api = Endpoint {
            resume: Some(resume),
            ..Endpoint::default()
        };
        let r = render(&mut api, &mut Priority, &mut c, &ctl, cfg());
        assert_eq!(r.end, RenderEnd::Drained);
        assert!(api.stopped && ctl.ended.load(Acquire));
        assert_eq!(r.valid_frames, 1);
        assert_eq!(ctl.valid_frames.load(Acquire), 1);
        assert_eq!(ctl.paused_frames.load(Acquire), r.paused_frames);
        assert_eq!(r.drain_frames, 2);
        assert_eq!(
            r.underrun_frames + r.tail_fill_frames + r.paused_frames + 3,
            2 * r.packets
        );
        match r.paused_frames {
            2 => {
                assert_eq!(api.sent, [[0; 8], TAIL, [0; 8]]);
                assert_eq!((r.underrun_frames, r.tail_fill_frames), (0, 1));
            }
            0 if r.underrun_frames == 1 => {
                assert_eq!(api.sent, [TAIL, [0; 8], [0; 8]]);
                assert_eq!(r.tail_fill_frames, 2);
            }
            0 => assert_eq!(api.sent, [TAIL, [0; 8]]),
            _ => panic!(),
        }
        assert_eq!(c.available_frames(), 0);
        if r.paused_frames != 0 {
            2
        } else {
            r.underrun_frames as usize
        }
    });
}

// FV-21。停止可以赢得首次提交，或在整包边界生效，或晚于排空。
#[test]
fn stop_during_drain() {
    explore(4, || {
        let (mut p, mut c) = queue();
        assert_eq!(p.push_frames(&A), Ok(1));
        let ctl = Arc::new(RenderControl::default());
        ctl.eof.store(true, Release);
        let signal = ctl.clone();
        let stop = thread::spawn(move || signal.stop.store(true, Release));
        let mut api = Endpoint::default();
        let r = render(&mut api, &mut Priority, &mut c, &ctl, cfg());
        stop.join().unwrap();
        assert!(ctl.ended.load(Acquire));
        assert!(matches!(r.end, RenderEnd::Stopped | RenderEnd::Drained));
        if r.end == RenderEnd::Drained {
            assert_eq!(api.sent.len(), 2);
        }
        assert_eq!(api.sent, [TAIL, [0; 8]][..api.sent.len()]);
        assert_eq!(api.stopped, !api.sent.is_empty());
        assert_eq!(r.valid_frames, u64::from(api.stopped));
        assert_eq!(ctl.valid_frames.load(Acquire), r.valid_frames);
        assert_eq!(r.valid_frames + c.available_frames() as u64, 1);
        assert_eq!(r.underrun_events, 0);
        if r.end == RenderEnd::Drained {
            3
        } else {
            api.sent.len()
        }
    });
}

// FV-22。消费端必须先归还。旧控制引用上的晚到通知与新流并发。
#[test]
fn late_old_control() {
    loom::model(|| {
        let (mut p, mut c) = queue();
        assert_eq!(p.push_frames(&B), Ok(1));
        let old = Arc::new(RenderControl::default());
        old.stop.store(true, Release);
        let worker = old.clone();
        let mut c = thread::spawn(move || {
            let mut api = Endpoint::default();
            let r = render(&mut api, &mut Priority, &mut c, &worker, cfg());
            assert_eq!(r.end, RenderEnd::Stopped);
            assert!(api.sent.is_empty() && worker.ended.load(Acquire));
            assert_eq!(c.available_frames(), 1);
            c
        })
        .join()
        .unwrap();
        let late = thread::spawn(move || {
            old.pause.store(true, Release);
            old.stop.store(true, Release);
            old.valid_frames.fetch_add(10, Relaxed);
        });
        reconfigure_for(&mut p, &mut c, &format(), 0, 2).unwrap();
        let new = RenderControl::default();
        assert_eq!(p.push_frames(&A), Ok(1));
        new.eof.store(true, Release);
        let mut api = Endpoint::default();
        let r = render(&mut api, &mut Priority, &mut c, &new, cfg());
        late.join().unwrap();
        assert_eq!(r.end, RenderEnd::Drained);
        assert_eq!(api.sent, [TAIL, [0; 8]]);
        assert_eq!(new.valid_frames.load(Acquire), 1);
        assert!(!new.stop.load(Acquire) && !new.pause.load(Acquire));
    });
}
