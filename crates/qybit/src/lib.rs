//! QyBit 命令行（M0 T6）。主体是库（E2）：[`run`] 对格式集合泛型，官方二进制传入
//! [`qy_player::Builtin`]；插件仓库传入自己的 [`Formats`] 即得到带新格式的同一个命令行。
//!
//! 后端按目标平台选择：Windows 为 WASAPI 独占，Linux 为 ALSA hw 设备（M2 T3）；
//! 其他平台明确报错，不做任何回退。播放驱动与报告来自 `qy-player`。
//! 输出只陈述源格式、请求格式、独占协商结果、MMCSS、欠载与错误，
//! 不宣称设备端 bit-perfect。

mod args;
mod diag;

use std::ffi::OsString;
use std::process::ExitCode;

use qy_player::{Diagnostics, Formats, HostResources};

use args::{Command, parse, usage};

/// 按进程的命令行参数运行（E2：格式由调用方给出）。参数按系统原样读取：文件名不是 UTF-8
/// （如旧编码留下的文件名）时照常打开，不因此 panic。
pub fn run<F: Formats>(formats: F) -> ExitCode {
    let argv: Vec<OsString> = std::env::args_os().skip(1).collect();
    run_args_os(&formats, &argv)
}

/// 按给定参数运行（不含程序名）。
pub fn run_args<F: Formats>(formats: &F, argv: &[String]) -> ExitCode {
    let argv: Vec<OsString> = argv.iter().map(OsString::from).collect();
    run_args_os(formats, &argv)
}

/// 同 [`run_args`]，参数为系统原样的字符串（文件路径可以不是 UTF-8）。
pub fn run_args_os<F: Formats>(formats: &F, argv: &[OsString]) -> ExitCode {
    match parse(argv, formats.extensions()) {
        Err(e) => {
            eprintln!("错误：{e}\n\n{}", usage(formats.names()));
            ExitCode::FAILURE
        }
        Ok(Command::Help) => {
            println!("{}", usage(formats.names()));
            ExitCode::SUCCESS
        }
        Ok(Command::Version) => {
            println!("qybit {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Ok(Command::Decode { input, out }) => match diag::decode(formats, &input, &out) {
            // 中途出错：已有的帧写出并照常说明，但命令以失败结束（脚本可据此判断文件有问题）。
            Ok(d) if d.partial => {
                println!("{}", d.message);
                eprintln!("错误：解码中途出错，输出文件不完整");
                ExitCode::FAILURE
            }
            Ok(d) => report(Ok(d.message)),
            Err(e) => report(Err(e)),
        },
        Ok(Command::Tone {
            out,
            rate,
            bits,
            float,
            seconds,
            freq,
        }) => report(diag::tone(&out, rate, bits, float, seconds, freq)),
        Ok(cmd) => run_platform(formats, cmd),
    }
}

fn report(r: Result<String, String>) -> ExitCode {
    match r {
        Ok(m) => {
            println!("{m}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("错误：{e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(windows)]
fn run_platform<F: Formats>(formats: &F, cmd: Command) -> ExitCode {
    use qy_host_wasapi::endpoints::{endpoint_info, list_render_endpoints};
    match cmd {
        Command::ListDevices => match list_render_endpoints() {
            Ok(list) => {
                if list.is_empty() {
                    eprintln!("没有活动的输出设备");
                }
                let first = list.first().map(|e| e.id.clone());
                for e in list {
                    println!("{}\t{}", e.id, e.name.unwrap_or_default());
                }
                // 端点 ID 含 {…}：PowerShell 中必须加引号，否则被当成脚本块。
                if let Some(id) = first {
                    eprintln!(
                        "\n播放示例（PowerShell 中端点 ID 须加单引号）：\n  qybit --device '{id}' a.wav b.flac"
                    );
                }
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("错误：枚举设备失败：{e}");
                ExitCode::FAILURE
            }
        },
        Command::Play {
            device,
            files,
            container,
            mono_to_stereo,
            float_to_int,
            volume,
            volume_control,
        } => {
            if matches!(volume, args::Volume::Percent(_)) || volume_control.is_some() {
                eprintln!(
                    "错误：--volume 目前只用于 Linux；Windows 上设备的硬件音量在 qybit-gui 中调节（GUI T5）"
                );
                return ExitCode::FAILURE;
            }
            let info = match endpoint_info(&device) {
                Ok(i) => i,
                Err(e) => {
                    eprintln!("错误：找不到设备 {device}：{e}");
                    return ExitCode::FAILURE;
                }
            };
            println!(
                "设备：{}（{}）",
                info.id,
                info.name.as_deref().unwrap_or("名称未知")
            );
            let mut res = match formats.resources() {
                Ok(r) => r,
                Err(e) => {
                    eprintln!("错误：{e}");
                    return ExitCode::FAILURE;
                }
            };
            apply_channel_policy(&mut res, mono_to_stereo);
            apply_float_policy(&mut res, float_to_int);
            let mut backend = qy_host_wasapi::wasapi::WasapiBackend::new(device);
            backend.container = container;
            if let Some(c) = container {
                println!("只请求容器 {c} 位的设备格式（--container）");
            }
            let stop = interrupt_flag(qy_host_wasapi::interrupt::install());
            let report = play_live(&mut backend, &mut res, &files, stop);
            ExitCode::from(report.exit_code())
        }
        Command::Matrix { device, out } => {
            let work = std::env::temp_dir().join(format!("qybit-matrix-{}", std::process::id()));
            let report = match qy_host_wasapi::wasapi::device_matrix(&device, &work) {
                Ok(r) => r,
                Err(e) => {
                    eprintln!("错误：{e}");
                    return ExitCode::FAILURE;
                }
            };
            let _ = std::fs::remove_dir_all(&work);
            let supported = report.entries.iter().filter(|e| e.supported()).count();
            let played = report.entries.iter().filter(|e| e.played_ok()).count();
            println!(
                "设备：{}（{}）\n矩阵 {} 项：独占支持 {supported} 项，播放完整 {played} 项",
                report.device.id,
                report.device.name.as_deref().unwrap_or("名称未知"),
                report.entries.len()
            );
            match &report.sequential {
                Some(s) => println!("顺序换曲 {:?} Hz：{}", s.rates, s.detail),
                None => println!("顺序换曲：未运行（支持并播放成功的采样率少于两个）"),
            }
            match report.write(&out) {
                Ok((json, csv)) => {
                    println!("报告：{}\n      {}", json.display(), csv.display());
                    println!(
                        "说明：接口成功与播放统计只证明兼容与运行，不证明 DAC 输入样本逐位一致。"
                    );
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("错误：写报告失败：{e}");
                    ExitCode::FAILURE
                }
            }
        }
        Command::Mixer { .. } => {
            eprintln!(
                "错误：qybit mixer 只用于 Linux ALSA；Windows 上设备的硬件音量在 qybit-gui 中调节（GUI T5）"
            );
            ExitCode::FAILURE
        }
        Command::Help | Command::Version | Command::Decode { .. } | Command::Tone { .. } => {
            ExitCode::SUCCESS
        }
    }
}

#[cfg(target_os = "linux")]
fn run_platform<F: Formats>(formats: &F, cmd: Command) -> ExitCode {
    use qy_host_alsa::AlsaBackend;
    use qy_host_alsa::linux::KernelOpener;
    use qy_host_alsa::linux::devices::list_playback;
    use qy_host_alsa::linux::priority::RtPriority;
    match cmd {
        Command::ListDevices => match list_playback() {
            Ok(list) => {
                if list.is_empty() {
                    eprintln!("没有可播放的 ALSA hw 设备");
                }
                for e in list {
                    println!("{}\t{} — {}", e.name, e.card_name, e.pcm_name);
                }
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("错误：枚举设备失败：{e}");
                ExitCode::FAILURE
            }
        },
        Command::Play {
            device,
            files,
            container,
            mono_to_stereo,
            float_to_int,
            volume,
            volume_control,
        } => {
            if container.is_some() {
                eprintln!("错误：--container 目前只用于 Windows WASAPI");
                return ExitCode::FAILURE;
            }
            if let Err(e) = check_device(&device) {
                eprintln!("错误：{e}");
                return ExitCode::FAILURE;
            }
            use qy_host_alsa::linux::mixer::{PlaybackVolume, playback_hint};
            println!("设备：{device}（ALSA hw）");
            let mut res = match formats.resources() {
                Ok(r) => r,
                Err(e) => {
                    eprintln!("错误：{e}");
                    return ExitCode::FAILURE;
                }
            };
            apply_channel_policy(&mut res, mono_to_stereo);
            apply_float_policy(&mut res, float_to_int);
            // 播放期间的设备硬件音量（tasks/A4.md）：设置失败时照常播放并说明原因。
            let percent = match volume {
                args::Volume::Default => Some(args::DEFAULT_VOLUME_PERCENT),
                args::Volume::Percent(p) => Some(p),
                args::Volume::Off => None,
            };
            let guard = percent.and_then(|p| {
                match PlaybackVolume::apply(&device, p, volume_control.as_deref()) {
                    Ok((g, line)) => {
                        println!("{line}");
                        Some(g)
                    }
                    Err(e) => {
                        println!("未调整设备硬件音量：{e}（不以软件缩放代替）");
                        None
                    }
                }
            });
            if let Some(h) = playback_hint(&device) {
                println!("{h}");
            }
            let mut backend = AlsaBackend::new(device, KernelOpener, RtPriority::default())
                .with_producer_priority(RtPriority::producer());
            let stop = interrupt_flag(qy_host_alsa::linux::interrupt::install());
            let report = play_live(&mut backend, &mut res, &files, stop);
            if let Some(g) = guard {
                match g.restore() {
                    Ok(l) => println!("{l}"),
                    Err(e) => eprintln!("警告：{e}"),
                }
            }
            ExitCode::from(report.exit_code())
        }
        Command::Matrix { device, out } => {
            let work = std::env::temp_dir().join(format!("qybit-matrix-{}", std::process::id()));
            let report = match qy_host_alsa::device_matrix(&device, &work) {
                Ok(r) => r,
                Err(e) => {
                    eprintln!("错误：{e}");
                    return ExitCode::FAILURE;
                }
            };
            let _ = std::fs::remove_dir_all(&work);
            let accepted = report.entries.iter().filter(|e| e.accepted).count();
            let played = report.entries.iter().filter(|e| e.played_ok()).count();
            println!(
                "设备：{}\n矩阵 {} 项：参数读回一致 {accepted} 项，播放完整 {played} 项",
                report.device,
                report.entries.len()
            );
            match &report.sequential {
                Some(s) => println!("顺序换曲 {:?} Hz：{}", s.rates, s.detail),
                None => println!("顺序换曲：未运行（支持并播放成功的采样率少于两个）"),
            }
            match report.write(&out) {
                Ok((json, csv)) => {
                    println!("报告：{}\n      {}", json.display(), csv.display());
                    println!(
                        "说明：参数读回与播放统计只证明兼容与运行，不证明 DAC 输入样本逐位一致。"
                    );
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("错误：写报告失败：{e}");
                    ExitCode::FAILURE
                }
            }
        }
        Command::Mixer { device } => {
            let r = qy_host_alsa::linux::mixer::show(&device);
            match r {
                Ok(lines) => {
                    for l in lines {
                        println!("{l}");
                    }
                    println!(
                        "说明：只读。播放时的音量用 qybit --device … --volume N% 指定（默认 {}%），播放结束后恢复。",
                        args::DEFAULT_VOLUME_PERCENT
                    );
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("错误：{e}");
                    ExitCode::FAILURE
                }
            }
        }
        Command::Help | Command::Version | Command::Decode { .. } | Command::Tone { .. } => {
            ExitCode::SUCCESS
        }
    }
}

/// 设备名检查（只接受 hw:），在分配资源之前给出明确原因。
#[cfg(target_os = "linux")]
fn check_device(device: &str) -> Result<(), String> {
    qy_host_alsa::pcm_name_check(device)
}

/// Ctrl+C 处理安装失败时仍可播放，只是不能中途优雅停止。
#[cfg(any(windows, target_os = "linux"))]
fn interrupt_flag(
    r: Result<&'static std::sync::atomic::AtomicBool, String>,
) -> Option<&'static std::sync::atomic::AtomicBool> {
    match r {
        Ok(f) => Some(f),
        Err(e) => {
            eprintln!("警告：{e}；Ctrl+C 将直接结束进程，不输出报告");
            None
        }
    }
}

/// `--mono-to-stereo`：引擎的声道策略改为单声道复制到左右两路（非严格，报告标为“已改变”）。
#[cfg(any(windows, target_os = "linux"))]
fn apply_channel_policy<D: Engineable>(res: &mut HostResources<D>, mono_to_stereo: bool) {
    if mono_to_stereo {
        res.engine
            .set_channel_policy(qy_core::engine::ChannelPolicy::DuplicateMono);
        println!(
            "已开启 --mono-to-stereo：单声道 [FC] 文件按 [FL FR] 播放，样本原样复制到左右两路\
             （非严格选项，样本值不变，报告标为“声道已改变”）"
        );
    }
}

/// `--float-to-int`：引擎的浮点策略改为设备不接受浮点时转为整数（非严格，报告标为“样本已改变”）。
#[cfg(any(windows, target_os = "linux"))]
fn apply_float_policy<D: Engineable>(res: &mut HostResources<D>, float_to_int: bool) {
    if float_to_int {
        res.engine
            .set_float_policy(qy_core::engine::FloatPolicy::ToInt);
        println!(
            "已开启 --float-to-int：设备不接受浮点格式时，浮点样本转为设备支持的整数\
             （非严格选项，样本已改变，报告给出不精确与限幅的样本数）"
        );
    }
}

/// 播放并实时输出进度（曲目、源格式、协商结果、跳过与修正），结束或中断后输出完整报告。
#[cfg(any(windows, target_os = "linux"))]
fn play_live<B: qy_player::Backend, D: Engineable>(
    backend: &mut B,
    res: &mut HostResources<D>,
    files: &[std::path::PathBuf],
    stop: Option<&std::sync::atomic::AtomicBool>,
) -> qy_player::PlaybackReport<B::Attempt> {
    use std::io::Write;
    println!("（Ctrl+C 停止并输出报告）");
    let report = qy_player::play_with(
        backend,
        res,
        &mut Files(files),
        qy_player::PlayControl {
            on_line: &mut |l: &str| {
                println!("{l}");
                let _ = std::io::stdout().flush();
            },
            stop,
            commands: None,
            first: 0,
            on_status: None,
        },
    );
    println!("\n—— 播放报告 ——");
    print!("{}", report.summary());
    report
}

/// 命令行给出的文件列表。
#[cfg(any(windows, target_os = "linux"))]
struct Files<'a>(&'a [std::path::PathBuf]);

#[cfg(any(windows, target_os = "linux"))]
impl qy_player::TrackSource for Files<'_> {
    type Reader = std::fs::File;

    fn count(&self) -> u32 {
        u32::try_from(self.0.len()).unwrap_or(u32::MAX)
    }

    fn open(&mut self, track: u32) -> std::io::Result<std::fs::File> {
        match self.0.get(track as usize) {
            Some(p) => std::fs::File::open(p),
            None => Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "曲目编号越界",
            )),
        }
    }

    fn name(&self, track: u32) -> String {
        self.0.get(track as usize).map_or_else(
            || format!("第 {} 首", track + 1),
            |p| p.display().to_string(),
        )
    }
}

/// 播放用解码器需要的接口（[`Formats::Decoder`] 满足）。
#[cfg(any(windows, target_os = "linux"))]
trait Engineable: qy_core::Decoder + qy_core::engine::Resources + Diagnostics {}

#[cfg(any(windows, target_os = "linux"))]
impl<D: qy_core::Decoder + qy_core::engine::Resources + Diagnostics> Engineable for D {}

#[cfg(not(any(windows, target_os = "linux")))]
fn run_platform<F: Formats>(_formats: &F, _cmd: Command) -> ExitCode {
    eprintln!("错误：当前只支持 Windows WASAPI 独占与 Linux ALSA hw 输出，本平台不播放。");
    ExitCode::FAILURE
}
