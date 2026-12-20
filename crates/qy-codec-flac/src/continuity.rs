//! FV-13～16。用带正确 CRC 的真实 FLAC 帧，检查对外的解码、释放和定位契约。
extern crate alloc;
use super::*;
use alloc::boxed::Box;

// 44.1 kHz / 16 bit。第一帧 16 对 (99, -99)，末帧 4 对互异的原样样本。
#[cfg(test)]
const FIRST: [u8; 15] = [
    255, 248, 105, 24, 0, 15, 146, 0, 0, 99, 0, 255, 157, 145, 85,
];
#[cfg(test)]
const LAST: [u8; 27] = [
    255, 248, 105, 24, 1, 3, 163, 2, 0, 1, 255, 254, 127, 255, 128, 0, 2, 0, 5, 0, 6, 0, 7, 0, 8,
    207, 24,
];
#[cfg(test)]
const FIRST_VAR: [u8; 15] = [255, 249, 105, 24, 0, 15, 240, 0, 0, 99, 0, 255, 157, 53, 8];
#[cfg(test)]
const LAST_VAR: [u8; 27] = [
    255, 249, 105, 24, 16, 3, 131, 2, 0, 1, 255, 254, 127, 255, 128, 0, 2, 0, 5, 0, 6, 0, 7, 0, 8,
    206, 98,
];
#[cfg(test)]
const TAIL: [i32; 8] = [1, 5, -2, 6, 32767, 7, -32768, 8];

fn decoder() -> FlacDecoder {
    let Ok(mut d) = FlacDecoder::new(
        Capacity::for_limits(16, 2, 16),
        Box::leak(Box::new([0; 32])),
        Box::leak(Box::new([0; 32])),
    ) else {
        panic!()
    };
    // 已在第一帧起点，跳过元数据读取。
    d.state = State::Frames;
    d.info = Some(StreamInfo {
        params: frame::StreamParams {
            sample_rate: 44_100,
            channels: 2,
            bits: 16,
        },
        format: None,
        max_block: 16,
        fixed_size: true,
        max_frame: 27,
        total_samples: 20,
    });
    d.offset = 42;
    d
}

fn progress(consumed: usize, status: Status) -> Result<Progress, DecodeError> {
    Ok(Progress { consumed, status })
}

#[cfg(kani)]
mod proofs {
    use super::*;

    // 对任意有效下标检查相等，避免让求解器展开动态长度的 memcmp。
    fn same(actual: &[i32], expected: &[i32]) {
        assert!(actual.len() == expected.len());
        let i: usize = kani::any();
        if i < expected.len() {
            assert!(actual[i] == expected[i]);
        }
    }

    fn block(variable: bool, number: u64, size: usize) -> frame::Decoded {
        frame::Decoded {
            variable,
            number,
            block_size: size,
            len: 15,
        }
    }

    // FV-13。任意非空的不完整输入。门槛必须严格递增、止于窗口且不能阻挡 EOF。
    #[kani::proof]
    #[kani::unwind(4)]
    fn retry_prefix() {
        let mut d = decoder();
        let pos = usize::from(kani::any::<u16>());
        let window = kani::any::<u32>() as usize;
        let n = kani::any::<u32>() as usize;
        kani::assume(n > 0 && n < window);
        d.cap.input_window = window;
        assert!(d.incomplete_frame(pos, n, false, false) == progress(pos, Status::NeedInput));
        assert!(d.retry_at() == (2 * n).min(window) && d.retry_at() > n);
        let more = kani::any::<u32>() as usize;
        kani::assume(more >= n && more <= window);
        assert!(d.awaiting_input(more, false) == (more < window && more - n < n));
        assert!(!d.awaiting_input(more, true));
        assert!(d.expected_number == Some(0) && d.decoded_samples == 0 && d.pcm().is_empty());
        // 对相同的已校验帧，重试后的可见样本及游标必须等于直接接收的结果。
        let mut direct = decoder();
        let values: [i32; 32] = kani::any();
        d.pcm.copy_from_slice(&values);
        direct.pcm.copy_from_slice(&values);
        let frame = block(kani::any(), 0, 16);
        assert!(d.accept_frame(frame, 2) == Ok(16));
        assert!(direct.accept_frame(frame, 2) == Ok(16));
        assert!(d.retry_at() == 0 && d.expected_number == direct.expected_number);
        assert!(d.decoded_samples == direct.decoded_samples);
        same(d.pcm(), direct.pcm());
    }

    #[kani::proof]
    #[kani::unwind(4)]
    fn retry_limit() {
        let mut d = decoder();
        let window = d.cap.input_window;
        let complete = kani::any();
        let eof = kani::any();
        let n = usize::from(kani::any::<u16>()) + 1;
        kani::assume(eof || n >= window);
        let r = d.incomplete_frame(7, n, eof, complete);
        if complete {
            assert!(r == progress(7, Status::End) && d.trailing_data());
        } else {
            assert!(r.is_err() && !d.trailing_data());
            assert!(
                d.last_error()
                    == Some(if eof && n <= window {
                        FlacError::Truncated
                    } else {
                        FlacError::FrameTooLarge
                    })
            );
        }
        assert!(d.pcm().is_empty());
    }

    // FV-14。固定块按帧号、可变块按样本号衔接。第二帧的策略和编号完全任意。
    #[kani::proof]
    #[kani::unwind(4)]
    fn adjacent() {
        let mut d = decoder();
        let variable: bool = kani::any();
        let size = usize::from(kani::any::<u8>() & 15) + 1;
        let second = block(kani::any(), kani::any(), size);
        assert!(d.accept_frame(block(variable, 0, 16), 2) == Ok(16));
        d.release(16);
        let want = if variable { 16 } else { 1 };
        assert!(d.expected_number == Some(want) && d.pcm().is_empty());
        let result = d.accept_frame(second, 2);
        if second.variable != variable {
            assert!(result == Err(FlacError::StreamMismatch));
        } else if second.number != want {
            assert!(result == Err(FlacError::FrameNumberMismatch));
        } else {
            assert!(result == Ok(size) && d.pcm().len() == size * 2);
            assert!(d.decoded_samples == 16 + size as u64);
            assert!(d.expected_number == Some(if variable { 16 + size as u64 } else { 2 }));
            return;
        }
        assert!(d.decoded_samples == 16 && d.expected_number == Some(want) && d.pcm().is_empty());
    }

    // FV-15。尚有 PCM 时必须先返回背压。最后一对释放后才允许报告 End。
    #[kani::proof]
    #[kani::unwind(3)]
    fn eof_release() {
        let mut d = decoder();
        let n = usize::from(kani::any::<u8>() & 15) + 1;
        let before = 20 - n as u64;
        d.decoded_samples = before;
        d.expected_number = Some(before);
        let values: [i32; 32] = kani::any();
        d.pcm.copy_from_slice(&values);
        assert!(d.accept_frame(block(true, before, n), 2) == Ok(n));
        let k = usize::from(kani::any::<u8>());
        kani::assume(k < n);
        d.release(k);
        assert!(d.decode(&[], true) == progress(0, Status::NeedOutput));
        same(d.pcm(), &values[k * 2..n * 2]);
        d.release(n - k);
        assert!(d.decode(&[], true) == progress(0, Status::End));
        assert!(d.pcm().is_empty() && d.decoded_samples == 20);
    }

    #[kani::proof]
    #[kani::unwind(3)]
    fn eof_length() {
        let mut d = decoder();
        let total = kani::any::<u64>() >> 28;
        let seen = kani::any::<u64>() >> 28;
        d.info.as_mut().unwrap().total_samples = total;
        d.decoded_samples = seen;
        let r = d.decode(&[], true);
        if total == 0 || seen == total {
            assert!(r == progress(0, Status::End));
        } else {
            assert!(r.is_err());
            assert!(
                d.last_error()
                    == Some(if seen < total {
                        FlacError::Truncated
                    } else {
                        FlacError::TotalSamplesMismatch
                    })
            );
        }
    }

    // FV-16。首次解码已有未释放的样本。定位成功必须清除它们，越界拒绝不得破坏它们。
    #[kani::proof]
    #[kani::unwind(4)]
    fn seek_reset() {
        let mut d = decoder();
        d.first_frame = Some(42);
        assert!(d.accept_frame(block(false, 0, 16), 2) == Ok(16));
        let target: u64 = kani::any();
        let result = d.seek(target);
        if target >= 20 {
            assert!(
                result == Err(SeekError::PastEnd) && d.pcm().len() == 32 && d.seeking.is_none()
            );
        } else {
            assert!(result == Ok(42) && d.pcm().is_empty());
            assert!(d.seeking.unwrap().target == target && d.expected_number.is_none());
            assert!(d.offset == 42 && d.retry_at() == 0 && d.skip == 0);
        }
    }

    #[kani::proof]
    #[kani::unwind(3)]
    fn seek_hit() {
        let mut d = decoder();
        let variable: bool = kani::any();
        d.first_frame = Some(42);
        assert!(d.accept_frame(block(variable, 0, 16), 2) == Ok(16));
        let k = usize::from(kani::any::<u8>() & 3);
        assert!(d.seek(16 + k as u64) == Ok(42));
        let s = d.seeking.take().unwrap();
        let values: [i32; 8] = kani::any();
        d.pcm[..8].copy_from_slice(&values);
        let hit = block(variable, if variable { 16 } else { 1 }, 4);
        assert!(d.probed(s, 57, hit, 15, &[0; 30], true) == progress(30, Status::Frames(4 - k)));
        same(d.pcm(), &values[k * 2..]);
        assert!(d.decoded_samples == 20);
        assert!(d.expected_number == Some(if variable { 20 } else { 2 }) && d.seeking.is_none());
    }

    #[kani::proof]
    #[kani::unwind(4)]
    fn seek_sequential() {
        let mut d = decoder();
        let k = usize::from(kani::any::<u8>() & 3);
        d.skip = 16 + k as u64;
        assert!(d.accept_frame(block(false, 0, 16), 2) == Ok(0));
        assert!(d.pcm().is_empty() && d.skip == k as u64);
        let values: [i32; 8] = kani::any();
        d.pcm[..8].copy_from_slice(&values);
        assert!(d.accept_frame(block(false, 1, 4), 2) == Ok(4 - k));
        same(d.pcm(), &values[k * 2..]);
        assert!(d.skip == 0 && d.decoded_samples == 20);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // 真实的 STREAMINFO、两帧和整曲参考。CRC 已写在固定输入中，解码时不生成。
    fn stream(variable: bool) -> [u8; 84] {
        let mut file = [0; 84];
        file[..12].copy_from_slice(b"fLaC\x80\0\0\x22\0\x10\0\x10");
        file[18..26]
            .copy_from_slice(&((44100u64 << 44) | (1 << 41) | (15 << 36) | 20).to_be_bytes());
        file[42..57].copy_from_slice(if variable { &FIRST_VAR } else { &FIRST });
        file[57..].copy_from_slice(if variable { &LAST_VAR } else { &LAST });
        file
    }

    fn expected() -> [i32; 40] {
        let mut pcm = [0; 40];
        for pair in pcm[..32].chunks_exact_mut(2) {
            pair.copy_from_slice(&[99, -99]);
        }
        pcm[32..].copy_from_slice(&TAIL);
        pcm
    }

    #[test]
    fn all_two_cuts() {
        let mut d = decoder();
        let pcm = expected();
        for variable in [false, true] {
            let file = stream(variable);
            for left in 0..=file.len() {
                for right in left..=file.len() {
                    d.reset();
                    let (mut used, mut sent) = (0, 0);
                    for (end, eof) in [(left, false), (right, false), (file.len(), true)] {
                        loop {
                            let Ok(p) = d.decode(&file[used..end], eof) else {
                                panic!("cuts {left}/{right}, offset {used}")
                            };
                            used += p.consumed;
                            assert_eq!(d.offset, used as u64);
                            match p.status {
                                Status::Frames(n) => {
                                    assert_eq!(used, if sent == 0 { 57 } else { 84 });
                                    assert_eq!(n, if sent == 0 { 16 } else { 4 });
                                    for remaining in (1..=n).rev() {
                                        assert_eq!(
                                            d.decode(&file[used..end], eof),
                                            progress(0, Status::NeedOutput)
                                        );
                                        assert_eq!(d.pcm(), &pcm[sent..sent + 2 * remaining]);
                                        d.release(1);
                                        sent += 2;
                                    }
                                }
                                Status::NeedInput if !eof => break,
                                Status::End if eof => break,
                                _ => panic!("cuts {left}/{right}, progress {p:?}"),
                            }
                        }
                    }
                    assert_eq!((used, sent), (84, 40));
                    assert_eq!(d.decode(&[], true), progress(0, Status::End));
                }
            }
        }
    }

    #[test]
    fn seek_every_sample_and_truncate() {
        let mut d = decoder();
        let pcm = expected();
        for variable in [false, true] {
            let file = stream(variable);
            for target in 0..=20 {
                d.reset();
                assert_eq!(d.decode(&file, true), progress(57, Status::Frames(16)));
                let result = d.seek(target as u64);
                if target == 20 {
                    assert_eq!(result, Err(SeekError::PastEnd));
                    assert_eq!(d.pcm(), &pcm[..32]);
                    continue;
                }
                assert_eq!(result, Ok(42));
                assert!(d.pcm().is_empty());
                let mut pos = 42;
                let mut sample = target;
                while sample < 20 {
                    let Ok(p) = d.decode(&file[pos..], true) else {
                        panic!("target {target}, offset {pos}")
                    };
                    let Status::Frames(n) = p.status else {
                        panic!()
                    };
                    assert!(n > 0);
                    assert_eq!(d.pcm(), &pcm[sample * 2..(sample + n) * 2]);
                    sample += n;
                    pos += p.consumed;
                    d.release(n);
                }
                assert_eq!(pos, file.len());
                assert_eq!(d.decode(&[], true), progress(0, Status::End));
            }
            for end in 57..84 {
                d.reset();
                assert_eq!(
                    d.decode(&file[..end], true),
                    progress(57, Status::Frames(16))
                );
                d.release(16);
                assert!(d.decode(&file[57..end], true).is_err());
                assert_eq!(d.last_error(), Some(FlacError::Truncated));
                assert!(d.pcm().is_empty());
            }
        }
    }
}
