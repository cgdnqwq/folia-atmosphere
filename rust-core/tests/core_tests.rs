//! 镜像 tests/core.test.cjs 的覆盖面：本地 CV 分析、排版生成、校验钳制、
//! 指纹缓存、PNG 解码子集、Wallpaper Engine 路径/输出解析、防抖、设置规范化，
//! 外加 op 分发与 WASM ABI 往返。无外部文件依赖。

use folia_atmosphere_core::*;
use serde_json::{json, Value};
use std::io::Write;

// ---- 合成图工具 ----
fn make_image<F: Fn(f64, f64, usize, usize) -> [u8; 3]>(
    width: usize,
    height: usize,
    painter: F,
) -> Vec<u8> {
    let mut data = vec![0u8; width * height * 4];
    for y in 0..height {
        for x in 0..width {
            let [r, g, b] = painter(x as f64 / width as f64, y as f64 / height as f64, x, y);
            let i = (y * width + x) * 4;
            data[i] = r;
            data[i + 1] = g;
            data[i + 2] = b;
            data[i + 3] = 255;
        }
    }
    data
}

// 右侧主体：左 2/3 平静浅色，右 1/3 高饱和棋盘（模拟 prototype subject-right）
fn subject_right() -> (Vec<u8>, usize, usize) {
    (
        make_image(480, 270, |fx, _fy, x, y| {
            if fx < 0.66 {
                [200, 220, 230]
            } else if ((x >> 3) + (y >> 3)) % 2 == 0 {
                [240, 30, 30]
            } else {
                [20, 20, 220]
            }
        }),
        480,
        270,
    )
}
fn dark_calm() -> (Vec<u8>, usize, usize) {
    (make_image(320, 180, |_, _, _, _| [18, 20, 28]), 320, 180)
}
fn light_calm() -> (Vec<u8>, usize, usize) {
    (make_image(320, 180, |_, _, _, _| [235, 238, 240]), 320, 180)
}

// ---- 分析 ----
#[test]
fn analyze_dark_calm() {
    let (data, w, h) = dark_calm();
    let a = analyze_pixels(&data, w, h).unwrap();
    assert_eq!(a.brightness, "dark");
    assert!(a.mean_luminance < 0.35);
    assert_eq!(a.complexity, 0.0);
    assert_eq!(a.cells.len(), 9);
    assert_eq!(a.avoid_regions.len(), 0);
    let color = &a.dominant_colors[0].color;
    assert_eq!(color.len(), 7);
    assert!(color.starts_with('#'));
    assert!(a.dominant_colors[0].proportion > 0.9);
}

#[test]
fn analyze_subject_right_avoid_regions() {
    let (data, w, h) = subject_right();
    let a = analyze_pixels(&data, w, h).unwrap();
    assert!(!a.avoid_regions.is_empty(), "应检出避让区");
    for r in &a.avoid_regions {
        assert!(r.x >= 0.66, "避让区应在右侧: {r:?}");
    }
    let left = a.cells.iter().find(|c| c.col == 0 && c.row == 1).unwrap();
    let right = a.cells.iter().find(|c| c.col == 2 && c.row == 1).unwrap();
    assert!(left.whitespace_score > right.whitespace_score);
    assert!(a.complexity > 0.03);
}

#[test]
fn analyze_incomplete_pixels_error() {
    assert!(analyze_pixels(&[0u8; 4], 10, 10).is_err());
}

// ---- 排版 ----
#[test]
fn layout_subject_right_avoids_subject_dark_text() {
    let (data, w, h) = subject_right();
    let layout = generate_layout(&analyze_pixels(&data, w, h).unwrap()).unwrap();
    let x = layout["layout"]["x"].as_f64().unwrap();
    let width = layout["layout"]["width"].as_f64().unwrap();
    assert!(x + width <= 0.66, "歌词不应压到右侧主体: {}", layout["layout"]);
    assert_eq!(layout["typography"]["color"], "#1A1D24");
    assert!(layout["reason"]
        .as_str()
        .unwrap()
        .contains(layout["layout"]["anchor"].as_str().unwrap()));
    assert_eq!(layout["schemaVersion"], 1);
}

#[test]
fn layout_dark_white_text_bottom() {
    let (data, w, h) = dark_calm();
    let layout = generate_layout(&analyze_pixels(&data, w, h).unwrap()).unwrap();
    assert_eq!(layout["typography"]["color"], "#FFFFFF");
    assert!(layout["layout"]["anchor"]
        .as_str()
        .unwrap()
        .starts_with("bottom-"));
    assert_eq!(layout["effects"]["background"]["enabled"], false);
}

#[test]
fn layout_light_dark_text() {
    let (data, w, h) = light_calm();
    let layout = generate_layout(&analyze_pixels(&data, w, h).unwrap()).unwrap();
    assert_eq!(layout["typography"]["color"], "#1A1D24");
}

#[test]
fn default_layout_valid() {
    let layout = default_layout(None).unwrap();
    assert_eq!(layout["layout"]["anchor"], "bottom-center");
    assert_eq!(layout["typography"]["color"], "#FFFFFF");
    assert!(validate_and_normalize(Some(&layout)).is_ok());
}

// ---- 校验 ----
#[test]
fn validate_clamps_out_of_range() {
    let mut cfg = default_layout(None).unwrap();
    cfg["layout"]["x"] = json!(0.9);
    cfg["layout"]["width"] = json!(0.9);
    cfg["layout"]["y"] = json!(-1);
    cfg["layout"]["height"] = json!(2);
    cfg["typography"]["fontSizePx"] = json!(500);
    cfg["typography"]["color"] = json!("#fff");
    cfg["effects"]["shadow"]["opacity"] = json!(7);
    cfg["avoidRegions"] = json!([{"x": 0.99, "y": 0.99, "width": 0.5, "height": 0.5, "confidence": 3}]);
    let out = validate_and_normalize(Some(&cfg)).unwrap();
    let l = &out["layout"];
    assert!(l["x"].as_f64().unwrap() + l["width"].as_f64().unwrap() <= 1.0);
    assert!(l["y"].as_f64().unwrap() + l["height"].as_f64().unwrap() <= 1.0);
    assert_eq!(out["typography"]["fontSizePx"], 96);
    assert_eq!(out["typography"]["color"], "#FFFFFF");
    assert_eq!(out["effects"]["shadow"]["opacity"], 1);
    let r = &out["avoidRegions"][0];
    assert!(r["x"].as_f64().unwrap() + r["width"].as_f64().unwrap() <= 1.0);
    assert_eq!(r["confidence"], 1);
}

#[test]
fn validate_rejects_structural_errors() {
    assert!(validate_and_normalize(None).is_err());
    assert!(validate_and_normalize(Some(&Value::Null)).is_err());
    assert!(validate_and_normalize(Some(&json!({"schemaVersion": 2}))).is_err());

    let mut bad_anchor = default_layout(None).unwrap();
    bad_anchor["layout"]["anchor"] = json!("nowhere");
    let err = validate_and_normalize(Some(&bad_anchor)).unwrap_err();
    assert!(err.contains("anchor"), "{err}");

    let mut bad_color = default_layout(None).unwrap();
    bad_color["typography"]["color"] = json!("red");
    let err = validate_and_normalize(Some(&bad_color)).unwrap_err();
    assert!(err.contains("颜色"), "{err}");

    let mut bad_type = default_layout(None).unwrap();
    bad_type["layout"]["x"] = json!("left");
    assert!(validate_and_normalize(Some(&bad_type)).is_err());

    let mut no_section = default_layout(None).unwrap();
    no_section.as_object_mut().unwrap().shift_remove("effects");
    let err = validate_and_normalize(Some(&no_section)).unwrap_err();
    assert!(err.contains("effects"), "{err}");
}

// ---- 指纹与缓存 ----
#[test]
fn fingerprint_vector() {
    let fp = fingerprint_buffer(
        b"hello",
        Some(&json!(2)),
        Some(&json!(3)),
        Some(&json!("PNG")),
    );
    assert_eq!(
        fp["sha256"],
        "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
    );
    assert_eq!(
        fp["fingerprint"],
        format!("sha256:{}:2x3:5", fp["sha256"].as_str().unwrap())
    );
    assert_eq!(fp["fileSize"], 5);
}

#[test]
fn layout_cache_roundtrip_corruption_eviction() {
    let mut stored: Option<Value> = None;
    let get = |stored: &Option<Value>, key: &str| cache_get(stored.as_ref(), Some(&json!(key)));
    let put = |stored: &mut Option<Value>, key: &str, config: Value| {
        let text = cache_put(stored.as_ref(), Some(&json!(key)), Some(&config), Some(&json!(3)));
        *stored = Some(Value::String(text));
    };
    assert_eq!(get(&stored, "a"), Value::Null);
    put(&mut stored, "a", json!({"layout": {"anchor": "center"}}));
    assert_eq!(get(&stored, "a"), json!({"layout": {"anchor": "center"}}));
    stored = Some(Value::String("{broken json".into()));
    assert_eq!(get(&stored, "a"), Value::Null, "损坏缓存视为未命中");
    put(&mut stored, "b", json!({"n": 1})); // 损坏后 put 应重写
    assert_eq!(get(&stored, "b"), json!({"n": 1}));
    put(&mut stored, "c", json!({"n": 2}));
    put(&mut stored, "d", json!({"n": 3}));
    put(&mut stored, "e", json!({"n": 4}));
    assert_eq!(get(&stored, "b"), Value::Null, "超过上限淘汰最旧");
    assert_eq!(get(&stored, "e"), json!({"n": 4}));
    // 重新 put 已有键刷新 LRU 顺序
    put(&mut stored, "c", json!({"n": 22}));
    put(&mut stored, "f", json!({"n": 5}));
    assert_eq!(get(&stored, "d"), Value::Null);
    assert_eq!(get(&stored, "c"), json!({"n": 22}));
}

// ---- PNG 解码子集 ----
fn crc32(buf: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for n in 0..256u32 {
        let mut c = n;
        for _ in 0..8 {
            c = if c & 1 != 0 {
                0xedb88320 ^ (c >> 1)
            } else {
                c >> 1
            };
        }
        table[n as usize] = c;
    }
    let mut c = 0xffffffffu32;
    for &byte in buf {
        c = table[((c ^ byte as u32) & 0xff) as usize] ^ (c >> 8);
    }
    c ^ 0xffffffff
}

fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc_input = kind.to_vec();
    crc_input.extend_from_slice(data);
    out.extend_from_slice(&crc32(&crc_input).to_be_bytes());
    out
}

/// 测试用 PNG 编码器：rows 为每行原始字节（不含过滤字节），filters 逐行指定。
fn encode_png(
    width: u32,
    height: u32,
    bit_depth: u8,
    color_type: u8,
    interlace: u8,
    palette: Option<&[u8]>,
    rows: &[Vec<u8>],
    filters: Option<&[u8]>,
) -> Vec<u8> {
    let mut ihdr = vec![0u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = bit_depth;
    ihdr[9] = color_type;
    ihdr[12] = interlace;
    let bpp = rows[0].len() / width as usize;
    let mut filtered = Vec::new();
    for (y, row) in rows.iter().enumerate() {
        let filter = filters.map(|f| f[y % f.len()]).unwrap_or(0);
        filtered.push(filter);
        for i in 0..row.len() {
            let left = if i >= bpp { row[i - bpp] as i32 } else { 0 };
            let up = if y > 0 { rows[y - 1][i] as i32 } else { 0 };
            let up_left = if y > 0 && i >= bpp {
                rows[y - 1][i - bpp] as i32
            } else {
                0
            };
            let predictor = match filter {
                1 => left,
                2 => up,
                3 => (left + up) / 2,
                4 => {
                    let p = left + up - up_left;
                    let (pa, pb, pc) = ((p - left).abs(), (p - up).abs(), (p - up_left).abs());
                    if pa <= pb && pa <= pc {
                        left
                    } else if pb <= pc {
                        up
                    } else {
                        up_left
                    }
                }
                _ => 0,
            };
            filtered.push(((row[i] as i32 - predictor) & 0xff) as u8);
        }
    }
    let mut encoder =
        flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(&filtered).unwrap();
    let idat = encoder.finish().unwrap();
    let mut out = PNG_SIGNATURE.to_vec();
    out.extend(png_chunk(b"IHDR", &ihdr));
    if let Some(pal) = palette {
        out.extend(png_chunk(b"PLTE", pal));
    }
    out.extend(png_chunk(b"IDAT", &idat));
    out.extend(png_chunk(b"IEND", &[]));
    out
}

#[test]
fn decode_png_rgb_all_filters() {
    let (width, height) = (4usize, 5usize);
    let mut rows = Vec::new();
    for y in 0..height {
        let mut row = vec![0u8; width * 3];
        for x in 0..width {
            row[x * 3] = (x * 60) as u8;
            row[x * 3 + 1] = (y * 50) as u8;
            row[x * 3 + 2] = 128;
        }
        rows.push(row);
    }
    let png = encode_png(
        width as u32,
        height as u32,
        8,
        2,
        0,
        None,
        &rows,
        Some(&[0, 1, 2, 3, 4]),
    );
    assert!(is_png(&png));
    let decoded = decode_png(&png).unwrap();
    assert_eq!(decoded.width, width);
    assert_eq!(decoded.height, height);
    // 像素 (3,4): r=180 g=200 b=128
    let i = (4 * width + 3) * 4;
    assert_eq!(&decoded.data[i..i + 4], &[180, 200, 128, 255]);
}

#[test]
fn decode_png_rgba_gray_palette_16bit() {
    let rgba = encode_png(1, 1, 8, 6, 0, None, &[vec![10, 20, 30, 40]], None);
    assert_eq!(decode_png(&rgba).unwrap().data, vec![10, 20, 30, 40]);

    let gray = encode_png(2, 1, 8, 0, 0, None, &[vec![77, 200]], None);
    assert_eq!(
        decode_png(&gray).unwrap().data,
        vec![77, 77, 77, 255, 200, 200, 200, 255]
    );

    let pal = encode_png(
        2,
        1,
        8,
        3,
        0,
        Some(&[255, 0, 0, 0, 255, 0]),
        &[vec![0, 1]],
        None,
    );
    assert_eq!(
        decode_png(&pal).unwrap().data,
        vec![255, 0, 0, 255, 0, 255, 0, 255]
    );

    let deep = encode_png(
        1,
        1,
        16,
        2,
        0,
        None,
        &[vec![0xab, 0xcd, 0x12, 0x34, 0xff, 0x00]],
        None,
    );
    assert_eq!(decode_png(&deep).unwrap().data, vec![0xab, 0x12, 0xff, 255]);
}

#[test]
fn decode_png_unsupported_and_not_png() {
    let interlaced = encode_png(1, 1, 8, 2, 1, None, &[vec![1, 2, 3]], None);
    let err = decode_png(&interlaced).unwrap_err();
    assert!(err.contains("interlace"), "{err}");
    let err = decode_png(b"not a png at all").unwrap_err();
    assert!(err.contains("not-png"), "{err}");
    assert!(!is_png(&[0xff, 0xd8, 0xff]), "JPEG 不是 PNG");
}

// ---- Wallpaper Engine 纯逻辑 ----
#[test]
fn we_parse_output() {
    assert_eq!(
        parse_get_wallpaper_output(Some(&json!(
            "C:\\Steam\\steamapps\\workshop\\content\\431960\\123\\project.json\r\n"
        ))),
        json!("C:\\Steam\\steamapps\\workshop\\content\\431960\\123\\project.json")
    );
    assert_eq!(
        parse_get_wallpaper_output(Some(&json!("\"D:\\壁纸\\a b.mp4\"\n"))),
        json!("D:\\壁纸\\a b.mp4")
    );
    assert_eq!(parse_get_wallpaper_output(Some(&json!(""))), Value::Null);
    assert_eq!(
        parse_get_wallpaper_output(Some(&json!("\r\n  \n"))),
        Value::Null
    );
    assert_eq!(parse_get_wallpaper_output(Some(&Value::Null)), Value::Null);
}

#[test]
fn we_candidates_priority_and_dedup() {
    let with_exe =
        we_exe_candidates(Some(&json!("X:\\WE\\wallpaper64.exe")), Some(&json!({}))).unwrap();
    assert_eq!(with_exe[0], "X:\\WE\\wallpaper64.exe");
    let with_dir = we_exe_candidates(Some(&json!("X:\\WE")), Some(&json!({}))).unwrap();
    assert_eq!(with_dir[0], "X:\\WE\\wallpaper64.exe");
    let auto = we_exe_candidates(
        None,
        Some(&json!({"ProgramFiles(x86)": "C:\\Program Files (x86)"})),
    )
    .unwrap();
    assert!(auto
        .iter()
        .any(|p| p.ends_with("steamapps\\common\\wallpaper_engine\\wallpaper64.exe")));
    assert!(auto.iter().any(|p| p.starts_with("D:\\SteamLibrary")));
    let mut deduped = auto.clone();
    deduped.sort();
    deduped.dedup();
    assert_eq!(deduped.len(), auto.len(), "候选不重复");
}

#[test]
fn classify_and_parse_project() {
    let kind = |p: &str| {
        classify_wallpaper_path(Some(&json!(p))).unwrap()["kind"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert_eq!(kind("C:\\w\\a.JPG"), "image");
    assert_eq!(kind("C:\\w\\a.mp4"), "video");
    assert_eq!(kind("C:\\w\\project.json"), "project");
    assert_eq!(kind("C:\\w\\scene.pkg"), "scene");
    assert_eq!(kind("C:\\w\\index.html"), "web");
    assert_eq!(
        parse_project_json(Some(&json!(
            "\u{FEFF}{\"type\":\"video\",\"file\":\"a.mp4\",\"preview\":\"preview.jpg\",\"title\":\"T\"}"
        ))),
        json!({"type": "video", "file": "a.mp4", "preview": "preview.jpg", "title": "T"})
    );
    assert_eq!(parse_project_json(Some(&json!("not json"))), Value::Null);
    assert_eq!(
        parse_project_json(Some(&json!("{\"preview\":123}"))),
        json!({"type": null, "file": null, "preview": null, "title": null})
    );
}

#[test]
fn image_candidates_cases() {
    assert_eq!(
        image_candidates(Some(&json!("C:\\pics\\wall.png")), None).unwrap(),
        json!([{"path": "C:\\pics\\wall.png", "source": "file"}])
    );
    let video = image_candidates(
        Some(&json!("C:\\Steam\\workshop\\123\\movie.mp4")),
        Some(&json!({"type": "video", "file": "movie.mp4", "preview": "preview.jpg", "title": null})),
    )
    .unwrap();
    assert_eq!(video[0]["source"], "video-preview");
    assert!(video[0]["path"].as_str().unwrap().ends_with("preview.jpg"));
    let scene = image_candidates(Some(&json!("C:\\Steam\\workshop\\456\\scene.pkg")), None).unwrap();
    let scene = scene.as_array().unwrap();
    assert!(scene.len() >= 3 && scene.iter().all(|c| c["source"] == "preview"));
    assert!(scene[0]["path"].as_str().unwrap().ends_with("preview.jpg"));
}

#[test]
fn debounce_requires_consecutive() {
    let mut state = Value::Null;
    let feed = |state: &mut Value, next: &str| {
        let out = debounce_feed(Some(state), Some(&json!(2)), &json!(next));
        *state = out["state"].clone();
        (out["stable"].clone(), out["changed"].as_bool().unwrap())
    };
    assert_eq!(feed(&mut state, "A"), (Value::Null, false));
    assert_eq!(feed(&mut state, "A"), (json!("A"), true));
    assert_eq!(feed(&mut state, "A"), (json!("A"), false));
    assert_eq!(feed(&mut state, "B"), (json!("A"), false));
    assert_eq!(feed(&mut state, "A"), (json!("A"), false), "闪回旧值不触发");
    feed(&mut state, "B");
    assert_eq!(feed(&mut state, "B"), (json!("B"), true));
}

#[test]
fn normalize_settings_clamps() {
    let defaults = json!({
        "enabled": true, "wePath": "", "pollSec": 5,
        "lockPosition": "auto", "strength": 1,
    });
    assert_eq!(normalize_settings(Some(&Value::Null), None), defaults);
    let s = normalize_settings(
        Some(&json!({
            "enabled": false, "wePath": "  X:\\WE  ", "pollSec": 999,
            "lockPosition": "bogus", "strength": 2,
        })),
        None,
    );
    assert_eq!(s["enabled"], false);
    assert_eq!(s["wePath"], "X:\\WE");
    assert_eq!(s["pollSec"], 60);
    assert_eq!(s["lockPosition"], "auto");
    assert_eq!(s["strength"], 1);
    assert_eq!(
        normalize_settings(Some(&json!({"pollSec": 1})), None)["pollSec"],
        2
    );
    assert_eq!(
        normalize_settings(Some(&json!({"lockPosition": "top-left"})), None)["lockPosition"],
        "top-left"
    );
}

// ---- op 分发与 ABI ----
#[test]
fn dispatch_shapes() {
    // analyze：未取整原值 + cells 形状
    let (data, w, h) = dark_calm();
    let out = dispatch(
        "analyze",
        &json!({"width": w, "height": h, "data_b64": base64_encode(&data)}),
    )
    .unwrap();
    assert_eq!(out["brightness"], "dark");
    assert_eq!(out["width"], w);
    assert_eq!(out["cells"].as_array().unwrap().len(), 9);
    for key in [
        "col", "row", "x", "y", "width", "height", "luminance", "luminanceStd", "saturation",
        "edgeDensity", "whitespaceScore",
    ] {
        assert!(out["cells"][0].get(key).is_some(), "cells 缺 {key}");
    }
    assert!(out["dominantColors"][0]["proportion"].as_f64().unwrap() > 0.9);

    let layout = dispatch(
        "layout_from_pixels",
        &json!({"width": w, "height": h, "data_b64": base64_encode(&data)}),
    )
    .unwrap();
    assert_eq!(layout["typography"]["color"], "#FFFFFF");

    assert_eq!(dispatch("is_png", &json!({"data_b64": base64_encode(b"hello")})).unwrap(), json!(false));
    assert_eq!(
        dispatch("we_parse", &json!({"stdout": ""})).unwrap(),
        json!({"path": null})
    );
    assert_eq!(
        dispatch("cache_get", &json!({"text": null, "sha256": "a"})).unwrap(),
        Value::Null
    );
    let put = dispatch(
        "cache_put",
        &json!({"text": null, "sha256": "a", "config": {"n": 1}, "maxEntries": 64}),
    )
    .unwrap();
    assert!(put["text"].as_str().unwrap().contains("\"a\""));
    assert!(dispatch("nope", &json!({})).is_err());
    assert!(dispatch("validate", &json!({"config": null})).is_err());
    assert_eq!(
        dispatch("default_layout", &json!({})).unwrap()["layout"]["anchor"],
        "bottom-center"
    );
    assert_eq!(
        dispatch("default_layout", &json!({"reason": "自定义"})).unwrap()["reason"],
        "自定义"
    );
}

#[test]
fn abi_roundtrip() {
    let op = b"fingerprint";
    let input = json!({
        "width": 2, "height": 3, "format": "PNG",
        "data_b64": base64_encode(b"hello"),
    })
    .to_string();
    unsafe {
        let op_ptr = fa_alloc(op.len() as u32);
        std::ptr::copy_nonoverlapping(op.as_ptr(), op_ptr, op.len());
        let in_ptr = fa_alloc(input.len() as u32);
        std::ptr::copy_nonoverlapping(input.as_ptr(), in_ptr, input.len());
        let out_ptr = fa_call(op_ptr, op.len() as u32, in_ptr, input.len() as u32);
        fa_free(op_ptr, op.len() as u32);
        fa_free(in_ptr, input.len() as u32);
        let len = u32::from_le_bytes(std::slice::from_raw_parts(out_ptr, 4).try_into().unwrap())
            as usize;
        let text = String::from_utf8(
            std::slice::from_raw_parts(out_ptr.add(4), len).to_vec(),
        )
        .unwrap();
        fa_free(out_ptr, (4 + len) as u32);
        let envelope: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(envelope["ok"], true);
        assert_eq!(
            envelope["result"]["sha256"],
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        );
    }
    // 错误信封
    let op = b"validate";
    let mut cfg = default_layout(None).unwrap();
    cfg["layout"]["anchor"] = json!("nowhere");
    let input = json!({"config": cfg}).to_string();
    let input = input.as_bytes();
    unsafe {
        let out_ptr = fa_call(op.as_ptr(), op.len() as u32, input.as_ptr(), input.len() as u32);
        let len = u32::from_le_bytes(std::slice::from_raw_parts(out_ptr, 4).try_into().unwrap())
            as usize;
        let text =
            String::from_utf8(std::slice::from_raw_parts(out_ptr.add(4), len).to_vec()).unwrap();
        fa_free(out_ptr, (4 + len) as u32);
        let envelope: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(envelope["ok"], false);
        assert!(envelope["error"].as_str().unwrap().contains("effects")
            || envelope["error"].as_str().unwrap().contains("anchor"));
    }
}

#[test]
fn base64_roundtrip() {
    for data in [&b""[..], b"f", b"fo", b"foo", b"hello world", &[0u8, 255, 128, 7]] {
        assert_eq!(base64_decode(&base64_encode(data)).unwrap(), data);
    }
    assert_eq!(base64_encode(b"hello"), "aGVsbG8=");
    assert!(base64_decode("!!!").is_err());
}
