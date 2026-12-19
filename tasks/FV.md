# FV 第一批 · 无损解码与立体声整数 PCM

## 版本验收

每个发布候选提交必须通过 CI 的 Kani 数字保真作业及常规测试，发布标签必须指向通过的提交。
CI 在每次 push（含标签）和 PR 上调用 [formal.yml](../.github/workflows/formal.yml)，
Windows、Linux 和 MCU 的发行构件作业依赖证明成功。证明失败、超时、漏编、数量下降到下限以下都阻止生成这些构件。
GitHub 网页手工创建 Release 仍由维护者控制，工作流本身不能禁止直接创建标签。
保留每周和手动重跑。没有使用 GitHub 发布权限，也不改变版本规则。

在仓库根目录使用 rust-toolchain.toml 固定的开发工具链和 Linux x86_64 运行：

```sh
cargo install --locked kani-verifier --version 0.68.0
cargo kani setup
cargo test --locked -p qy-codec-flac -p qy-pcm-format
python3 scripts/verify-formal.py
```

四个 crate 的最低证明数分别为 FLAC 16、PCM 34、WAV 4、AIFF 1，合计 55。
[脚本](../scripts/verify-formal.py)同时核对新增的 22 个证明名称、每次运行的成功数及 Kani 退出状态。
升级工具时同时审查日志格式。禁止关掉展开检查或为了通过而缩小输入域。
验证入口仅由 `cfg(kani)` 编译，回归用例仅在 `cfg(test)` 中；不增加生产依赖、诊断线程或播放时的校验。

## 证明契约

| 项目 | 新增 | 生产对象和必须成立的性质 |
|---|---:|---|
| FV-01 残差范围 | 2 | `partition_size` 对非零 16 位块长、分区阶数 0–15、预测阶数 0–min(32, 块长) 检查整除、接受域和残差总数。`unfold` 对任意 u64 检查合法值正向折叠还原、兼容值及溢出错误。 |
| FV-02 立体声完整帧 | 6 | 96 kHz，FL/FR，整数小端，容器全部有效。16→16/24/32、24→24/32、32→32。两帧共四个任意合法样本从 `Pcm::exact` 经 `pack`，逐样本与独立整数乘法的参考字节比较。检查返回帧数、非对齐起点和不足一帧的尾部不变。 |
| FV-03 声道顺序 | 3 | 在 32→32 上增加 FL/FR→FR/FL、FR/FL→FL/FR、FR/FL→FR/FL。连同 FV-02 覆盖四种顺序组合，检查按位置映射，不能串帧。 |
| FV-04 FLAC 声道恢复 | 4 | 任意 4–32 位原始样本对正向编码为 independent、left/side、side/right、mid/side，再调用 `interleave`。结果左右逐值等于原样本，包括负奇数平均和 33 位差声道。 |
| FV-05 CRC | 2 | CRC-8、CRC-16 各证明空串基例和任意状态追加一个任意字节的归纳步。保留长度 0–4 的端到端证明及标准向量。 |
| FV-06 Fixed 预测 | 5 | 阶数 0–4，任意 1–33 位合法历史与任意 i32 残差。用反复作一阶差分的末项之和求预测值。调用 `fixed_predict` 验证单步输出、历史不变以及越界返回 SampleOverflow。 |

## 独立规格与证明边界

- [RFC 9639 §9.2.7](https://www.rfc-editor.org/rfc/rfc9639.html#section-9.2.7) 要求每区样本数严格大于预测阶数。
  [§9.2.7.3](https://www.rfc-editor.org/rfc/rfc9639.html#section-9.2.7.3) 要求残差绝对值小于 2^31。
  原有解码器兼容空首区和残差 −2^31，二者单独验收。合法 32 位 PCM 样本仍可取 −2^31。
  不据此放宽编码规则，也不改变兼容性。帧级测试覆盖相等、小于、残差正负合法极值、兼容值和超界值。
- CRC 任意有限长度的结论由结构归纳得到。生产入口为从零开始的标准库顺序 fold。
  空前缀状态相等。若某前缀状态相等，两个 step 证明保证追加任意一个字节后仍相等。
  Kani 检查基例和归纳步，归纳推论依赖 fold 的顺序语义。CRC 仅校验码流。
- Fixed 的单步等价要求传入正确历史，声道恢复要求子帧已经正确解码。
  此批未证明位读取、完整 Rice 码流、LPC、任意长度帧循环、跨回调队列或硬件输出。
  不能从这些证明推出整曲或设备 Bit-perfect。其余格式、分块和 I/O 继续由原有测试覆盖。
