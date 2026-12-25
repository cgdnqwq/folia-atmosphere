# 壁纸入歌（Folia Atmosphere）

自己用 Wallpaper Engine 壁纸听歌时，歌词老挡着人物脸，就写了这个模组。

它会看一眼你当前壁纸长什么样——哪边空、哪边是主体、画面亮还是暗——然后把歌词挪到不挡人的地方，字色和阴影也跟着配一下。壁纸换了，它自己重新挪。不用联网，也不用填什么 key，都是在本地算的。

Folium 模组，需要 Folia >= 0.7.22。目前还是实验版，先说在前头。

## 它是怎么干活的

- 每隔几秒问一次 WE 官方 CLI（`wallpaper64.exe -control getWallpaper`）现在放的是哪张壁纸。WE 没给事件通知，只能这么轮询。路径连着两次一样才算真换了，免得误触发。
- 静态图壁纸直接读原图；Scene、Web、视频这类，拿同目录 `project.json` 里的预览图凑合分析。视频不抽帧，所以预览和当前画面对不上时，排版可能有点偏——状态提示里会写明。
- 分析就是本地算一算：主色、明暗、哪块区域比较空、哪块大概是主体。然后在九个位置里挑一个最合适的，字色按背景亮度选，画面太花就给歌词垫一层半透明底。
- 同一张壁纸分析过就记下来（按图片指纹缓存），下次直接用，不重复算。
- 歌词渲染走 client 入口，当前行逐字高亮，带下一行。换壁纸导致位置变化时是平滑滑过去的，不会跳。
- 实在搞不定——比如没装 WE、WE 没开、图片读不出来——就老老实实回到默认样子：底部居中白字，角落小字告诉你为啥。

WE 的安装路径会自动找常见的 Steam 目录，找不到的话在设置里手动填。

## 设置

模组面板里展开本模组就能改：

| 设置 | 说明 |
|---|---|
| 启用壁纸感知 | 关掉就停止检测，歌词回默认位置 |
| Wallpaper Engine 路径 | 留空自动找；也可以填 `wallpaper64.exe` 的完整路径或它所在目录 |
| 壁纸检测间隔（秒） | 2–60，默认 5 |
| 手动锁定位置 | 锁住之后位置不再随壁纸变，字色这些还会适配 |
| 适配强度 | 1 是完全按壁纸排，0 是默认位置，中间自己调 |

## 权限

只申请了 `filesystem.data`，用来存设置和排版缓存。

有一点得说明：Folium 的 main 入口本身就是完整 Node 权限，这是框架的设计。这个模组用它只做两件事——跑 WE 官方 CLI、读壁纸图片。不联网，不改你的工坊文件。不放心的话代码都在这儿，随便看。

## 开发

核心逻辑（壁纸分析、排版生成、校验、PNG 解码、指纹缓存、WE 路径解析）
是 Rust 写的，在 `rust-core/`，编译成 `lib/folia_atmosphere_core.wasm`。
Folium 的入口本身是 JS、宿主没有原生模块接口，所以 `index.cjs` /
`client.mjs` / `lib/core.cjs` 只剩薄壳：加载 WASM、搬运数据、渲染歌词。

```sh
# 改了 Rust 核心后重新编译 WASM
cd rust-core && cargo test
cargo build --release --target wasm32-unknown-unknown
cp target/wasm32-unknown-unknown/release/folia_atmosphere_core.wasm ../lib/
cd .. && node --check index.cjs && node --check client.mjs
node --test "tests/*.test.*"   # 25 个单元测试（经 WASM 跑）
```

`preview.png` 是拿原型示例图凑的，不是实机截图，上市场前会在 Windows 实机上换掉。

> 还没在 Windows + WE 实机上完整验过：`getWallpaper` 返回的路径长什么样、WE 没开时它输出啥、多屏怎么对应，都是按官方文档写的，做了容错。碰到问题欢迎反馈：he-muse-114514@muse.ai

作者：cgdn <he-muse-114514@muse.ai> · MIT

---

# Folia Atmosphere (English)

I kept having lyrics cover the character's face on my Wallpaper Engine
wallpapers, so I made this mod.

It takes a look at your current wallpaper — where the empty space is, where
the subject sits, how bright or busy the image is — then moves the lyrics
somewhere out of the way and picks a text color and shadow that still read
well. Change the wallpaper and it redoes the layout on its own. Everything
runs locally: no network, no API key.

It's a Folium mod for Folia >= 0.7.22, and still experimental.

## How it works

- Every few seconds it asks the official WE CLI
  (`wallpaper64.exe -control getWallpaper`) what's currently showing. WE
  offers no change event, so polling it is. A new path has to show up twice
  in a row before anything happens, to avoid false triggers.
- Static-image wallpapers are read directly. Scene / Web / Video ones fall
  back to the `preview` image in the sibling `project.json`. Video isn't
  frame-sampled, so if the preview doesn't match the current frame the
  layout can be a bit off — the status hint says when that's the case.
- The analysis is plain local math: dominant colors, brightness, which
  regions are empty, which ones probably hold the subject. It scores nine
  candidate spots, picks text color from background luminance, and adds a
  translucent backdrop when the image is busy.
- Results are cached by image fingerprint, so the same wallpaper is only
  analyzed once.
- Lyrics render in the client entry: current line with per-character
  highlight, plus the next line. When a wallpaper change moves them, they
  slide over smoothly instead of jumping.
- If anything's off — no WE, WE not running, image unreadable — it falls
  back to the default look (bottom-center white text) with a small note in
  the corner explaining why.

The WE install path is auto-detected from common Steam locations; you can
also set it manually.

## Settings

Expand this mod in the mods panel:

| Setting | What it does |
|---|---|
| Enable wallpaper sensing | Off = stop checking, lyrics back to default |
| Wallpaper Engine path | Empty = auto-detect, or point it at `wallpaper64.exe` / its folder |
| Check interval (seconds) | 2–60, default 5 |
| Lock lyric position | Position stays put across wallpapers; colors still adapt |
| Adaptation strength | 1 = fully adapted, 0 = default placement, blend in between |

## Permissions

Only `filesystem.data`, for settings and the layout cache.

One honest note: Folium's main entry runs with full Node access by design.
This mod uses it for exactly two things — running the official WE CLI and
reading wallpaper image files. No network, no touching your workshop files.
The code is all here if you want to check.

## Development

The core logic (wallpaper analysis, layout generation, validation, PNG
decoding, fingerprint cache, WE path parsing) is Rust, in `rust-core/`,
compiled to `lib/folia_atmosphere_core.wasm`. Folium entries are JS and
the host has no native-module interface, so `index.cjs` / `client.mjs` /
`lib/core.cjs` are thin shells: load the WASM, move data, render lyrics.

```sh
cd rust-core && cargo test
cargo build --release --target wasm32-unknown-unknown
cp target/wasm32-unknown-unknown/release/folia_atmosphere_core.wasm ../lib/
cd .. && node --check index.cjs && node --check client.mjs
node --test "tests/*.test.*"   # 25 unit tests, through the WASM
```

`preview.png` is a stand-in from a prototype example, not a real
screenshot; it'll be replaced on real Windows hardware before market
submission.

> Not yet fully verified on real Windows + WE: the exact path form
> `getWallpaper` returns, what it prints when WE isn't running, and
> multi-monitor mapping are implemented from the official docs with
> tolerant parsing. Feedback welcome: he-muse-114514@muse.ai

Author: cgdn <he-muse-114514@muse.ai> · MIT
