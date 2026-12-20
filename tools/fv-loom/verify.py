#!/usr/bin/env python3
"""在临时目录用 Loom 跟踪生产渲染控制和 rtrb 的读写游标。"""
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import tomllib

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
MODELS = {
    "publish_before_eof", "reuse_after_read", "pause_resume_eof",
    "stop_during_drain", "late_old_control",
}


def replace_once(path, before, after):
    text = path.read_text()
    if text.count(before) != 1:
        raise SystemExit(f"{path.name} 插桩位置已变化，需重新审查")
    path.write_text(text.replace(before, after))


def instrument(temp):
    # 先按独立锁文件下载，再离线编译副本。禁止回写 Cargo 缓存和生产工程。
    metadata = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--locked", "--format-version", "1"], cwd=HERE,
    ))
    rb, = [p for p in metadata["packages"] if p["name"] == "rtrb"]
    locked, = [p for p in tomllib.loads((ROOT / "Cargo.lock").read_text())["package"]
               if p["name"] == "rtrb"]
    if rb["version"] != "0.4.0" or rb["version"] != locked["version"] or rb["source"] != locked["source"]:
        raise SystemExit("rtrb 来源或版本变化，需重新审查 Loom 插桩")
    dep = temp / "rtrb"
    shutil.copytree(Path(rb["manifest_path"]).parent, dep)
    with (dep / "Cargo.toml").open("a") as f:
        f.write('\n[dependencies.loom]\nversion = "=0.7.2"\n')
    replace_once(dep / "src/lib.rs",
                 "use core::sync::atomic::{AtomicU8, AtomicUsize, Ordering};",
                 "use core::sync::atomic::{AtomicU8, Ordering};\nuse loom::sync::atomic::AtomicUsize;")
    shutil.copy(ROOT / "rust-toolchain.toml", temp)
    render = temp / "src/render"
    shutil.copytree(ROOT / "crates/qy-player/src/render", render)
    replace_once(render / "mod.rs", "use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};",
                 "use loom::sync::atomic::{AtomicBool, AtomicU64, Ordering};")
    (temp / "src/lib.rs").write_text("pub mod render;\n")
    shutil.copytree(HERE / "tests", temp / "tests")
    shutil.copy(HERE / "Cargo.lock", temp)
    manifest = (HERE / "Cargo.toml").read_text().replace("../../crates/", f"{ROOT}/crates/")
    (temp / "Cargo.toml").write_text(manifest + '\n[patch.crates-io]\nrtrb = { path = "rtrb" }\n')
    patched = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--offline", "--format-version", "1"], cwd=temp,
    ))
    actual, = [Path(p["manifest_path"]) for p in patched["packages"] if p["name"] == "rtrb"]
    if actual.resolve() != (dep / "Cargo.toml").resolve():
        raise SystemExit("未使用插桩的 rtrb")


def check(log):
    passed = re.findall(r"^test (\w+) \.\.\. ok$", log, re.M)
    if set(passed) != MODELS or len(passed) != len(MODELS) or (
        f"test result: ok. {len(MODELS)} passed; 0 failed; 0 ignored; 0 measured; 0 filtered out"
        not in log
    ):
        raise SystemExit(f"Loom 必跑模型记录不完整，通过 {passed}")


def main():
    with tempfile.TemporaryDirectory(prefix="qy-loom-") as directory:
        temp = Path(directory)
        instrument(temp)
        # 禁止通过环境变量限缩探索次数、抢占数或读取已有检查点。
        env = {k: v for k, v in os.environ.items() if not k.startswith("LOOM_")}
        env.setdefault("CARGO_TARGET_DIR", str(HERE / "target"))
        result = subprocess.run(
            ["cargo", "test", "--frozen", "--test", "concurrency", "--",
             "--test-threads=1", "--format=pretty", "--color=never"],
            cwd=temp, env=env, stdout=subprocess.PIPE, text=True,
        )
        print(result.stdout, flush=True)
        result.check_returncode()
        check(result.stdout)


if __name__ == "__main__":
    main()
