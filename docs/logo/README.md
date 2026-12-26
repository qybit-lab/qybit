# qybit-lab 标识

字母 q 由两色组成：上面一段弧是蓝色，其余部分（字碗的下半与竖笔）是红色，单看红色部分就是字母 y，合起来读作 qy。竖笔下的金色圆点表示一个采样点，即数字音频里的一个离散样本。

| 颜色 | 用途 | 色值 |
| --- | --- | --- |
| 蓝 | 上弧 | `#006BB4` |
| 红 | y（字碗下半与竖笔） | `#C61826` |
| 金 | 采样点 | `#D9A21B` |
| 白 | 底色 | `#FFFFFF` |

## 文件

| 文件 | 用途 |
| --- | --- |
| [`qybit-lab-icon.svg`](qybit-lab-icon.svg) | 带白色圆角底的图标，README、文档、网页使用；在深色背景上也能看清 |
| [`qybit-lab-mark.svg`](qybit-lab-mark.svg) | 透明底的标志本身，只用于浅色背景 |
| [`qybit-lab-avatar.svg`](qybit-lab-avatar.svg) | 方形满版（无圆角），用作头像的源文件 |
| [`qybit-lab-avatar-1024.png`](qybit-lab-avatar-1024.png) | 1024 × 1024 头像，供 GitHub 组织设置上传；圆角由平台添加 |

## 使用

- 标志为浅色背景设计：蓝色上弧在深色背景上看不清。放在深色背景上时用 `qybit-lab-icon.svg`（自带白底），不要直接用透明底的标志。
- 不改颜色、比例和各部分的相对位置，不加描边、阴影或渐变。
- 最小使用尺寸 16 px；更小时三种颜色难以分辨。

## 生成方法

全部 SVG 由 [`generate.py`](generate.py) 生成，只依赖 Python 标准库：

```bash
python3 docs/logo/generate.py
```

几何与颜色都是脚本开头的常量，改完重跑即可。PNG 用任一 SVG 渲染器导出，例如：

```bash
rsvg-convert -w 1024 -h 1024 docs/logo/qybit-lab-avatar.svg -o qybit-lab-avatar-1024.png
```

所有图形画在 100 × 100 的坐标里。主标识的关键参数：

| 参数 | 值 | 原因 |
| --- | --- | --- |
| 圆心 | (46.5, 37) | 整体左移 3.5：竖笔和采样点在右侧，居中放置时视觉重心偏右 |
| 圆环 | 中线半径 20，宽 9（外径 24.5） | |
| 上弧张角 | 150°（正上方左右各 75°） | 120° 时 y 的两臂太高，像整个 q；180° 时两臂太短，像碗 |
| 竖笔 | 宽 9，底端 y = 73 | 右缘与外圆相切 |
| 采样点 | 半径 5.5，与竖笔间隙 2.5 | 直径略宽于竖笔，像字母 i 上的点 |

y 由圆环下段与竖笔合成一条连续轮廓：两个图形在切点分开画时，抗锯齿会留下一道细缝。

## QyPlayer 子标识

`qyplayer/` 下是播放器 QyPlayer 的标识：深海底上，一个实心的珊瑚色 q，圆碗里镂空出播放键，竖笔圆头、不带采样点。它和主标识共用 q 的外径与竖笔位置，颜色不同，表示同一家族的子产品。

| 颜色 | 用途 | 色值 |
| --- | --- | --- |
| 深海 | 底色 | `#0F1B2D` |
| 珊瑚 | q | `#FF5A5F` |
| 雾白 | 浅色底版本的底色 | `#F3F5F8` |

| 参数 | 值 | 原因 |
| --- | --- | --- |
| 圆碗 | 圆心 (46.5, 42)，半径 24.5 | 去掉采样点后重心自然居中 |
| 竖笔 | 宽 12，圆头，最低点 y = 82 | 9 显得单薄，13.5 抢了圆碗的分量 |
| 播放三角 | 高 21，圆角 3.2 | 位置取几何重心与外框居中的中间：按重心放显得偏右，按外框放显得偏左 |

| 文件 | 用途 |
| --- | --- |
| [`qyplayer/qyplayer-icon.svg`](qyplayer/qyplayer-icon.svg) | 深色底图标 |
| [`qyplayer/qyplayer-icon-light.svg`](qyplayer/qyplayer-icon-light.svg) | 浅色底图标 |
| [`qyplayer/qyplayer-mark.svg`](qyplayer/qyplayer-mark.svg) | 透明底标志，播放三角是真正的镂空 |
| [`qyplayer/harmony7-foreground.svg`](qyplayer/harmony7-foreground.svg) | 鸿蒙分层图标的前景层：透明底，图形缩到 84% 留在安全区 |
| [`qyplayer/harmony7-background.svg`](qyplayer/harmony7-background.svg) | 鸿蒙分层图标的背景层：由上到下的深海渐变（`#1C2D47` → `#0A1220`） |
| [`qyplayer/harmony7-preview.svg`](qyplayer/harmony7-preview.svg) | 两层合成并按系统外形裁切后的预览，只用于查看 |

鸿蒙图标按开发者社区的说法（前景扁平、背景纯色或简单渐变、1024 × 1024）制作；提交应用市场前，需用华为官方图标模板核对安全区与尺寸。
