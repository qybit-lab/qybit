#!/usr/bin/env python3
"""生成 qybit-lab 主标识与 QyPlayer 子标识的全部 SVG（只用 Python 标准库）。

用法：
    python3 docs/logo/generate.py            # 写到 docs/logo/ 与 docs/logo/qyplayer/
    python3 docs/logo/generate.py OUTDIR     # 写到 OUTDIR/ 与 OUTDIR/qyplayer/

所有图形画在 100 × 100 的坐标里，SVG 的 width/height 只决定默认显示尺寸。改下面的参数后
重跑即可得到新图；PNG 用任一 SVG 渲染器导出，例如：
    rsvg-convert -w 1024 -h 1024 docs/logo/qybit-lab-avatar.svg -o qybit-lab-avatar-1024.png

设计记录（为什么是这些数）见 docs/logo/README.md。
"""

import math
import os
import sys

# ---------------------------------------------------------------- qybit-lab 主标识

MAIN_BLUE = "#006BB4"  # 上弧
MAIN_RED = "#C61826"  # y：字碗下半与竖笔
MAIN_GOLD = "#D9A21B"  # 采样点
MAIN_BG = "#FFFFFF"
EDGE = "#D5DAE2"  # 浅色底图标的细描边，白底放在白页面上时仍看得出边界

MAIN_CX, MAIN_CY = 46.5, 37.0  # 圆心；整体左移 3.5，抵消竖笔与采样点使重心偏右
MAIN_STROKE = 9.0  # 圆环与竖笔宽度
MAIN_R_MID = 20.0  # 圆环中线半径（外 24.5、内 15.5）
CAP_DEG = 150.0  # 上弧张角：以正上方为中心，左右各 75°
STEM_BOTTOM = 73.0  # 竖笔底端
DOT_GAP = 2.5  # 竖笔底端到采样点上缘的间隙
DOT_R = 5.5  # 采样点半径（直径 11，略宽于竖笔）


def _pt(cx, cy, r, deg):
    a = math.radians(deg)
    return cx + r * math.cos(a), cy + r * math.sin(a)


def _f(p):
    return f"{p[0]:.2f} {p[1]:.2f}"


def main_paths():
    """返回 (上弧中线路径, y 的填充轮廓, 采样点 (cx, cy, r))。

    y 由圆环下段与竖笔合成一条连续轮廓：两个图形在竖笔右缘与外圆相切，分开画时抗锯齿会在
    切点留下细缝。
    """
    ro = MAIN_R_MID + MAIN_STROKE / 2
    ri = MAIN_R_MID - MAIN_STROKE / 2
    t1, t2 = -90 - CAP_DEG / 2, -90 + CAP_DEG / 2  # -165°、-15°（屏幕坐标，y 向下）
    cap = f"M{_f(_pt(MAIN_CX, MAIN_CY, MAIN_R_MID, t1))} A{MAIN_R_MID:g} {MAIN_R_MID:g} 0 0 1 {_f(_pt(MAIN_CX, MAIN_CY, MAIN_R_MID, t2))}"
    right = MAIN_CX + ro  # 竖笔右缘与外圆相切
    left = right - MAIN_STROKE
    yj = MAIN_CY + math.sqrt(ro**2 - (left - MAIN_CX) ** 2)  # 竖笔左缘与外圆交点
    a_out = _pt(MAIN_CX, MAIN_CY, ro, t2)
    b_out = _pt(MAIN_CX, MAIN_CY, ro, t1 + 360)
    b_in = _pt(MAIN_CX, MAIN_CY, ri, t1 + 360)
    a_in = _pt(MAIN_CX, MAIN_CY, ri, t2)
    y = (
        f"M{_f(a_out)} A{ro:g} {ro:g} 0 0 1 {right:.2f} {MAIN_CY:.2f} "
        f"L{right:.2f} {STEM_BOTTOM:.2f} L{left:.2f} {STEM_BOTTOM:.2f} L{left:.2f} {yj:.2f} "
        f"A{ro:g} {ro:g} 0 0 1 {_f(b_out)} L{_f(b_in)} A{ri:g} {ri:g} 0 1 0 {_f(a_in)} Z"
    )
    dot = (MAIN_CX + MAIN_R_MID, STEM_BOTTOM + DOT_GAP + DOT_R, DOT_R)
    return cap, y, dot


def main_svg(viewbox, size, background):
    cap, y, (dx, dy, dr) = main_paths()
    w, h = size
    lines = [
        f'<svg role="img" aria-labelledby="t" xmlns="http://www.w3.org/2000/svg" viewBox="{viewbox}" width="{w}" height="{h}">',
        '  <title id="t">qybit-lab</title>',
    ]
    if background:
        lines.append(f"  {background}")
    lines += [
        f'  <path d="{cap}" fill="none" stroke="{MAIN_BLUE}" stroke-width="{MAIN_STROKE:g}"/>',
        f'  <path d="{y}" fill="{MAIN_RED}"/>',
        f'  <circle cx="{dx:g}" cy="{dy:g}" r="{dr:g}" fill="{MAIN_GOLD}"/>',
        "</svg>",
    ]
    return "\n".join(lines) + "\n"


# ---------------------------------------------------------------- QyPlayer 子标识

QP_BG = "#0F1B2D"  # 深海
QP_LIGHT = "#F3F5F8"  # 雾白（浅色底版本）
QP_CORAL = "#FF5A5F"  # 珊瑚
QP_HARMONY_GRADIENT = ("#1C2D47", "#0A1220")  # 鸿蒙背景层，上浅下深

QP_CX, QP_CY = 46.5, 42.0  # 圆碗圆心；去掉采样点后重心自然居中
QP_R = 24.5  # 实心圆碗半径（与主标识圆环外径相同）
QP_STEM = 12.0  # 竖笔宽度，右缘与圆碗相切
QP_BOTTOM = 82.0  # 竖笔圆头的最低点
TRI_H = 21.0  # 播放三角高
TRI_ROUND = 3.2  # 三角圆角（镂空遮罩的描边宽度）
HARMONY_SCALE = 0.84  # 鸿蒙前景缩进安全区


def qp_paths():
    """返回 (实心 q 的轮廓, 播放三角)。三角取几何重心与外框居中的中间位置（视觉居中）。"""
    right = QP_CX + QP_R
    left = right - QP_STEM
    r = QP_STEM / 2
    yj = QP_CY + math.sqrt(QP_R**2 - (left - QP_CX) ** 2)
    body = (
        f"M{right:.2f} {QP_CY:g} V{QP_BOTTOM - r:.2f} A{r:.2f} {r:.2f} 0 0 1 {left:.2f} {QP_BOTTOM - r:.2f} "
        f"V{yj:.2f} A{QP_R:g} {QP_R:g} 0 1 1 {right:.2f} {QP_CY:g} Z"
    )
    w = TRI_H * 0.866
    x0 = ((QP_CX + 0.9 - w / 3) + (QP_CX - w / 2)) / 2
    tri = f"M{x0:.2f} {QP_CY - TRI_H / 2:.2f} L{x0 + w:.2f} {QP_CY:g} L{x0:.2f} {QP_CY + TRI_H / 2:.2f} Z"
    return body, tri


SQUIRCLE = "M50 0 C92 0 100 8 100 50 C100 92 92 100 50 100 C8 100 0 92 0 50 C0 8 8 0 50 0 Z"


def qp_glyph():
    body, tri = qp_paths()
    return (
        '  <defs>\n'
        '    <mask id="play" maskUnits="userSpaceOnUse" x="0" y="0" width="100" height="100">\n'
        '      <rect width="100" height="100" fill="#FFFFFF"/>\n'
        f'      <path d="{tri}" fill="#000000" stroke="#000000" stroke-width="{TRI_ROUND:g}" stroke-linejoin="round"/>\n'
        "    </mask>\n"
        "  </defs>\n"
        f'  <path d="{body}" fill="{QP_CORAL}" mask="url(#play)"/>\n'
    )


def qp_svg(viewbox, size, pre="", scaled=False):
    w, h = size
    glyph = qp_glyph()
    if scaled:
        glyph = (
            f'  <g transform="translate(50 50) scale({HARMONY_SCALE:g}) translate(-50 -50)">\n'
            + "".join("  " + line + "\n" for line in glyph.rstrip("\n").split("\n"))
            + "  </g>\n"
        )
    return (
        f'<svg role="img" aria-labelledby="t" xmlns="http://www.w3.org/2000/svg" viewBox="{viewbox}" width="{w}" height="{h}">\n'
        "  <title id=\"t\">QyPlayer</title>\n"
        + pre
        + glyph
        + "</svg>\n"
    )


def gradient(fill_target):
    a, b = QP_HARMONY_GRADIENT
    return (
        '  <defs>\n'
        '    <linearGradient id="bg" x1="0" y1="0" x2="0" y2="1">\n'
        f'      <stop offset="0" stop-color="{a}"/>\n'
        f'      <stop offset="1" stop-color="{b}"/>\n'
        "    </linearGradient>\n"
        "  </defs>\n"
        f"  {fill_target}\n"
    )


# ---------------------------------------------------------------- 输出

def files():
    sq = (1024, 1024)
    out = {
        "qybit-lab-icon.svg": main_svg(
            "0 0 100 100", sq, f'<rect width="100" height="100" rx="22" fill="{MAIN_BG}" stroke="{EDGE}" stroke-width="0.6"/>'
        ),
        "qybit-lab-avatar.svg": main_svg("0 0 100 100", sq, f'<rect width="100" height="100" rx="0" fill="{MAIN_BG}"/>'),
        "qybit-lab-mark.svg": main_svg("18 10 58 80", (725, 1000), ""),
        "qyplayer/qyplayer-icon.svg": qp_svg(
            "0 0 100 100", sq, f'  <rect width="100" height="100" rx="22" fill="{QP_BG}"/>\n'
        ),
        "qyplayer/qyplayer-icon-light.svg": qp_svg(
            "0 0 100 100", sq, f'  <rect width="100" height="100" rx="22" fill="{QP_LIGHT}" stroke="{EDGE}" stroke-width="0.6"/>\n'
        ),
        "qyplayer/qyplayer-mark.svg": qp_svg("20 15 56 70", (800, 1000)),
        "qyplayer/harmony7-foreground.svg": qp_svg("0 0 100 100", sq, scaled=True),
        "qyplayer/harmony7-background.svg": (
            '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100" width="1024" height="1024">\n'
            + gradient('<rect width="100" height="100" fill="url(#bg)"/>')
            + "</svg>\n"
        ),
        "qyplayer/harmony7-preview.svg": qp_svg(
            "0 0 100 100", sq, gradient(f'<path d="{SQUIRCLE}" fill="url(#bg)"/>'), scaled=True
        ),
    }
    return out


def run(outdir):
    for name, text in files().items():
        path = os.path.join(outdir, name)
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w", encoding="utf-8") as f:
            f.write(text)
        print(path)


if __name__ == "__main__":
    run(sys.argv[1] if len(sys.argv) > 1 else os.path.dirname(os.path.abspath(__file__)))
