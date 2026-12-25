//! Folia Atmosphere 纯函数核心的 Rust 移植，语义等价于 `lib/core.cjs`：
//! 壁纸像素分析（主色/明暗/复杂度/3x3 留白/避让区）、9 锚点排版生成、
//! 配置校验钳制、无第三方库的 PNG 解码子集、sha256 指纹与布局缓存、
//! Wallpaper Engine 路径/输出解析、路径防抖与设置规范化。
//!
//! 对外提供 raw extern "C" WASM ABI（不用 wasm-bindgen）：
//! - `fa_alloc(len) -> ptr` / `fa_free(ptr, len)`
//! - `fa_call(op_ptr, op_len, in_ptr, in_len) -> ptr`：返回 buffer 前 4 字节为
//!   小端 u32 长度，其后是 UTF-8 JSON 信封 `{ok:true,result}` 或
//!   `{ok:false,error}`；调用方用 `fa_free(ptr, 4 + len)` 释放。

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::Read;

// ---------------------------------------------------------------- JS 语义小工具
// core.cjs 的数值/字符串口径是 JS 的，这里逐项对齐，避免移植后悄悄漂移。

pub fn clamp(v: f64, lo: f64, hi: f64) -> f64 {
    // Math.max(lo, Math.min(hi, v))
    lo.max(hi.min(v))
}
pub fn clamp01(v: f64) -> f64 {
    clamp(v, 0.0, 1.0)
}

/// Math.round：半数向 +∞ 取整（不是 Rust 的远离零）。
pub fn js_math_round(v: f64) -> f64 {
    if !v.is_finite() || v == 0.0 {
        return v;
    }
    let f = v.floor();
    let d = v - f;
    let r = if d < 0.5 { f } else { f + 1.0 };
    if r == 0.0 {
        0.0 // JS 的 -0 在 JSON 里也是 0
    } else {
        r
    }
}

/// core.cjs 的 round(v, digits) = Math.round(v * 10^digits) / 10^digits。
pub fn round(v: f64, digits: i32) -> f64 {
    let f = 10f64.powi(digits);
    js_math_round(v * f) / f
}

/// Number.prototype.toFixed(2)（本核心只对 0..=1 量级的非负数用）。
/// 按 f64 的精确二进制值做十进制半数进位，与 JS 一致。
pub fn to_fixed_2(v: f64) -> String {
    if !v.is_finite() {
        return format!("{v}");
    }
    // v = m * 2^e（m 为 53 位整数），精确计算 round(v * 100)（半数进位）。
    let bits = v.to_bits();
    let sign = if bits >> 63 == 1 { "-" } else { "" };
    let exp = ((bits >> 52) & 0x7ff) as i64;
    let frac = bits & ((1u64 << 52) - 1);
    let (m, e) = if exp == 0 {
        (frac as u128, -1074i64)
    } else {
        ((frac | (1u64 << 52)) as u128, exp - 1075)
    };
    // scaled = m * 100 * 2^e，四舍五入到整数
    let num = m * 100;
    let scaled: u128 = if e >= 0 {
        num << (e as u32)
    } else {
        let shift = (-e) as u32;
        if shift >= 128 {
            0
        } else {
            let q = num >> shift;
            let rem = num - (q << shift);
            let half = 1u128 << (shift - 1);
            if rem >= half {
                q + 1
            } else {
                q
            }
        }
    };
    format!("{sign}{}.{:02}", scaled / 100, scaled % 100)
}

pub fn hex_of(r: f64, g: f64, b: f64) -> String {
    let c = |v: f64| clamp(js_math_round(v), 0.0, 255.0) as u8;
    format!("#{:02X}{:02X}{:02X}", c(r), c(g), c(b))
}

/// RGB(0..1) -> [h,s,v]，与 Python colorsys.rgb_to_hsv / core.cjs 同口径。
pub fn rgb_to_hsv(r: f64, g: f64, b: f64) -> [f64; 3] {
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let v = max;
    if max == min {
        return [0.0, 0.0, v];
    }
    let s = (max - min) / max;
    let rc = (max - r) / (max - min);
    let gc = (max - g) / (max - min);
    let bc = (max - b) / (max - min);
    let mut h = if r == max {
        bc - gc
    } else if g == max {
        2.0 + rc - bc
    } else {
        4.0 + gc - rc
    };
    h = ((h / 6.0) % 1.0 + 1.0) % 1.0;
    [h, s, v]
}

/// HSV -> RGB(0..1)，与 Python colorsys.hsv_to_rgb / core.cjs 同口径。
pub fn hsv_to_rgb(h: f64, s: f64, v: f64) -> [f64; 3] {
    if s == 0.0 {
        return [v, v, v];
    }
    let i = ((h * 6.0).floor() as i64).rem_euclid(6);
    let f = h * 6.0 - (h * 6.0).floor();
    let p = v * (1.0 - s);
    let q = v * (1.0 - s * f);
    let t = v * (1.0 - s * (1.0 - f));
    match i {
        0 => [v, t, p],
        1 => [q, v, p],
        2 => [p, v, t],
        3 => [p, q, v],
        4 => [t, p, v],
        _ => [v, p, q],
    }
}

/// JS String.prototype.trim 的空白集合（含 U+FEFF，Rust 的 is_whitespace 不含）。
fn is_js_space(c: char) -> bool {
    matches!(c,
        '\t' | '\n' | '\u{000B}' | '\u{000C}' | '\r' | ' ' | '\u{00A0}' | '\u{1680}'
        | '\u{2000}'..='\u{200A}' | '\u{2028}' | '\u{2029}' | '\u{202F}' | '\u{205F}'
        | '\u{3000}' | '\u{FEFF}')
}
pub fn js_trim(s: &str) -> &str {
    s.trim_matches(is_js_space)
}

/// JS typeof（入参为 None 表示 undefined）。
fn js_typeof(v: Option<&Value>) -> &'static str {
    match v {
        None => "undefined",
        Some(Value::Null) | Some(Value::Array(_)) | Some(Value::Object(_)) => "object",
        Some(Value::Bool(_)) => "boolean",
        Some(Value::Number(_)) => "number",
        Some(Value::String(_)) => "string",
    }
}

/// JS 真值判断。
fn js_truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => {
            let f = n.as_f64().unwrap_or(0.0);
            f != 0.0 && !f.is_nan()
        }
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(_)) | Some(Value::Object(_)) => true,
    }
}

/// JS Number.prototype.toString（十进制/指数阈值与 JS 一致）。
fn js_num_to_string(v: f64) -> String {
    if v.is_nan() {
        return "NaN".into();
    }
    if v.is_infinite() {
        return if v > 0.0 { "Infinity" } else { "-Infinity" }.into();
    }
    if v == 0.0 {
        return "0".into();
    }
    let a = v.abs();
    if (1e-6..1e21).contains(&a) {
        // Rust 的 Display 给最短往返十进制，与 JS 同为最短表示
        format!("{v}")
    } else {
        // Rust {:e} 形如 1e21 / 1.5e-7；JS 是 1e+21 / 1.5e-7
        let s = format!("{v:e}");
        match s.split_once('e') {
            Some((mant, exp)) if !exp.starts_with('-') => format!("{mant}e+{exp}"),
            _ => s,
        }
    }
}

/// JS String(value)（None 表示 undefined）。
fn js_to_string(v: Option<&Value>) -> String {
    match v {
        None => "undefined".into(),
        Some(Value::Null) => "null".into(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => js_num_to_string(n.as_f64().unwrap_or(f64::NAN)),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| match item {
                Value::Null => String::new(),
                other => js_to_string(Some(other)),
            })
            .collect::<Vec<_>>()
            .join(","),
        Some(Value::Object(_)) => "[object Object]".into(),
    }
}

/// JS Number(value)（None 表示 undefined -> NaN）。
fn js_to_number(v: Option<&Value>) -> f64 {
    match v {
        None => f64::NAN,
        Some(Value::Null) => 0.0,
        Some(Value::Bool(b)) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(s)) => js_string_to_number(s),
        Some(Value::Array(_)) => js_string_to_number(&js_to_string(v)),
        Some(Value::Object(_)) => f64::NAN,
    }
}

fn js_string_to_number(s: &str) -> f64 {
    let t = js_trim(s);
    if t.is_empty() {
        return 0.0;
    }
    // 0x/0b/0o 前缀不允许带符号（Number("-0x10") 是 NaN）
    for (prefix, radix) in [("0x", 16), ("0X", 16), ("0b", 2), ("0B", 2), ("0o", 8), ("0O", 8)] {
        if let Some(rest) = t.strip_prefix(prefix) {
            if rest.is_empty() {
                return f64::NAN;
            }
            return i128::from_str_radix(rest, radix)
                .map(|n| n as f64)
                .unwrap_or(f64::NAN);
        }
    }
    match t {
        "Infinity" | "+Infinity" => return f64::INFINITY,
        "-Infinity" => return f64::NEG_INFINITY,
        _ => {}
    }
    // 只接受 JS 十进制字面量形状，避免 Rust parse 放行 "inf" 之类
    let bytes = t.as_bytes();
    let mut i = 0;
    if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
        i += 1;
    }
    let mut digits = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
        digits += 1;
    }
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
            digits += 1;
        }
    }
    if digits == 0 {
        return f64::NAN;
    }
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        i += 1;
        if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
            i += 1;
        }
        let mut exp_digits = 0;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
            exp_digits += 1;
        }
        if exp_digits == 0 {
            return f64::NAN;
        }
    }
    if i != bytes.len() {
        return f64::NAN;
    }
    t.parse::<f64>().unwrap_or(f64::NAN)
}

/// 是否为 JS 的数组下标键（0 <= n < 2^32-1 的规范十进制写法），
/// 这类键在 JS 对象里排在最前并按数值升序。
fn js_array_index(key: &str) -> Option<u32> {
    if key.is_empty() || key.len() > 10 {
        return None;
    }
    if key.len() > 1 && key.starts_with('0') {
        return None;
    }
    if !key.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: u64 = key.parse().ok()?;
    if n < 0xFFFF_FFFF {
        Some(n as u32)
    } else {
        None
    }
}

/// 把 Value 规范化成 JS 里 JSON.parse / JSON.stringify 的形状：
/// 整数值浮点变整数、-0 变 0、超出安全整数范围的整数按 f64 舍入、
/// 对象键按 JS 顺序（数组下标键在前升序，其余保持插入序）。
pub fn normalize_js_value(v: &Value) -> Value {
    match v {
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                if i.unsigned_abs() <= 9_007_199_254_740_991 {
                    return Value::from(i);
                }
            }
            if let Some(u) = n.as_u64() {
                if u <= 9_007_199_254_740_991 {
                    return Value::from(u);
                }
            }
            let f = n.as_f64().unwrap_or(0.0);
            if f == 0.0 {
                Value::from(0)
            } else if f.fract() == 0.0 && f.abs() < 9.223_372_036_854_776e18 {
                Value::from(f as i64)
            } else {
                Value::Number(serde_json::Number::from_f64(f).unwrap_or_else(|| 0.into()))
            }
        }
        Value::Array(items) => Value::Array(items.iter().map(normalize_js_value).collect()),
        Value::Object(map) => {
            let mut indexed: Vec<(u32, &String, &Value)> = Vec::new();
            let mut rest: Vec<(&String, &Value)> = Vec::new();
            for (k, val) in map {
                match js_array_index(k) {
                    Some(idx) => indexed.push((idx, k, val)),
                    None => rest.push((k, val)),
                }
            }
            indexed.sort_by_key(|(idx, _, _)| *idx);
            let mut out = Map::new();
            for (_, k, val) in indexed {
                out.insert(k.clone(), normalize_js_value(val));
            }
            for (k, val) in rest {
                out.insert(k.clone(), normalize_js_value(val));
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

fn js_escape_string(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000C}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// JSON.stringify(value) 或 JSON.stringify(value, null, 2)（pretty=true）。
/// 调用方应先 normalize_js_value，这里再兜底处理数字形状。
pub fn js_stringify(v: &Value, pretty: bool) -> String {
    fn write(v: &Value, pretty: bool, depth: usize, out: &mut String) {
        match v {
            Value::Null => out.push_str("null"),
            Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Value::Number(n) => {
                if let Some(i) = n.as_i64() {
                    if i.unsigned_abs() <= 9_007_199_254_740_991 {
                        out.push_str(&i.to_string());
                        return;
                    }
                }
                if let Some(u) = n.as_u64() {
                    if u <= 9_007_199_254_740_991 {
                        out.push_str(&u.to_string());
                        return;
                    }
                }
                out.push_str(&js_num_to_string(n.as_f64().unwrap_or(f64::NAN)));
            }
            Value::String(s) => js_escape_string(s, out),
            Value::Array(items) => {
                if items.is_empty() {
                    out.push_str("[]");
                    return;
                }
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    if pretty {
                        out.push('\n');
                        out.push_str(&"  ".repeat(depth + 1));
                    }
                    write(item, pretty, depth + 1, out);
                }
                if pretty {
                    out.push('\n');
                    out.push_str(&"  ".repeat(depth));
                }
                out.push(']');
            }
            Value::Object(map) => {
                // 键序按 JS 规则（normalize 已排过，这里再保证一次）
                let normalized = normalize_js_value(v);
                let map = normalized.as_object().unwrap_or(map);
                if map.is_empty() {
                    out.push_str("{}");
                    return;
                }
                out.push('{');
                for (i, (k, val)) in map.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    if pretty {
                        out.push('\n');
                        out.push_str(&"  ".repeat(depth + 1));
                    }
                    js_escape_string(k, out);
                    out.push(':');
                    if pretty {
                        out.push(' ');
                    }
                    write(val, pretty, depth + 1, out);
                }
                if pretty {
                    out.push('\n');
                    out.push_str(&"  ".repeat(depth));
                }
                out.push('}');
            }
        }
    }
    let mut out = String::new();
    write(v, pretty, 0, &mut out);
    out
}

fn fv(v: f64) -> Value {
    // 有限性由各调用点保证；兜底 0 避免 panic
    Value::Number(serde_json::Number::from_f64(v).unwrap_or_else(|| 0.into()))
}

fn get<'a>(obj: Option<&'a Value>, key: &str) -> Option<&'a Value> {
    obj.and_then(|v| v.as_object()).and_then(|m| m.get(key))
}

/// `a ?? b`：a 缺失或为 null 时取 b。
fn coalesce<'a>(v: Option<&'a Value>, default: &'a Value) -> &'a Value {
    match v {
        Some(val) if !val.is_null() => val,
        _ => default,
    }
}

// ---------------------------------------------------------------- validation
// 移植 validation.py：结构性错误抛错，数值越界钳制。坐标一律相对 0~1。

pub const ANCHORS: [&str; 9] = [
    "bottom-center",
    "bottom-left",
    "bottom-right",
    "top-center",
    "top-left",
    "top-right",
    "left-middle",
    "right-middle",
    "center",
];
pub const ALIGNMENTS: [&str; 3] = ["left", "center", "right"];

fn num(value: Option<&Value>, field: &str) -> Result<f64, String> {
    match value {
        Some(Value::Number(n)) => {
            let f = n.as_f64().unwrap_or(f64::NAN);
            if f.is_finite() {
                Ok(f)
            } else {
                Err(format!("{field} 必须是有限数字，得到 number"))
            }
        }
        other => Err(format!(
            "{field} 必须是有限数字，得到 {}",
            js_typeof(other)
        )),
    }
}
fn clamp_num(value: Option<&Value>, lo: f64, hi: f64, field: &str) -> Result<f64, String> {
    Ok(clamp(num(value, field)?, lo, hi))
}

fn color(value: &Value, field: &str) -> Result<String, String> {
    let ok = match value {
        Value::String(s) => {
            let t = js_trim(s);
            let hex = t.strip_prefix('#');
            matches!(hex, Some(h) if (h.len() == 3 || h.len() == 6)
                && h.bytes().all(|b| b.is_ascii_hexdigit()))
        }
        _ => false,
    };
    if !ok {
        return Err(format!(
            "{field} 颜色格式非法（需 #RGB 或 #RRGGBB）: {}",
            js_stringify(&normalize_js_value(value), false)
        ));
    }
    let mut v = js_trim(value.as_str().unwrap()).to_uppercase();
    if v.len() == 4 {
        let mut expanded = String::from("#");
        for c in v[1..].chars() {
            expanded.push(c);
            expanded.push(c);
        }
        v = expanded;
    }
    Ok(v)
}

fn rect(obj: Option<&Value>, field: &str) -> Result<Map<String, Value>, String> {
    let map = match obj {
        Some(Value::Object(m)) => m,
        _ => return Err(format!("{field} 必须是对象")),
    };
    for k in ["x", "y", "width", "height"] {
        if !map.contains_key(k) {
            return Err(format!("{field} 缺少 {k}"));
        }
    }
    let mut x = clamp_num(map.get("x"), 0.0, 0.95, &format!("{field}.x"))?;
    let mut y = clamp_num(map.get("y"), 0.0, 0.95, &format!("{field}.y"))?;
    let mut w = clamp_num(map.get("width"), 0.05, 1.0, &format!("{field}.width"))?;
    let mut h = clamp_num(map.get("height"), 0.05, 1.0, &format!("{field}.height"))?;
    if x + w > 1.0 {
        w = 1.0 - x;
        if w < 0.05 {
            w = 0.05;
            x = 0.95;
        }
    }
    if y + h > 1.0 {
        h = 1.0 - y;
        if h < 0.05 {
            h = 0.05;
            y = 0.95;
        }
    }
    let mut out = map.clone();
    out.insert("x".into(), fv(round(x, 4)));
    out.insert("y".into(), fv(round(y, 4)));
    out.insert("width".into(), fv(round(w, 4)));
    out.insert("height".into(), fv(round(h, 4)));
    Ok(out)
}

fn effect(obj: Option<&Value>, field: &str, default_color: &str) -> Result<Value, String> {
    // obj == null（缺失或 null）时按 {} 处理
    let empty = Map::new();
    let map = match obj {
        None | Some(Value::Null) => &empty,
        Some(Value::Object(m)) => m,
        _ => return Err(format!("{field} 必须是对象")),
    };
    let mut out = map.clone();
    let enabled = match map.get("enabled") {
        Some(v) if !v.is_null() => js_truthy(Some(v)),
        _ => false,
    };
    out.insert("enabled".into(), Value::Bool(enabled));
    let default_color_v = Value::String(default_color.into());
    out.insert(
        "color".into(),
        Value::String(color(
            coalesce(map.get("color"), &default_color_v),
            &format!("{field}.color"),
        )?),
    );
    let zero = Value::from(0);
    out.insert(
        "opacity".into(),
        fv(round(
            clamp_num(
                Some(coalesce(map.get("opacity"), &zero)),
                0.0,
                1.0,
                &format!("{field}.opacity"),
            )?,
            4,
        )),
    );
    if map.contains_key("blur") {
        out.insert(
            "blur".into(),
            fv(round(
                clamp_num(map.get("blur"), 0.0, 64.0, &format!("{field}.blur"))?,
                2,
            )),
        );
    }
    for k in ["offsetX", "offsetY"] {
        if map.contains_key(k) {
            out.insert(
                k.into(),
                fv(round(
                    clamp_num(map.get(k), -32.0, 32.0, &format!("{field}.{k}"))?,
                    2,
                )),
            );
        }
    }
    if map.contains_key("width") {
        out.insert(
            "width".into(),
            fv(round(
                clamp_num(map.get("width"), 0.0, 16.0, &format!("{field}.width"))?,
                2,
            )),
        );
    }
    if map.contains_key("radius") {
        out.insert(
            "radius".into(),
            fv(round(
                clamp_num(map.get("radius"), 0.0, 64.0, &format!("{field}.radius"))?,
                2,
            )),
        );
    }
    Ok(Value::Object(out))
}

pub fn validate_and_normalize(config: Option<&Value>) -> Result<Value, String> {
    let cfg_map = match config {
        Some(Value::Object(m)) => m.clone(),
        _ => return Err("配置顶层必须是对象".into()),
    };
    let mut cfg = cfg_map;
    let one = Value::from(1);
    let version = coalesce(cfg.get("schemaVersion"), &one).clone();
    if version.as_f64() != Some(1.0) {
        return Err(format!(
            "不支持的 schemaVersion: {}",
            js_stringify(&normalize_js_value(&version), false)
        ));
    }
    cfg.insert("schemaVersion".into(), Value::from(1));
    for section in ["layout", "typography", "effects"] {
        match cfg.get(section) {
            Some(Value::Object(_)) => {}
            _ => return Err(format!("缺少或非法的 {section} section")),
        }
    }

    let mut layout = rect(cfg.get("layout"), "layout")?;
    let anchor_default = Value::String("bottom-center".into());
    let anchor = coalesce(layout.get("anchor"), &anchor_default).clone();
    if !matches!(&anchor, Value::String(s) if ANCHORS.contains(&s.as_str())) {
        return Err(format!(
            "未知 anchor: {}",
            js_stringify(&normalize_js_value(&anchor), false)
        ));
    }
    let alignment_default = Value::String("center".into());
    let alignment = coalesce(layout.get("alignment"), &alignment_default).clone();
    if !matches!(&alignment, Value::String(s) if ALIGNMENTS.contains(&s.as_str())) {
        return Err(format!(
            "未知 alignment: {}",
            js_stringify(&normalize_js_value(&alignment), false)
        ));
    }
    layout.insert("anchor".into(), anchor);
    layout.insert("alignment".into(), alignment);
    let two = Value::from(2);
    let max_lines = clamp_num(
        Some(coalesce(layout.get("maxLines"), &two)),
        1.0,
        5.0,
        "layout.maxLines",
    )?
    .trunc();
    layout.insert("maxLines".into(), fv(max_lines));
    let safe_default = fv(0.03);
    let safe_margin = round(
        clamp_num(
            Some(coalesce(layout.get("safeMargin"), &safe_default)),
            0.0,
            0.2,
            "layout.safeMargin",
        )?,
        4,
    );
    layout.insert("safeMargin".into(), fv(safe_margin));
    cfg.insert("layout".into(), Value::Object(layout));

    let mut typo = cfg
        .get("typography")
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_default();
    let family_default = Value::String("sans-serif".into());
    let family = coalesce(typo.get("fontFamily"), &family_default).clone();
    let family_trimmed = match &family {
        Value::String(s) if !js_trim(s).is_empty() => js_trim(s).to_string(),
        _ => return Err("typography.fontFamily 必须是非空字符串".into()),
    };
    typo.insert("fontFamily".into(), Value::String(family_trimmed));
    // fontSizePx 以 1080p 高度为基准，渲染端按实际高度等比缩放
    let d36 = Value::from(36);
    typo.insert(
        "fontSizePx".into(),
        fv(round(
            clamp_num(
                Some(coalesce(typo.get("fontSizePx"), &d36)),
                12.0,
                96.0,
                "typography.fontSizePx",
            )?,
            2,
        )),
    );
    let d600 = Value::from(600);
    let weight = clamp_num(
        Some(coalesce(typo.get("fontWeight"), &d600)),
        100.0,
        900.0,
        "typography.fontWeight",
    )?
    .trunc();
    typo.insert(
        "fontWeight".into(),
        fv(js_math_round(weight / 100.0) * 100.0),
    );
    let white = Value::String("#FFFFFF".into());
    typo.insert(
        "color".into(),
        Value::String(color(
            coalesce(typo.get("color"), &white),
            "typography.color",
        )?),
    );
    if typo.contains_key("accentColor") {
        let accent = typo.get("accentColor").cloned().unwrap_or(Value::Null);
        typo.insert(
            "accentColor".into(),
            Value::String(color(&accent, "typography.accentColor")?),
        );
    }
    let d135 = fv(1.35);
    typo.insert(
        "lineHeight".into(),
        fv(round(
            clamp_num(
                Some(coalesce(typo.get("lineHeight"), &d135)),
                1.0,
                2.5,
                "typography.lineHeight",
            )?,
            3,
        )),
    );
    let zero = Value::from(0);
    typo.insert(
        "letterSpacing".into(),
        fv(round(
            clamp_num(
                Some(coalesce(typo.get("letterSpacing"), &zero)),
                -2.0,
                10.0,
                "typography.letterSpacing",
            )?,
            2,
        )),
    );
    cfg.insert("typography".into(), Value::Object(typo));

    let mut effects = cfg
        .get("effects")
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_default();
    let shadow = effect(effects.get("shadow"), "effects.shadow", "#000000")?;
    let stroke = effect(effects.get("stroke"), "effects.stroke", "#000000")?;
    let background = effect(effects.get("background"), "effects.background", "#000000")?;
    effects.insert("shadow".into(), shadow);
    effects.insert("stroke".into(), stroke);
    effects.insert("background".into(), background);
    cfg.insert("effects".into(), Value::Object(effects));

    let empty_arr = Value::Array(vec![]);
    let avoid = coalesce(cfg.get("avoidRegions"), &empty_arr).clone();
    let avoid_items = match &avoid {
        Value::Array(items) => items.clone(),
        _ => return Err("avoidRegions 必须是数组".into()),
    };
    let mut avoid_out = Vec::new();
    for (i, region) in avoid_items.iter().enumerate() {
        let mut r = rect(Some(region), &format!("avoidRegions[{i}]"))?;
        let d05 = fv(0.5);
        let confidence = round(
            clamp_num(
                Some(coalesce(r.get("confidence"), &d05)),
                0.0,
                1.0,
                &format!("avoidRegions[{i}].confidence"),
            )?,
            3,
        );
        r.insert("confidence".into(), fv(confidence));
        let empty_str = Value::String(String::new());
        let reason = coalesce(r.get("reason"), &empty_str).clone();
        if !matches!(reason, Value::String(_)) {
            return Err(format!("avoidRegions[{i}].reason 必须是字符串"));
        }
        r.insert("reason".into(), reason);
        avoid_out.push(Value::Object(r));
    }
    cfg.insert("avoidRegions".into(), Value::Array(avoid_out));

    let empty_str = Value::String(String::new());
    let reason = coalesce(cfg.get("reason"), &empty_str).clone();
    if !matches!(reason, Value::String(_)) {
        return Err("reason 必须是字符串".into());
    }
    cfg.insert("reason".into(), reason);
    if let Some(meta) = cfg.get("meta") {
        if !matches!(meta, Value::Object(_)) {
            return Err("meta 必须是对象".into());
        }
    }
    Ok(normalize_js_value(&Value::Object(cfg)))
}

// ---------------------------------------------------------------- analysis
// 移植 analysis.py。输入 RGBA 像素（alpha 忽略，与 PIL convert('RGB') 一致），
// 内部盒式降采样到宽 <=320 后统计。

pub const ANALYSIS_WIDTH: usize = 320;
pub const GRID_COLS: usize = 3;
pub const GRID_ROWS: usize = 3;
pub const EDGE_THRESHOLD: f64 = 24.0; // 灰度差阈值（0~255）

/// 盒式降采样。width <= target 时原样返回（与 core.cjs 一致，
/// 包括 data 比 width*height*4 更长时多出的尾巴）。
pub fn downscale_rgba(
    data: &[u8],
    width: usize,
    height: usize,
    target_width: usize,
) -> (Vec<u8>, usize, usize) {
    if width <= target_width {
        return (data.to_vec(), width, height);
    }
    let w = target_width;
    let h = (js_math_round(height as f64 * target_width as f64 / width as f64) as usize).max(1);
    let mut out = vec![0u8; w * h * 4];
    for y in 0..h {
        let y0 = (y as f64 * height as f64 / h as f64).floor() as usize;
        let y1 = (((y + 1) as f64 * height as f64 / h as f64).floor() as usize).max(y0 + 1);
        for x in 0..w {
            let x0 = (x as f64 * width as f64 / w as f64).floor() as usize;
            let x1 = (((x + 1) as f64 * width as f64 / w as f64).floor() as usize).max(x0 + 1);
            let (mut r, mut g, mut b, mut n) = (0u64, 0u64, 0u64, 0u64);
            for yy in y0..y1 {
                let mut i = (yy * width + x0) * 4;
                for _xx in x0..x1 {
                    r += data[i] as u64;
                    g += data[i + 1] as u64;
                    b += data[i + 2] as u64;
                    n += 1;
                    i += 4;
                }
            }
            let o = (y * w + x) * 4;
            // Uint8ClampedArray 赋值：四舍六入五成双
            let avg = |sum: u64| {
                clamp((sum as f64 / n as f64).round_ties_even(), 0.0, 255.0) as u8
            };
            out[o] = avg(r);
            out[o + 1] = avg(g);
            out[o + 2] = avg(b);
            out[o + 3] = 255;
        }
    }
    (out, w, h)
}

#[derive(Debug, Clone)]
pub struct DominantColor {
    pub color: String,
    pub proportion: f64,
}

fn dominant_colors(small: &[u8], width: usize, height: usize, top: usize) -> Vec<DominantColor> {
    // 32 级量化直方图取主色（原型在宽<=160 的图上做）
    let (img, _w, _h) = downscale_rgba(small, width, height, 160);
    let mut buckets: Vec<[u64; 4]> = Vec::new(); // 插入序，与 JS Map 一致
    let mut index: HashMap<(u8, u8, u8), usize> = HashMap::new();
    let mut total = 0u64;
    let mut i = 0;
    while i < img.len() {
        // 与 JS 一致：尾巴不足 4 字节时缺失通道按 undefined >> 5 = 0 计
        let (r, g, b) = (
            img[i],
            img.get(i + 1).copied().unwrap_or(0),
            img.get(i + 2).copied().unwrap_or(0),
        );
        let key = (r >> 5, g >> 5, b >> 5);
        let idx = *index.entry(key).or_insert_with(|| {
            buckets.push([0, 0, 0, 0]);
            buckets.len() - 1
        });
        let acc = &mut buckets[idx];
        acc[0] += r as u64;
        acc[1] += g as u64;
        acc[2] += b as u64;
        acc[3] += 1;
        total += 1;
        i += 4;
    }
    // JS Array.sort 稳定排序：同计数保持插入序
    buckets.sort_by(|a, b| b[3].cmp(&a[3]));
    buckets
        .iter()
        .take(top)
        .map(|a| DominantColor {
            color: hex_of(
                a[0] as f64 / a[3] as f64,
                a[1] as f64 / a[3] as f64,
                a[2] as f64 / a[3] as f64,
            ),
            proportion: round(a[3] as f64 / total as f64, 4),
        })
        .collect()
}

#[derive(Debug, Clone)]
pub struct Cell {
    pub col: usize,
    pub row: usize,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub luminance: f64,
    pub luminance_std: f64,
    pub saturation: f64,
    pub edge_density: f64,
    pub whitespace_score: f64,
}

#[derive(Debug, Clone)]
pub struct AvoidRegion {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub confidence: f64,
    pub reason: String,
}

impl AvoidRegion {
    fn to_value(&self) -> Value {
        json!({
            "x": self.x, "y": self.y, "width": self.width, "height": self.height,
            "confidence": self.confidence, "reason": self.reason,
        })
    }
}

fn avoid_regions(cells: &[Cell]) -> Vec<AvoidRegion> {
    // 高复杂度或高饱和+有边缘的格子视为疑似主体，水平相邻合并
    let mut flagged: HashMap<(usize, usize), f64> = HashMap::new();
    for c in cells {
        let score = (c.edge_density * 4.0).min(1.0).max(if c.edge_density > 0.03 {
            c.saturation
        } else {
            0.0
        });
        if c.edge_density > 0.08 || (c.saturation > 0.55 && c.edge_density > 0.03) {
            flagged.insert((c.row, c.col), clamp01(0.4 + 0.6 * score));
        }
    }
    let mut regions = Vec::new();
    for row in 0..GRID_ROWS {
        let mut col = 0;
        while col < GRID_COLS {
            if !flagged.contains_key(&(row, col)) {
                col += 1;
                continue;
            }
            let start = col;
            let mut confs = Vec::new();
            while col < GRID_COLS {
                match flagged.get(&(row, col)) {
                    Some(conf) => {
                        confs.push(*conf);
                        col += 1;
                    }
                    None => break,
                }
            }
            regions.push(AvoidRegion {
                x: round(start as f64 / GRID_COLS as f64, 4),
                y: round(row as f64 / GRID_ROWS as f64, 4),
                width: round((col - start) as f64 / GRID_COLS as f64, 4),
                height: round(1.0 / GRID_ROWS as f64, 4),
                confidence: round(confs.iter().sum::<f64>() / confs.len() as f64, 3),
                reason: "高复杂度/高饱和区域，疑似主体，歌词应避让".into(),
            });
        }
    }
    regions
}

#[derive(Debug, Clone)]
pub struct Analysis {
    pub width: usize,
    pub height: usize,
    pub dominant_colors: Vec<DominantColor>,
    pub mean_luminance: f64,
    pub luminance_std: f64,
    pub brightness: String,
    pub mean_saturation: f64,
    pub complexity: f64,
    pub cells: Vec<Cell>,
    pub avoid_regions: Vec<AvoidRegion>,
    // regionStats 用的降采样灰度图
    gray: Vec<f64>,
    small_width: usize,
    small_height: usize,
}

impl Analysis {
    /// 任意相对矩形内的平均亮度与亮度标准差（原型 region_stats，灰度口径）。
    pub fn region_stats(&self, x: f64, y: f64, rw: f64, rh: f64) -> (f64, f64) {
        let (w, h) = (self.small_width, self.small_height);
        let x0 = (x * w as f64).floor() as i64;
        let y0 = (y * h as f64).floor() as i64;
        let x1 = ((x + rw) * w as f64)
            .floor()
            .max((x0 + 1) as f64)
            .min(w as f64) as i64;
        let y1 = ((y + rh) * h as f64)
            .floor()
            .max((y0 + 1) as f64)
            .min(h as f64) as i64;
        let mut sum = 0.0;
        let mut cnt = 0u64;
        for yy in y0..y1 {
            for xx in x0..x1 {
                sum += self.gray[(yy as usize) * w + xx as usize] / 255.0;
                cnt += 1;
            }
        }
        let mean = sum / cnt as f64;
        let mut var_sum = 0.0;
        for yy in y0..y1 {
            for xx in x0..x1 {
                let d = self.gray[(yy as usize) * w + xx as usize] / 255.0 - mean;
                var_sum += d * d;
            }
        }
        (mean, (var_sum / cnt as f64).sqrt())
    }

    /// analyze op 的返回形状（未取整原值；cells 而非 toJSON 的 grid）。
    pub fn to_value(&self) -> Value {
        json!({
            "dominantColors": self.dominant_colors.iter().map(|d| json!({
                "color": d.color, "proportion": d.proportion,
            })).collect::<Vec<_>>(),
            "meanLuminance": self.mean_luminance,
            "luminanceStd": self.luminance_std,
            "brightness": self.brightness,
            "meanSaturation": self.mean_saturation,
            "complexity": self.complexity,
            "cells": self.cells.iter().map(|c| json!({
                "col": c.col, "row": c.row,
                "x": c.x, "y": c.y, "width": c.width, "height": c.height,
                "luminance": c.luminance, "luminanceStd": c.luminance_std,
                "saturation": c.saturation, "edgeDensity": c.edge_density,
                "whitespaceScore": c.whitespace_score,
            })).collect::<Vec<_>>(),
            "avoidRegions": self.avoid_regions.iter().map(|r| r.to_value()).collect::<Vec<_>>(),
            "width": self.width,
            "height": self.height,
        })
    }
}

/// 分析一帧 RGBA 像素。
pub fn analyze_pixels(data: &[u8], width: usize, height: usize) -> Result<Analysis, String> {
    if width < 1 || height < 1 || (data.len() as u128) < width as u128 * height as u128 * 4 {
        return Err("analyzePixels: 像素数据不完整".into());
    }
    let (px, w, h) = downscale_rgba(data, width, height, ANALYSIS_WIDTH);
    // 灰度：PIL convert('L') 的 ITU-R 601-2 系数
    let mut gray = vec![0.0f64; w * h];
    let mut lum = vec![0.0f64; w * h];
    let mut sat = vec![0.0f64; w * h];
    for p in 0..w * h {
        let i = p * 4;
        let (r, g, b) = (px[i] as f64, px[i + 1] as f64, px[i + 2] as f64);
        gray[p] = (r * 299.0 + g * 587.0 + b * 114.0) / 1000.0;
        lum[p] = (0.2126 * r + 0.7152 * g + 0.0722 * b) / 255.0;
        sat[p] = rgb_to_hsv(r / 255.0, g / 255.0, b / 255.0)[1];
    }

    let mut edge = vec![false; w * h];
    let mut edge_count = 0u64;
    for y in 0..h {
        for x in 0..w {
            let p = y * w + x;
            if (x + 1 < w && (gray[p] - gray[p + 1]).abs() > EDGE_THRESHOLD)
                || (y + 1 < h && (gray[p] - gray[p + w]).abs() > EDGE_THRESHOLD)
            {
                edge[p] = true;
                edge_count += 1;
            }
        }
    }
    let complexity = edge_count as f64 / (w * h) as f64;

    let (mut lum_sum, mut lum_sq, mut sat_sum) = (0.0, 0.0, 0.0);
    for p in 0..w * h {
        lum_sum += lum[p];
        lum_sq += lum[p] * lum[p];
        sat_sum += sat[p];
    }
    let n = (w * h) as f64;
    let mean_lum = lum_sum / n;
    let lum_std = (lum_sq / n - mean_lum * mean_lum).max(0.0).sqrt();
    let brightness = if mean_lum < 0.35 {
        "dark"
    } else if mean_lum > 0.65 {
        "light"
    } else {
        "mixed"
    };

    let mut cells = Vec::new();
    for row in 0..GRID_ROWS {
        for col in 0..GRID_COLS {
            let x0 = (col as f64 * w as f64 / GRID_COLS as f64).floor() as usize;
            let x1 = ((col + 1) as f64 * w as f64 / GRID_COLS as f64).floor() as usize;
            let y0 = (row as f64 * h as f64 / GRID_ROWS as f64).floor() as usize;
            let y1 = ((row + 1) as f64 * h as f64 / GRID_ROWS as f64).floor() as usize;
            let cnt = ((x1 - x0) * (y1 - y0)).max(1) as f64;
            let (mut l_sum, mut l_sq, mut s_sum, mut e_cnt) = (0.0, 0.0, 0.0, 0u64);
            for y in y0..y1 {
                for x in x0..x1 {
                    let p = y * w + x;
                    l_sum += lum[p];
                    l_sq += lum[p] * lum[p];
                    s_sum += sat[p];
                    if edge[p] {
                        e_cnt += 1;
                    }
                }
            }
            let c_lum = l_sum / cnt;
            let c_std = (l_sq / cnt - c_lum * c_lum).max(0.0).sqrt();
            let c_sat = s_sum / cnt;
            let c_edge = e_cnt as f64 / cnt;
            // 留白 = 边缘少、饱和低、亮度均匀
            let whitespace = clamp01(
                1.0 - (0.55 * (c_edge * 4.0).min(1.0)
                    + 0.25 * c_sat
                    + 0.20 * (c_std * 3.0).min(1.0)),
            );
            cells.push(Cell {
                col,
                row,
                x: col as f64 / GRID_COLS as f64,
                y: row as f64 / GRID_ROWS as f64,
                width: 1.0 / GRID_COLS as f64,
                height: 1.0 / GRID_ROWS as f64,
                luminance: c_lum,
                luminance_std: c_std,
                saturation: c_sat,
                edge_density: c_edge,
                whitespace_score: whitespace,
            });
        }
    }

    Ok(Analysis {
        width,
        height,
        dominant_colors: dominant_colors(&px, w, h, 5),
        mean_luminance: mean_lum,
        luminance_std: lum_std,
        brightness: brightness.into(),
        mean_saturation: sat_sum / n,
        complexity,
        avoid_regions: avoid_regions(&cells),
        cells,
        gray,
        small_width: w,
        small_height: h,
    })
}

// ---------------------------------------------------------------- layout
// 移植 layout.py：9 锚点候选评分 + 按区域亮度选字色 + 复杂画面加底衬。

// (anchor, x, y, width, height, alignment, 位置偏好分)
pub const CANDIDATES: [(&str, f64, f64, f64, f64, &str, f64); 9] = [
    ("bottom-center", 0.15, 0.72, 0.70, 0.20, "center", 0.12),
    ("bottom-left", 0.05, 0.70, 0.45, 0.22, "left", 0.10),
    ("bottom-right", 0.50, 0.70, 0.45, 0.22, "right", 0.08),
    ("top-center", 0.15, 0.06, 0.70, 0.20, "center", 0.02),
    ("top-left", 0.05, 0.06, 0.45, 0.22, "left", 0.00),
    ("top-right", 0.50, 0.06, 0.45, 0.22, "right", 0.00),
    ("left-middle", 0.04, 0.34, 0.38, 0.32, "left", -0.02),
    ("right-middle", 0.58, 0.34, 0.38, 0.32, "right", -0.02),
    ("center", 0.25, 0.38, 0.50, 0.24, "center", -0.08),
];

fn overlap_area(a: [f64; 4], b: [f64; 4]) -> f64 {
    let x = ((a[0] + a[2]).min(b[0] + b[2]) - a[0].max(b[0])).max(0.0);
    let y = ((a[1] + a[3]).min(b[1] + b[3]) - a[1].max(b[1])).max(0.0);
    x * y
}

pub fn score_candidate(analysis: &Analysis, cand: &(&str, f64, f64, f64, f64, &str, f64)) -> f64 {
    let (_, x, y, w, h, _, pref) = *cand;
    let rect_arr = [x, y, w, h];
    let area = w * h;
    let whitespace = analysis
        .cells
        .iter()
        .map(|c| c.whitespace_score * overlap_area(rect_arr, [c.x, c.y, c.width, c.height]))
        .sum::<f64>()
        / area;
    let avoid_overlap = analysis
        .avoid_regions
        .iter()
        .map(|r| overlap_area(rect_arr, [r.x, r.y, r.width, r.height]))
        .sum::<f64>()
        / area;
    whitespace - 0.6 * avoid_overlap + pref
}

fn accent_color(analysis: &Analysis, dark_text: bool) -> String {
    let mut best: Option<[f64; 3]> = None;
    let mut best_sat = -1.0;
    for item in &analysis.dominant_colors {
        let hexv = item.color.trim_start_matches('#');
        let channel = |i: usize| {
            u8::from_str_radix(&hexv[i..i + 2], 16).unwrap_or(0) as f64 / 255.0
        };
        let hsv = rgb_to_hsv(channel(0), channel(2), channel(4));
        if hsv[1] > best_sat {
            best = Some(hsv);
            best_sat = hsv[1];
        }
    }
    match best {
        None => {
            if dark_text {
                "#3A6EA5".into()
            } else {
                "#FFD166".into()
            }
        }
        Some(_) if best_sat < 0.15 => {
            if dark_text {
                "#3A6EA5".into()
            } else {
                "#FFD166".into()
            }
        }
        Some(hsv) => {
            let [r, g, b] = hsv_to_rgb(
                hsv[0],
                hsv[1].max(0.55),
                if dark_text { 0.55 } else { 0.95 },
            );
            hex_of(r * 255.0, g * 255.0, b * 255.0)
        }
    }
}

pub fn generate_layout(analysis: &Analysis) -> Result<Value, String> {
    let mut best = &CANDIDATES[0];
    let mut best_score = f64::NEG_INFINITY;
    for cand in &CANDIDATES {
        let score = score_candidate(analysis, cand);
        if score > best_score {
            best_score = score;
            best = cand;
        }
    }
    let (anchor, x, y, w, h, alignment, _) = *best;
    let (region_lum, region_std) = analysis.region_stats(x, y, w, h);
    let dark_text = region_lum >= 0.55;
    let text_color = if dark_text { "#1A1D24" } else { "#FFFFFF" };

    let mut font_size = if w >= 0.6 {
        40
    } else if w >= 0.4 {
        34
    } else {
        30
    };
    if analysis.complexity > 0.12 {
        font_size += 4;
    }

    let need_backdrop = region_std > 0.16 || analysis.complexity > 0.15;
    let brightness_zh = match analysis.brightness.as_str() {
        "dark" => "偏暗",
        "light" => "偏亮",
        _ => "明暗混合",
    };
    let reason = format!(
        "画面整体{}（平均亮度 {}），复杂度 {}；候选区域中 {} 留白评分最高且与疑似主体避让区（{} 处）重叠最少，故歌词置于此处；该区域亮度 {}，选用{}字{}",
        brightness_zh,
        to_fixed_2(analysis.mean_luminance),
        to_fixed_2(analysis.complexity),
        anchor,
        analysis.avoid_regions.len(),
        to_fixed_2(region_lum),
        if dark_text { "深色" } else { "白色" },
        if need_backdrop {
            "并加半透明底衬保证可读性。"
        } else {
            "并以阴影保证可读性。"
        },
    );

    let config = json!({
        "schemaVersion": 1,
        "layout": {
            "anchor": anchor, "x": x, "y": y, "width": w, "height": h,
            "alignment": alignment, "maxLines": 2, "safeMargin": 0.03,
        },
        "typography": {
            "fontFamily": "Microsoft YaHei UI, sans-serif",
            "fontSizePx": font_size, "fontWeight": 600,
            "color": text_color,
            "accentColor": accent_color(analysis, dark_text),
            "lineHeight": 1.35, "letterSpacing": 0.5,
        },
        "effects": {
            "shadow": {
                "enabled": true, "color": if dark_text { "#FFFFFF" } else { "#000000" },
                "opacity": if dark_text { 0.45 } else { 0.6 },
                "blur": 8, "offsetX": 0, "offsetY": 2,
            },
            "stroke": {
                "enabled": !need_backdrop,
                "color": if dark_text { "#FFFFFF" } else { "#000000" },
                "opacity": 0.35, "width": 1,
            },
            "background": {
                "enabled": need_backdrop,
                "color": if dark_text { "#FFFFFF" } else { "#000000" },
                "opacity": if need_backdrop { 0.35 } else { 0.0 }, "radius": 16,
            },
        },
        "avoidRegions": analysis.avoid_regions.iter().map(|r| r.to_value()).collect::<Vec<_>>(),
        "reason": reason,
    });
    validate_and_normalize(Some(&config))
}

/// 无壁纸感知时的默认排版（底部居中白字 + 阴影），与候选表 bottom-center 一致。
/// reason 为 None（JS 的 undefined）时用默认文案；Some(null) 时经校验变成空串，
/// 与 core.cjs 的 defaultLayout(null) 一致。
pub fn default_layout(reason: Option<&Value>) -> Result<Value, String> {
    let reason = match reason {
        None => Value::String("未感知到壁纸，使用默认排版。".into()),
        Some(v) => v.clone(),
    };
    let config = json!({
        "schemaVersion": 1,
        "layout": {
            "anchor": "bottom-center", "x": 0.15, "y": 0.72, "width": 0.70, "height": 0.20,
            "alignment": "center", "maxLines": 2, "safeMargin": 0.03,
        },
        "typography": {
            "fontFamily": "Microsoft YaHei UI, sans-serif",
            "fontSizePx": 40, "fontWeight": 600, "color": "#FFFFFF",
            "accentColor": "#FFD166", "lineHeight": 1.35, "letterSpacing": 0.5,
        },
        "effects": {
            "shadow": {"enabled": true, "color": "#000000", "opacity": 0.6, "blur": 8, "offsetX": 0, "offsetY": 2},
            "stroke": {"enabled": true, "color": "#000000", "opacity": 0.35, "width": 1},
            "background": {"enabled": false, "color": "#000000", "opacity": 0, "radius": 16},
        },
        "avoidRegions": [],
        "reason": reason,
        "meta": {"source": "default", "cached": false},
    });
    validate_and_normalize(Some(&config))
}

// ---------------------------------------------------------------- PNG 解码子集
// 无第三方库约束下的兜底：非交错、位深 8/16、颜色类型 0(灰)/2(RGB)/3(调色板)/
// 4(灰+alpha)/6(RGBA)。交错(Adam7)与低位深明确抛 unsupported，调用方回退。

pub const PNG_SIGNATURE: [u8; 8] = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];

pub fn is_png(buf: &[u8]) -> bool {
    buf.len() > 8 && buf[..8] == PNG_SIGNATURE
}

fn paeth(a: i32, b: i32, c: i32) -> i32 {
    let p = a + b - c;
    let pa = (p - a).abs();
    let pb = (p - b).abs();
    let pc = (p - c).abs();
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

#[derive(Debug, Clone)]
pub struct DecodedPng {
    pub data: Vec<u8>, // RGBA
    pub width: usize,
    pub height: usize,
    pub format: String,
}

pub fn decode_png(buf: &[u8]) -> Result<DecodedPng, String> {
    if !is_png(buf) {
        return Err("not-png".into());
    }
    let mut offset = 8usize;
    let mut ihdr: Option<(u32, u32, u8, u8, Option<u8>)> = None;
    let mut palette: Option<&[u8]> = None;
    let mut idat: Vec<u8> = Vec::new();
    while offset + 8 <= buf.len() {
        let length = u32::from_be_bytes(buf[offset..offset + 4].try_into().unwrap()) as usize;
        let chunk_type = &buf[offset + 4..offset + 8];
        let data_start = offset + 8;
        let data_end = data_start + length;
        if data_end > buf.len() {
            return Err("png-truncated".into());
        }
        let chunk = &buf[data_start..data_end];
        match chunk_type {
            b"IHDR" => {
                if chunk.len() < 8 {
                    // core.cjs 里 readUInt32BE 越界抛 RangeError
                    return Err("Attempt to access memory outside buffer bounds".into());
                }
                ihdr = Some((
                    u32::from_be_bytes(chunk[0..4].try_into().unwrap()),
                    u32::from_be_bytes(chunk[4..8].try_into().unwrap()),
                    chunk.get(8).copied().unwrap_or(0),
                    chunk.get(9).copied().unwrap_or(0),
                    chunk.get(12).copied(), // 缺失时 JS 为 undefined，!== 0
                ));
            }
            b"PLTE" => palette = Some(chunk),
            b"IDAT" => idat.extend_from_slice(chunk),
            b"IEND" => break,
            _ => {}
        }
        offset = data_end + 4; // 跳过 CRC（不校验，分析用途可容忍）
    }
    let (width, height, bit_depth, color_type, interlace) =
        ihdr.ok_or_else(|| "png-no-ihdr".to_string())?;
    let (width, height) = (width as usize, height as usize);
    if width < 1 || height < 1 || width as u64 * height as u64 > 64 * 1024 * 1024 {
        return Err(format!("png-unsupported-size:{width}x{height}"));
    }
    if interlace != Some(0) {
        return Err("png-unsupported-interlace".into());
    }
    if bit_depth != 8 && bit_depth != 16 {
        return Err(format!("png-unsupported-bit-depth:{bit_depth}"));
    }
    let channels: usize = match color_type {
        0 => 1,
        2 => 3,
        3 => 1,
        4 => 2,
        6 => 4,
        _ => return Err(format!("png-unsupported-color-type:{color_type}")),
    };
    if color_type == 3 && palette.is_none() {
        return Err("png-no-palette".into());
    }

    let bytes_per_sample = (bit_depth / 8) as usize;
    let bpp = channels * bytes_per_sample; // 每像素字节数（过滤器步长）
    let row_bytes = width * bpp;
    let max_output = (row_bytes + 1) * height + 1024;
    let mut raw = Vec::new();
    let decoder = flate2::read::ZlibDecoder::new(&idat[..]);
    decoder
        .take(max_output as u64 + 1)
        .read_to_end(&mut raw)
        .map_err(|e| e.to_string())?;
    if raw.len() > max_output {
        // core.cjs 的 zlib.inflateSync maxOutputLength 超限抛错
        return Err("png-inflated-too-large".into());
    }
    if raw.len() < (row_bytes + 1) * height {
        return Err("png-truncated-data".into());
    }

    let mut rows = vec![0u8; row_bytes * height];
    for y in 0..height {
        let filter = raw[y * (row_bytes + 1)];
        for i in 0..row_bytes {
            let src = raw[y * (row_bytes + 1) + 1 + i] as i32;
            let left = if i >= bpp {
                rows[y * row_bytes + i - bpp] as i32
            } else {
                0
            };
            let up = if y > 0 {
                rows[(y - 1) * row_bytes + i] as i32
            } else {
                0
            };
            let up_left = if y > 0 && i >= bpp {
                rows[(y - 1) * row_bytes + i - bpp] as i32
            } else {
                0
            };
            let predictor = match filter {
                0 => 0,
                1 => left,
                2 => up,
                3 => (left + up) / 2,
                4 => paeth(left, up, up_left),
                other => return Err(format!("png-bad-filter:{other}")),
            };
            rows[y * row_bytes + i] = ((src + predictor) & 0xff) as u8;
        }
    }

    let mut out = vec![0u8; width * height * 4];
    // 16 位取高字节
    let sample = |pixel: usize, channel: usize| rows[pixel * bpp + channel * bytes_per_sample];
    for p in 0..width * height {
        let o = p * 4;
        match color_type {
            0 => {
                let v = sample(p, 0);
                out[o] = v;
                out[o + 1] = v;
                out[o + 2] = v;
                out[o + 3] = 255;
            }
            2 => {
                out[o] = sample(p, 0);
                out[o + 1] = sample(p, 1);
                out[o + 2] = sample(p, 2);
                out[o + 3] = 255;
            }
            3 => {
                let idx = sample(p, 0) as usize * 3;
                let pal = palette.unwrap_or(&[]);
                out[o] = pal.get(idx).copied().unwrap_or(0);
                out[o + 1] = pal.get(idx + 1).copied().unwrap_or(0);
                out[o + 2] = pal.get(idx + 2).copied().unwrap_or(0);
                out[o + 3] = 255;
            }
            4 => {
                let v = sample(p, 0);
                out[o] = v;
                out[o + 1] = v;
                out[o + 2] = v;
                out[o + 3] = sample(p, 1);
            }
            _ => {
                out[o] = sample(p, 0);
                out[o + 1] = sample(p, 1);
                out[o + 2] = sample(p, 2);
                out[o + 3] = sample(p, 3);
            }
        }
    }
    Ok(DecodedPng {
        data: out,
        width,
        height,
        format: "PNG".into(),
    })
}

// ---------------------------------------------------------------- 指纹与缓存
// 移植 fingerprint.py。缓存文本 {sha256: config}，读写由调用方注入；
// 损坏/缺失视为未命中。cache_get/cache_put 直接吃/吐缓存文件文本。

pub fn sha256_hex(buf: &[u8]) -> String {
    let digest = Sha256::digest(buf);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn fingerprint_buffer(
    buf: &[u8],
    width: Option<&Value>,
    height: Option<&Value>,
    format: Option<&Value>,
) -> Value {
    let sha256 = sha256_hex(buf);
    let mut out = Map::new();
    out.insert(
        "fingerprint".into(),
        Value::String(format!(
            "sha256:{}:{}x{}:{}",
            sha256,
            js_to_string(width),
            js_to_string(height),
            buf.len()
        )),
    );
    out.insert("sha256".into(), Value::String(sha256));
    out.insert("fileSize".into(), Value::from(buf.len()));
    // JS 里 width/height 为 undefined 时 JSON 会丢掉该键
    if let Some(w) = width {
        out.insert("width".into(), w.clone());
    }
    if let Some(h) = height {
        out.insert("height".into(), h.clone());
    }
    out.insert(
        "format".into(),
        if js_truthy(format) {
            format.cloned().unwrap_or(Value::Null)
        } else {
            Value::String("UNKNOWN".into())
        },
    );
    Value::Object(out)
}

fn cache_load(text: Option<&Value>) -> Map<String, Value> {
    // JSON.parse(read() ?? '')：非字符串会被 JS 强转成字符串再解析
    let parsed = match text {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => serde_json::from_str::<Value>(s).ok(),
        other => serde_json::from_str::<Value>(&js_to_string(other)).ok(),
    };
    match parsed {
        Some(Value::Object(map)) => match normalize_js_value(&Value::Object(map)) {
            Value::Object(m) => m,
            _ => Map::new(),
        },
        _ => Map::new(),
    }
}

pub fn cache_get(text: Option<&Value>, sha256: Option<&Value>) -> Value {
    let data = cache_load(text);
    match data.get(&js_to_string(sha256)) {
        Some(v @ Value::Object(_)) => v.clone(),
        _ => Value::Null,
    }
}

/// 返回新的缓存文件文本（JSON.stringify(data, null, 2)）。
/// config 为 None 表示 JS 的 undefined：键计入淘汰计数但不进 JSON。
pub fn cache_put(
    text: Option<&Value>,
    sha256: Option<&Value>,
    config: Option<&Value>,
    max_entries: Option<&Value>,
) -> String {
    let mut data = cache_load(text);
    let key = js_to_string(sha256);
    data.shift_remove(&key); // 重新插入到末尾，兼作 LRU 顺序
    data.insert(key.clone(), config.cloned().unwrap_or(Value::Null));
    // 键序按 JS 对象规则（数组下标键在前）后再淘汰
    if let Value::Object(m) = normalize_js_value(&Value::Object(data.clone())) {
        data = m;
    }
    let max = match max_entries {
        None => 64.0,
        some => js_to_number(some),
    };
    while !data.is_empty() && (data.len() as f64) > max {
        let oldest = data.keys().next().cloned().unwrap();
        data.shift_remove(&oldest);
    }
    if config.is_none() {
        data.shift_remove(&key);
    }
    js_stringify(&Value::Object(data), true)
}

// ---------------------------------------------------------------- Wallpaper Engine 纯逻辑
// 依据 research/WALLPAPER_ENGINE_RESEARCH.md：官方 CLI
//   wallpaper64.exe -control getWallpaper [-monitor N]
// 把当前壁纸路径输出到 stdout；无事件订阅，只能轮询比路径。
// 返回路径形态官方未写明（Scene 可能是 project.json 或 scene.pkg），故分类容错。
// 路径拼接/拆分按 Node path.win32 语义实现（不依赖宿主平台）。

fn is_sep(c: char) -> bool {
    c == '\\' || c == '/'
}

/// Node path.win32.normalize 的等价实现（覆盖盘符/UNC/相对路径与 .. 折叠）。
pub fn win_normalize(path: &str) -> String {
    let chars: Vec<char> = path.chars().collect();
    let trailing_sep = chars.last().map(|c| is_sep(*c)).unwrap_or(false);
    let segments_of = |s: &str| -> Vec<String> {
        s.split(|c| is_sep(c))
            .filter(|seg| !seg.is_empty())
            .map(|seg| seg.to_string())
            .collect()
    };

    let (root, rest, absolute): (String, Vec<String>, bool) =
        if chars.len() >= 2 && is_sep(chars[0]) && is_sep(chars[1]) {
            let segs = segments_of(path);
            if segs.len() >= 2 {
                // UNC：\\server\share\ 为根
                (
                    format!("\\\\{}\\{}\\", segs[0], segs[1]),
                    segs[2..].to_vec(),
                    true,
                )
            } else if segs.len() == 1 {
                // \\server（无 share）Node 按根目录下的 server 处理
                ("\\".into(), segs, true)
            } else {
                ("\\".into(), vec![], true)
            }
        } else if chars.len() >= 2 && chars[0].is_ascii_alphabetic() && chars[1] == ':' {
            if chars.len() >= 3 && is_sep(chars[2]) {
                (
                    format!("{}:\\", chars[0]),
                    segments_of(&path[3..]),
                    true,
                )
            } else {
                // 盘符相对路径 C:foo
                (format!("{}:", chars[0]), segments_of(&path[2..]), false)
            }
        } else if !chars.is_empty() && is_sep(chars[0]) {
            ("\\".into(), segments_of(path), true)
        } else {
            (String::new(), segments_of(path), false)
        };

    let mut stack: Vec<String> = Vec::new();
    for seg in rest {
        match seg.as_str() {
            "." => {}
            ".." => {
                if matches!(stack.last(), Some(last) if last != "..") {
                    stack.pop();
                } else if !absolute {
                    stack.push(seg);
                }
            }
            _ => stack.push(seg),
        }
    }

    let mut out = if stack.is_empty() {
        if root.is_empty() {
            ".".to_string()
        } else if root.ends_with(':') {
            format!("{root}.")
        } else {
            root.clone()
        }
    } else {
        format!("{}{}", root, stack.join("\\"))
    };
    if trailing_sep && !out.ends_with('\\') {
        out.push('\\');
    }
    out
}

/// Node path.win32.join：非空片段以 \ 连接后 normalize。
pub fn win_join(parts: &[&str]) -> String {
    let non_empty: Vec<&str> = parts.iter().copied().filter(|p| !p.is_empty()).collect();
    if non_empty.is_empty() {
        return ".".into();
    }
    win_normalize(&non_empty.join("\\"))
}

/// Node path.win32.dirname（保留原有分隔符样式，如 a/b）。
pub fn win_dirname(path: &str) -> String {
    if path.is_empty() {
        return ".".into();
    }
    let bytes = path.as_bytes();
    // 根长度：UNC 含 share 及其后分隔符；盘符 X:\ 为 3、X: 为 2；单个分隔符为 1
    let root_end = {
        let chars: Vec<char> = path.chars().collect();
        if chars.len() >= 2 && is_sep(chars[0]) && is_sep(chars[1]) {
            // 找 server 与 share 的边界（字节下标，分隔符为 ASCII 可安全切片）
            let mut idx = 0;
            while idx < bytes.len() && is_sep(bytes[idx] as char) {
                idx += 1;
            }
            let server_start = idx;
            while idx < bytes.len() && !is_sep(bytes[idx] as char) {
                idx += 1;
            }
            if idx > server_start && idx < bytes.len() {
                let share_start = idx + 1;
                let mut share_end = share_start;
                while share_end < bytes.len() && !is_sep(bytes[share_end] as char) {
                    share_end += 1;
                }
                if share_end > share_start {
                    if share_end < bytes.len() {
                        share_end + 1
                    } else {
                        share_end
                    }
                } else {
                    1
                }
            } else {
                1
            }
        } else if chars.len() >= 2 && chars[0].is_ascii_alphabetic() && chars[1] == ':' {
            if chars.len() >= 3 && is_sep(chars[2]) {
                3
            } else {
                2
            }
        } else if is_sep(chars[0]) {
            1
        } else {
            0
        }
    };
    // 去掉尾部分隔符（不越过根）
    let mut end = path.len();
    while end > root_end && is_sep(bytes[end - 1] as char) {
        end -= 1;
    }
    let trimmed = &path[..end];
    match trimmed.rfind(|c| is_sep(c)) {
        None => {
            if root_end > 0 {
                path[..root_end].to_string()
            } else {
                ".".into()
            }
        }
        Some(last_sep) => {
            if last_sep < root_end {
                path[..root_end].to_string()
            } else {
                trimmed[..last_sep].to_string()
            }
        }
    }
}

/// Node path.win32.basename。
pub fn win_basename(path: &str) -> String {
    let chars: Vec<char> = path.chars().collect();
    let start = if chars.len() >= 2 && chars[0].is_ascii_alphabetic() && chars[1] == ':' {
        2
    } else {
        0
    };
    let rest = &path[start..];
    let trimmed = rest.trim_end_matches(|c| is_sep(c));
    match trimmed.rfind(|c| is_sep(c)) {
        Some(idx) => trimmed[idx + 1..].to_string(),
        None => trimmed.to_string(),
    }
}

/// Node path.win32.extname。
pub fn win_extname(path: &str) -> String {
    let trimmed = path.trim_end_matches(|c| is_sep(c));
    let base = match trimmed.rfind(|c| is_sep(c)) {
        Some(idx) => &trimmed[idx + 1..],
        None => trimmed,
    };
    if base == "." || base == ".." {
        return String::new();
    }
    match base.rfind('.') {
        Some(0) | None => String::new(),
        Some(idx) => base[idx..].to_string(),
    }
}

pub const IMAGE_EXTS: [&str; 6] = [".png", ".jpg", ".jpeg", ".gif", ".bmp", ".webp"];
pub const VIDEO_EXTS: [&str; 6] = [".mp4", ".webm", ".mov", ".m4v", ".avi", ".wmv"];

/// 解析 getWallpaper 的 stdout：取第一条非空行，去掉首尾引号。无输出返回 null。
pub fn parse_get_wallpaper_output(stdout: Option<&Value>) -> Value {
    let text = match stdout {
        Some(Value::String(s)) => s,
        _ => return Value::Null,
    };
    // split(/\r?\n/)
    for line in text.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let trimmed = js_trim(line).trim_matches('"');
        let trimmed = js_trim(trimmed);
        if !trimmed.is_empty() {
            return Value::String(trimmed.to_string());
        }
    }
    Value::Null
}

fn path_type_error() -> String {
    "The \"path\" argument must be of type string".into()
}

/// wallpaper64.exe 候选路径（按优先级）：用户设置项 > 常见 Steam 库位置。
/// 设置项可以是 exe 本身，也可以是 wallpaper_engine 目录。
/// env 注入以便单测（ProgramFiles / ProgramFiles(x86)）。
pub fn we_exe_candidates(
    configured: Option<&Value>,
    env: Option<&Value>,
) -> Result<Vec<String>, String> {
    let mut candidates: Vec<String> = Vec::new();
    let push = |p: String, candidates: &mut Vec<String>| {
        if !p.is_empty() && !candidates.contains(&p) {
            candidates.push(p);
        }
    };
    let cfg = match configured {
        Some(Value::String(s)) => js_trim(s).to_string(),
        _ => String::new(),
    };
    if !cfg.is_empty() {
        if cfg.to_lowercase().ends_with(".exe") {
            push(cfg, &mut candidates);
        } else {
            push(win_join(&[&cfg, "wallpaper64.exe"]), &mut candidates);
            push(win_join(&[&cfg, "wallpaper32.exe"]), &mut candidates);
        }
    }
    // env 缺失按 {}；env 为 null 时 core.cjs 读属性会抛 TypeError
    if matches!(env, Some(Value::Null)) {
        return Err(
            "Cannot read properties of null (reading 'ProgramFiles(x86)')".into(),
        );
    }
    let mut steam_roots: Vec<String> = Vec::new();
    for key in ["ProgramFiles(x86)", "ProgramFiles"] {
        let value = get(env, key);
        if js_truthy(value) {
            match value {
                Some(Value::String(s)) => {
                    steam_roots.push(win_join(&[s, "Steam"]));
                }
                _ => return Err(path_type_error()),
            }
        }
    }
    for root in [
        "C:\\Program Files (x86)\\Steam",
        "C:\\Program Files\\Steam",
        "D:\\SteamLibrary",
        "D:\\Steam",
        "E:\\SteamLibrary",
        "E:\\Steam",
        "F:\\SteamLibrary",
    ] {
        steam_roots.push(root.to_string());
    }
    for root in &steam_roots {
        push(
            win_join(&[
                root,
                "steamapps",
                "common",
                "wallpaper_engine",
                "wallpaper64.exe",
            ]),
            &mut candidates,
        );
    }
    for root in &steam_roots {
        push(
            win_join(&[
                root,
                "steamapps",
                "common",
                "wallpaper_engine",
                "wallpaper32.exe",
            ]),
            &mut candidates,
        );
    }
    Ok(candidates)
}

/// 按扩展名粗分 getWallpaper 返回的路径。path 为假值时按空串处理
/// （core.cjs 的 `wallpaperPath || ''`），真值非字符串时 win32 函数抛错。
pub fn classify_wallpaper_path(path: Option<&Value>) -> Result<Value, String> {
    let path_str = if !js_truthy(path) {
        String::new()
    } else {
        match path {
            Some(Value::String(s)) => s.clone(),
            _ => return Err(path_type_error()),
        }
    };
    let ext = win_extname(&path_str).to_lowercase();
    let base = win_basename(&path_str).to_lowercase();
    let kind = if IMAGE_EXTS.contains(&ext.as_str()) {
        "image"
    } else if VIDEO_EXTS.contains(&ext.as_str()) {
        "video"
    } else if base == "project.json" {
        "project"
    } else if ext == ".pkg" {
        "scene"
    } else if ext == ".html" || ext == ".htm" {
        "web"
    } else if ext == ".exe" {
        "app"
    } else {
        "unknown"
    };
    Ok(json!({"kind": kind, "ext": ext}))
}

/// 容错解析 project.json 文本（去 BOM、字段类型不对就当没有）。
pub fn parse_project_json(text: Option<&Value>) -> Value {
    // String(text)：缺失为 "undefined"，对象为 "[object Object]" 等
    let text = js_to_string(text);
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(&text);
    let data = match serde_json::from_str::<Value>(text) {
        Ok(v @ Value::Object(_)) => v,
        _ => return Value::Null,
    };
    let field = |key: &str| -> Value {
        match get(Some(&data), key) {
            Some(Value::String(s)) if !js_trim(s).is_empty() => {
                Value::String(js_trim(s).to_string())
            }
            _ => Value::Null,
        }
    };
    json!({
        "type": field("type"),
        "file": field("file"),
        "preview": field("preview"),
        "title": field("title"),
    })
}

/// 给定壁纸路径与（可能为 null 的）project.json 内容，排出取图候选（绝对路径，按序试）：
/// - 静态图：原图直读；
/// - 视频：仅预览图兜底（无抽帧，见 README 注明）；
/// - Scene/Web/App/未知：project.json 的 preview，及目录下常见 preview.* 兜底。
/// 返回 [{ path, source: 'file'|'preview'|'video-preview' }]。
pub fn image_candidates(path: Option<&Value>, project: Option<&Value>) -> Result<Value, String> {
    let classified = classify_wallpaper_path(path)?;
    let kind = classified
        .get("kind")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown")
        .to_string();
    let path_str = if !js_truthy(path) {
        String::new()
    } else {
        match path {
            Some(Value::String(s)) => s.clone(),
            _ => return Err(path_type_error()),
        }
    };
    let dir = win_dirname(&path_str);
    let mut out: Vec<Value> = Vec::new();
    let push = |p: String, source: &str, out: &mut Vec<Value>| {
        if !p.is_empty()
            && !out.iter().any(|c| {
                c.get("path")
                    .and_then(|v| v.as_str())
                    .map(|existing| existing.to_lowercase() == p.to_lowercase())
                    .unwrap_or(false)
            })
        {
            out.push(json!({"path": p, "source": source}));
        }
    };
    if kind == "image" {
        push(path_str, "file", &mut out);
        return Ok(Value::Array(out));
    }
    let preview_source = if kind == "video" {
        "video-preview"
    } else {
        "preview"
    };
    let preview = get(project, "preview");
    if js_truthy(preview) {
        match preview {
            Some(Value::String(s)) => push(win_join(&[&dir, s]), preview_source, &mut out),
            _ => return Err(path_type_error()),
        }
    }
    // project.json 的 file 若指向静态图（如图片类工程），也值得一试
    let file = get(project, "file");
    if js_truthy(file) {
        match file {
            Some(Value::String(s)) => {
                if IMAGE_EXTS.contains(&win_extname(s).to_lowercase().as_str()) {
                    push(win_join(&[&dir, s]), "file", &mut out);
                }
            }
            _ => return Err(path_type_error()),
        }
    }
    for name in ["preview.jpg", "preview.png", "preview.gif", "preview.jpeg"] {
        push(win_join(&[&dir, name]), preview_source, &mut out);
    }
    Ok(Value::Array(out))
}

/// 路径变化防抖：新路径需连续出现 required 次才算稳定切换，
/// 避免播放列表/加载途中的瞬时值触发分析。
/// state 为可 JSON 往返的对象 {stable, pending, seen}，初始传 null。
/// 返回 {state, stable, changed}。
pub fn debounce_feed(state: Option<&Value>, required: Option<&Value>, next: &Value) -> Value {
    let (mut stable, mut pending, mut seen) = match state {
        Some(Value::Object(_)) => (
            get(state, "stable").cloned().unwrap_or(Value::Null),
            get(state, "pending").cloned().unwrap_or(Value::Null),
            get(state, "seen").and_then(|v| v.as_f64()).unwrap_or(0.0),
        ),
        _ => (Value::Null, Value::Null, 0.0),
    };
    let required = match required {
        None => 2.0,
        some => js_to_number(some),
    };
    let mut changed = false;
    if *next == stable {
        pending = Value::Null;
        seen = 0.0;
    } else {
        if seen > 0.0 && *next == pending {
            seen += 1.0;
        } else {
            pending = next.clone();
            seen = 1.0;
        }
        if seen >= required {
            stable = pending.clone();
            pending = Value::Null;
            seen = 0.0;
            changed = true;
        }
    }
    json!({
        "state": {"stable": stable.clone(), "pending": pending, "seen": seen},
        "stable": stable,
        "changed": changed,
    })
}

// ---------------------------------------------------------------- 设置

pub fn lock_positions() -> Vec<&'static str> {
    let mut v = vec!["auto"];
    v.extend(ANCHORS);
    v
}

/// 把 client 传来 / 存储里读到的设置钳制成合法形状（未知键丢弃）。
pub fn normalize_settings(raw: Option<&Value>, prev: Option<&Value>) -> Value {
    // src = raw 是对象（含数组）才取字段，否则 {}
    let src_get = |key: &str| -> Option<&Value> {
        match raw {
            Some(Value::Object(_)) => get(raw, key),
            _ => None,
        }
    };
    // base = {...DEFAULT_SETTINGS, ...prev}（prev 为 null/数字等展开无字段）
    let mut base = Map::new();
    base.insert("enabled".into(), Value::Bool(true));
    base.insert("wePath".into(), Value::String(String::new()));
    base.insert("pollSec".into(), Value::from(5));
    base.insert("lockPosition".into(), Value::String("auto".into()));
    base.insert("strength".into(), Value::from(1));
    if let Some(Value::Object(prev_map)) = prev {
        for (k, v) in prev_map {
            base.insert(k.clone(), v.clone());
        }
    }

    let poll_value = match src_get("pollSec") {
        Some(v) if !v.is_null() => Some(v.clone()),
        _ => base.get("pollSec").cloned(),
    };
    let poll_sec = js_to_number(poll_value.as_ref());
    let strength_value = match src_get("strength") {
        Some(v) if !v.is_null() => Some(v.clone()),
        _ => base.get("strength").cloned(),
    };
    let strength = js_to_number(strength_value.as_ref());

    let enabled = match src_get("enabled") {
        None => js_truthy(base.get("enabled")),
        some => js_truthy(some),
    };
    let we_path = match src_get("wePath") {
        Some(Value::String(s)) => js_trim(s).to_string(),
        _ => match base.get("wePath") {
            Some(v) if !v.is_null() => js_to_string(Some(v)),
            _ => String::new(),
        },
    };
    let lock_position = match src_get("lockPosition") {
        Some(Value::String(s)) if lock_positions().contains(&s.as_str()) => {
            Value::String(s.clone())
        }
        _ => base
            .get("lockPosition")
            .cloned()
            .unwrap_or(Value::String("auto".into())),
    };
    let out = json!({
        "enabled": enabled,
        "wePath": we_path,
        "pollSec": if poll_sec.is_finite() {
            fv(clamp(js_math_round(poll_sec), 2.0, 60.0))
        } else {
            Value::from(5)
        },
        "lockPosition": lock_position,
        "strength": if strength.is_finite() {
            fv(clamp01(strength))
        } else {
            Value::from(1)
        },
    });
    normalize_js_value(&out)
}

// ---------------------------------------------------------------- base64

const B64_ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn base64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0] as u32,
            *chunk.get(1).unwrap_or(&0) as u32,
            *chunk.get(2).unwrap_or(&0) as u32,
        ];
        let n = (b[0] << 16) | (b[1] << 8) | b[2];
        out.push(B64_ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(B64_ALPHABET[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            B64_ALPHABET[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            B64_ALPHABET[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

pub fn base64_decode(text: &str) -> Result<Vec<u8>, String> {
    let mut vals: Vec<u8> = Vec::with_capacity(text.len() * 3 / 4 + 3);
    for c in text.chars() {
        let v = match c {
            'A'..='Z' => c as u8 - b'A',
            'a'..='z' => c as u8 - b'a' + 26,
            '0'..='9' => c as u8 - b'0' + 52,
            '+' | '-' => 62,
            '/' | '_' => 63,
            '=' => break,
            c if is_js_space(c) => continue,
            _ => return Err("invalid base64".into()),
        };
        vals.push(v);
    }
    if vals.len() % 4 == 1 {
        return Err("invalid base64".into());
    }
    let mut out = Vec::with_capacity(vals.len() * 3 / 4 + 3);
    for chunk in vals.chunks(4) {
        let mut n: u32 = 0;
        for (i, v) in chunk.iter().enumerate() {
            n |= (*v as u32) << (18 - 6 * i);
        }
        out.push((n >> 16) as u8);
        if chunk.len() > 2 {
            out.push((n >> 8) as u8);
        }
        if chunk.len() > 3 {
            out.push(n as u8);
        }
    }
    Ok(out)
}

fn data_b64(input: &Value) -> Result<Vec<u8>, String> {
    match get(Some(input), "data_b64") {
        Some(Value::String(s)) => base64_decode(s),
        _ => Err("data_b64 必须是 base64 字符串".into()),
    }
}

fn dimension(input: &Value, key: &str) -> Result<usize, String> {
    match get(Some(input), key).and_then(|v| v.as_f64()) {
        Some(f) if f >= 1.0 && f.fract() == 0.0 && f <= usize::MAX as f64 => Ok(f as usize),
        _ => Err("analyzePixels: 像素数据不完整".into()),
    }
}

// ---------------------------------------------------------------- op 分发

/// 执行一个 op。入参/出参均为 JSON 值；错误信息与 core.cjs 的 Error message 一致。
pub fn dispatch(op: &str, input: &Value) -> Result<Value, String> {
    // 入参先按 JS JSON 形状规范化（数字/键序），与 core.cjs 收到 JS 对象等价
    let input = &normalize_js_value(input);
    let result = match op {
        "validate" => validate_and_normalize(get(Some(input), "config")),
        "default_layout" => default_layout(get(Some(input), "reason")),
        "layout_from_pixels" => {
            let data = data_b64(input)?;
            let analysis = analyze_pixels(
                &data,
                dimension(input, "width")?,
                dimension(input, "height")?,
            )?;
            generate_layout(&analysis)
        }
        "analyze" => {
            let data = data_b64(input)?;
            let analysis = analyze_pixels(
                &data,
                dimension(input, "width")?,
                dimension(input, "height")?,
            )?;
            Ok(analysis.to_value())
        }
        "region_stats" => {
            let data = data_b64(input)?;
            let analysis = analyze_pixels(
                &data,
                dimension(input, "width")?,
                dimension(input, "height")?,
            )?;
            let num = |key: &str| {
                get(Some(input), key)
                    .and_then(|v| v.as_f64())
                    .unwrap_or(0.0)
            };
            let (mean, std) = analysis.region_stats(num("x"), num("y"), num("w"), num("h"));
            Ok(json!([mean, std]))
        }
        "decode_png" => {
            let decoded = decode_png(&data_b64(input)?)?;
            Ok(json!({
                "width": decoded.width,
                "height": decoded.height,
                "format": decoded.format,
                "data_b64": base64_encode(&decoded.data),
            }))
        }
        "is_png" => Ok(Value::Bool(is_png(&data_b64(input)?))),
        "fingerprint" => Ok(fingerprint_buffer(
            &data_b64(input)?,
            get(Some(input), "width"),
            get(Some(input), "height"),
            get(Some(input), "format"),
        )),
        "cache_get" => Ok(cache_get(
            get(Some(input), "text"),
            get(Some(input), "sha256"),
        )),
        "cache_put" => Ok(json!({
            "text": cache_put(
                get(Some(input), "text"),
                get(Some(input), "sha256"),
                get(Some(input), "config"),
                get(Some(input), "maxEntries"),
            ),
        })),
        "we_parse" => Ok(json!({
            "path": parse_get_wallpaper_output(get(Some(input), "stdout")),
        })),
        "we_candidates" => Ok(Value::Array(
            we_exe_candidates(get(Some(input), "configured"), get(Some(input), "env"))?
                .into_iter()
                .map(Value::String)
                .collect(),
        )),
        "classify" => classify_wallpaper_path(get(Some(input), "path")),
        "parse_project" => Ok(parse_project_json(get(Some(input), "text"))),
        "image_candidates" => {
            image_candidates(get(Some(input), "path"), get(Some(input), "project"))
        }
        "normalize_settings" => Ok(normalize_settings(
            get(Some(input), "raw"),
            get(Some(input), "prev"),
        )),
        "debounce_feed" => {
            let next = get(Some(input), "next").cloned().unwrap_or(Value::Null);
            Ok(debounce_feed(
                get(Some(input), "state"),
                get(Some(input), "required"),
                &next,
            ))
        }
        other => Err(format!("unknown op: {other}")),
    }?;
    Ok(normalize_js_value(&result))
}

// ---------------------------------------------------------------- WASM ABI

/// 分配 len 字节，返回指针。len 为 0 时也返回非空指针，fa_free(ptr, 0) 安全。
#[no_mangle]
pub extern "C" fn fa_alloc(len: u32) -> *mut u8 {
    let size = (len as usize).max(1);
    let layout = std::alloc::Layout::from_size_align(size, 1).unwrap();
    // SAFETY: layout 尺寸 >= 1、对齐 1，恒合法
    let ptr = unsafe { std::alloc::alloc(layout) };
    if ptr.is_null() {
        std::alloc::handle_alloc_error(layout);
    }
    ptr
}

/// 释放 fa_alloc / fa_call 返回的 buffer，len 须与分配时一致
/// （fa_call 的返回值用 4 + 信封长度）。
#[no_mangle]
pub extern "C" fn fa_free(ptr: *mut u8, len: u32) {
    if ptr.is_null() {
        return;
    }
    let size = (len as usize).max(1);
    let layout = std::alloc::Layout::from_size_align(size, 1).unwrap();
    // SAFETY: ptr/len 来自 fa_alloc 或 fa_call 的同规格分配
    unsafe { std::alloc::dealloc(ptr, layout) }
}

/// 执行 op：op 与入参均为 UTF-8（入参是 JSON 文本）。
/// 返回 buffer：前 4 字节小端 u32 长度 + UTF-8 JSON 信封
/// {ok:true,result} 或 {ok:false,error}。调用方用 fa_free(ptr, 4+len) 释放。
#[no_mangle]
pub extern "C" fn fa_call(
    op_ptr: *const u8,
    op_len: u32,
    in_ptr: *const u8,
    in_len: u32,
) -> *mut u8 {
    let envelope = std::panic::catch_unwind(|| {
        // SAFETY: 调用方保证 op/in 指向 op_len/in_len 字节可读内存
        let op_bytes = if op_ptr.is_null() || op_len == 0 {
            &[][..]
        } else {
            unsafe { std::slice::from_raw_parts(op_ptr, op_len as usize) }
        };
        let in_bytes = if in_ptr.is_null() || in_len == 0 {
            &[][..]
        } else {
            unsafe { std::slice::from_raw_parts(in_ptr, in_len as usize) }
        };
        let op = String::from_utf8_lossy(op_bytes).into_owned();
        let input_text = match std::str::from_utf8(in_bytes) {
            Ok(t) if !t.trim().is_empty() => t.to_string(),
            Ok(_) => "{}".to_string(),
            Err(e) => {
                return json!({"ok": false, "error": format!("invalid utf-8 input: {e}")});
            }
        };
        let input: Value = match serde_json::from_str(&input_text) {
            Ok(v) => v,
            Err(e) => return json!({"ok": false, "error": format!("invalid json input: {e}")}),
        };
        match dispatch(&op, &input) {
            Ok(result) => json!({"ok": true, "result": result}),
            Err(error) => json!({"ok": false, "error": error}),
        }
    })
    .unwrap_or_else(|_| json!({"ok": false, "error": "internal panic"}));

    let text = js_stringify(&envelope, false);
    let bytes = text.as_bytes();
    let total = 4 + bytes.len();
    let ptr = fa_alloc(total as u32);
    // SAFETY: ptr 是 total 字节的新分配
    unsafe {
        std::ptr::copy_nonoverlapping((bytes.len() as u32).to_le_bytes().as_ptr(), ptr, 4);
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.add(4), bytes.len());
    }
    ptr
}
