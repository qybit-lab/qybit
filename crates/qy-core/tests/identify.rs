//! 核心中与格式无关的约定：文件头标记比对（E3 识别的第一步）、`Identify` 的辅助方法、`Decoder`
//! 各可选方法的默认实现与跳转故障的说明文字。
//!
//! 这些由各解码器与组合识别（`qy-codec-auto`）使用，那里的测试间接覆盖了它们；在核心中直接测试，
//! 使 qy-core 的变异测试（只运行核心与宿主的测试）也能发现对它们的改动。

use qy_core::{
    DecodeError, Decoder, Identify, JumpFault, Progress, SeekError, SourceFormat, Status,
    magic_matches,
};

/// 标记比对：完整匹配任一标记为 `Some(true)`；比所有标记都短且是某个标记的前缀时，源未结束为
/// `None`（还要更多字节），已结束为 `Some(false)`；其余为 `Some(false)`。
#[test]
fn magic_matches_rules() {
    let magics: &[&[u8]] = &[b"RIFF", b"RF64", b"fLaC!"];
    let cases: [(&[u8], bool, Option<bool>); 14] = [
        (b"RIFF", false, Some(true)),
        (b"RIFF....WAVE", true, Some(true)),
        (b"RF64xxxx", false, Some(true)),
        (b"fLaC!", true, Some(true)),
        // 比标记短、是前缀：源未结束要更多字节，已结束不是。
        (b"RI", false, None),
        (b"RI", true, Some(false)),
        (b"R", false, None),
        (b"fLaC", false, None),
        (b"fLaC", true, Some(false)),
        // 空输入是所有标记的前缀。
        (b"", false, None),
        (b"", true, Some(false)),
        // 不是任何标记的前缀。
        (b"RX", false, Some(false)),
        (b"RIFX", false, Some(false)),
        (b"OggS", false, Some(false)),
    ];
    for (head, eof, want) in cases {
        assert_eq!(
            magic_matches(head, magics, eof),
            want,
            "{head:?}, eof = {eof}"
        );
    }
    // 同一输入对一个标记已足够长、对另一个仍是前缀（`fLaC` 对 `RIFF` 不匹配，对 `fLaC!` 是前缀）。
    assert_eq!(magic_matches(b"fLaC", &[b"RIFF", b"fLaC!"], false), None);
    // 没有标记：从不匹配。
    assert_eq!(magic_matches(b"RIFF", &[], false), Some(false));
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Detail(u8);

/// `is_mine`：`Supported` 与 `Rejected` 是本格式；`NeedMore` 只在文件头标记已符合（`container`）时
/// 是；`Foreign` 与 `Skip` 不是。`map_detail` 只换明细类型，其余原样保留。
#[test]
fn identify_helpers() {
    let Ok(format) = SourceFormat::new(48_000, 2, 16) else {
        panic!("格式");
    };
    let supported: Identify<Detail> = Identify::Supported {
        format,
        data_start: 44,
    };
    let rejected = Identify::Rejected {
        error: DecodeError::Unsupported,
        detail: Some(Detail(7)),
    };
    let cases = [
        (supported, true),
        (rejected, true),
        (
            Identify::NeedMore {
                total: 12,
                container: true,
            },
            true,
        ),
        (
            Identify::NeedMore {
                total: 12,
                container: false,
            },
            false,
        ),
        (Identify::Foreign, false),
        (Identify::Skip { bytes: 10 }, false),
    ];
    for (id, mine) in cases {
        assert_eq!(id.is_mine(), mine, "{id:?}");
        let mapped = id.map_detail(|d| u16::from(d.0) * 100);
        assert_eq!(mapped.is_mine(), mine, "{id:?}");
    }
    assert_eq!(
        rejected.map_detail(|d| u16::from(d.0) * 100),
        Identify::Rejected {
            error: DecodeError::Unsupported,
            detail: Some(700),
        }
    );
    assert_eq!(
        supported.map_detail(|d| d.0),
        Identify::Supported {
            format,
            data_start: 44,
        }
    );
    assert_eq!(
        Identify::<Detail>::Skip { bytes: 10 }.map_detail(|d| d.0),
        Identify::Skip { bytes: 10 }
    );
}

/// 只实现必需方法的解码器。
struct Minimal;

impl Decoder for Minimal {
    fn reset(&mut self) {}
    fn format(&self) -> Option<SourceFormat> {
        None
    }
    fn decode(&mut self, _: &[u8], _: bool) -> Result<Progress, DecodeError> {
        Ok(Progress {
            consumed: 0,
            status: Status::End,
        })
    }
    fn pcm(&self) -> &[i32] {
        &[]
    }
    fn release(&mut self, _: usize) {}
}

/// 可选方法的默认实现：不支持定位（核心改为顺序解码），没有定位中的再跳转、预滚与读取跳转。
#[test]
fn decoder_defaults() {
    let mut d = Minimal;
    for frame in [0, 1, 12_345, u64::MAX] {
        assert_eq!(d.seek(frame), Err(SeekError::Unsupported), "{frame}");
    }
    assert_eq!(d.seek_request(), None);
    assert_eq!(d.take_preroll(), 0);
    assert_eq!(d.take_jump(), None);
}

/// 跳转故障的说明文字（报告中给用户看）：三种故障各不相同，且说明原因。
#[test]
fn jump_fault_text() {
    let texts = [
        (JumpFault::Unseekable, "音源不可定位"),
        (JumpFault::NoProgress, "没有读取任何数据"),
        (JumpFault::Protocol, "违反接口约定"),
    ];
    for (f, key) in texts {
        let t = f.to_string();
        assert!(t.contains(key), "{f:?}：{t}");
    }
}
