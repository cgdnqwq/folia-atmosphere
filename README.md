# Folia Atmosphere

壁纸感知歌词排版（实验性 Folium 模组，Folium 1，Folia >= 0.7.22）。

分析 Wallpaper Engine 当前壁纸的留白、明暗与疑似主体位置，自动决定歌词
放哪、用什么字色与阴影/描边/底衬——让歌词不挡画面主体，又始终看得清。
本地 CV 分析，无需联网、无需密钥。

## 工作方式

- **main 入口**（`index.cjs`，Windows）：轮询 Wallpaper Engine 官方 CLI
  `wallpaper64.exe -control getWallpaper` 检测壁纸切换（官方无事件订阅，
  只能轮询；新路径需连续两次相同才触发分析，防抖）。自动探测常见 Steam
  安装位置，探测不到可在设置里填路径。
- **取图**：静态图壁纸直读原图；Scene / Web / Application / 视频壁纸用同
  目录 `project.json` 的 `preview` 预览图兜底。**视频壁纸不抽帧**，只按
  预览图分析，预览可能与当前帧不一致（状态里会注明）。预览图也可能低清
  或与用户属性下的实际画面有出入，分析接受这一误差。
- **解码**：Electron `nativeImage`（PNG/JPEG/GIF/BMP/WebP）；不可用时用
  内置纯 JS PNG 解码子集兜底（非交错 8/16 位），此时 JPEG 等格式明确
  不支持并回退默认排版。
- **分析与排版**（`lib/core.cjs`）：主色、明暗、边缘复杂度、3×3 留白
  评分、粗避让区；9 个锚点候选评分选位，按区域亮度选字色，复杂画面加
  半透明底衬。排版 JSON 相对坐标 0~1，校验时结构错误拒绝、数值钳制。
- **缓存**：按图片 sha256 指纹缓存排版（`api.storage.paths.cache`），
  同一张壁纸不重复分析。
- **client 入口**（`client.mjs`）：注册歌词动画「Folia Atmosphere」，
  按排版相对坐标渲染当前行（逐字高亮）+ 下一行，布局变化平滑过渡；
  经 rpc 拉取排版并订阅 `layoutChanged` 推送。
- **回退**：非 Windows / WE 未找到 / WE 未运行 / 取图或解码失败时回退
  默认排版（底部居中白字），并在画面角落小字提示原因。

## 设置（模组面板 → 本模组展开区）

| 设置 | 说明 |
|---|---|
| 启用壁纸感知 | 关闭后停止轮询，回到默认排版 |
| Wallpaper Engine 路径 | 留空自动探测；填 `wallpaper64.exe` 完整路径或其目录 |
| 壁纸检测间隔（秒） | 2–60，默认 5 |
| 手动锁定位置 | 锁定锚点后位置不再随壁纸变化（字色/效果仍适配） |
| 适配强度 | 1 完全按壁纸排版，0 默认位置，中间插值 |

## 权限

仅 `filesystem.data`：保存设置与排版指纹缓存（`api.storage` /
`api.storage.paths`）。visualizer、settingsSections、rpc 按 Folium 契约
无需权限。main 入口为完整 Node 权限（Folium 设计如此）：本模组只用它
执行 WE 官方 CLI、读壁纸图片文件，不联网、不改写工坊文件。

## 开发

```sh
node --check index.cjs && node --check client.mjs
node --test "tests/*.test.*"   # 25 个单元测试（分析/排版/校验/缓存/PNG/WE 解析/client 纯函数）
```

`preview.png` 是原型示例图（`prototype/examples/subject-right.preview.png`，
1280×720）的适配，**不是实机截图**；提交市场前须在 Windows 实机替换。

> 状态：实验性。Windows + Wallpaper Engine 实机行为（getWallpaper 返回
> 路径形态、WE 未运行时的输出、多屏 `-monitor` 对应关系）尚未实机验证，
> 代码按官方文档与容错解析实现。反馈：he-muse-114514@muse.ai

作者：cgdn <he-muse-114514@muse.ai> · 许可证：MIT

---

# Folia Atmosphere (English)

Wallpaper-aware lyric layout (experimental Folium mod, Folium 1, Folia >= 0.7.22).

It analyzes your current Wallpaper Engine wallpaper — negative space,
brightness, and likely subject regions — and decides where lyrics should go,
which text color and shadow/stroke/backdrop to use, so lyrics never cover
the subject yet stay readable. Local CV only; no network, no API key.

## How it works

- **Main entry** (`index.cjs`, Windows): polls the official Wallpaper Engine
  CLI `wallpaper64.exe -control getWallpaper` to detect wallpaper changes
  (there is no official event subscription; a new path must appear twice in
  a row before analysis runs). Common Steam install locations are probed;
  a manual path can be set in settings.
- **Image source**: static-image wallpapers are read directly; Scene / Web /
  Application / Video wallpapers fall back to the `preview` image from the
  sibling `project.json`. **Video wallpapers are not frame-sampled** — only
  the preview is analyzed, which may differ from the current frame (the
  status line says so). Previews may also be low-resolution or differ from
  the wallpaper under current user properties.
- **Decoding**: Electron `nativeImage` (PNG/JPEG/GIF/BMP/WebP), with a
  built-in pure-JS PNG decoder subset as fallback (non-interlaced 8/16-bit);
  without nativeImage, JPEG etc. are explicitly unsupported and the mod
  falls back to the default layout.
- **Analysis & layout** (`lib/core.cjs`): dominant colors, brightness, edge
  complexity, 3×3 negative-space scoring, coarse avoid-regions; nine anchor
  candidates scored for placement, text color by region luminance, backdrop
  on busy images. Layout JSON uses relative 0–1 coordinates; validation
  rejects structural errors and clamps numeric ranges.
- **Cache**: layouts are cached by image sha256 fingerprint
  (`api.storage.paths.cache`); the same wallpaper is analyzed once.
- **Client entry** (`client.mjs`): registers the "Folia Atmosphere" lyric
  visualizer, rendering the current line (per-character highlight) plus the
  next line at the layout's relative coordinates with smooth transitions;
  pulls the layout over rpc and subscribes to `layoutChanged` pushes.
- **Fallback**: non-Windows, WE not found / not running, or image/decode
  failure all fall back to the default layout (bottom-center white text)
  with a discreet status hint in the corner.

## Settings (mods panel → expand this mod)

Enable wallpaper sensing · Wallpaper Engine path (empty = auto-detect) ·
check interval 2–60 s (default 5) · lock lyric position · adaptation
strength (1 = fully adapted, 0 = default placement, blends in between).

## Permissions

Only `filesystem.data` (settings + layout fingerprint cache via
`api.storage` / `api.storage.paths`). Visualizers, settings sections and
rpc need no permission under the Folium contract. The main entry runs with
full Node access by Folium design; this mod only runs the official WE CLI
and reads wallpaper image files — no network, no writing to workshop files.

## Development

```sh
node --check index.cjs && node --check client.mjs
node --test "tests/*.test.*"   # 25 unit tests
```

`preview.png` is adapted from a prototype example image (1280×720), **not**
a real screenshot; replace it on real Windows hardware before market
submission.

> Status: experimental. Real Windows + Wallpaper Engine behavior (the exact
> path form `getWallpaper` returns, its output when WE is not running,
> `-monitor` mapping) has not been verified on hardware; the code follows
> the official docs with tolerant parsing. Feedback:
> he-muse-114514@muse.ai

Author: cgdn <he-muse-114514@muse.ai> · License: MIT
