//! 预读（读取与解码解耦）：每首曲目一个读取线程，把文件提前读入启动时分配一次的缓冲；生产端的
//! 读取请求直接从缓冲满足。存储停顿（硬盘唤醒、网络共享抖动、杀毒扫描等）期间解码照常进行，直到
//! 预读耗尽；此前生产端在同一线程同步读文件，一次停顿超过 PCM 队列时长就会欠载。
//!
//! 规则：
//! - 缓冲只在 [`HostResources`](crate::HostResources) 创建时分配一次（[`READ_AHEAD_BYTES`]），
//!   换曲、定位与每次播放复用；
//! - 打开曲目时为它启动一个读取线程（持有该曲目的读取器）；关闭、换曲或打开下一首时作废该线程：
//!   它可能正卡在一次读取里，读取返回后发现已作废即退出，不再写缓冲，也不阻塞新曲目；
//! - 交给生产端的字节顺序与文件一致：缓冲内的数据在前，然后才是结尾或读取错误；
//! - 定位：目标在缓冲覆盖的范围内（含末尾）时直接丢弃前面的字节，不访问存储；否则交给读取线程
//!   执行 `seek`，成功后清空缓冲、从新位置预读，失败时缓冲与文件位置保持不变（核心随后按规则
//!   重开曲目或判定失败）。不能报告当前位置的音源（如管道）不走缓冲内定位，结果与以前相同；
//! - 生产端不阻塞等待：数据未到时返回“未就绪”，读取线程写入数据、到达结尾、出错或完成定位后
//!   唤醒正在等待的生产端；其间生产端照常响应停止、切歌等命令；
//! - 读取线程异常结束（读取器 panic）时按读取错误回报，不让生产端无限等待。
//!
//! 缓冲用 `Mutex` + `Condvar` 保护的 `VecDeque`（标准库，不是自写的无锁结构）；读取线程在锁外
//! 读文件，只在追加时短暂持锁。

use std::collections::VecDeque;
use std::io::{self, ErrorKind, Read, Seek, SeekFrom};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::Thread;

/// 预读缓冲大小：16 MiB。桌面宿主的资源配置，不是格式上限：768 kHz / 32 位双声道 WAV
/// （约 6.1 MB/s）约 2.7 秒，384 kHz / 32 位双声道约 5.4 秒，CD 规格 WAV 约 95 秒，FLAC 按
/// 压缩率更长。
pub const READ_AHEAD_BYTES: usize = 16 << 20;

/// 读取线程每次读取的最大字节数；缓冲空闲不足这么多时（缓冲本身更小时为缓冲大小）等待。
const CHUNK_BYTES: usize = 128 << 10;

/// 读取线程的结束状态（缓冲内的数据交完之后才交给生产端）。
#[derive(Debug, Clone, PartialEq, Eq)]
enum End {
    /// 仍在读。
    Open,
    Eof,
    Error(ErrorKind, String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SeekState {
    Idle,
    /// 生产端请求的目标偏移，读取线程尚未执行。
    Requested(u64),
    /// 读取线程已执行：是否成功。
    Done(bool),
}

struct State {
    /// 已读入、尚未交给生产端的字节（容量在创建时一次分配，之后不增长）。
    data: VecDeque<u8>,
    capacity: usize,
    /// `data` 首字节在文件中的偏移；音源不能报告位置时为 `None`。
    pos: Option<u64>,
    /// 当前读取线程的编号；关闭或重新打开时加一，旧线程据此退出。
    epoch: u64,
    /// 有曲目打开（有读取线程负责）。
    active: bool,
    end: End,
    seek: SeekState,
    /// 正在等待数据或定位结果的生产端。
    waiter: Option<Thread>,
}

impl State {
    fn free(&self) -> usize {
        self.capacity - self.data.len()
    }

    /// 读取线程可以再读一块的空闲阈值。
    fn chunk(&self) -> usize {
        CHUNK_BYTES.min(self.capacity)
    }

    fn reset(&mut self) {
        self.data.clear();
        self.pos = None;
        self.epoch = self.epoch.wrapping_add(1);
        self.active = false;
        self.end = End::Open;
        self.seek = SeekState::Idle;
        self.waiter = None;
    }

    fn wake(&mut self) {
        if let Some(t) = self.waiter.take() {
            t.unpark();
        }
    }
}

struct Shared {
    state: Mutex<State>,
    /// 读取线程等待空闲空间或定位请求。
    cv: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// 读取的结果：就绪（与 `Read::read` 相同：`Ok(0)` 为结尾），或数据未到（读取线程会唤醒调用线程）。
#[derive(Debug)]
pub(crate) enum Ready<T> {
    Now(T),
    Pending,
}

/// 预读缓冲与当前曲目的读取线程。
pub(crate) struct ReadAhead {
    shared: Arc<Shared>,
}

impl ReadAhead {
    /// 一次性分配 `capacity` 字节（至少 1）的缓冲。
    pub(crate) fn new(capacity: usize) -> Self {
        let capacity = capacity.max(1);
        Self {
            shared: Arc::new(Shared {
                state: Mutex::new(State {
                    data: VecDeque::with_capacity(capacity),
                    capacity,
                    pos: None,
                    epoch: 0,
                    active: false,
                    end: End::Open,
                    seek: SeekState::Idle,
                    waiter: None,
                }),
                cv: Condvar::new(),
            }),
        }
    }

    pub(crate) fn capacity(&self) -> usize {
        self.shared.lock().capacity
    }

    /// 作废当前读取线程（若有）并为 `reader` 启动新的读取线程。线程无法创建时返回错误，此时没有
    /// 曲目打开。
    pub(crate) fn open<R: Read + Seek + Send + 'static>(&self, reader: R) -> io::Result<()> {
        let epoch = {
            let mut s = self.shared.lock();
            s.reset();
            s.active = true;
            s.epoch
        };
        self.shared.cv.notify_all();
        let shared = Arc::clone(&self.shared);
        let spawned = std::thread::Builder::new()
            .name("qybit-read".into())
            .spawn(move || run(&shared, epoch, reader));
        if spawned.is_err() {
            self.close();
        }
        spawned.map(drop)
    }

    /// 作废当前读取线程并清空缓冲（关闭曲目）。
    pub(crate) fn close(&self) {
        self.shared.lock().reset();
        self.shared.cv.notify_all();
    }

    /// 取出至多 `dst.len()` 字节。没有曲目打开时为 `None`；数据未到时登记调用线程，读取线程写入
    /// 数据、到达结尾或出错时唤醒它。
    pub(crate) fn read(&self, dst: &mut [u8]) -> Option<Ready<io::Result<usize>>> {
        let mut s = self.shared.lock();
        if !s.active {
            return None;
        }
        if !s.data.is_empty() {
            let had_room = s.free() >= s.chunk();
            let n = dst.len().min(s.data.len());
            for (d, b) in dst.iter_mut().zip(s.data.drain(..n)) {
                *d = b;
            }
            s.pos = s.pos.and_then(|p| p.checked_add(n as u64));
            let wake_reader = !had_room && s.free() >= s.chunk();
            drop(s);
            if wake_reader {
                self.shared.cv.notify_all();
            }
            return Some(Ready::Now(Ok(n)));
        }
        Some(match &s.end {
            End::Eof => Ready::Now(Ok(0)),
            End::Error(kind, msg) => Ready::Now(Err(io::Error::new(*kind, msg.clone()))),
            End::Open => {
                s.waiter = Some(std::thread::current());
                Ready::Pending
            }
        })
    }

    /// 定位到文件偏移 `offset`。没有曲目打开时为 `None`；目标在缓冲覆盖的范围内时立即完成；否则
    /// 交给读取线程，结果用 [`Self::poll_seek`] 取得。
    pub(crate) fn seek(&self, offset: u64) -> Option<Ready<bool>> {
        let mut s = self.shared.lock();
        if !s.active {
            return None;
        }
        if let Some(p) = s.pos
            && let Some(skip) = offset.checked_sub(p)
            && skip <= s.data.len() as u64
        {
            let had_room = s.free() >= s.chunk();
            // skip ≤ data.len() ≤ usize::MAX。
            s.data.drain(..skip as usize);
            s.pos = Some(offset);
            let wake_reader = !had_room && s.free() >= s.chunk();
            drop(s);
            if wake_reader {
                self.shared.cv.notify_all();
            }
            return Some(Ready::Now(true));
        }
        s.seek = SeekState::Requested(offset);
        s.waiter = Some(std::thread::current());
        drop(s);
        self.shared.cv.notify_all();
        Some(Ready::Pending)
    }

    /// 读取线程执行定位的结果；尚未完成时登记调用线程，完成时唤醒它。没有进行中的定位时为
    /// `Now(false)`。
    pub(crate) fn poll_seek(&self) -> Ready<bool> {
        let mut s = self.shared.lock();
        match s.seek {
            SeekState::Done(ok) => {
                s.seek = SeekState::Idle;
                Ready::Now(ok)
            }
            SeekState::Requested(_) if s.active => {
                s.waiter = Some(std::thread::current());
                Ready::Pending
            }
            SeekState::Requested(_) | SeekState::Idle => Ready::Now(false),
        }
    }
}

impl Drop for ReadAhead {
    fn drop(&mut self) {
        self.close();
    }
}

enum Job {
    Read(usize),
    Seek(u64),
}

/// 读取线程结束时（含读取器 panic）：若仍是当前线程，按读取错误结束，唤醒等待的生产端。
struct ExitGuard<'a> {
    shared: &'a Shared,
    epoch: u64,
}

impl Drop for ExitGuard<'_> {
    fn drop(&mut self) {
        let mut s = self.shared.lock();
        if s.epoch != self.epoch {
            return;
        }
        if s.end == End::Open {
            s.end = End::Error(ErrorKind::Other, "读取线程异常结束".into());
        }
        if matches!(s.seek, SeekState::Requested(_)) {
            s.seek = SeekState::Done(false);
        }
        s.wake();
    }
}

fn run<R: Read + Seek>(shared: &Shared, epoch: u64, mut reader: R) {
    let _guard = ExitGuard { shared, epoch };
    let start = reader.stream_position().ok();
    {
        let mut s = shared.lock();
        if s.epoch != epoch {
            return;
        }
        s.pos = start;
    }
    let mut chunk = vec![0u8; CHUNK_BYTES];
    loop {
        let job = {
            let mut s = shared.lock();
            loop {
                if s.epoch != epoch {
                    return;
                }
                if let SeekState::Requested(offset) = s.seek {
                    break Job::Seek(offset);
                }
                if s.end == End::Open && s.free() >= s.chunk() {
                    break Job::Read(s.chunk().min(chunk.len()));
                }
                s = shared.cv.wait(s).unwrap_or_else(PoisonError::into_inner);
            }
        };
        match job {
            Job::Read(len) => {
                let result = loop {
                    match reader.read(&mut chunk[..len]) {
                        Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                        r => break r,
                    }
                };
                let mut s = shared.lock();
                if s.epoch != epoch {
                    return;
                }
                match result {
                    Ok(0) => s.end = End::Eof,
                    Ok(n) => {
                        // 读取器不应返回超过缓冲的长度；按缓冲长度截断。
                        s.data.extend(&chunk[..n.min(len)]);
                    }
                    Err(e) => s.end = End::Error(e.kind(), e.to_string()),
                }
                s.wake();
            }
            Job::Seek(offset) => {
                let result = reader.seek(SeekFrom::Start(offset));
                let mut s = shared.lock();
                if s.epoch != epoch {
                    return;
                }
                match result {
                    Ok(at) => {
                        s.data.clear();
                        s.pos = Some(at);
                        s.end = End::Open;
                        s.seek = SeekState::Done(true);
                    }
                    Err(_) => s.seek = SeekState::Done(false),
                }
                s.wake();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::time::{Duration, Instant};

    fn data(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i * 7 + i / 251) as u8).collect()
    }

    /// 读到就绪为止（未就绪时休眠到被唤醒，带超时以免测试挂死）。
    fn read_now(r: &ReadAhead, dst: &mut [u8]) -> io::Result<usize> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match r.read(dst) {
                Some(Ready::Now(x)) => return x,
                Some(Ready::Pending) => {
                    assert!(Instant::now() < deadline, "等待数据超时");
                    std::thread::park_timeout(Duration::from_millis(100));
                }
                None => panic!("没有曲目打开"),
            }
        }
    }

    fn read_all(r: &ReadAhead, step: usize) -> Vec<u8> {
        let mut out = Vec::new();
        let mut buf = vec![0; step];
        loop {
            match read_now(r, &mut buf) {
                Ok(0) => return out,
                Ok(n) => out.extend_from_slice(&buf[..n]),
                Err(e) => panic!("{e}"),
            }
        }
    }

    fn seek_now(r: &ReadAhead, offset: u64) -> bool {
        match r.seek(offset) {
            Some(Ready::Now(ok)) => ok,
            Some(Ready::Pending) => poll_seek_now(r),
            None => panic!("没有曲目打开"),
        }
    }

    fn poll_seek_now(r: &ReadAhead) -> bool {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Ready::Now(ok) = r.poll_seek() {
                return ok;
            }
            assert!(Instant::now() < deadline, "等待定位超时");
            std::thread::park_timeout(Duration::from_millis(100));
        }
    }

    #[test]
    fn delivers_file_in_order_with_any_buffer_and_request_size() {
        let big = data(1_000_003);
        let small = data(20_011);
        for (cap, step, src) in [
            (READ_AHEAD_BYTES, 4096, &big),
            (200_000, 65_537, &big),
            (1, 3, &small),
            (7, 1000, &small),
        ] {
            let r = ReadAhead::new(cap);
            assert!(r.open(Cursor::new(src.clone())).is_ok());
            assert_eq!(&read_all(&r, step), src, "缓冲 {cap}，每次 {step}");
            // 结尾之后仍是结尾。
            assert_eq!(read_now(&r, &mut [0; 4]).ok(), Some(0));
        }
    }

    #[test]
    fn nothing_open_is_reported() {
        let r = ReadAhead::new(16);
        assert!(r.read(&mut [0; 4]).is_none());
        assert!(r.seek(0).is_none());
        assert!(matches!(r.poll_seek(), Ready::Now(false)));
        assert!(r.open(Cursor::new(data(10))).is_ok());
        r.close();
        assert!(r.read(&mut [0; 4]).is_none());
    }

    /// 按通道逐次放行的读取器：每次 `read` 等一个许可，可模拟任意长的停顿。
    struct Gated {
        inner: Cursor<Vec<u8>>,
        gate: Receiver<()>,
        started: Option<Sender<u64>>,
        seekable: bool,
    }

    impl Read for Gated {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if let Some(started) = &self.started {
                let _ = started.send(self.inner.position());
            }
            if self.gate.recv().is_err() {
                return Err(io::Error::other("通道关闭"));
            }
            self.inner.read(buf)
        }
    }

    impl Seek for Gated {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            if self.seekable {
                self.inner.seek(pos)
            } else {
                Err(io::Error::from(ErrorKind::Unsupported))
            }
        }
    }

    fn gated(src: &[u8], seekable: bool) -> (Gated, Sender<()>) {
        let (tx, rx) = channel();
        (
            Gated {
                inner: Cursor::new(src.to_vec()),
                gate: rx,
                started: None,
                seekable,
            },
            tx,
        )
    }

    #[test]
    fn pending_until_data_arrives_then_wakes_reader_thread() {
        let src = data(300_000);
        let r = ReadAhead::new(READ_AHEAD_BYTES);
        let (g, tx) = gated(&src, true);
        assert!(r.open(g).is_ok());
        // 停顿中：数据未到，不阻塞。
        let mut buf = vec![0; 1000];
        assert!(matches!(r.read(&mut buf), Some(Ready::Pending)));
        // 放行一次：读取线程读入一块并唤醒本线程。
        assert!(tx.send(()).is_ok());
        assert_eq!(read_now(&r, &mut buf).ok(), Some(1000));
        assert_eq!(buf, src[..1000]);
        for _ in 0..10 {
            let _ = tx.send(());
        }
        let mut rest = buf.clone();
        rest.extend(read_all(&r, 777));
        assert_eq!(rest, src);
    }

    #[test]
    fn read_error_comes_after_buffered_data_and_sticks() {
        struct Failing(usize);
        impl Read for Failing {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                if self.0 == 0 {
                    return Err(io::Error::new(ErrorKind::TimedOut, "坏扇区"));
                }
                let n = buf.len().min(self.0);
                buf[..n].fill(5);
                self.0 -= n;
                Ok(n)
            }
        }
        impl Seek for Failing {
            fn seek(&mut self, _: SeekFrom) -> io::Result<u64> {
                Err(io::Error::from(ErrorKind::Unsupported))
            }
        }
        let r = ReadAhead::new(READ_AHEAD_BYTES);
        assert!(r.open(Failing(1000)).is_ok());
        let mut got = 0;
        let mut buf = [0; 300];
        let err = loop {
            match read_now(&r, &mut buf) {
                Ok(n) => {
                    assert!(n > 0 && buf[..n].iter().all(|&b| b == 5));
                    got += n;
                }
                Err(e) => break e,
            }
        };
        assert_eq!(got, 1000);
        assert_eq!(err.kind(), ErrorKind::TimedOut);
        assert!(err.to_string().contains("坏扇区"));
        let again = read_now(&r, &mut buf);
        assert_eq!(again.map_err(|e| e.kind()), Err(ErrorKind::TimedOut));
    }

    #[test]
    fn seek_inside_buffer_needs_no_storage_access() {
        let src = data(100_000);
        let r = ReadAhead::new(READ_AHEAD_BYTES);
        let (mut g, tx) = gated(&src, true);
        let (started, reads) = channel();
        g.started = Some(started);
        assert!(r.open(g).is_ok());
        // 放行一次读取：缓冲里有前 100 000 字节（一块 128 KiB 读完整个文件）。
        assert!(tx.send(()).is_ok());
        let mut buf = [0; 10];
        assert_eq!(read_now(&r, &mut buf).ok(), Some(10));
        // 第二次 read 确实已进入等待才发起定位，否则工作线程可能先处理定位请求。
        assert_eq!(reads.recv_timeout(Duration::from_secs(10)), Ok(0));
        assert_eq!(reads.recv_timeout(Duration::from_secs(10)), Ok(100_000));
        // 之后不再放行：缓冲内的定位与读取都不访问读取器。
        assert!(matches!(r.seek(50_000), Some(Ready::Now(true))));
        assert_eq!(read_now(&r, &mut buf).ok(), Some(10));
        assert_eq!(buf, src[50_000..50_010]);
        // 定位到缓冲末尾（文件末尾）也在范围内。
        assert!(matches!(r.seek(100_000), Some(Ready::Now(true))));
        // 向后定位需要读取线程执行：它正卡在下一次读取里，读取返回（此处为结尾）后才定位。
        assert!(matches!(r.seek(20), Some(Ready::Pending)));
        assert!(matches!(r.poll_seek(), Ready::Pending));
        let _ = tx.send(());
        assert!(poll_seek_now(&r));
        let _ = tx.send(());
        assert_eq!(read_now(&r, &mut buf).ok(), Some(10));
        assert_eq!(buf, src[20..30]);
    }

    #[test]
    fn failed_seek_keeps_buffer_and_position() {
        let src = data(50_000);
        let r = ReadAhead::new(READ_AHEAD_BYTES);
        let (g, tx) = gated(&src, false);
        assert!(r.open(g).is_ok());
        let _ = tx.send(());
        let mut buf = [0; 100];
        assert_eq!(read_now(&r, &mut buf).ok(), Some(100));
        // 不能报告位置的音源：不走缓冲内定位，交给读取线程（放行它正在进行的读取，读到结尾），
        // 定位失败。
        let _ = tx.send(());
        assert!(!seek_now(&r, 200));
        assert_eq!(read_now(&r, &mut buf).ok(), Some(100));
        assert_eq!(buf, src[100..200]);
    }

    #[test]
    fn reopen_does_not_wait_for_a_stalled_reader() {
        let r = ReadAhead::new(READ_AHEAD_BYTES);
        let (g, stalled) = gated(&data(1000), true);
        assert!(r.open(g).is_ok());
        assert!(matches!(r.read(&mut [0; 8]), Some(Ready::Pending)));
        // 第一首卡在读取里：打开第二首立即可读，旧线程之后返回的数据不进入缓冲。
        let second = data(5000).iter().map(|b| b ^ 0x55).collect::<Vec<_>>();
        assert!(r.open(Cursor::new(second.clone())).is_ok());
        let t = Instant::now();
        assert_eq!(read_all(&r, 999), second);
        assert!(t.elapsed() < Duration::from_secs(5));
        let _ = stalled.send(());
        drop(stalled);
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(read_now(&r, &mut [0; 8]).ok(), Some(0));
    }

    #[test]
    fn panicking_reader_is_reported_as_read_error() {
        struct Boom;
        impl Read for Boom {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                panic!("读取器内部错误（测试）");
            }
        }
        impl Seek for Boom {
            fn seek(&mut self, _: SeekFrom) -> io::Result<u64> {
                Ok(0)
            }
        }
        let r = ReadAhead::new(READ_AHEAD_BYTES);
        assert!(r.open(Boom).is_ok());
        let e = read_now(&r, &mut [0; 8]);
        assert_eq!(e.map_err(|e| e.kind()), Err(ErrorKind::Other));
    }

    #[test]
    fn buffer_never_grows_past_capacity() {
        let r = ReadAhead::new(1000);
        assert!(r.open(Cursor::new(data(1_000_000))).is_ok());
        // 读取线程填满后等待空间。
        let deadline = Instant::now() + Duration::from_secs(5);
        while r.shared.lock().data.len() < 1000 {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        std::thread::sleep(Duration::from_millis(20));
        let (len, capacity) = {
            let s = r.shared.lock();
            (s.data.len(), s.data.capacity())
        };
        assert_eq!(len, 1000);
        assert!(capacity >= 1000);
        assert_eq!(r.capacity(), 1000);
    }
}
