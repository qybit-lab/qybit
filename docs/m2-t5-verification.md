# M2 T5：验证加强（Kani、cargo-mutants、场景 fuzz、Miri）

日期：2026-10-15。任务卡：[tasks/M2.md](../tasks/M2.md) §T5。开发机为 4 vCPU 的 KVM 虚拟机（见 [r1-reliability.md §6.1](r1-reliability.md)）。本卡全部是软件验证，不涉及真实设备。

## 1. 工具与版本

| 工具 | 版本 | 用途 |
| --- | --- | --- |
| Kani | kani-verifier 0.68.0（CBMC 6.11.0，Kani 自带 nightly-2026-08-21） | 有界模型检查 |
| cargo-mutants | 27.1.0 | 变异测试 |
| cargo-fuzz / libFuzzer | 0.13.2（CI 用 nightly-2026-10-12） | 场景 fuzz |
| Miri | nightly 2026-10-12（miri 0.1.0 e9bbadf682） | 未定义行为检查 |
| rustc（常规构建与测试） | 1.97.0（`rust-toolchain.toml`） | — |

CI：`.github/workflows/verify.yml` 每周一与手动运行 Kani 与 cargo-mutants（不阻塞提交）；场景 fuzz 加入 `ci.yml` 的 fuzz 冒烟（每次提交 60 秒）。

## 2. Kani 有界证明

命令：在各 crate 目录 `cargo kani`。全部 24 个证明通过，没有删除或放宽断言。

| 证明 | 内容与边界 | 求解时间 |
| --- | --- | --- |
| `qy-pcm-format` pack，16 个 | 对每种容器 C ∈ {16, 24, 32}、放置方式（高位/低位）与字节序（小端、大端、半字交换；24 位不能半字交换）：所有 1 ≤ N ≤ V ≤ C 与任意 N 位样本，`placement_shift` + `place_sample` 不 panic、不溢出；按独立方法解包（按字节序取回容器字、符号扩展、取出 V 位、去掉 V−N 位零填充）后等于原样本，填充位为 0 | 1.3–3.5 秒 / 个 |
| `qy-pcm-format` 24 位半字交换 | 任意有效位与放置方式下构造被拒绝（pack 因此不必处理） | 0.1 秒 |
| `qy-codec-flac` CRC-8 / CRC-16 | 查表实现与按位定义（逐位移位、最高位为 1 时异或多项式）对长度 0–4 的任意输入相等 | 5–7 秒 |
| `qy-codec-flac` STREAMINFO | 34 字节全为任意值：解析与能力检查不 panic；成功时声道 1–8、位深 4–32、采样率 > 0、最大块 ≥ 16 | 6.5 秒 |
| `qy-codec-wav` RIFF 头、块头、fmt | 任意字节（块头另加任意的 RIFF 剩余长度与“data 已读完”状态；fmt 另加任意声明长度）：不 panic；fmt 成功时块对齐 = 容器字节 × 声道数，右移量 < 32 | 1.4–9.6 秒 |
| `qy-codec-aiff` 80 位采样率 | 任意 10 字节：不 panic（移位量受检查）；结果与独立计算的精确值一致，`Some(r)` 时 r ≥ 1 且 r 精确等于 m × 2^(e − 16383 − 63)，正的有限整数且 ≤ `u32::MAX` 时必为 `Some` | 3.0 秒 |

**证明边界**：
- pack 的证明对象是单个样本的位移与按字节序写出，这是 pack 中唯一的数值运算，为此从 `pack_with` 中抽出了 `placement_shift` 与 `place_sample` 两个函数（行为不变）。对整个 `pack` 做证明时，每个组合 28 分钟以上仍未求解完（内含 18 个声道位置的映射循环与迭代器）。声道映射、逐帧遍历与范围检查仍由单元测试、往返测试与 fuzz 覆盖。
- 解码器的证明对象是文件头解析函数，不是整个解码状态机：对整个 `decode` 的证明同样超过 15 分钟未完成。
- 任务卡写于 F2 之前，未列 AIFF；AIFF 的 80 位采样率换算适合做精确性证明，一并加入。

## 3. cargo-mutants

### 3.1 运行方式

`.cargo/mutants.toml` 排除 Kani 证明（`proofs::` 模块不是测试），并且不复制被 `.gitignore` 忽略的文件（否则子目录中的 `target` 会占满构建目录的磁盘）。

| crate | 命令 | 测试范围 |
| --- | --- | --- |
| `qy-codec-wav` | `cargo mutants -p qy-codec-wav` | 本 crate |
| `qy-codec-flac` | `cargo mutants -p qy-codec-flac --features static-cell,test-metrics` | 本 crate（含 MCU 静态缓冲与统计特性的测试） |
| `qy-codec-auto` | `cargo mutants -p qy-codec-auto` | 本 crate |
| `qy-pcm-format` | `cargo mutants -p qy-pcm-format --features ring,static-queue --test-package qy-pcm-format --test-package qy-player --test-package qy-host-alsa --test-package qy-host-wasapi` | 本 crate 与使用 pack/队列的播放器、两个后端 |
| `qy-core` | `cargo mutants -p qy-core --test-package qy-core --test-package qy-host-sim --test-package qy-host-embedded --test-package qy-player --timeout 400` | 本 crate 与执行引擎的模拟、嵌入式宿主、播放器 |

`qy-core` 与 `qy-pcm-format` 的行为主要由使用它们的宿主测试覆盖（核心与引擎没有设备，只有在宿主循环里才完整运行），只用本 crate 的测试时首轮存活分别为 167 与 108 个，大多是这一原因，因此测试范围加入这些宿主。`--test-package` 时基线只构建被变异的 crate，自动超时（20 秒）短于 qy-core 测试范围一轮的用时（约 2 分钟），会把存活变异误报为超时，所以 qy-core 显式给出 400 秒。CI 中 qy-core 分 3 片（`--shard k/3`）运行。

### 3.2 结果

| crate | 变异总数 | 首轮 存活 | 补测试后 被杀 / 存活 / 超时 / 不可编译 | 用时 |
| --- | --- | --- | --- | --- |
| `qy-codec-wav` | 312 | 31 | 280 / 5 / 2 / 25 | 2 分钟 |
| `qy-codec-flac` | 771 | 129 | 691 / 18 / 14 / 48 | 22 分钟 |
| `qy-codec-auto` | 189 | 32 | 143 / 10 / 5 / 31 | 2 分钟 |
| `qy-pcm-format` | 710 | 108（只用本 crate 测试）/ 83（加入宿主测试） | 591 / 14 / 33 / 72 | 35 分钟（复测 49 个存活与超时项 7 分钟） |
| `qy-core` | 250 | 167（只用本 crate 测试）/ 35（加入宿主测试，400 秒超时） | 198 / 9 / 1 / 42 | 45 分钟（补测试后复测 36 个存活与超时项 15 分钟） |

超时是变异后陷入死循环（例如循环步长被改为 `*=`），由超时检出，计为发现。

### 3.3 补充的测试（首轮存活项对应的真实缺口）

**WAV**（`crates/qy-codec-wav/tests/boundaries.rs`）：
- 码流识别的近似样本：14 位 DTS 同步模式的半字节、16 位 DTS 帧头各字段的边界与下一帧同步字、IEC 61937 的数据类型与长度；
- 码流扫描只针对 16 位双声道整容器 PCM（单声道、24 位、有效位少于容器的文件照常按 PCM 播放）；
- fmt 的零字段、EXTENSIBLE 的 `cbSize` 越界、奇数长度 fmt 的填充；
- RIFF 长度为占位值或写短时块的填充与结束情形；
- 明细文字。

**FLAC**（`src/frame.rs` 单元测试，`tests/boundaries.rs`）：
- 帧级：类 UTF-8 编号 1–7 字节全部长度与非法编码；帧头的全部块大小码、采样率码、位深码；只差一项的流参数不一致；侧声道解相关后单个声道溢出；预测阶数等于/大于块大小；首分区样本数等于/小于预测阶数；残差 zigzag 上界 2^32 − 1 与溢出；
- 流级：STREAMINFO 位深、最大块、采样率的边界；声明的最大帧长度超出窗口；元数据块顺序与长度；结束时总样本数核对（含 > 2^32）；声道掩码标签的识别（超长字段不解析、长字段前后、尾部字节、十六进制位数）；窗口满时 EOF 为截断；
- 其他：`FlacBuffers::check` 逐项检查、读越界时的位置、重试统计。

**qy-codec-auto**（`crates/qy-codec-auto/tests/boundaries.rs`）：ID3v2 标签头的版本与标志字节、同步安全整数的高位、v2.4 标签尾；标签跨越分块与超出文件；配置档预算的各缓冲。

**qy-pcm-format**（各模块单元测试）：
- pack：低位放置且 N < V、单声道复制在 N = V 时、正负越界样本，以及 N 位范围的精确边界（−2^(N−1) 与 2^(N−1) − 1 接受，2^(N−1) 拒绝；原测试只用了远超范围的值）；
- 帧队列：经 `FrameSink` / `FrameSource` 接口调用与固有方法一致、容量/代次/帧宽访问器、最宽帧；
- 队列预算：单项计算、暂存区与队列预算、`min_ms(0)`；WAVE 默认掩码与声道数范围；布局位置列表长度上限；ALSA 格式候选、参数核对与声道映射的逐项分支。

**qy-core**（`src/lib.rs`、`src/engine.rs` 单元测试，`crates/qy-host-sim/tests/engine_state.rs`，以及 `sim_engine.rs`、`sim_mono_duplicate.rs` 中的统计断言）：
- 核心：EOF 后仍缺输入、窗口已满仍缺输入均为输入窗口错误（未满时继续读剩余空间）；读取目标只交给当前代次的当前请求；起始曲目不在列表内时直接结束；`with_window` 的容量检查；默认工作区大小；
- 引擎对宿主公开的状态：曲目序号与曲目数、设备格式、播放计划（设备未定时按最小容器估计帧宽：双声道 24 位为 6 字节）、入队帧数、跳过数与单声道复制曲目数的统计；
- 队列中最多记录 8 个曲目边界：设备未取数时第 9 首短曲目等旧曲目播完才入队（此时启动设备），正在播放的曲目始终可知；
- 设备断开：关闭音源、不再排空、不报告正常结束，再次播放时重新打开设备；
- 帧队列入队失败（宿主未重配置队列）：报告输出错误并停止；
- 控制动作队列溢出时不覆盖已排队动作，计为协议错误（容量原为 6 项，2026-11-11 起按一轮 `poll` 的最坏情况定为 `9 + MAX_REPAIRS + 3`，测试随之按容量计算）；
- 修正明细与播放计划的显示文字（块标识中的空格、不可显示字节、最大帧未声明）；解码器资源接口的默认实现。

**代码化简**（不改变行为，变异测试指出的死代码）：FLAC 中一个只有注释的空 `if` 块；重试门槛中 n ≥ 1 时不起作用的 `.max(n + 1)`。

### 3.4 存活变异的结论

**WAV（5 个，均为等价变异）**：

| 位置 | 变异 | 结论 |
| --- | --- | --- |
| `dts16_frame` 合并 48 位帧头（2 处） | `\|` → `^` | 三个 16 位字左移后互不重叠，或与异或相同 |
| `step`：`tail > 0` | → `>=` | tail 为 0 时把“丢弃 0 字节”记为 0，与不记相同 |
| `step`：`rest > 0` | → `>=` | 同上 |
| `step`：码流扫描 `avail.len() < need` | → `<=` | 恰好够时多等一次输入，扫描的窗口相同，结果与分块无关 |

**FLAC（18 个）**：

| 位置 | 变异 | 结论 |
| --- | --- | --- |
| `MAX_FRAME_HEADER_BYTES` 中的 `2 + 2` | → `2 * 2` | 巧合相等（都是 4） |
| `with_min_window`：`>` | → `>=` | 相等时两个分支取同一个值 |
| `DESKTOP_MULTICHANNEL` 的最小窗口 `1 << 20` | → `>>` | 8 声道的 verbatim 上界（2 097 146 字节）已大于 1 MiB，最小窗口不起作用 |
| 位字段合并（STREAMINFO 4 处、声道掩码十六进制、`Bits::read` / `read_signed`、编号、mid/side、残差 zigzag，共 10 处） | `\|` → `^` | 合并的位互不重叠 |
| `step`：标记 `avail.len() < 4` | → `<=` | 恰好 4 字节时多等一次输入；EOF 时两者都以截断结束 |
| `subframe`：`k > 0`（wasted bits 左移） | → `>=` | 左移 0 位不变 |
| `read_signed` 的 0 位分支 | 删除 | 不可达：有效位深 ≥ 1（wasted bits 小于子帧位深），escape 的 0 位单独处理 |
| 残差一元码商 `q > u32::MAX`（2 处） | → `>=` / `==` | 不可达：商达到 2^32 需要至少 2^32 个连续 0 位（512 MiB），超过任何输入窗口；该检查是防御性的 |

**qy-codec-auto（10 个，均为等价变异）**：

| 位置 | 变异 | 结论 |
| --- | --- | --- |
| `id3v2_len` 合并同步安全整数 | `\|` → `^` | 每字节最高位为 0（已检查），左移 7 位后互不重叠 |
| `identify`：`tag_left > 0`（取用标签字节前） | → `>=` | 为 0 时取用 0 字节，状态不变 |
| `identify`：`tag_left > 0`（取用后） | → `<` | 无符号数不小于 0，改为继续识别；此时输入已用完，空余部分按标签前缀等待输入，结果相同（EOF 时同为截断） |
| `identify`：不足 3 字节时的标签前缀判断（4 处） | `<` → `<=` / `==` / `>`，`&&` → `\|\|` | 只影响不足 4 字节时等待 10 字节还是 4 字节；两者都大于已有长度，都是继续等待输入，EOF 时都是截断 |
| `activate`：容器与上一首相同时的守卫（2 处） | → `true` | 新曲目已复位解码器，重新构造与复用的结果相同（只多一次构造） |
| `Profile::budget`：`input_window > window` | → `>=` | 相等时取同一个值 |

**qy-pcm-format（14 个，均为等价变异）**：

| 位置 | 变异 | 结论 |
| --- | --- | --- |
| `alsa::candidates`：`out.len < 4` | → `<=` | ALSA 格式只有 4 种，去重后候选不会超过 4 个，上限检查不起作用 |
| `M_ACCESS = 1 << 0` | → `>>` | 都是 1 |
| `Mismatches::is_empty` | → `false` | `Mismatches` 只在至少一项不符时构造，取值总是非空 |
| `alsa::confirm` 合并不符项位、`layout_from_chmap` 合并掩码、`wave::channel_mask` | `\|` → `^` | 各位互不重叠 |
| `OpenError::from_errno`：`err < 0` | → `<=` | 0 取反仍是 0 |
| `ChannelLayout::from_mask` 循环上界 | `<` → `<=` | 已检查掩码第 18 位及以上为 0，多走一位不会选中 |
| `queue_bytes`：`frames > usize::MAX` | → `==` / `>=` | 64 位目标上帧数（u32 × u32 / 1000）达不到 `u64::MAX`；该检查只在 32 位目标上起作用 |
| `ring::reconfigure_for`、`static_queue::reconfigure` 代次检查 | `\|\|` → `&&` | 生产端与消费端的代次总是同时设置，二者相等 |
| `push_frames` / `pop_frames`：`n > 0` | → `>=` | 0 字节的块写入/读取后提交 0 字节，结果相同 |

**qy-core（9 个，等价或不可达）**：

| 位置 | 变异 | 结论 |
| --- | --- | --- |
| `Resources::repair` 默认实现 | → `None` | 原实现就是返回 `None` |
| `core_handle`：旧代次与协议错误计数（4 处） | `+=` → `-=` / `*=` | 不可达：引擎内部转交核心的回报只用当前模式中记录的代次，停止与播放会重置模式；转交的帧数不超过待输出帧数。模拟中该计数断言为 0 |
| `on_output`：PCM 或设备缺失时的协议错误计数（2 处） | `+=` → `-=` / `*=` | 不可达：核心只在配置成功（已有设备）后才发出输出动作 |
| `on_output`：单声道复制的条件 | `&&` → `\|\|` | 只有单声道源按策略呈现为双声道时才置位复制，此时设备必为双声道，附加条件恒真 |
| `on_output`：入队 0 帧时是否记录曲目边界 | `>` → `>=` | 提前记录的边界与之后真正入队时记录的起点相同（期间没有入队），边界上限检查也已在这次调用中完成 |

超时（qy-core 1 个、qy-pcm-format 33 个、qy-codec-auto 5 个）是变异后测试不能在限时内结束：例如入队/出队固定返回 0 帧或帧数算错，生产端或设备循环无法推进；`take_control` 的计数改为 `/=`。由超时检出，计为发现。

### 3.5 复查（2026-12-03）

M2 T5 之后陆续加入了定位（S1）、文件头识别（E3）、读取跳转（E6）、尾部数据（W2）等功能，每周的变异测试（verify.yml）存活数随之上升。按 2026-11-30 那一次运行（run 45112052094）：

| crate | 变异总数 | 存活 | M2 T5 补测试后的存活 |
| --- | ---: | ---: | ---: |
| `qy-codec-flac` | 1012 | 196 | 18 |
| `qy-codec-auto` | 261 | 47 | 10 |
| `qy-codec-wav` | 462 | 35 | 5 |
| `qy-pcm-format` | 1096 | 42 | 14 |
| `qy-core`（3 片） | 476 | 65 | 9 |

本次处理了其中原因明确、成片存活的三处：

1. **FLAC 定位（156 个）**：契约测试的夹具太短，目标都在“离下界不到 1 秒”之内，二分与定位表的路径走不到，也不检查代价。新增 `qy-codec-flac/tests/seek_cost.rs`：
   - 在 60 秒的长文件上测试，覆盖均匀码率、静音与噪声交替两种文件，有无 SEEKTABLE 各一，另有写错的表；
   - 每个文件定位 60 个目标，分别按一次读完和每次读 3000 字节两种方式读取；
   - 核对送出的样本从目标帧开始，并限定最多与平均跳转次数、落点离目标的距离；
   - 另测能否定位的前提，以及定位表分多次读入的情形。

   测量时还发现两次多余的跳转，已修正（docs/s1-seek.md）。用 CI 相同的参数只对定位相关函数（`seek_to`、`guess`、`probe_step`、`probed`、`table_step`、`next_jump` 与新增的 `settle`、`between_points`）运行：215 个变异中存活由 51（加测试前，含新代码）降到 35，另有 13 个被超时检出。

   之后又针对 `table_step` 与 `settle` 补了两处，复测这两个函数时 55 个中存活 9 个：
   - 表分多次读入；
   - 测试驱动与核心一样，输入窗口装满仍缺输入即报错。
2. **qy-codec-auto `aiff_by_magic`（21 个）**：识别测试只覆盖全部格式都启用的情况。新增单元测试 `identify_disabled_formats_by_magic`，覆盖各格式未启用时按标记识别的全部分支。
3. **WAV / FLAC `identify`（13 / 7 个）**：识别与完整解码的一致性测试在 `qy-codec-auto/tests/identify.rs`，而 WAV、FLAC 的变异作业只跑各自 crate 的测试。verify.yml 中这两个作业加上 `--test-package qy-codec-auto`，本地复测 WAV `identify` 的 19 个变异，存活由 13 降为 2。

**仍然存活、已分析的**：

| 位置 | 变异 | 结论 |
| --- | --- | --- |
| WAV `identify`：`NeedMore` 下界 `head.len() + 1`（2 处） | `+` → `-` / `*` | 兜底下限；前面算出的 `offset + wanted` 总是更大，走不到 |
| FLAC `table_step`：选点的比较（4 处） | `>` → `>=`、`<` → `==` / `<=` | 等价：规范要求定位点按样本号递增且不重复（§8.5），此时两种比较选出同一个点 |
| FLAC `table_step`：`at > s.lo.0` 与跳转计数（4 处） | → `true` / `>=`、`+=` → `-=` / `*=` | 两点之间插值后的位置总在第一帧之后；跳转计数只用于 32 次上限，测试中最多 11 次 |
| FLAC `between_points`：`clamp` 上界 `n.1 - 1` | → `+` / `/` | 上界差 1，落点相同 |
| FLAC `settle`：`total_samples == 0 \|\| jumps >= 上限` | `\|\|` → `&&` | 总样本数未知时只能按表定位；两点之间插值的第一次试探就落在含目标的帧上，走不到这个判断（手工套用后同一测试的跳转次数与落点不变） |

`probe_step`、`probed`、`guess` 中还有 20 余个与上界、假同步、读到文件末尾相关的存活，以及 `qy-pcm-format` 中的增量，本次未逐个分析，留待下次复查。

**qy-core（2026-12-04）**：65 个存活中，有行为意义的缺口补了测试：

- 定位回报的请求编号：同一代次、编号不对的 `SeekDone` / `SeekFailed` 必须作废。新增 `jumps.rs` 的 `seek_reply_for_another_request_is_stale`，手工把编号检查改为恒真时失败。
- `magic_matches`、`Identify::is_mine` / `map_detail`、`Decoder` 可选方法的默认实现、`JumpFault` 的说明文字：测试原先都在别的 crate，qy-core 的变异作业不运行它们。新增 `tests/identify.rs`。
- 浮点转整数时续用整数设备（`Options::reuse_converted`、`Engine::converting`）：只在 `ReusePolicy::Accepts` 下生效，而模拟宿主用 `Identical`。新增 `tests/float_reuse.rs`。

只用 qy-core 自己的测试，对这些函数复测：57 个变异中 44 个被杀、12 个不可编译、1 个存活。存活的是 `reuse_converted` 中“设备接受且能力检查通过”的 `&&` → `||`：测试的配置下能力检查总能通过，两者结果相同。

其余未补的存活中，`Core::poll` 的步数预算、`step` 中 `preroll > 0`、`output_or_configure` 中 `discard > 0` 为等价变异（加 0 帧、丢弃 0 帧），`core_handle` 的计数与 3.4 节相同不可达；`playing_progress` / `on_output` 中定位起点的判断、`PlaybackPlan` 中 DSD 的显示文字、各统计计数只影响显示与统计，留待下次复查。

**qy-pcm-format（2026-12-04）**：本地按 CI 参数全量运行（1098 个变异），存活 44 个，比 3.4 节的 14 个多出的集中在 D1（DSD 输出）与 F3（浮点转换）之后加的代码。有行为意义的缺口补了测试：

- ALSA 每种 DSD / DoP 格式对应的传输方式：删去任一分支原先都不被发现。新增 `tests/dsd.rs` 的 `alsa_dsd_transports`，逐一核对 8 种格式，并经设备格式往返认回同一 ALSA 格式。
- 每帧最多字节数 `MAX_FRAME_BYTES`（`*` 改为 `+` 不被发现）与 `SilenceFrame::zeros` 的截断：静音帧测试扩到 18 声道；新增 `zero_silence_frames`。
- 环形队列：`pack_push` 只在 qy-host-sim 与 qy-player 中测试，返回固定值不被发现；入队帧数受草稿区容量限制（`/` 改为 `*` 不被发现）；18 声道 binary64 一帧 144 字节，恰为拼帧临时区上限（`>` 改为 `>=` 不被发现）。新增 `ring` 的 `pack_push_is_limited_by_scratch` 与 `widest_float_frame_split_by_wrap`（让这样的帧被回绕切开）。
- 浮点 pack 在输出容量不足时报告的帧数；`WaveFormatExtensible::float_layout` 的声道数上限本身（18 声道）；ALSA 浮点源的候选按编码匹配（`==` 改为 `!=` 不被发现）；格式、参数不一致、声道映射与打开错误的说明文字。

复测（同样全量）：存活 29 个，均为等价变异。除 3.4 节已列的 14 个之外：

| 位置 | 变异 | 结论 |
| --- | --- | --- |
| `SilenceFrame::zeros`：`len > MAX_FRAME_BYTES` | → `>=` | 相等时取同一个值 |
| `DeviceFormat::silence_frame` 原生 DSD 循环 `i < len` | → `<=` | 原生 DSD 一帧最多 72 字节，多写的一个字节在帧长之外，`as_bytes` 不含它 |
| `silence_frame` 的 DoP 字、`pack_float` 的 binary64 高低字、`dsd_sample` 的 DoP 字、`convert` 的 `decompose` 隐含位与 `float_to_int` 的高低字 | `\|` → `^` | 各位互不重叠 |
| `DeviceFormat::accepts`、`pack::check` 中“浮点或 DSD 直接接受” | `\|\|` → `&&` | 改后转而比较位数：浮点源与同编码设备的位数相等，DSD 源记为 1 位，都通过，结果相同 |
| `convert::scale`：左移超过 64 位、右移超过 64 位的判断 | `>` → `>=` | 恰为 64 位时：左移后同样远超 32 位范围而限幅；右移后商为 0、余数小于一半，同样舍入为 0 且标为不精确 |
| `convert::scale`：`u128::MAX >> 1`（2 处） | → `<<` | 该值只作上限，改后的数更大，而实际幅值从未超过 2^117，取值不变 |
| `WaveFormatExtensible::float_layout`：`channels == 0 \|\| channels > 18` | `\|\|` → `&&` | 布局的声道数总在 1–18 之间，两个条件都不会成立 |

## 4. 场景 fuzz

目标 `fuzz/fuzz_targets/sim_scenario.rs`：输入的前 8 字节为种子（`种子 % 10` 选场景类型：正常、超预算停顿、输入故障、输出故障、停止重启），其余字节经 `Rng::from_tape` 依次决定曲目组合（格式、时长、样本）、读取模型、生产端停顿、断开与重启时刻等每个选择，用完后按种子继续。场景生成与核对和固定种子回归 `sim_seeds` 共用 `tests/seeds_common`，模拟宿主为真实核心、自有解码器、pack 与队列。

核对分两层：
- **不变式**（场景 fuzz 与固定种子共同）：不 panic、不超时、无协议错误与输出错误；正常场景设备字节与独立公式逐字节一致；故障场景为期望前缀并报告故障；重启时在途的旧代次读取全部被拒绝；
- **覆盖要求**（只用于固定种子回归）：例如停止重启场景要求重启时确有在途读取，以确认覆盖了“拒绝旧回报”。

命令：`cargo +nightly fuzz run sim_scenario <语料> -- -max_total_time=600 -max_len=4096 -len_control=0 -seed=1`，初始语料为种子 0–9 各 8 字节（覆盖全部场景类型）。初始语料只有 8 字节，不加 `-len_control=0` 时 libFuzzer 的长度上限增长很慢，输入几乎只含种子，与固定种子回归无异；CI 冒烟同样加上此参数。

| 运行 | 结果 |
| --- | --- |
| 第一次（10 分钟计划） | 176 秒时失败：种子 3940652374624259（停止重启）。每首曲目只需一两次大块读取，重启点之后 1000 ms 内恰好没有在途读取，模拟按约定在 1000 ms 后照常重启并正确完成；失败的是覆盖要求，不是播放错误。处理：把覆盖要求与不变式分开，场景 fuzz 只核对不变式；该输入加入 `sim_seeds.rs` 的回归测试（核对不变式成立，覆盖要求仍对它报错） |
| 第二次 | 601 秒，13 857 次执行，无失败；覆盖 1883 条边、语料 404 个（28 KB），约 23 次/秒（与变异测试共用 4 核） |

CI：`ci.yml` 的 fuzz 冒烟每次提交运行 60 秒。

## 5. Miri

工具：nightly 2026-10-12 的 Miri。`MIRIFLAGS="-Zmiri-disable-isolation -Zmiri-ignore-leaks"`：测试读取夹具文件与时钟需要关闭隔离；宿主按项目规则在启动时用 `Box::leak` 取得 `&'static mut` 缓冲，这是有意的一次性泄漏，需要忽略泄漏报告（不忽略时 qy-core 测试报 5 处泄漏，都是这些缓冲）。

项目代码不写 `unsafe`（核心、codec 与播放器都 `deny(unsafe_code)`）；`unsafe` 边界在帧队列依赖 `rtrb`（桌面）与 `bbqueue`（MCU 静态队列）中，经 `qy-pcm-format` 的队列测试和 `qy-player` 的渲染测试运行。FFI 部分（WASAPI 的 COM 调用、ALSA 的 alsa-lib 调用、线程优先级系统调用）不适用 Miri，未运行；播放器测试使用不经 FFI 的模拟后端。

| 测试 | 结果 | 用时 |
| --- | --- | --- |
| `qy-pcm-format --features ring,static-queue --lib`：`ring::`、`static_queue::`（7 个） | 通过 | 275 秒 |
| `qy-pcm-format` 其余单元测试（32 个） | 通过 | 106 秒 |
| `qy-core --lib`（13 个） | 通过 | 3 秒 |
| `qy-player --lib`：`render::`（8 个，渲染线程、短写/整包、欠载与停止）与 3 个播放器测试 | 通过 | 491 秒 |
| `qy-player --lib` 其余 13 个中的 12 个（逐个运行：AIFF、设备失效、FLAC 解码错误、换格式、ID3 标签、单声道复制、多声道、同格式无缝、三项报告文字、资源容量） | 通过 | 2–2726 秒 / 个（多声道最长） |
| `qy-player --lib`：`flac_and_wav_mixed_playlist` | **未完成**：两次运行都被内存不足终止（见下），不是断言失败，也没有报告未定义行为；单独运行（不与其他进程并行）110 分钟未结束，按时限终止 | — |

Miri 下随机队列测试的轮数从 200 减为 8（`cfg!(miri)`），检查的不变式相同。整个 `qy-player --lib` 一次运行超过 50 分钟未完成，因此分组运行。

`flac_and_wav_mixed_playlist` 的复核（2026-10-15）：
- 第一次运行（709 秒）与保留输出的复跑（1017 秒）都以 SIGKILL 结束。内核日志显示是本会话内存配额用满后的 OOM：第一次时并行的变异测试进程占用约 8 GB，miri 被终止时约 2 GB；复跑时另一个 Miri 进程并行，miri 被终止时约 7.2 GB。
- 原因：该测试对 3 种设备模型各播放一次 5 首曲目（含 192 kHz 32 位与 65535 帧最大块的 FLAC），每次都按项目规则用 `Box::leak` 一次性取得输入窗口、FLAC 工作区等大缓冲；Miri 为每个分配额外记录状态，内存随之增长。
- 之前怀疑的“模拟设备 20 秒真实时间上限”不是原因（两次都没有到达断言）。
- 结论：该测试在本开发环境中**没有在 Miri 下完成**，不能记为通过；也没有观察到未定义行为。另一次单独运行（不与其他进程并行，模拟设备的 20 秒等待上限临时放宽到 2 小时，未提交）没有被内存不足终止（内存峰值约 8.3 GB），但 110 分钟内没有结束，按时限终止。这个测试走的代码（解码、pack、队列、渲染线程）其余部分已由上表中通过的测试覆盖。

## 6. 未运行与限制

- 全部是软件验证；不涉及真实设备，不证明设备端 bit-perfect。
- Kani 证明是有界的：pack 只证明单样本内核，解码器只证明文件头解析函数（§2）。
- cargo-mutants 只覆盖任务卡列出的 5 个 crate；`qy-codec-aiff`、宿主与播放器 crate 未做变异测试。
- Miri 不运行 FFI（WASAPI、ALSA、线程优先级）。
- `qy-player` 的 `flac_and_wav_mixed_playlist` 在 Miri 下因内存不足未完成（§5）。
