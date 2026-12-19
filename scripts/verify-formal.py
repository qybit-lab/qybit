#!/usr/bin/env python3
"""运行全部 Kani 证明。防止漏编译、误过滤或零用例成功。"""

from pathlib import Path
import re
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
# 最少数量包括 M2 的旧证明。FV 的必跑项还逐个核对完整名称。
REQUIRED = {
    "qy-codec-flac": (16, {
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
}


def check(crate, log):
    minimum, names = REQUIRED[crate]
    ran = set(re.findall(r"^Checking harness (\S+)\.\.\.$", log, re.M))
    passed = log.splitlines().count("VERIFICATION:- SUCCESSFUL")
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
        result = subprocess.run(
            ["cargo", "kani", "--output-format", "terse"],
            cwd=ROOT / "crates" / crate, stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT, text=True,
        )
        print(result.stdout, flush=True)
        if result.returncode:
            sys.exit(result.returncode)
        total += check(crate, result.stdout)
    print(f"FV 通过，共 {total} 个证明")


if __name__ == "__main__":
    main()
