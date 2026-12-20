#!/usr/bin/env python3
"""运行全部 Kani 证明和 Loom 模型。防止漏编译、误过滤或零用例成功。"""

from pathlib import Path
import re
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
# 组合证明仅可使用 FV-07 实际验证过的逐字段读取规格。
COMPOSED = {
    f"frame::proofs::stream::{name}" for name in (
        "partitions", "constant_wasted", "verbatim", "fixed_subframe",
        "lpc_subframe", "frame_stereo", "frame_mid_side",
    )
}

# 最少数量包括 M2 的旧证明。FV 的必跑项还逐个核对完整名称。
REQUIRED = {
    "qy-codec-flac": (38, {
        *(f"continuity::proofs::{name}" for name in (
            "retry_prefix", "retry_limit", "adjacent", "eof_release", "eof_length",
            "seek_reset", "seek_hit", "seek_sequential",
        )),
        *COMPOSED,
        "bits::proofs::read_window",
        "bits::proofs::unary_and_padding",
        "frame::proofs::stream::rice_payload",
        "frame::proofs::lpc_accumulation",
        "frame::proofs::lpc_rounding",
        "frame::proofs::lpc_lags",
        "frame::proofs::wasted_samples",
        "frame::proofs::partition_domain",
        "frame::proofs::residual_domain",
        "frame::proofs::independent",
        "frame::proofs::left_side",
        "frame::proofs::side_right",
        "frame::proofs::mid_side",
        "crc::proofs::crc8_induction_step",
        "crc::proofs::crc16_induction_step",
        *(f"frame::proofs::fixed_{order}" for order in range(5)),
    }),
    "qy-pcm-format": (34, {
        f"pack::stereo_proofs::stereo_{case}"
        for case in ("16_16", "16_24", "16_32", "24_24", "24_32", "32_32",
                     "lr_rl", "rl_lr", "rl_rl")
    }),
    "qy-codec-wav": (4, set()),
    "qy-codec-aiff": (1, set()),
    "qy-core": (3, {
        "engine::proofs::drain_handshake",
        "engine::proofs::generation_barrier",
        "engine::proofs::media_clock",
    }),
    "qy-player": (4, {
        "render::packet::proofs::packet_tail",
        "render::write::proofs::device_epoch",
        "render::write::proofs::ring_wrap",
        "render::write::proofs::short_commit",
    }),
}


def check(crate, log):
    minimum, names = REQUIRED[crate]
    ran = set(re.findall(r"^Checking harness (\S+)\.\.\.$", log, re.M))
    passed = log.splitlines().count("VERIFICATION:- SUCCESSFUL")
    blocks = re.split(r"^Checking harness (\S+)\.\.\.$", log, flags=re.M)
    for name, block in zip(blocks[1::2], blocks[2::2]):
        stubs = re.findall(r"^ +- Stub: (.+)$", block, re.M)
        composed = crate == "qy-codec-flac" and name in COMPOSED
        expected = ["crate::bits::Bits::read->crate::bits::Bits::field"] if composed else []
        if [item.replace(" ", "") for item in stubs] != expected:
            raise SystemExit(f"{name} 使用的替换与证明契约不符 {stubs}")
    if names - ran:
        raise SystemExit(f"{crate} 缺少证明 {sorted(names - ran)}")
    if passed < minimum or passed != len(ran) or (
        f"Complete - {passed} successfully verified harnesses, 0 failures, {passed} total."
        not in log
    ):
        raise SystemExit(f"{crate} 证明记录不完整，需至少 {minimum} 个，运行 {len(ran)}，成功 {passed}")
    return passed


def main():
    total = 0
    for crate in REQUIRED:
        print(f"== {crate}", flush=True)
        options = ["-Z", "stubbing"] if crate == "qy-codec-flac" else []
        result = subprocess.run(
            ["cargo", "kani", *options, "--output-format", "terse"],
            cwd=ROOT / "crates" / crate, stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT, text=True,
        )
        print(result.stdout, flush=True)
        if result.returncode:
            sys.exit(result.returncode)
        total += check(crate, result.stdout)
    subprocess.run([sys.executable, ROOT / "tools/fv-loom/verify.py"], cwd=ROOT, check=True)
    print(f"FV 通过，共 {total} 个 Kani 证明，Loom 模型全部通过")


if __name__ == "__main__":
    main()
