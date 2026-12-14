# 版本记录

版本规则与对外接口的范围见 [docs/e4-versioning.md](docs/e4-versioning.md)。0.x 阶段次版本号变化表示有破坏性修改，写在该版本的“破坏性”小节。插件仓库按 tag 以 git 依赖（暂不发布 crates.io）。

## [0.2.0] - 2026-12-14

第一个按 PolyForm Noncommercial License 1.0.0 发布的版本。含破坏性修改（见“对外接口：破坏性”）：插件仓库升级到本版本时按该小节修改，并重跑 `qy-testkit` 契约测试。

### 许可

- 许可由 MIT OR Apache-2.0 改为 PolyForm Noncommercial License 1.0.0（`LICENSE`、`NOTICE`）：非商业用途免费，商业用途须取得商业许可并付费（2026-11-11 用户决定）。`v0.1.0` 及更早的提交仍按当时的 MIT OR Apache-2.0。

### 修复

- 引擎：控制队列容量不足（6 格）。开启单声道复制与浮点转整数的曲目遇到非有限样本、解码器又有 2 条以上结构修正时，`DrainDevice` 或 `TrackSkipped` 被丢弃，引擎停在等待设备排空；3 条以上时 `Close` 也丢失。容量按一轮 `poll` 的最坏情况重新确定。官方解码器走不到这条路径，带结构修正的插件解码器可以触发。
- 命令行：文件名不是 UTF-8 时不再 panic（参数改为按系统原样读取）；`qybit decode` 解到一半出错时退出码为 1（此前为 0）。
- Linux：SIGTERM 与 SIGHUP 同 Ctrl+C 一样先停止播放并恢复设备硬件音量（此前进程被直接结束，音量停在播放时的值）。
- FLAC：码流之后的数据（文件末尾的 ID3v1 标签、填充）不再使曲目以 `LostSync` 失败、播放列表停止；声明的总样本数已解满时正常结束并写明（[tasks/W2.md](tasks/W2.md)）。

### 定位

- FLAC 定位少一次跳转：试探到的帧在目标之前且离目标不到 1 秒时，原地继续顺序解码，不再请核心跳回同一位置重读；有 SEEKTABLE 时在目标前后两点之间插值，不再先跳到前一点再估计。码率均匀、无表的文件定位从 2 次跳转降到 1 次（[docs/s1-seek.md](docs/s1-seek.md)）。新增定位代价的回归测试 `qy-codec-flac/tests/seek_cost.rs`。

### 发布

- 发布构件附上 `LICENSE`、`NOTICE` 与 `THIRD_PARTY_LICENSES.txt`：程序静态链接的第三方 crate（Linux 约 120 个、Windows 10 个）及其许可证文本，由 `scripts/third-party-licenses.py` 生成。此前构件只有程序本身，未附第三方 crate 的许可要求的版权与许可声明。

- 发布的程序改用新的 `dist` 构建配置：整体链接优化、去掉符号（x86_64 musl 静态程序：`qybit` 1.48 → 1.02 MB，`qybit-gui` 11.91 → 7.20 MB），并显式关闭调试断言与溢出检查。此前 CI 为测试打开的这两项（`CARGO_PROFILE_RELEASE_*` 环境变量）也作用到了同一作业上传的 Linux 程序。

### 播放稳定性

- 读取与解码解耦（预读）：每首曲目一个读取线程，把文件提前读入启动时分配一次的 16 MiB 缓冲（`qy_player::READ_AHEAD_BYTES`），生产端的读取请求直接从缓冲满足。存储停顿（硬盘唤醒、网络共享抖动等）在预读耗尽之前不再造成欠载：端到端基准中 768 kHz / 32 位双声道 WAV“每 4 MiB 停顿 600 ms”从欠载 314 次降到 0，“每 16 MiB 停顿 2 s”从 488 次降到 0（[docs/r1-reliability.md](docs/r1-reliability.md) §6.8）。
- 存储卡住时（读取一直不返回）停止、切歌等命令照常立即生效，不再卡在那次读取里；卡住的读取线程被作废，之后返回也不影响新曲目。
- 播放报告新增读取统计 `PlaybackReport::input`（`InputStats`：预读缓冲大小、等待存储的次数、累计与最长等待），摘要多一行“读取：……”。
- 生产端（解码线程）也提升优先级，低于渲染线程：Linux 用 `SCHED_FIFO` 60（渲染线程 70），Windows 用 MMCSS “Audio”（渲染线程 “Pro Audio”）。只作尝试，结果写入报告（摘要“生产端（解码线程）……”），失败按普通优先级播放；播放结束后撤销。此前只有渲染线程提升，CPU 被大量普通进程占满时解码被饿死：基准中 256 个忙循环线程下 192 kHz / 8 声道 FLAC 从欠载 2263 次降到 0（[docs/r1-reliability.md](docs/r1-reliability.md) §6.9）。

### 性能

- 核心输入窗口不再在每次解码之后搬移：解码只前移读取起点，发出读取之前才把剩余数据移到窗口开头。曲目大于输入窗口时，桌面上经核心解码 WAV 快约 4 倍，FLAC 快 10–17%（[docs/r1-reliability.md](docs/r1-reliability.md) §6.6）。宿主看到的动作序列不变。
- pack 的整数内层循环按容器字节数单态化：桌面上从约 7 ns/样本降到 1.1–1.4 ns/样本，输出逐字节不变；MCU 演示代码段增加约 0.9–1.3 KB（[docs/r1-reliability.md](docs/r1-reliability.md) §6.7）。

### 对外接口：破坏性

- `qy_player::TrackSource::Reader` 的约束由 `Read + Seek` 改为 `Read + Seek + Send + 'static`（读取器交给预读线程）。`File`、`Cursor<Vec<u8>>`、`BufReader<File>` 等都满足，不用改；借用数据的读取器（如 `Cursor<&[u8]>`）改为持有数据（`Cursor<Vec<u8>>` 或 `Arc<[u8]>`）。示例 `qy-ext-demo` 不用改即可编译（`scripts/compat-check.py`）。
- `PlaybackReport` 新增公开字段 `input` 与 `producer_priority`：用结构体字面量构造报告的代码需补上这两个字段（或用 `..Default::default()`）。

### 对外接口（新增）

- `qy_player::READ_AHEAD_BYTES`、`qy_player::InputStats`。
- `Backend::producer_priority`（带默认实现：不提升，已有后端不用改）；`ThreadPriority` 对 `Box<T>` 的实现。
- `qy-host-alsa`：`RtPriority::producer()`、`PRODUCER_RT_PRIORITY`、`AlsaBackend::with_producer_priority` 与字段 `producer`；`qy-host-wasapi`：`MMCSS_PRODUCER_LABEL`。
- `qybit::run_args_os(&formats, &[OsString])`；`run_args(&[String])` 不变。
- `qy_player::Diagnostics::end_notes`（带默认实现）。
- `FlacDecoder::trailing_data`、`AutoDecoder::trailing_data`。
- 命令行：播放命令中单独的 `--` 之后的参数都按文件处理。

## [0.1.0] - 2026-10-19

第一个版本 tag。此前各 crate 版本为 `0.0.0`，没有兼容承诺。

### 对外接口

- 解码器契约：`qy_core::Decoder`（`decode` / `pcm` / `release` / `seek` / `seek_request` / `take_preroll` / `reset` / `format`）、`Status`、`Progress`、`DecodeError`、`SeekError`；样本为交错、右对齐的 `i32`，携带有效位数（X1、[docs/x1-extensions.md](docs/x1-extensions.md)）。
- 格式：`SourceFormat`（整数、浮点、DSD；有损标记 E1）、`ChannelLayout`、`DeviceFormat` 与 DSD 传输方式（D1）。
- 文件头识别：`qy_core::Identify`、`magic_matches`，官方解码器的 `identify` 与 `AutoDecoder::identify`（E3）。
- 定位预滚：`Decoder::take_preroll`（E5）。
- 解码需要的读取跳转：`Decoder::take_jump`、`JumpGuard` / `Jump` / `JumpFault` / `ParseJump`、`Fault::Jump`、`HostAction::ParseJumped`；嵌入式时序预算 `Load` 增加 `header_jumps` / `unit_jumps` / `jump_us`，`Margins` 增加 `seek_response_us` / `header_jumps`；`Storage::seek` 越过文件末尾时成功、之后读取返回 0（E6）。
- DSD 输出通道：`SampleEncoding::Dsd`、`SourceFormat::dsd`、`DeviceFormat::dsd`，ALSA 原生 DSD 与 DoP、WASAPI DoP（D1）。
- 应用组装：`qy_player::Formats` / `Builtin` / `Probe` / `TrackInfo` / `read_header`，`qybit::run` / `run_args`，`qybit_gui::run`（E2）；`HostResources::with_decoder`、`Diagnostics`（X1）。
- 契约测试：`qy-testkit` 的 `check`、`check_seek`、`check_identify`、`decode`。

### 版本决定（E6）

E6 修改了 M0 T4 起冻结的接口（`Fault` 新增 `Jump` 变体）并给公开的枚举与结构体增加了变体与字段，按 E4 的规则属于破坏性修改。首个版本 tag 当时尚未发布（远端没有任何 tag），用户 2026-10-19 同意把 E6 纳入 0.1.0，并在 E6 完成后再次确认（决定记录见 [tasks/E6.md](tasks/E6.md) §0），所以不升到 0.2.0；`v0.1.0` 打在 E6 完成后的提交 `5e9a9fc` 上。

### 基础格式

WAV（整数、浮点、8 位、EXTENSIBLE、RF64/BW64）、FLAC、AIFF / AIFF-C 未压缩（`NONE`、`twos`、`sowt`、`fl32`/`fl64`），均为自行实现的解码器。
