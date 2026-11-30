# 第三方许可证文本（补充）

`scripts/third-party-licenses.py` 从各 crate 包内取许可证文件。少数 crate 发布到 crates.io 的包里没有许可证文件，这里按原样存放其上游仓库的文件，脚本按 crate 的 `repository` 地址取用。

| 目录 | 上游 | 取自 | 适用的 crate |
| --- | --- | --- | --- |
| `accesskit/` | https://github.com/AccessKit/accesskit | tag `accesskit-v0.25.1` 的 `LICENSE-MIT`、`LICENSE-APACHE`（与 main 分支相同，2026-11-30 核对） | `accesskit`、`accesskit_atspi_common`、`accesskit_consumer`、`accesskit_unix`（许可 MIT OR Apache-2.0） |

更新依赖版本时，若脚本报告新的 crate 没有许可证文件，先看同一仓库的其他 crate 是否已带（脚本会自动沿用），否则按上表补上上游文件。
