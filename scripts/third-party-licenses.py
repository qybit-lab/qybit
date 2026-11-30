#!/usr/bin/env python3
"""第三方许可声明：列出随发布程序分发的第三方 crate，附上它们自带的许可证文本。

发布的 `qybit` 与 `qybit-gui` 静态链接了第三方 crate。MIT、Apache-2.0、BSD、Zlib 等许可都要求
分发二进制时附上版权与许可声明，本脚本生成这份文件（CI 放进每个发布构件，见 ci.yml）。

范围：给定目标平台上、给定包的正常依赖（`cargo tree -e normal,no-proc-macro`，按实际启用的特性
解析；不含开发与构建依赖与过程宏，它们只在编译时运行，不进入程序）。本仓库自己的 crate 不列入
（按本仓库的 LICENSE）。

每个 crate 写出：名称、版本、许可表达式（Cargo.toml 的 `license`）、仓库地址，以及 crate 包内
找到的许可证文件全文（LICENSE*、LICENCE*、COPYING*、NOTICE*、COPYRIGHT*，含一层子目录）。
同一份文本只写一次，其余 crate 引用它。crate 包内没有许可证文件时，依次沿用同一仓库
（`repository` 相同）的其他 crate 的文件、`scripts/third-party/` 中按上游仓库存放的文件（见那里的
README）；仍找不到时照常列出并注明，脚本以退出码 1 结束（`--allow-missing` 时只警告），以便发现
后补上。

用法：
  scripts/third-party-licenses.py --target x86_64-unknown-linux-musl --out THIRD_PARTY_LICENSES.txt
  scripts/third-party-licenses.py --target x86_64-pc-windows-msvc -p qybit -p qybit-gui

只用标准库。需要已下载依赖（`cargo fetch` 或任何一次构建之后）。
"""

import argparse
import hashlib
import json
import os
import re
import subprocess
import sys

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))
# crate 包内没有许可证文件时，按 `repository` 取用的上游文件（目录相对仓库根目录）。
VENDORED = {
    "https://github.com/AccessKit/accesskit": "scripts/third-party/accesskit",
}
LICENSE_NAME = re.compile(r"^(LICEN[CS]E|COPYING|NOTICE|COPYRIGHT|UNLICENSE)", re.IGNORECASE)


def cargo(args):
    # cargo 输出 UTF-8（工作区 crate 的描述含中文）；不按系统区域编码解码（Windows 上为 cp1252）。
    return subprocess.run(
        ["cargo", *args], cwd=ROOT, check=True, capture_output=True, encoding="utf-8"
    ).stdout


def dependency_ids(target, packages):
    """`cargo tree` 给出的（名称, 版本），按实际特性解析。"""
    args = ["tree", "--locked", "-e", "normal,no-proc-macro", "--target", target, "--prefix", "none",
            "-f", "{p}"]
    for p in packages:
        args += ["-p", p]
    ids = set()
    for line in cargo(args).splitlines():
        m = re.match(r"^(\S+) v(\S+)", line.strip())
        if m:
            ids.add((m.group(1), m.group(2)))
    return ids


def license_files(pkg_dir):
    """crate 包内的许可证文件（顶层与一层子目录），按路径排序。"""
    found = []
    for entry in sorted(os.listdir(pkg_dir)):
        path = os.path.join(pkg_dir, entry)
        if os.path.isfile(path) and LICENSE_NAME.match(entry):
            found.append(path)
        elif os.path.isdir(path) and entry.lower() in ("license", "licenses", "licence"):
            for sub in sorted(os.listdir(path)):
                if os.path.isfile(os.path.join(path, sub)):
                    found.append(os.path.join(path, sub))
    return found


def main():
    # 提示信息含中文：Windows 上标准输出、标准错误接到管道时默认不是 UTF-8。
    for stream in (sys.stdout, sys.stderr):
        if hasattr(stream, "reconfigure"):
            stream.reconfigure(encoding="utf-8")
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--target", required=True, help="目标三元组，如 x86_64-unknown-linux-musl")
    ap.add_argument("-p", "--package", action="append", dest="packages",
                    help="发布的包（可重复；默认 qybit 与 qybit-gui）")
    ap.add_argument("--out", help="输出文件（默认标准输出）")
    ap.add_argument("--allow-missing", action="store_true",
                    help="有 crate 找不到许可证文件时只警告，不以失败结束")
    a = ap.parse_args()
    packages = a.packages or ["qybit", "qybit-gui"]

    wanted = dependency_ids(a.target, packages)
    meta = json.loads(cargo(["metadata", "--locked", "--format-version", "1",
                             "--filter-platform", a.target]))
    crates = []
    for pkg in meta["packages"]:
        if pkg["source"] is None:  # 本仓库的 crate
            continue
        if (pkg["name"], pkg["version"]) not in wanted:
            continue
        crates.append(pkg)
    crates.sort(key=lambda p: (p["name"], p["version"]))
    resolved = {(p["name"], p["version"]) for p in crates}
    local = {(p["name"], p["version"]) for p in meta["packages"] if p["source"] is None}
    unresolved = sorted(wanted - resolved - local)
    if unresolved:
        print(f"错误：cargo metadata 中找不到：{unresolved}", file=sys.stderr)
        return 1

    own = {id(p): license_files(os.path.dirname(p["manifest_path"])) for p in crates}
    texts = {}  # 摘要 -> (序号, 文本)
    body, missing = [], []
    for pkg in crates:
        pkg_dir = os.path.dirname(pkg["manifest_path"])
        files = own[id(pkg)]
        head = f"{pkg['name']} {pkg['version']}"
        lines = [head, "-" * len(head),
                 f"许可：{pkg.get('license') or '（未声明 license 字段）'}"]
        repo = (pkg.get("repository") or "").rstrip("/")
        if repo:
            lines.append(f"仓库：{repo}")
        if not files and repo:
            # 同一仓库的其他 crate 带了许可证文件（同一项目，条款相同）。
            sibling = next((p for p in crates
                            if own[id(p)] and (p.get("repository") or "").rstrip("/") == repo), None)
            if sibling is not None:
                files = own[id(sibling)]
                pkg_dir = os.path.dirname(sibling["manifest_path"])
                lines.append(f"（包内没有许可证文件，沿用同一仓库的 {sibling['name']} "
                             f"{sibling['version']} 所带的文件）")
            elif repo in VENDORED:
                pkg_dir = os.path.join(ROOT, VENDORED[repo])
                files = license_files(pkg_dir)
                lines.append(f"（包内没有许可证文件，取自上游仓库，存放在 {VENDORED[repo]}）")
        if not files:
            missing.append(head)
            lines.append("许可证文本：crate 包内没有许可证文件；条款见上面的许可表达式与仓库。")
        for path in files:
            with open(path, "rb") as f:
                raw = f.read()
            text = raw.decode("utf-8", errors="replace").replace("\r\n", "\n").strip()
            digest = hashlib.sha256(text.encode()).hexdigest()
            name = os.path.relpath(path, pkg_dir)
            if digest in texts:
                lines.append(f"{name}：与文本 [{texts[digest][0]}] 相同")
            else:
                n = len(texts) + 1
                texts[digest] = (n, text)
                lines.append(f"{name}：见文本 [{n}]")
        body.append("\n".join(lines))

    out = [
        "QyBit 第三方许可声明",
        "====================",
        "",
        f"本文件列出 {', '.join(packages)} 在 {a.target} 上链接的第三方 crate（共 {len(crates)} 个）",
        "及其许可证文本。QyBit 本身的许可见随附的 LICENSE 与 NOTICE。",
        "由 scripts/third-party-licenses.py 生成。",
        "",
        "",
        "\n\n".join(body),
        "",
        "",
        "许可证文本",
        "==========",
    ]
    for digest, (n, text) in sorted(texts.items(), key=lambda kv: kv[1][0]):
        out += ["", f"[{n}]", "", text]
    result = "\n".join(out) + "\n"
    if a.out:
        with open(a.out, "w", encoding="utf-8") as f:
            f.write(result)
        print(f"{a.out}：{len(crates)} 个 crate，{len(texts)} 份不同的许可证文本", file=sys.stderr)
    else:
        sys.stdout.write(result)
    if missing:
        level = "警告" if a.allow_missing else "错误"
        print(f"{level}：以下 crate 包内没有许可证文件：{', '.join(missing)}", file=sys.stderr)
        return 0 if a.allow_missing else 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
