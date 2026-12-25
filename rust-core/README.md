# folia-atmosphere-core

`lib/core.cjs` 全部纯逻辑的 Rust 移植，编译为 WASM（`cdylib` + `rlib`），
数值口径、错误信息与 JSON 形状与 JS 参考实现等价：

- 像素分析 `analyzePixels`（主色/明暗/复杂度/3x3 留白/避让区）
- 排版生成 `generateLayout` / `defaultLayout`（9 锚点评分 + 对比度选字色）
- 配置校验 `validateAndNormalize`（结构错误抛错、数值越界钳制）
- PNG 解码子集 `decodePng` / `isPng`（非交错、位深 8/16、颜色类型 0/2/3/4/6）
- 指纹与布局缓存 `fingerprintBuffer` / `LayoutCache`（sha256 + JSON 文本、LRU 淘汰）
- Wallpaper Engine 纯逻辑（stdout 解析、exe 候选路径、路径分类、
  project.json 解析、取图候选；路径拼接按 Node `path.win32` 语义）
- 路径防抖 `createPathDebouncer`、设置规范化 `normalizeSettings`

依赖只有 `serde_json`（preserve_order）、`flate2`（rust_backend）、`sha2`；
base64 自行实现。

## WASM ABI（raw extern "C"，不用 wasm-bindgen）

- `fa_alloc(len) -> ptr` / `fa_free(ptr, len)`
- `fa_call(op_ptr, op_len, in_ptr, in_len) -> ptr`：op 与入参为 UTF-8
  （入参是 JSON 文本）；返回 buffer 前 4 字节为小端 u32 长度，其后是
  UTF-8 JSON 信封 `{ok:true,result}` 或 `{ok:false,error}`，
  调用方用 `fa_free(ptr, 4 + len)` 释放。

| op | 入参 | 返回 result |
|---|---|---|
| `validate` | `{config}` | 规范化后的 config |
| `default_layout` | `{reason?}` | config |
| `layout_from_pixels` | `{width,height,data_b64}`（RGBA） | layout config |
| `analyze` | `{width,height,data_b64}`（RGBA） | 分析对象（未取整原值，含 `cells[]`/`avoidRegions[]`） |
| `decode_png` | `{data_b64}` | `{width,height,format,data_b64}`（RGBA） |
| `is_png` | `{data_b64}` | bool |
| `fingerprint` | `{width,height,format,data_b64}` | `{fingerprint,sha256,fileSize,width,height,format}` |
| `cache_get` | `{text,sha256}` | value 或 null |
| `cache_put` | `{text,sha256,config,maxEntries}` | `{text}`（新的缓存文件文本） |
| `we_parse` | `{stdout}` | `{path}`（string 或 null） |
| `we_candidates` | `{configured,env}` | 路径数组 |
| `classify` | `{path}` | `{kind,ext}` |
| `parse_project` | `{text}` | 对象或 null |
| `image_candidates` | `{path,project}` | `[{path,source}]` |
| `normalize_settings` | `{raw,prev}` | settings |
| `debounce_feed` | `{state,required,next}`（state 初始传 null） | `{state,stable,changed}` |

## 构建与测试

```sh
cargo test
cargo build --release --target wasm32-unknown-unknown
cp target/wasm32-unknown-unknown/release/folia_atmosphere_core.wasm ../lib/
```
