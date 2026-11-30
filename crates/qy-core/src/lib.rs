//! QyBit sans-IO 播放核心。
//!
//! `#![no_std]`、不用 `alloc`，不访问文件、设备、线程或系统时钟（AGENTS §2）。
//! 宿主循环调用 [`Core::poll`] 取得下一个 [`Action`] 并执行，结果以 [`Event`]
//! 经 [`Core::handle`] 回报。输入窗口由宿主启动时一次性提供 `&'static mut [u8]`，
//! 解码器持有宿主提供的 PCM 工作区；停止/换曲复用二者，不分配。
//!
//! 播放流程（每首曲目一个新代次）：
//! `Open` → (`Read`)* → 首批 PCM 时若格式与已配置输出不同则 `Configure` →
//! (`Output` | `Read`)* → 码流结束 `Close` → 下一首 `Open` … → `Finished`。
//! 任一失败：若音源已打开先 `Close`，再 `Failed`，播放列表停止。
//! 相同格式的相邻曲目不重新配置，PCM 无缝衔接；格式变化时宿主须先排空旧格式
//! 的队列与设备，再回报 `Configured`。
//!
//! 旧代次或非当前请求的回报返回 [`CoreError::Stale`] 且不改变状态；宿主对
//! 旧读取不得写入（[`Core::read_target`] 对其返回 `None`）。
//!
//! M0 T4 验收后 `Action`、`Event`、`Decoder` 为冻结接口，破坏性变更须先征得用户同意。
//! S1（曲目内定位，2026-10-15 用户同意）新增 `Action::Seek`、`Event::SeekDone` /
//! `SeekFailed`，`Decoder` 只新增带默认实现的方法。
//!
//! 定位（[`Core::play_at`]）：从目标帧重新开始一首曲目。打开音源、解析文件头后，核心向解码器
//! 要目标帧的字节位置（[`Decoder::seek`]）并发出 `Seek`，宿主移动读取位置后继续读取；解码器
//! 只输出目标帧及之后的样本。解码器不支持定位或宿主回报 `SeekFailed` 时，核心重新打开该曲目，
//! 顺序解码并丢弃目标帧之前的样本——结果同样精确，只是更慢。解码器只能落在目标之前（有损格式
//! 定位到包）时，用 [`Decoder::take_preroll`] 说明目标之前还会输出几帧，核心解码并丢弃（E5）。
//!
//! 浮点源（F3）：解码输出按位存放（binary64 每样本两个 `i32`），帧数一律按
//! [`SourceFormat::words_per_frame`] 计算。
#![no_std]

pub mod engine;

pub use qy_pcm_format::pack::{Exact, Pcm};
pub use qy_pcm_format::{
    ChannelLayout, DeviceFormat, DopContainer, DsdTransport, DsdWord, Endian, MAX_CHANNELS,
    SampleEncoding, SilenceFrame, SourceFormat, Speaker,
};

/// M0 默认输入窗口字节数。
pub const INPUT_WINDOW_BYTES: usize = 8192;
/// M0 默认 PCM 工作区帧数。
pub const PCM_WORK_FRAMES: usize = 4096;
/// WAV PCM 工作区样本数（4096 帧双声道）。声道更多时每次解码的帧数相应减少（F1）。
pub const PCM_WORK_SAMPLES: usize = PCM_WORK_FRAMES * 2;

/// 解码器一次调用的结果状态。各状态互斥，零产出不兼表缺输入与 EOF。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// 产出若干完整帧，可从 [`Decoder::pcm`] 读取。
    Frames(usize),
    /// 需要更多输入才能继续；下次调用从暂停处继续。
    NeedInput,
    /// PCM 工作区已满，需先 [`Decoder::release`]。
    NeedOutput,
    /// 码流正常结束。
    End,
}

/// 解码器一次调用的进度：消耗的输入字节数与状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    pub consumed: usize,
    pub status: Status,
}

/// 解码错误。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeError {
    /// 码流结构非法。
    Malformed,
    /// 合法但本阶段不支持的格式。
    Unsupported,
    /// 源在完整结构前结束。
    Truncated,
    /// 宿主提供的缓冲不足。
    CapacityExceeded,
}

/// 定位失败的原因（[`Decoder::seek`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeekError {
    /// 解码器不支持定位，或当前码流无法定位（核心改为顺序解码并丢弃）。
    Unsupported,
    /// 目标帧等于或超过曲目长度（核心按播完该曲处理）。
    PastEnd,
}

/// 文件头识别的结论（E3）：官方解码器的 `identify(head, eof)` 不消耗输入、不需要工作区，按与
/// 完整解码相同的规则回答“这个文件是不是我的、我支不支持”。`head` 总是从文件（或容器）开头
/// 算起的前若干字节；`eof` 表示文件就到 `head` 末尾为止。`D` 为该格式的拒绝明细。
///
/// 与完整解码的关系（由各解码器的一致性测试核对）：
/// - [`Identify::Supported`]：完整解码给出同一个源格式；若出错，错误出现在样本数据开始之后；
/// - [`Identify::Rejected`]：完整解码在输出任何样本之前以同一错误、同一明细失败；
/// - [`Identify::Foreign`]：文件头标记不是本格式，完整解码在输出任何样本之前失败。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Identify<D> {
    /// 不是本格式（文件头标记不符）。
    Foreign,
    /// 文件开头是 `bytes` 字节的元数据（如 ID3v2 标签），不属于任何容器：跳过之后从其后的字节
    /// 重新识别。只有组合识别（`qy-codec-auto`）给出。
    Skip { bytes: u64 },
    /// 还不能回答：至少要有共 `total` 字节（从开头算，大于 `head.len()`）。只在 `eof` 为假时
    /// 给出。`container` 为真时文件头标记已经符合本格式，只是子类型还没读到（例如 WAV 的
    /// `fmt ` 前有很大的块）；路由层在自己的输入窗口装不下 `total` 时可以据此交给本解码器。
    NeedMore { total: u64, container: bool },
    /// 本格式，文件头到样本数据开始处都被本解码器接受。`data_start` 为样本数据第一个字节距开头
    /// 的位置。宿主资源（工作区容量）不在识别范围内，由 [`engine::Resources`] 另行报告。
    Supported {
        format: SourceFormat,
        data_start: u64,
    },
    /// 本格式，但解码器拒绝：不支持的子类型、不合规或不完整的文件头。
    Rejected {
        error: DecodeError,
        detail: Option<D>,
    },
}

impl<D> Identify<D> {
    /// 是不是本格式的文件（`Supported` / `Rejected`，或文件头标记已符合的 `NeedMore`）。
    pub fn is_mine(&self) -> bool {
        match self {
            Identify::Supported { .. } | Identify::Rejected { .. } => true,
            Identify::NeedMore { container, .. } => *container,
            Identify::Foreign | Identify::Skip { .. } => false,
        }
    }

    /// 换掉明细类型（组合识别把各格式的明细包进自己的枚举）。
    pub fn map_detail<E>(self, f: impl FnOnce(D) -> E) -> Identify<E> {
        match self {
            Identify::Foreign => Identify::Foreign,
            Identify::Skip { bytes } => Identify::Skip { bytes },
            Identify::NeedMore { total, container } => Identify::NeedMore { total, container },
            Identify::Supported { format, data_start } => {
                Identify::Supported { format, data_start }
            }
            Identify::Rejected { error, detail } => Identify::Rejected {
                error,
                detail: detail.map(f),
            },
        }
    }
}

/// 文件头标记的比较（E3 识别的第一步）：`head` 是否以 `magic` 之一开头。`head` 比标记短且是某个
/// 标记的前缀时，`eof` 为假返回 `None`（还要更多字节），为真返回 `Some(false)`；否则返回结论。
pub fn magic_matches(head: &[u8], magics: &[&[u8]], eof: bool) -> Option<bool> {
    let mut partial = false;
    for m in magics {
        if head.len() >= m.len() {
            if &head[..m.len()] == *m {
                return Some(true);
            }
        } else if m.starts_with(head) {
            partial = true;
        }
    }
    if partial && !eof { None } else { Some(false) }
}

/// 推送式解码器接口（静态分发）。
///
/// 实现必须 `no_std`、无 alloc，不调用 `Read/Seek`，不等待输入。
pub trait Decoder {
    /// 回到初始状态（换曲/停止），复用已有工作区。
    fn reset(&mut self);
    /// 头部解析完成前返回 `None`，不得伪造格式。
    fn format(&self) -> Option<SourceFormat>;
    /// 喂入当前可用输入；`eof` 表示源已结束且 `input` 之后不再有数据。
    fn decode(&mut self, input: &[u8], eof: bool) -> Result<Progress, DecodeError>;
    /// 已解码、尚未取走的交错右对齐样本。
    fn pcm(&self) -> &[i32];
    /// 声明已取走 `frames` 帧。
    fn release(&mut self, frames: usize);

    /// 定位到第 `frame` 帧（从 0 起），返回宿主应移动到的字节位置（距音源开头）。只在文件头
    /// 解析完成、首次产出 PCM 之后由核心调用；调用后解码器丢弃未取走的样本，从该位置的数据
    /// 继续解码，并且只输出 `frame` 及之后的样本。默认不支持。
    fn seek(&mut self, frame: u64) -> Result<u64, SeekError> {
        let _ = frame;
        Err(SeekError::Unsupported)
    }

    /// 定位过程中解码器需要再跳一次（如 FLAC 无定位表时的二分查找）：返回并清除新的字节位置。
    /// 核心在每次 `decode` 之后取一次。默认没有。
    fn seek_request(&mut self) -> Option<u64> {
        None
    }

    /// 定位预滚（E5）：[`Decoder::seek`]（及之后 [`Decoder::seek_request`] 的跳转）落在目标之前
    /// 的某一帧时，返回目标帧之前还会输出的帧数 k。有损格式常需要这样：MP3 的比特储备、AAC 的
    /// 重叠相加要先解码并丢弃落点之后的若干帧，才能得到正确的样本。核心解码并丢弃这 k 帧，定位后
    /// 送出的第一帧仍是目标帧（精确性不变）。
    ///
    /// 核心在每次 `decode` 之后取一次，取走即清零；解码器最迟在落点之后第一次产出样本的那次
    /// `decode` 中给出（可以分几次给出，合计为 k），k 不得超过目标帧号。未定位时返回 0。默认 0：
    /// 解码器自己只输出目标帧及之后的样本（S1 的约定，官方解码器都是这样）。
    fn take_preroll(&mut self) -> u64 {
        0
    }

    /// 解码需要的读取跳转（E6，tasks/E6.md）：下一批需要的字节不在当前读取位置之后时（容器的索引
    /// 在文件末尾、要跳过很大的块、按索引回到数据或在交错的块之间移动），返回新的字节位置（距音源
    /// 开头）。取走即清空；[`Decoder::reset`] 清除未取走的跳转。默认没有。
    ///
    /// 核心在每次成功的 `decode` 之后取一次（与 [`Decoder::seek_request`] 不能同时给出，返回
    /// [`Status::End`] 时不得给出）。跳转完成后，输入窗口中旧位置的字节全部废弃、EOF 状态清除，
    /// 解码器下一次看到的输入从该位置开始；跳到文件末尾或之后时，下一次得到 `eof = true` 与空输入。
    /// 已产出、尚未取走的样本不受影响。音源不可定位时曲目以 [`JumpFault::Unseekable`] 失败，不重新
    /// 打开；自上一次跳转完成（或打开音源）以来没有读到任何字节就再次请求跳转，为
    /// [`JumpFault::NoProgress`]。有尚未交给解码器的定位目标且本次产出了样本时，核心先调用
    /// [`Decoder::seek`]，本次的跳转随之作废（解码器从 `seek` 返回的位置继续）。
    fn take_jump(&mut self) -> Option<u64> {
        None
    }
}

/// 解码需要的读取跳转（[`Decoder::take_jump`]）失败的原因（E6）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JumpFault {
    /// 解码需要跳转到文件中的其他位置，但音源不可定位（如管道）。
    Unseekable,
    /// 自上一次跳转完成（或打开音源）以来没有读到任何字节就再次请求跳转（解码器错误）。
    NoProgress,
    /// 违反约定：同一次 `decode` 同时给出 `take_jump` 与 `seek_request`，或返回 `End` 时给出跳转。
    Protocol,
}

impl core::fmt::Display for JumpFault {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            Self::Unseekable => {
                "此文件需要随机读取（解码器要求跳转到文件中的其他位置），但音源不可定位"
            }
            Self::NoProgress => "解码器连续请求跳转而没有读取任何数据（解码器错误）",
            Self::Protocol => {
                "解码器的跳转请求违反接口约定（同一次调用同时请求两种跳转，或结束时仍请求跳转）"
            }
        })
    }
}

/// 一次 `decode` 之后取到的跳转（[`JumpGuard::take`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Jump {
    None,
    /// 解码需要的跳转（[`Decoder::take_jump`]）。
    Parse(u64),
    /// 用户定位过程中的再次跳转（[`Decoder::seek_request`]）。
    Seek(u64),
}

/// 跳转的协议检查（E6）：取跳转请求并核对 [`JumpFault::Protocol`] 与 [`JumpFault::NoProgress`]。
/// 核心与各同步驱动（`qy_player::read_header`、`qybit decode`、`qy-testkit`）共用这一份规则。
///
/// 只检测“没有读到任何字节就再次跳转”；读到了字节却在几个位置之间来回跳的循环属于解码器的错误，
/// 由契约测试（`qy-testkit` 的步数上限）发现，生产环境不检测。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct JumpGuard {
    /// 自上一次跳转完成（或打开音源）以来读到的字节数。
    read: u64,
}

impl JumpGuard {
    pub const fn new() -> Self {
        Self { read: 0 }
    }

    /// 打开音源或一次跳转完成（任一种）：从新位置重新计数。
    pub fn restart(&mut self) {
        self.read = 0;
    }

    /// 从音源读到 `n` 字节。
    pub fn on_read(&mut self, n: usize) {
        self.read = self.read.saturating_add(n as u64);
    }

    /// 一次成功的 `decode`（状态为 `status`）之后，取走解码器的跳转请求并核对约定。
    pub fn take<D: Decoder + ?Sized>(
        &mut self,
        decoder: &mut D,
        status: Status,
    ) -> Result<Jump, JumpFault> {
        let parse = decoder.take_jump();
        let seek = decoder.seek_request();
        match (parse, seek) {
            (Some(_), Some(_)) => Err(JumpFault::Protocol),
            (Some(_), None) if status == Status::End => Err(JumpFault::Protocol),
            (Some(_), None) if self.read == 0 => Err(JumpFault::NoProgress),
            (Some(offset), None) => Ok(Jump::Parse(offset)),
            (None, Some(offset)) => Ok(Jump::Seek(offset)),
            (None, None) => Ok(Jump::None),
        }
    }
}

/// 一次解析跳转（[`Core::take_parse_jump`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParseJump {
    /// 跳到的字节位置。
    pub offset: u64,
    /// 该曲目（本次打开）首次产出样本之前（文件头阶段）。
    pub header: bool,
}

/// 播放代次：每首曲目打开时与停止时递增，旧代次的回报一律拒绝。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Generation(pub u32);

/// 播放失败原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    /// 宿主打开音源失败。
    Open,
    /// 宿主读取失败。
    Read,
    /// 解码失败（含截断）。
    Decode(DecodeError),
    /// 输出无法按源格式配置（设备不支持、独占打开失败等）。
    Configure,
    /// 输入窗口已满仍缺输入（解码器单一结构超出窗口容量）。
    InputWindow,
    /// 解码需要的读取跳转失败（E6）。
    Jump(JumpFault),
}

/// 核心请求宿主执行的操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// 打开第 `track` 首音源，完成后回报 `Opened` / `OpenFailed`。
    Open { generation: Generation, track: u32 },
    /// 读取至多 `max` 字节写入 [`Core::read_target`]，完成后回报
    /// `ReadDone` / `ReadEof` / `ReadFailed`。
    Read {
        generation: Generation,
        request: u32,
        max: usize,
    },
    /// 按源格式配置输出；若当前输出为其他格式，宿主须先排空旧格式数据。
    /// 完成后回报 `Configured` / `ConfigureFailed`。
    Configure {
        generation: Generation,
        format: SourceFormat,
    },
    /// 有 `frames` 帧 PCM 可取：宿主经 [`Core::pcm`] 取得并 pack 入队至多该帧数，
    /// 回报 `Output` 实际取走帧数（队列满时可为 0，宿主应等待空间后再 poll）。
    Output {
        generation: Generation,
        frames: usize,
    },
    /// 把音源读取位置移到距开头 `offset` 字节处，此后的 `Read` 从该处读取（S1）。
    /// 完成后回报 `SeekDone` / `SeekFailed`（音源不可定位，如管道）。
    Seek {
        generation: Generation,
        request: u32,
        offset: u64,
    },
    /// 关闭当前音源。
    Close { generation: Generation },
    /// 播放列表全部完成；宿主排空队列与设备中剩余音频。
    Finished { generation: Generation },
    /// 播放失败，播放列表停止；已入队的有效音频仍可排空播放。
    Failed {
        generation: Generation,
        track: u32,
        fault: Fault,
    },
}

/// 宿主回报给核心的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    Opened {
        generation: Generation,
    },
    OpenFailed {
        generation: Generation,
    },
    /// 读取完成，`len` 字节已写入读取目标；`len == 0` 不表示 EOF。
    ReadDone {
        generation: Generation,
        request: u32,
        len: usize,
    },
    /// 源已到结尾（明确的 EOF，区别于零长度读取）。
    ReadEof {
        generation: Generation,
        request: u32,
    },
    ReadFailed {
        generation: Generation,
        request: u32,
    },
    /// 读取位置已移动（S1）。
    SeekDone {
        generation: Generation,
        request: u32,
    },
    /// 音源不可定位；核心改为重新打开并顺序解码到目标帧。
    SeekFailed {
        generation: Generation,
        request: u32,
    },
    Configured {
        generation: Generation,
    },
    ConfigureFailed {
        generation: Generation,
    },
    /// 宿主已从 `Output` 取走 `frames` 帧。
    Output {
        generation: Generation,
        frames: usize,
    },
}

/// 核心错误。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoreError {
    /// 宿主提供的缓冲小于声明容量。
    CapacityExceeded { required: usize, provided: usize },
    /// 回报属于旧代次或非当前请求，已丢弃。
    Stale,
    /// 回报与当前状态不符（例如读取长度超出请求、取走帧数超出可用）。
    Protocol,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Idle,
    Open,
    Opening,
    Run,
    Reading {
        request: u32,
        max: usize,
    },
    /// `parse`：解码需要的跳转（E6），否则为用户定位的跳转（S1）。
    Seek {
        offset: u64,
        parse: bool,
    },
    Seeking {
        request: u32,
        parse: bool,
    },
    /// 定位失败后重新打开当前曲目（先关闭已打开的音源）。
    Reopen,
    Configure(SourceFormat),
    Configuring(SourceFormat),
    Output {
        frames: usize,
    },
    EndOfTrack,
    Finish,
    Fail(Fault),
}

/// sans-IO 播放核心。
pub struct Core<D: Decoder> {
    input: &'static mut [u8],
    /// 输入窗口中尚未交给解码器消耗的数据：`input[start..filled]`。解码器消耗的字节只前移
    /// `start`，到需要读取新数据时才把剩余数据移到窗口开头（[`Core::compact`]）。
    start: usize,
    filled: usize,
    decoder: D,
    generation: Generation,
    next_request: u32,
    state: State,
    source_eof: bool,
    source_open: bool,
    configured: Option<SourceFormat>,
    /// 最近一次产出样本的曲目序号与源格式（见 [`Core::track_format`]）。
    track_format: Option<(u32, SourceFormat)>,
    track: u32,
    track_count: u32,
    /// 尚未交给解码器的定位目标帧（S1）。
    seek: Option<u64>,
    /// 定位进行中的目标帧（`SeekFailed` 时据此改为顺序解码）。
    seek_target: Option<u64>,
    /// 顺序解码时还要丢弃的帧数。
    discard: u64,
    /// 本曲目改为顺序解码到目标帧（宿主据此报告），取走后清除。
    sequential: bool,
    /// 定位预滚（E5）丢弃的累计帧数（宿主据此报告），取走后清除。
    prerolled: u64,
    /// 跳转的协议检查（E6）。
    jumps: JumpGuard,
    /// 本次打开以来解码器已产出过样本（E6：此前的跳转属文件头阶段）。
    produced: bool,
    /// 最近一次解析跳转（宿主据此计数），取走后清除。
    parse_jump: Option<ParseJump>,
}

impl<D: Decoder> Core<D> {
    /// 用宿主提供的输入窗口构造核心；长度不足 [`INPUT_WINDOW_BYTES`] 返回错误。
    pub fn new(input: &'static mut [u8], decoder: D) -> Result<Self, CoreError> {
        if input.len() < INPUT_WINDOW_BYTES {
            return Err(CoreError::CapacityExceeded {
                required: INPUT_WINDOW_BYTES,
                provided: input.len(),
            });
        }
        Ok(Self {
            input,
            start: 0,
            filled: 0,
            decoder,
            generation: Generation(0),
            next_request: 0,
            state: State::Idle,
            source_eof: false,
            source_open: false,
            configured: None,
            track_format: None,
            track: 0,
            track_count: 0,
            seek: None,
            seek_target: None,
            discard: 0,
            sequential: false,
            prerolled: 0,
            jumps: JumpGuard::new(),
            produced: false,
            parse_jump: None,
        })
    }

    /// 用宿主声明的输入窗口容量构造核心（如 FLAC 桌面配置 1 MiB）。
    /// 切片短于 `window` 或短于 [`INPUT_WINDOW_BYTES`] 时返回容量错误。
    pub fn with_window(
        input: &'static mut [u8],
        window: usize,
        decoder: D,
    ) -> Result<Self, CoreError> {
        if input.len() < window {
            return Err(CoreError::CapacityExceeded {
                required: window,
                provided: input.len(),
            });
        }
        Self::new(input, decoder)
    }

    pub fn generation(&self) -> Generation {
        self.generation
    }

    /// 当前曲目序号。
    pub fn track(&self) -> u32 {
        self.track
    }

    /// 最近一次产出样本的曲目序号与解码器给出的源格式。宿主据此按曲目记录源格式（如 E1 的有损
    /// 标记）：产出样本时序号就是该曲目；[`Core::track`] 在曲目结束后、下一首打开前已指向下一首，
    /// 此时解码器的格式仍是上一首的。同格式的相邻曲目不重新配置，但每首都会更新本记录。
    pub fn track_format(&self) -> Option<(u32, SourceFormat)> {
        self.track_format
    }

    pub fn decoder(&self) -> &D {
        &self.decoder
    }

    /// 是否处于空闲（未播放或已完成/失败/停止）。
    pub fn is_idle(&self) -> bool {
        self.state == State::Idle
    }

    /// 从第 `first` 首开始播放共 `count` 首的列表。正在播放时先隐式停止
    /// （调用方应先用 [`Core::stop`] 关闭音源）。
    pub fn play(&mut self, first: u32, count: u32) {
        self.reset_generation();
        self.clear_seek();
        self.configured = None;
        self.track = first;
        self.track_count = count;
        self.state = if first < count {
            State::Open
        } else {
            State::Finish
        };
    }

    /// 同 [`Core::play`]，第 `first` 首从第 `frame` 帧开始（S1 定位）。`frame` 为 0 时与
    /// `play` 相同；等于或超过曲目长度时按播完该曲处理。
    pub fn play_at(&mut self, first: u32, count: u32, frame: u64) {
        self.play(first, count);
        if frame > 0 {
            self.seek = Some(frame);
        }
    }

    /// 本曲目的定位改为顺序解码到目标帧（解码器不支持定位或音源不可定位）时返回 `true`，
    /// 每次定位至多一次；取走后清除。
    pub fn take_sequential_seek(&mut self) -> bool {
        core::mem::take(&mut self.sequential)
    }

    /// 定位预滚（E5，[`Decoder::take_preroll`]）丢弃的累计帧数；取走后清零。
    pub fn take_prerolled(&mut self) -> u64 {
        core::mem::take(&mut self.prerolled)
    }

    /// 最近一次解析跳转（E6，[`Decoder::take_jump`]）；取走后清除。核心每次跳转都返回
    /// `Action::Seek`，宿主在每次 `poll` 之后取一次即不会遗漏。
    pub fn take_parse_jump(&mut self) -> Option<ParseJump> {
        self.parse_jump.take()
    }

    fn clear_seek(&mut self) {
        self.seek = None;
        self.seek_target = None;
        self.discard = 0;
        self.sequential = false;
    }

    /// 改为顺序解码：从头重新打开当前曲目，丢弃目标帧之前的样本。
    fn seek_sequentially(&mut self, target: u64) {
        self.seek = None;
        self.seek_target = None;
        self.discard = target;
        self.sequential = true;
        self.state = State::Reopen;
    }

    /// 停止：进入新代次，此后旧代次的回报全部拒绝；已配置输出视为失效。
    /// 音源已打开时返回 `Close`（旧代次）。
    pub fn stop(&mut self) -> Option<Action> {
        let old = self.generation;
        let was_open = self.source_open;
        self.reset_generation();
        self.clear_seek();
        self.configured = None;
        self.state = State::Idle;
        was_open.then_some(Action::Close { generation: old })
    }

    fn reset_generation(&mut self) {
        self.generation = Generation(self.generation.0.wrapping_add(1));
        self.start = 0;
        self.filled = 0;
        self.source_eof = false;
        self.source_open = false;
        self.decoder.reset();
        self.jumps.restart();
        self.produced = false;
        self.parse_jump = None;
    }

    /// 取得下一个宿主操作；`None` 表示正在等待回报或已空闲。
    pub fn poll(&mut self) -> Option<Action> {
        // 每次最多推进有限步（解析头部、跳过 chunk 等），不会无限循环：
        // 每一步要么返回动作，要么切换到返回动作的状态。顺序定位（S1）丢弃样本时，每一步都在
        // 消耗输入或样本，直到需要读取（返回 `Read`）或曲目结束，这些步不计入上限。
        let mut budget = 8u32;
        while budget > 0 {
            budget -= 1;
            match self.state {
                State::Idle
                | State::Opening
                | State::Reading { .. }
                | State::Seeking { .. }
                | State::Configuring(_)
                | State::Output { .. } => return None,
                State::Seek { offset, parse } => {
                    let request = self.next_request;
                    self.next_request = self.next_request.wrapping_add(1);
                    self.state = State::Seeking { request, parse };
                    return Some(Action::Seek {
                        generation: self.generation,
                        request,
                        offset,
                    });
                }
                State::Reopen => {
                    self.state = State::Open;
                    if self.source_open {
                        self.source_open = false;
                        return Some(Action::Close {
                            generation: self.generation,
                        });
                    }
                }
                State::Open => {
                    self.reset_generation();
                    self.state = State::Opening;
                    return Some(Action::Open {
                        generation: self.generation,
                        track: self.track,
                    });
                }
                State::Configure(format) => {
                    self.state = State::Configuring(format);
                    return Some(Action::Configure {
                        generation: self.generation,
                        format,
                    });
                }
                State::EndOfTrack => {
                    let generation = self.generation;
                    self.source_open = false;
                    self.clear_seek();
                    let next = self.track.saturating_add(1);
                    if next < self.track_count {
                        self.track = next;
                        self.state = State::Open;
                    } else {
                        self.state = State::Finish;
                    }
                    return Some(Action::Close { generation });
                }
                State::Finish => {
                    self.state = State::Idle;
                    return Some(Action::Finished {
                        generation: self.generation,
                    });
                }
                State::Fail(fault) => {
                    if self.source_open {
                        self.source_open = false;
                        return Some(Action::Close {
                            generation: self.generation,
                        });
                    }
                    self.state = State::Idle;
                    return Some(Action::Failed {
                        generation: self.generation,
                        track: self.track,
                        fault,
                    });
                }
                State::Run => {
                    let before = (
                        self.discard,
                        self.start,
                        self.filled,
                        self.decoder.pcm().len(),
                    );
                    if let Some(action) = self.step() {
                        return Some(action);
                    }
                    let after = (
                        self.discard,
                        self.start,
                        self.filled,
                        self.decoder.pcm().len(),
                    );
                    if before.0 > 0 && after != before && self.state == State::Run {
                        budget += 1;
                    }
                }
            }
        }
        None
    }

    /// 解码推进一步；返回 `None` 时状态已切换，由 `poll` 继续。
    fn step(&mut self) -> Option<Action> {
        if !self.decoder.pcm().is_empty() {
            return self.output_or_configure();
        }
        let progress = match self
            .decoder
            .decode(&self.input[self.start..self.filled], self.source_eof)
        {
            Ok(p) => p,
            Err(e) => {
                self.state = State::Fail(Fault::Decode(e));
                return None;
            }
        };
        let consumed = progress.consumed.min(self.filled - self.start);
        self.start += consumed;
        if self.start == self.filled {
            // 全部消耗：窗口直接回到空，不必搬移。
            self.start = 0;
            self.filled = 0;
        }
        // E5：定位落在目标之前时，解码器给出的预滚帧数一并丢弃。
        let preroll = self.decoder.take_preroll();
        if preroll > 0 {
            self.discard = self.discard.saturating_add(preroll);
            self.prerolled = self.prerolled.saturating_add(preroll);
        }
        if matches!(progress.status, Status::Frames(_)) {
            self.produced = true;
        }
        // E6：取跳转请求（顺序见 tasks/E6.md §2.1）。
        let parse = match self.jumps.take(&mut self.decoder, progress.status) {
            Ok(Jump::None) => None,
            Ok(Jump::Parse(offset)) => Some(offset),
            // 解码器在定位过程中要求再跳一次（FLAC 二分）。
            Ok(Jump::Seek(offset)) => {
                self.jump(offset, false);
                return None;
            }
            Err(fault) => {
                self.state = State::Fail(Fault::Jump(fault));
                return None;
            }
        };
        // 文件头已解析、首次产出 PCM：把定位目标交给解码器。用户定位优先：`seek` 让解码器从目标处
        // 重新定位，本次的解析跳转随之作废。
        if let (Some(target), Status::Frames(_) | Status::NeedOutput) = (self.seek, progress.status)
        {
            self.seek = None;
            match self.decoder.seek(target) {
                Ok(offset) => {
                    self.seek_target = Some(target);
                    self.jump(offset, false);
                    return None;
                }
                Err(SeekError::PastEnd) => {
                    self.state = State::EndOfTrack;
                    return None;
                }
                // 已在数据开头：就地顺序解码，丢弃目标帧之前的样本（解码器状态未变，解析跳转照常）。
                Err(SeekError::Unsupported) => {
                    self.discard = target;
                    self.sequential = true;
                }
            }
        }
        // 解码需要的跳转（E6）；定位目标若仍待交，等跳转之后首次产出样本时再交。
        if let Some(offset) = parse {
            self.parse_jump = Some(ParseJump {
                offset,
                header: !self.produced,
            });
            self.jump(offset, true);
            return None;
        }
        match progress.status {
            Status::Frames(_) | Status::NeedOutput => self.output_or_configure(),
            Status::NeedInput => {
                self.compact();
                let max = self.input.len() - self.filled;
                if self.source_eof || max == 0 {
                    // 解码器契约：EOF 时不返回 NeedInput；窗口满仍缺输入为容量不足。
                    self.state = State::Fail(Fault::InputWindow);
                    return None;
                }
                let request = self.next_request;
                self.next_request = self.next_request.wrapping_add(1);
                self.state = State::Reading { request, max };
                Some(Action::Read {
                    generation: self.generation,
                    request,
                    max,
                })
            }
            Status::End => {
                self.state = State::EndOfTrack;
                None
            }
        }
    }

    /// 丢弃窗口中旧位置的数据与 EOF 状态，请宿主把读取位置移到 `offset`。`parse`：解码需要的跳转
    /// （E6），失败时曲目失败；否则为用户定位的跳转，失败时改为顺序解码。
    fn jump(&mut self, offset: u64, parse: bool) {
        self.start = 0;
        self.filled = 0;
        self.source_eof = false;
        self.state = State::Seek { offset, parse };
    }

    /// 把尚未消耗的数据移到窗口开头，腾出窗口末尾给下一次读取。只在发出读取之前调用：每次解码
    /// 之后都搬移会使窗口装满时每解一帧就前移整个窗口（1 MiB 窗口、约 9 KB 的 FLAC 帧时，搬移量约
    /// 为数据量的百倍）；读取之前才搬移，搬的只是解码器还不能处理的尾部（不足一个解码单元），总
    /// 搬移量不超过数据量。宿主看到的读取（时机与 `max`）与每次都搬移时相同。
    fn compact(&mut self) {
        if self.start > 0 {
            self.input.copy_within(self.start..self.filled, 0);
            self.filled -= self.start;
            self.start = 0;
        }
    }

    fn output_or_configure(&mut self) -> Option<Action> {
        let Some(format) = self.decoder.format() else {
            self.state = State::Fail(Fault::Decode(DecodeError::Malformed));
            return None;
        };
        if self.discard > 0 {
            // 顺序定位：丢弃目标帧之前的样本（不配置输出、不送出）。
            let frames = (self.decoder.pcm().len() / format.words_per_frame()) as u64;
            let n = self.discard.min(frames);
            self.decoder
                .release(usize::try_from(n).unwrap_or(usize::MAX));
            self.discard -= n;
            if self.decoder.pcm().is_empty() {
                self.state = State::Run;
                return None;
            }
        }
        self.track_format = Some((self.track, format));
        if self.configured != Some(format) {
            self.state = State::Configure(format);
            return None;
        }
        let frames = self.decoder.pcm().len() / format.words_per_frame();
        self.state = State::Output { frames };
        Some(Action::Output {
            generation: self.generation,
            frames,
        })
    }

    /// 当前 `Output` 动作对应的精确 PCM；其他状态返回 `None`。
    pub fn pcm(&self) -> Option<Pcm<'_, Exact>> {
        match self.state {
            State::Output { .. } => Pcm::exact(self.decoder.pcm(), self.decoder.format()?).ok(),
            _ => None,
        }
    }

    /// 宿主为当前读取请求写入数据的目标切片；代次或请求不符时返回 `None`。
    pub fn read_target(&mut self, generation: Generation, request: u32) -> Option<&mut [u8]> {
        match self.state {
            State::Reading { request: r, max } if r == request && generation == self.generation => {
                Some(&mut self.input[self.filled..self.filled + max])
            }
            _ => None,
        }
    }

    /// 处理宿主回报。旧代次或非当前请求返回 [`CoreError::Stale`] 且不改变状态。
    pub fn handle(&mut self, event: Event) -> Result<(), CoreError> {
        let generation = match event {
            Event::Opened { generation }
            | Event::OpenFailed { generation }
            | Event::ReadDone { generation, .. }
            | Event::ReadEof { generation, .. }
            | Event::ReadFailed { generation, .. }
            | Event::SeekDone { generation, .. }
            | Event::SeekFailed { generation, .. }
            | Event::Configured { generation }
            | Event::ConfigureFailed { generation }
            | Event::Output { generation, .. } => generation,
        };
        if generation != self.generation {
            return Err(CoreError::Stale);
        }
        let request_matches = |request: u32, state: State| -> Result<usize, CoreError> {
            match state {
                State::Reading { request: r, max } if r == request => Ok(max),
                _ => Err(CoreError::Stale),
            }
        };
        match event {
            Event::Opened { .. } | Event::OpenFailed { .. } => {
                if self.state != State::Opening {
                    return Err(CoreError::Protocol);
                }
                if matches!(event, Event::Opened { .. }) {
                    self.source_open = true;
                    self.state = State::Run;
                } else {
                    self.state = State::Fail(Fault::Open);
                }
            }
            Event::ReadDone { request, len, .. } => {
                let max = request_matches(request, self.state)?;
                if len > max {
                    return Err(CoreError::Protocol);
                }
                self.filled += len;
                self.jumps.on_read(len);
                self.state = State::Run;
            }
            Event::ReadEof { request, .. } => {
                request_matches(request, self.state)?;
                self.source_eof = true;
                self.state = State::Run;
            }
            Event::ReadFailed { request, .. } => {
                request_matches(request, self.state)?;
                self.state = State::Fail(Fault::Read);
            }
            Event::SeekDone { request, .. } | Event::SeekFailed { request, .. } => {
                let parse = match self.state {
                    State::Seeking { request: r, parse } if r == request => parse,
                    _ => return Err(CoreError::Stale),
                };
                if matches!(event, Event::SeekDone { .. }) {
                    self.jumps.restart();
                    self.state = State::Run;
                } else if parse {
                    // E6：解码需要的跳转无法执行，不重新打开（避免反复重开）。
                    self.state = State::Fail(Fault::Jump(JumpFault::Unseekable));
                } else {
                    let target = self.seek_target.unwrap_or(0);
                    self.seek_sequentially(target);
                }
            }
            Event::Configured { .. } | Event::ConfigureFailed { .. } => {
                let State::Configuring(format) = self.state else {
                    return Err(CoreError::Protocol);
                };
                if matches!(event, Event::Configured { .. }) {
                    self.configured = Some(format);
                    self.state = State::Run;
                } else {
                    self.state = State::Fail(Fault::Configure);
                }
            }
            Event::Output { frames, .. } => {
                let State::Output { frames: available } = self.state else {
                    return Err(CoreError::Protocol);
                };
                if frames > available {
                    return Err(CoreError::Protocol);
                }
                self.decoder.release(frames);
                self.state = State::Run;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::boxed::Box;
    use std::vec;

    /// 可编排的测试解码器：先要求一次输入，然后产出固定帧，最后结束。
    struct ScriptDecoder {
        resets: u32,
        stage: u8,
        pcm: [i32; 4],
        pending: usize,
    }

    impl ScriptDecoder {
        fn new() -> Self {
            Self {
                resets: 0,
                stage: 0,
                pcm: [1, 2, 3, 4],
                pending: 0,
            }
        }
    }

    impl Decoder for ScriptDecoder {
        fn reset(&mut self) {
            self.resets += 1;
            self.stage = 0;
            self.pending = 0;
        }
        fn format(&self) -> Option<SourceFormat> {
            (self.stage > 0).then(|| SourceFormat::new(48_000, 2, 16).ok())?
        }
        fn decode(&mut self, input: &[u8], eof: bool) -> Result<Progress, DecodeError> {
            match self.stage {
                0 if input.is_empty() => {
                    if eof {
                        return Err(DecodeError::Truncated);
                    }
                    Ok(Progress {
                        consumed: 0,
                        status: Status::NeedInput,
                    })
                }
                0 => {
                    self.stage = 1;
                    self.pending = 4;
                    Ok(Progress {
                        consumed: input.len(),
                        status: Status::Frames(2),
                    })
                }
                _ => Ok(Progress {
                    consumed: 0,
                    status: Status::End,
                }),
            }
        }
        fn pcm(&self) -> &[i32] {
            &self.pcm[..self.pending]
        }
        fn release(&mut self, frames: usize) {
            self.pending = self.pending.saturating_sub(frames * 2);
        }
    }

    fn leak(n: usize) -> &'static mut [u8] {
        Box::leak(vec![0u8; n].into_boxed_slice())
    }

    fn core() -> Core<ScriptDecoder> {
        match Core::new(leak(INPUT_WINDOW_BYTES), ScriptDecoder::new()) {
            Ok(c) => c,
            Err(e) => panic!("{e:?}"),
        }
    }

    fn read(core: &mut Core<ScriptDecoder>) -> (Generation, u32) {
        let Some(Action::Read {
            generation,
            request,
            max,
        }) = core.poll()
        else {
            panic!("expected read");
        };
        assert_eq!(max, INPUT_WINDOW_BYTES);
        (generation, request)
    }

    #[test]
    fn rejects_small_input_window() {
        let r = Core::new(leak(INPUT_WINDOW_BYTES - 1), ScriptDecoder::new());
        assert!(matches!(
            r,
            Err(CoreError::CapacityExceeded {
                required: INPUT_WINDOW_BYTES,
                provided: 8191
            })
        ));
    }

    #[test]
    fn two_track_playlist_same_format_configures_once() {
        let mut c = core();
        c.play(0, 2);
        for track in 0..2u32 {
            let Some(Action::Open {
                generation: g,
                track: t,
            }) = c.poll()
            else {
                panic!("open");
            };
            assert_eq!(t, track);
            assert_eq!(c.poll(), None, "等待 Opened");
            assert_eq!(c.handle(Event::Opened { generation: g }), Ok(()));
            let (g2, req) = read(&mut c);
            assert_eq!(g2, g);
            let Some(dst) = c.read_target(g, req) else {
                panic!("target");
            };
            dst[0] = 9;
            assert_eq!(
                c.handle(Event::ReadDone {
                    generation: g,
                    request: req,
                    len: 1
                }),
                Ok(())
            );
            if track == 0 {
                let Some(Action::Configure { format, .. }) = c.poll() else {
                    panic!("configure");
                };
                assert_eq!(format.channels(), 2);
                assert_eq!(c.handle(Event::Configured { generation: g }), Ok(()));
            }
            assert_eq!(
                c.poll(),
                Some(Action::Output {
                    generation: g,
                    frames: 2
                })
            );
            assert_eq!(c.pcm().map(|p| p.samples().len()), Some(4));
            assert_eq!(
                c.handle(Event::Output {
                    generation: g,
                    frames: 3
                }),
                Err(CoreError::Protocol)
            );
            assert_eq!(
                c.handle(Event::Output {
                    generation: g,
                    frames: 1
                }),
                Ok(())
            );
            assert_eq!(
                c.poll(),
                Some(Action::Output {
                    generation: g,
                    frames: 1
                })
            );
            assert_eq!(
                c.handle(Event::Output {
                    generation: g,
                    frames: 1
                }),
                Ok(())
            );
            assert_eq!(c.poll(), Some(Action::Close { generation: g }));
        }
        assert!(matches!(c.poll(), Some(Action::Finished { .. })));
        assert!(c.is_idle());
        assert_eq!(c.poll(), None);
    }

    #[test]
    fn stale_events_rejected_after_stop_and_new_track() {
        let mut c = core();
        c.play(0, 1);
        let Some(Action::Open { generation: g1, .. }) = c.poll() else {
            panic!("open");
        };
        assert_eq!(c.handle(Event::Opened { generation: g1 }), Ok(()));
        let (_, req) = read(&mut c);
        assert_eq!(c.stop(), Some(Action::Close { generation: g1 }));
        assert!(c.read_target(g1, req).is_none());
        assert_eq!(
            c.handle(Event::ReadDone {
                generation: g1,
                request: req,
                len: 1
            }),
            Err(CoreError::Stale)
        );
        c.play(0, 1);
        let Some(Action::Open { generation: g2, .. }) = c.poll() else {
            panic!("open");
        };
        assert!(g2 > g1);
        assert_eq!(
            c.handle(Event::Opened { generation: g1 }),
            Err(CoreError::Stale)
        );
        assert_eq!(c.handle(Event::Opened { generation: g2 }), Ok(()));
        let (_, req2) = read(&mut c);
        assert_ne!(req, req2);
        // 当前代次但旧请求 ID 也被拒绝。
        assert_eq!(
            c.handle(Event::ReadDone {
                generation: g2,
                request: req,
                len: 1
            }),
            Err(CoreError::Stale)
        );
        assert_eq!(
            c.handle(Event::ReadDone {
                generation: g2,
                request: req2,
                len: INPUT_WINDOW_BYTES + 1
            }),
            Err(CoreError::Protocol)
        );
    }

    #[test]
    fn faults_close_then_fail() {
        // 打开失败：没有打开的音源，直接 Failed。
        let mut c = core();
        c.play(0, 3);
        let Some(Action::Open { generation: g, .. }) = c.poll() else {
            panic!("open");
        };
        assert_eq!(c.handle(Event::OpenFailed { generation: g }), Ok(()));
        assert_eq!(
            c.poll(),
            Some(Action::Failed {
                generation: g,
                track: 0,
                fault: Fault::Open
            })
        );
        assert_eq!(c.poll(), None);

        // 零长度读取不是 EOF；EOF 后解码器报截断 → Close 再 Failed。
        c.play(0, 1);
        let Some(Action::Open { generation: g, .. }) = c.poll() else {
            panic!("open");
        };
        assert_eq!(c.handle(Event::Opened { generation: g }), Ok(()));
        let (_, req) = read(&mut c);
        assert_eq!(
            c.handle(Event::ReadDone {
                generation: g,
                request: req,
                len: 0
            }),
            Ok(())
        );
        let (_, req) = read(&mut c);
        assert_eq!(
            c.handle(Event::ReadEof {
                generation: g,
                request: req
            }),
            Ok(())
        );
        assert_eq!(c.poll(), Some(Action::Close { generation: g }));
        assert_eq!(
            c.poll(),
            Some(Action::Failed {
                generation: g,
                track: 0,
                fault: Fault::Decode(DecodeError::Truncated)
            })
        );

        // 读取失败与配置失败。
        c.play(0, 1);
        let Some(Action::Open { generation: g, .. }) = c.poll() else {
            panic!("open");
        };
        assert_eq!(c.handle(Event::Opened { generation: g }), Ok(()));
        let (_, req) = read(&mut c);
        assert_eq!(
            c.handle(Event::ReadFailed {
                generation: g,
                request: req
            }),
            Ok(())
        );
        assert_eq!(c.poll(), Some(Action::Close { generation: g }));
        assert!(matches!(
            c.poll(),
            Some(Action::Failed {
                fault: Fault::Read,
                ..
            })
        ));

        c.play(0, 1);
        let Some(Action::Open { generation: g, .. }) = c.poll() else {
            panic!("open");
        };
        assert_eq!(c.handle(Event::Opened { generation: g }), Ok(()));
        let (_, req) = read(&mut c);
        assert_eq!(
            c.handle(Event::ReadDone {
                generation: g,
                request: req,
                len: 1
            }),
            Ok(())
        );
        assert!(matches!(c.poll(), Some(Action::Configure { .. })));
        assert_eq!(
            c.handle(Event::Output {
                generation: g,
                frames: 0
            }),
            Err(CoreError::Protocol)
        );
        assert_eq!(c.handle(Event::ConfigureFailed { generation: g }), Ok(()));
        assert_eq!(c.poll(), Some(Action::Close { generation: g }));
        assert!(matches!(
            c.poll(),
            Some(Action::Failed {
                fault: Fault::Configure,
                ..
            })
        ));
    }

    #[test]
    fn stop_invalidates_configuration() {
        let mut c = core();
        c.play(0, 1);
        let Some(Action::Open { generation: g, .. }) = c.poll() else {
            panic!("open");
        };
        assert_eq!(c.handle(Event::Opened { generation: g }), Ok(()));
        let (_, req) = read(&mut c);
        assert_eq!(
            c.handle(Event::ReadDone {
                generation: g,
                request: req,
                len: 1
            }),
            Ok(())
        );
        assert!(matches!(c.poll(), Some(Action::Configure { .. })));
        assert_eq!(c.handle(Event::Configured { generation: g }), Ok(()));
        assert!(matches!(c.poll(), Some(Action::Output { .. })));
        assert_eq!(c.stop(), Some(Action::Close { generation: g }));
        assert!(c.pcm().is_none());
        c.play(0, 1);
        let Some(Action::Open { generation: g, .. }) = c.poll() else {
            panic!("open");
        };
        assert_eq!(c.handle(Event::Opened { generation: g }), Ok(()));
        let (_, req) = read(&mut c);
        assert_eq!(
            c.handle(Event::ReadDone {
                generation: g,
                request: req,
                len: 1
            }),
            Ok(())
        );
        assert!(
            matches!(c.poll(), Some(Action::Configure { .. })),
            "停止后须重新配置"
        );
    }

    /// 始终缺输入、不消耗的解码器（违反“EOF 时不返回 NeedInput”的契约）。
    struct Hungry;

    impl Decoder for Hungry {
        fn reset(&mut self) {}
        fn format(&self) -> Option<SourceFormat> {
            None
        }
        fn decode(&mut self, _: &[u8], _: bool) -> Result<Progress, DecodeError> {
            Ok(Progress {
                consumed: 0,
                status: Status::NeedInput,
            })
        }
        fn pcm(&self) -> &[i32] {
            &[]
        }
        fn release(&mut self, _: usize) {}
    }

    fn open_hungry() -> (Core<Hungry>, Generation, u32) {
        let Ok(mut c) = Core::new(leak(INPUT_WINDOW_BYTES), Hungry) else {
            panic!("core");
        };
        c.play(0, 1);
        let Some(Action::Open { generation: g, .. }) = c.poll() else {
            panic!("open");
        };
        assert_eq!(c.handle(Event::Opened { generation: g }), Ok(()));
        let Some(Action::Read { request, max, .. }) = c.poll() else {
            panic!("read");
        };
        assert_eq!(max, INPUT_WINDOW_BYTES);
        (c, g, request)
    }

    /// M2 T5：EOF 后仍缺输入、或输入窗口已满仍缺输入，都是输入窗口错误（不再发出读取）。
    #[test]
    fn need_input_at_eof_or_full_window_is_input_window_fault() {
        let (mut c, g, request) = open_hungry();
        assert_eq!(
            c.handle(Event::ReadEof {
                generation: g,
                request
            }),
            Ok(())
        );
        assert_eq!(c.poll(), Some(Action::Close { generation: g }));
        assert_eq!(
            c.poll(),
            Some(Action::Failed {
                generation: g,
                track: 0,
                fault: Fault::InputWindow
            })
        );

        let (mut c, g, request) = open_hungry();
        assert_eq!(
            c.handle(Event::ReadDone {
                generation: g,
                request,
                len: INPUT_WINDOW_BYTES
            }),
            Ok(())
        );
        assert_eq!(c.poll(), Some(Action::Close { generation: g }));
        assert!(matches!(
            c.poll(),
            Some(Action::Failed {
                fault: Fault::InputWindow,
                ..
            })
        ));

        // 未满时照常继续读取剩余空间。
        let (mut c, g, request) = open_hungry();
        assert_eq!(
            c.handle(Event::ReadDone {
                generation: g,
                request,
                len: 100
            }),
            Ok(())
        );
        assert!(matches!(
            c.poll(),
            Some(Action::Read { max, .. }) if max == INPUT_WINDOW_BYTES - 100
        ));
    }

    /// 读取目标只交给当前代次的当前请求。
    #[test]
    fn read_target_requires_current_generation_and_request() {
        let (mut c, g, request) = open_hungry();
        assert!(c.read_target(Generation(g.0 + 1), request).is_none());
        assert!(c.read_target(g, request.wrapping_add(1)).is_none());
        assert_eq!(
            c.read_target(g, request).map(|t| t.len()),
            Some(INPUT_WINDOW_BYTES)
        );
    }

    /// 起始曲目不在列表内时直接结束，不打开音源。
    #[test]
    fn play_past_end_finishes_without_open() {
        let mut c = core();
        c.play(2, 2);
        assert!(matches!(c.poll(), Some(Action::Finished { .. })));
        c.play(1, 2);
        assert!(matches!(c.poll(), Some(Action::Open { track: 1, .. })));
    }

    /// 输入窗口切片短于声明的窗口时拒绝；相等时接受。
    #[test]
    fn with_window_checks_declared_window() {
        let r = Core::with_window(leak(20_000), 20_001, ScriptDecoder::new());
        assert!(matches!(
            r,
            Err(CoreError::CapacityExceeded {
                required: 20_001,
                provided: 20_000
            })
        ));
        assert!(Core::with_window(leak(20_000), 20_000, ScriptDecoder::new()).is_ok());
    }

    /// 默认工作区：4096 帧双声道。
    #[test]
    fn default_workspace_sizes() {
        assert_eq!(core::hint::black_box(PCM_WORK_SAMPLES), 8_192);
        assert_eq!(core::hint::black_box(PCM_WORK_FRAMES), 4_096);
    }
}
