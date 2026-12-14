//! 渲染线程与生产端（解码线程）的实时调度（`SCHED_FIFO`）。只作尝试：失败（常见为无
//! `CAP_SYS_NICE` 或 `RLIMIT_RTPRIO` 不够时的 `EPERM`）写入报告，不阻止播放；结束时恢复原调度
//! 策略。生产端的优先级低于渲染线程（[`PRODUCER_RT_PRIORITY`]）：渲染线程只做有界搬运，必须先于
//! 解码得到 CPU；生产端高于普通进程，系统繁忙时解码不被饿死。
//!
//! 出处：POSIX `pthread_getschedparam(3)`、`pthread_setschedparam(3)`（作用于调用线程）。
//! 不用 `sched_setscheduler(2)`：musl 按 POSIX 的进程级语义不实现它（固定返回 `ENOSYS`），
//! 而线程级的 pthread 接口在 glibc 与 musl 中都直接对线程 id 调用内核（A1 静态程序用 musl）。
#![allow(unsafe_code)]

use qy_player::render::{ErrorCode, ThreadPriority};

/// 渲染线程的 `SCHED_FIFO` 优先级（1..=99 中取中等值，低于常见音频服务器的设置）。
pub const RT_PRIORITY: i32 = 70;

/// 生产端的 `SCHED_FIFO` 优先级：低于渲染线程。`RLIMIT_RTPRIO` 介于两者之间时只有生产端能注册
/// 成功，报告分别写明。
pub const PRODUCER_RT_PRIORITY: i32 = 60;

#[derive(Debug, Clone)]
pub struct RtPriority {
    priority: i32,
    saved: Option<(i32, i32)>,
}

/// 渲染线程用（[`RT_PRIORITY`]）。
impl Default for RtPriority {
    fn default() -> Self {
        Self {
            priority: RT_PRIORITY,
            saved: None,
        }
    }
}

impl RtPriority {
    /// 生产端用（[`PRODUCER_RT_PRIORITY`]）。
    pub fn producer() -> Self {
        Self {
            priority: PRODUCER_RT_PRIORITY,
            saved: None,
        }
    }
}

/// pthread 接口直接返回错误号（不设 errno）。
fn check(r: i32) -> Result<(), ErrorCode> {
    if r == 0 {
        Ok(())
    } else {
        Err(ErrorCode::Errno(r))
    }
}

impl ThreadPriority for RtPriority {
    fn label(&self) -> &'static str {
        if self.priority == RT_PRIORITY {
            "SCHED_FIFO 实时调度"
        } else {
            "SCHED_FIFO 实时调度（低于渲染线程）"
        }
    }

    fn register(&mut self) -> Result<(), ErrorCode> {
        // SAFETY: 只查询调用线程（pthread_self）的调度策略与参数；输出为本地变量。
        let (policy, prio) = unsafe {
            let mut policy = 0;
            let mut param: libc::sched_param = std::mem::zeroed();
            check(libc::pthread_getschedparam(
                libc::pthread_self(),
                &mut policy,
                &mut param,
            ))?;
            (policy, param.sched_priority)
        };
        // SAFETY: 只修改调用线程的调度策略；param 为有效的本地变量。
        check(unsafe {
            let mut param: libc::sched_param = std::mem::zeroed();
            param.sched_priority = self.priority;
            libc::pthread_setschedparam(libc::pthread_self(), libc::SCHED_FIFO, &param)
        })?;
        self.saved = Some((policy, prio));
        Ok(())
    }

    fn revert(&mut self) -> Result<(), ErrorCode> {
        let Some((policy, prio)) = self.saved.take() else {
            return Ok(());
        };
        // SAFETY: 恢复调用线程注册前的调度策略与参数。
        check(unsafe {
            let mut param: libc::sched_param = std::mem::zeroed();
            param.sched_priority = prio;
            libc::pthread_setschedparam(libc::pthread_self(), policy, &param)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 调用线程当前的调度策略与优先级。
    fn current() -> (i32, i32) {
        // SAFETY: 只查询调用线程的调度参数；输出为本地变量。
        unsafe {
            let mut policy = 0;
            let mut param: libc::sched_param = std::mem::zeroed();
            assert_eq!(
                libc::pthread_getschedparam(libc::pthread_self(), &mut policy, &mut param),
                0
            );
            (policy, param.sched_priority)
        }
    }

    /// 生产端低于渲染线程；注册只作用于调用线程，撤销恢复原策略。没有实时调度权限时注册返回
    /// `EPERM`，调度不变（两种情况都是正确结果，测试按实际权限检查）。
    #[test]
    fn producer_is_below_render_and_revert_restores() {
        const { assert!(PRODUCER_RT_PRIORITY < RT_PRIORITY && PRODUCER_RT_PRIORITY >= 1) };
        assert_ne!(
            RtPriority::producer().label(),
            RtPriority::default().label()
        );
        let joined = std::thread::spawn(|| {
            let before = current();
            let mut p = RtPriority::producer();
            match p.register() {
                Ok(()) => {
                    assert_eq!(current(), (libc::SCHED_FIFO, PRODUCER_RT_PRIORITY));
                    assert_eq!(p.revert(), Ok(()));
                }
                Err(e) => {
                    assert_eq!(e, ErrorCode::Errno(libc::EPERM));
                    assert_eq!(p.revert(), Ok(()), "未注册时撤销是空操作");
                }
            }
            assert_eq!(current(), before);
        })
        .join();
        assert!(joined.is_ok());
    }
}
