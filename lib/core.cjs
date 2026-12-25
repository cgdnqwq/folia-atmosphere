// lib/core.cjs — Folia Atmosphere 纯函数核心（main 入口 require，单元测试直接引用）。
//
// 内容移植自 prototype/folia_atmosphere/（Python 本地 CV 原型）：
//   analysis.py  -> analyzePixels（主色/明暗/复杂度/3x3 留白/避让区）
//   layout.py    -> generateLayout（9 锚点评分 + 对比度选字色）
//   validation.py-> validateAndNormalize（结构错误抛错、数值越界钳制）
//   fingerprint.py -> fingerprintBuffer / LayoutCache（sha256 + JSON 缓存）
// 另含：无第三方库的 PNG 解码子集、Wallpaper Engine 路径/输出解析等纯逻辑。
// 本文件不碰 Electron、不碰文件系统（缓存的读写由调用方注入），可在 Node 下单测。

'use strict';

const crypto = require('crypto');
const path = require('path');
const zlib = require('zlib');

// ---------------------------------------------------------------- utils

const clamp = (v, lo, hi) => Math.max(lo, Math.min(hi, v));
const clamp01 = (v) => clamp(v, 0, 1);
const round = (v, digits) => {
    const f = 10 ** digits;
    return Math.round(v * f) / f;
};
const hexOf = (r, g, b) => '#' + [r, g, b]
    .map((c) => clamp(Math.round(c), 0, 255).toString(16).padStart(2, '0').toUpperCase())
    .join('');

/** RGB(0..1) -> [h,s,v]，与 Python colorsys.rgb_to_hsv 同口径。 */
function rgbToHsv(r, g, b) {
    const max = Math.max(r, g, b);
    const min = Math.min(r, g, b);
    const v = max;
    if (max === min) return [0, 0, v];
    const s = (max - min) / max;
    const rc = (max - r) / (max - min);
    const gc = (max - g) / (max - min);
    const bc = (max - b) / (max - min);
    let h;
    if (r === max) h = bc - gc;
    else if (g === max) h = 2 + rc - bc;
    else h = 4 + gc - rc;
    h = ((h / 6) % 1 + 1) % 1;
    return [h, s, v];
}

/** HSV -> RGB(0..1)，与 Python colorsys.hsv_to_rgb 同口径。 */
function hsvToRgb(h, s, v) {
    if (s === 0) return [v, v, v];
    const i = Math.floor(h * 6) % 6;
    const f = h * 6 - Math.floor(h * 6);
    const p = v * (1 - s);
    const q = v * (1 - s * f);
    const t = v * (1 - s * (1 - f));
    switch (i) {
        case 0: return [v, t, p];
        case 1: return [q, v, p];
        case 2: return [p, v, t];
        case 3: return [p, q, v];
        case 4: return [t, p, v];
        default: return [v, p, q];
    }
}

// ---------------------------------------------------------------- validation
// 移植 validation.py：结构性错误抛 Error，数值越界钳制。坐标一律相对 0~1。

const ANCHORS = new Set([
    'bottom-center', 'bottom-left', 'bottom-right',
    'top-center', 'top-left', 'top-right',
    'left-middle', 'right-middle', 'center',
]);
const ALIGNMENTS = new Set(['left', 'center', 'right']);
const COLOR_RE = /^#(?:[0-9a-fA-F]{3}|[0-9a-fA-F]{6})$/;

function num(value, field) {
    if (typeof value !== 'number' || Number.isNaN(value) || !Number.isFinite(value)) {
        throw new Error(`${field} 必须是有限数字，得到 ${typeof value}`);
    }
    return value;
}
const clampNum = (value, lo, hi, field) => clamp(num(value, field), lo, hi);

function color(value, field) {
    if (typeof value !== 'string' || !COLOR_RE.test(value.trim())) {
        throw new Error(`${field} 颜色格式非法（需 #RGB 或 #RRGGBB）: ${JSON.stringify(value)}`);
    }
    let v = value.trim().toUpperCase();
    if (v.length === 4) v = '#' + [...v.slice(1)].map((c) => c + c).join('');
    return v;
}

function rect(obj, field) {
    if (!obj || typeof obj !== 'object' || Array.isArray(obj)) {
        throw new Error(`${field} 必须是对象`);
    }
    for (const k of ['x', 'y', 'width', 'height']) {
        if (!(k in obj)) throw new Error(`${field} 缺少 ${k}`);
    }
    let x = clampNum(obj.x, 0, 0.95, `${field}.x`);
    let y = clampNum(obj.y, 0, 0.95, `${field}.y`);
    let w = clampNum(obj.width, 0.05, 1, `${field}.width`);
    let h = clampNum(obj.height, 0.05, 1, `${field}.height`);
    if (x + w > 1) { w = 1 - x; if (w < 0.05) { w = 0.05; x = 0.95; } }
    if (y + h > 1) { h = 1 - y; if (h < 0.05) { h = 0.05; y = 0.95; } }
    return { ...obj, x: round(x, 4), y: round(y, 4), width: round(w, 4), height: round(h, 4) };
}

function effect(obj, field, defaultColor) {
    if (obj == null) obj = {};
    if (typeof obj !== 'object' || Array.isArray(obj)) throw new Error(`${field} 必须是对象`);
    const out = { ...obj };
    out.enabled = Boolean(obj.enabled ?? false);
    out.color = color(obj.color ?? defaultColor, `${field}.color`);
    out.opacity = round(clampNum(obj.opacity ?? 0, 0, 1, `${field}.opacity`), 4);
    if ('blur' in obj) out.blur = round(clampNum(obj.blur, 0, 64, `${field}.blur`), 2);
    for (const k of ['offsetX', 'offsetY']) {
        if (k in obj) out[k] = round(clampNum(obj[k], -32, 32, `${field}.${k}`), 2);
    }
    if ('width' in obj) out.width = round(clampNum(obj.width, 0, 16, `${field}.width`), 2);
    if ('radius' in obj) out.radius = round(clampNum(obj.radius, 0, 64, `${field}.radius`), 2);
    return out;
}

function validateAndNormalize(config) {
    if (!config || typeof config !== 'object' || Array.isArray(config)) {
        throw new Error('配置顶层必须是对象');
    }
    const cfg = JSON.parse(JSON.stringify(config));
    const version = cfg.schemaVersion ?? 1;
    if (version !== 1) throw new Error(`不支持的 schemaVersion: ${JSON.stringify(version)}`);
    cfg.schemaVersion = 1;
    for (const section of ['layout', 'typography', 'effects']) {
        if (!cfg[section] || typeof cfg[section] !== 'object' || Array.isArray(cfg[section])) {
            throw new Error(`缺少或非法的 ${section} section`);
        }
    }

    const layout = rect(cfg.layout, 'layout');
    const anchor = layout.anchor ?? 'bottom-center';
    if (!ANCHORS.has(anchor)) throw new Error(`未知 anchor: ${JSON.stringify(anchor)}`);
    const alignment = layout.alignment ?? 'center';
    if (!ALIGNMENTS.has(alignment)) throw new Error(`未知 alignment: ${JSON.stringify(alignment)}`);
    layout.anchor = anchor;
    layout.alignment = alignment;
    layout.maxLines = Math.trunc(clampNum(layout.maxLines ?? 2, 1, 5, 'layout.maxLines'));
    layout.safeMargin = round(clampNum(layout.safeMargin ?? 0.03, 0, 0.2, 'layout.safeMargin'), 4);
    cfg.layout = layout;

    const typo = { ...cfg.typography };
    const family = typo.fontFamily ?? 'sans-serif';
    if (typeof family !== 'string' || !family.trim()) {
        throw new Error('typography.fontFamily 必须是非空字符串');
    }
    typo.fontFamily = family.trim();
    // fontSizePx 以 1080p 高度为基准，渲染端按实际高度等比缩放
    typo.fontSizePx = round(clampNum(typo.fontSizePx ?? 36, 12, 96, 'typography.fontSizePx'), 2);
    const weight = Math.trunc(clampNum(typo.fontWeight ?? 600, 100, 900, 'typography.fontWeight'));
    typo.fontWeight = Math.round(weight / 100) * 100;
    typo.color = color(typo.color ?? '#FFFFFF', 'typography.color');
    if ('accentColor' in typo) typo.accentColor = color(typo.accentColor, 'typography.accentColor');
    typo.lineHeight = round(clampNum(typo.lineHeight ?? 1.35, 1, 2.5, 'typography.lineHeight'), 3);
    typo.letterSpacing = round(clampNum(typo.letterSpacing ?? 0, -2, 10, 'typography.letterSpacing'), 2);
    cfg.typography = typo;

    cfg.effects = {
        ...cfg.effects,
        shadow: effect(cfg.effects.shadow, 'effects.shadow', '#000000'),
        stroke: effect(cfg.effects.stroke, 'effects.stroke', '#000000'),
        background: effect(cfg.effects.background, 'effects.background', '#000000'),
    };

    const avoid = cfg.avoidRegions ?? [];
    if (!Array.isArray(avoid)) throw new Error('avoidRegions 必须是数组');
    cfg.avoidRegions = avoid.map((region, i) => {
        const r = rect(region, `avoidRegions[${i}]`);
        r.confidence = round(clampNum(r.confidence ?? 0.5, 0, 1, `avoidRegions[${i}].confidence`), 3);
        const reason = r.reason ?? '';
        if (typeof reason !== 'string') throw new Error(`avoidRegions[${i}].reason 必须是字符串`);
        r.reason = reason;
        return r;
    });

    const reason = cfg.reason ?? '';
    if (typeof reason !== 'string') throw new Error('reason 必须是字符串');
    cfg.reason = reason;
    if ('meta' in cfg && (typeof cfg.meta !== 'object' || cfg.meta === null || Array.isArray(cfg.meta))) {
        throw new Error('meta 必须是对象');
    }
    return cfg;
}

// ---------------------------------------------------------------- analysis
// 移植 analysis.py。输入 RGBA 像素（alpha 忽略，与 PIL convert('RGB') 一致），
// 内部盒式降采样到宽 <=320 后统计。

const ANALYSIS_WIDTH = 320;
const GRID_COLS = 3;
const GRID_ROWS = 3;
const EDGE_THRESHOLD = 24; // 灰度差阈值（0~255）

function downscaleRgba(data, width, height, targetWidth) {
    if (width <= targetWidth) return { data, width, height };
    const w = targetWidth;
    const h = Math.max(1, Math.round(height * targetWidth / width));
    const out = new Uint8ClampedArray(w * h * 4);
    for (let y = 0; y < h; y += 1) {
        const y0 = Math.floor(y * height / h);
        const y1 = Math.max(y0 + 1, Math.floor((y + 1) * height / h));
        for (let x = 0; x < w; x += 1) {
            const x0 = Math.floor(x * width / w);
            const x1 = Math.max(x0 + 1, Math.floor((x + 1) * width / w));
            let r = 0; let g = 0; let b = 0; let n = 0;
            for (let yy = y0; yy < y1; yy += 1) {
                let i = (yy * width + x0) * 4;
                for (let xx = x0; xx < x1; xx += 1, i += 4) {
                    r += data[i]; g += data[i + 1]; b += data[i + 2]; n += 1;
                }
            }
            const o = (y * w + x) * 4;
            out[o] = r / n; out[o + 1] = g / n; out[o + 2] = b / n; out[o + 3] = 255;
        }
    }
    return { data: out, width: w, height: h };
}

function dominantColors(small, top = 5) {
    // 32 级量化直方图取主色（原型在宽<=160 的图上做）
    const img = downscaleRgba(small.data, small.width, small.height, 160);
    const buckets = new Map();
    let total = 0;
    for (let i = 0; i < img.data.length; i += 4) {
        const r = img.data[i]; const g = img.data[i + 1]; const b = img.data[i + 2];
        const key = `${r >> 5},${g >> 5},${b >> 5}`;
        let acc = buckets.get(key);
        if (!acc) { acc = [0, 0, 0, 0]; buckets.set(key, acc); }
        acc[0] += r; acc[1] += g; acc[2] += b; acc[3] += 1;
        total += 1;
    }
    return [...buckets.values()]
        .sort((a, b) => b[3] - a[3])
        .slice(0, top)
        .map((a) => ({ color: hexOf(a[0] / a[3], a[1] / a[3], a[2] / a[3]), proportion: round(a[3] / total, 4) }));
}

function avoidRegions(cells) {
    // 高复杂度或高饱和+有边缘的格子视为疑似主体，水平相邻合并
    const flagged = new Map();
    for (const c of cells) {
        const score = Math.max(
            Math.min(c.edgeDensity * 4, 1),
            c.edgeDensity > 0.03 ? c.saturation : 0,
        );
        if (c.edgeDensity > 0.08 || (c.saturation > 0.55 && c.edgeDensity > 0.03)) {
            flagged.set(`${c.row},${c.col}`, clamp01(0.4 + 0.6 * score));
        }
    }
    const regions = [];
    for (let row = 0; row < GRID_ROWS; row += 1) {
        let col = 0;
        while (col < GRID_COLS) {
            if (!flagged.has(`${row},${col}`)) { col += 1; continue; }
            const start = col;
            const confs = [];
            while (col < GRID_COLS && flagged.has(`${row},${col}`)) {
                confs.push(flagged.get(`${row},${col}`));
                col += 1;
            }
            regions.push({
                x: round(start / GRID_COLS, 4),
                y: round(row / GRID_ROWS, 4),
                width: round((col - start) / GRID_COLS, 4),
                height: round(1 / GRID_ROWS, 4),
                confidence: round(confs.reduce((a, b) => a + b, 0) / confs.length, 3),
                reason: '高复杂度/高饱和区域，疑似主体，歌词应避让',
            });
        }
    }
    return regions;
}

/**
 * 分析一帧 RGBA 像素。返回与原型 ImageAnalysis.to_dict() 同形的对象，
 * 外加 regionStats(x,y,w,h) 与原始尺寸（不进 JSON 时由调用方摘除）。
 */
function analyzePixels(data, width, height) {
    if (!data || width < 1 || height < 1 || data.length < width * height * 4) {
        throw new Error('analyzePixels: 像素数据不完整');
    }
    const small = downscaleRgba(data, width, height, ANALYSIS_WIDTH);
    const w = small.width;
    const h = small.height;
    const px = small.data;
    // 灰度：PIL convert('L') 的 ITU-R 601-2 系数
    const gray = new Float64Array(w * h);
    const lum = new Float64Array(w * h);
    const sat = new Float64Array(w * h);
    for (let i = 0, p = 0; p < w * h; p += 1, i += 4) {
        const r = px[i]; const g = px[i + 1]; const b = px[i + 2];
        gray[p] = (r * 299 + g * 587 + b * 114) / 1000;
        lum[p] = (0.2126 * r + 0.7152 * g + 0.0722 * b) / 255;
        sat[p] = rgbToHsv(r / 255, g / 255, b / 255)[1];
    }

    const edge = new Uint8Array(w * h);
    let edgeCount = 0;
    for (let y = 0; y < h; y += 1) {
        for (let x = 0; x < w; x += 1) {
            const p = y * w + x;
            if ((x + 1 < w && Math.abs(gray[p] - gray[p + 1]) > EDGE_THRESHOLD)
                || (y + 1 < h && Math.abs(gray[p] - gray[p + w]) > EDGE_THRESHOLD)) {
                edge[p] = 1;
                edgeCount += 1;
            }
        }
    }
    const complexity = edgeCount / (w * h);

    let lumSum = 0; let lumSq = 0; let satSum = 0;
    for (let p = 0; p < w * h; p += 1) {
        lumSum += lum[p]; lumSq += lum[p] * lum[p]; satSum += sat[p];
    }
    const n = w * h;
    const meanLum = lumSum / n;
    const lumStd = Math.sqrt(Math.max(0, lumSq / n - meanLum ** 2));
    const brightness = meanLum < 0.35 ? 'dark' : meanLum > 0.65 ? 'light' : 'mixed';

    const cells = [];
    for (let row = 0; row < GRID_ROWS; row += 1) {
        for (let col = 0; col < GRID_COLS; col += 1) {
            const x0 = Math.floor(col * w / GRID_COLS);
            const x1 = Math.floor((col + 1) * w / GRID_COLS);
            const y0 = Math.floor(row * h / GRID_ROWS);
            const y1 = Math.floor((row + 1) * h / GRID_ROWS);
            const cnt = Math.max(1, (x1 - x0) * (y1 - y0));
            let lSum = 0; let lSq = 0; let sSum = 0; let eCnt = 0;
            for (let y = y0; y < y1; y += 1) {
                for (let x = x0; x < x1; x += 1) {
                    const p = y * w + x;
                    lSum += lum[p]; lSq += lum[p] * lum[p]; sSum += sat[p];
                    if (edge[p]) eCnt += 1;
                }
            }
            const cLum = lSum / cnt;
            const cStd = Math.sqrt(Math.max(0, lSq / cnt - cLum ** 2));
            const cSat = sSum / cnt;
            const cEdge = eCnt / cnt;
            // 留白 = 边缘少、饱和低、亮度均匀
            const whitespace = clamp01(1 - (0.55 * Math.min(cEdge * 4, 1)
                + 0.25 * cSat + 0.20 * Math.min(cStd * 3, 1)));
            cells.push({
                col, row,
                x: col / GRID_COLS, y: row / GRID_ROWS,
                width: 1 / GRID_COLS, height: 1 / GRID_ROWS,
                luminance: cLum, luminanceStd: cStd, saturation: cSat,
                edgeDensity: cEdge, whitespaceScore: whitespace,
            });
        }
    }

    return {
        width, height,
        dominantColors: dominantColors(small),
        meanLuminance: meanLum,
        luminanceStd: lumStd,
        brightness,
        meanSaturation: satSum / n,
        complexity,
        cells,
        avoidRegions: avoidRegions(cells),
        /** 任意相对矩形内的平均亮度与亮度标准差（原型 region_stats，灰度口径）。 */
        regionStats(x, y, rw, rh) {
            const x0 = Math.floor(x * w);
            const y0 = Math.floor(y * h);
            const x1 = Math.min(w, Math.max(x0 + 1, Math.floor((x + rw) * w)));
            const y1 = Math.min(h, Math.max(y0 + 1, Math.floor((y + rh) * h)));
            let sum = 0; let cnt = 0;
            for (let yy = y0; yy < y1; yy += 1) {
                for (let xx = x0; xx < x1; xx += 1) { sum += gray[yy * w + xx] / 255; cnt += 1; }
            }
            const mean = sum / cnt;
            let varSum = 0;
            for (let yy = y0; yy < y1; yy += 1) {
                for (let xx = x0; xx < x1; xx += 1) {
                    const d = gray[yy * w + xx] / 255 - mean;
                    varSum += d * d;
                }
            }
            return [mean, Math.sqrt(varSum / cnt)];
        },
        toJSON() {
            return {
                dominantColors: this.dominantColors,
                meanLuminance: round(this.meanLuminance, 4),
                luminanceStd: round(this.luminanceStd, 4),
                brightness: this.brightness,
                meanSaturation: round(this.meanSaturation, 4),
                complexity: round(this.complexity, 4),
                grid: this.cells.map((c) => ({
                    col: c.col, row: c.row,
                    x: round(c.x, 4), y: round(c.y, 4),
                    width: round(c.width, 4), height: round(c.height, 4),
                    luminance: round(c.luminance, 4),
                    luminanceStd: round(c.luminanceStd, 4),
                    saturation: round(c.saturation, 4),
                    edgeDensity: round(c.edgeDensity, 4),
                    whitespaceScore: round(c.whitespaceScore, 4),
                })),
            };
        },
    };
}

// ---------------------------------------------------------------- layout
// 移植 layout.py：9 锚点候选评分 + 按区域亮度选字色 + 复杂画面加底衬。

// [anchor, x, y, width, height, alignment, 位置偏好分]
const CANDIDATES = [
    ['bottom-center', 0.15, 0.72, 0.70, 0.20, 'center', 0.12],
    ['bottom-left', 0.05, 0.70, 0.45, 0.22, 'left', 0.10],
    ['bottom-right', 0.50, 0.70, 0.45, 0.22, 'right', 0.08],
    ['top-center', 0.15, 0.06, 0.70, 0.20, 'center', 0.02],
    ['top-left', 0.05, 0.06, 0.45, 0.22, 'left', 0.00],
    ['top-right', 0.50, 0.06, 0.45, 0.22, 'right', 0.00],
    ['left-middle', 0.04, 0.34, 0.38, 0.32, 'left', -0.02],
    ['right-middle', 0.58, 0.34, 0.38, 0.32, 'right', -0.02],
    ['center', 0.25, 0.38, 0.50, 0.24, 'center', -0.08],
];

const overlapArea = (a, b) => {
    const x = Math.max(0, Math.min(a[0] + a[2], b[0] + b[2]) - Math.max(a[0], b[0]));
    const y = Math.max(0, Math.min(a[1] + a[3], b[1] + b[3]) - Math.max(a[1], b[1]));
    return x * y;
};

function scoreCandidate(analysis, cand) {
    const [, x, y, w, h, , pref] = cand;
    const rectArr = [x, y, w, h];
    const area = w * h;
    const whitespace = analysis.cells.reduce(
        (sum, c) => sum + c.whitespaceScore * overlapArea(rectArr, [c.x, c.y, c.width, c.height]), 0,
    ) / area;
    const avoidOverlap = analysis.avoidRegions.reduce(
        (sum, r) => sum + overlapArea(rectArr, [r.x, r.y, r.width, r.height]), 0,
    ) / area;
    return whitespace - 0.6 * avoidOverlap + pref;
}

function accentColor(analysis, darkText) {
    let best = null;
    let bestSat = -1;
    for (const item of analysis.dominantColors) {
        const hexv = item.color.replace('#', '');
        const [r, g, b] = [0, 2, 4].map((i) => parseInt(hexv.slice(i, i + 2), 16) / 255);
        const hsv = rgbToHsv(r, g, b);
        if (hsv[1] > bestSat) { best = hsv; bestSat = hsv[1]; }
    }
    if (!best || bestSat < 0.15) return darkText ? '#3A6EA5' : '#FFD166';
    const [r, g, b] = hsvToRgb(best[0], Math.max(best[1], 0.55), darkText ? 0.55 : 0.95);
    return hexOf(r * 255, g * 255, b * 255);
}

function generateLayout(analysis) {
    let best = CANDIDATES[0];
    let bestScore = -Infinity;
    for (const cand of CANDIDATES) {
        const score = scoreCandidate(analysis, cand);
        if (score > bestScore) { bestScore = score; best = cand; }
    }
    const [anchor, x, y, w, h, alignment] = best;
    const [regionLum, regionStd] = analysis.regionStats(x, y, w, h);
    const darkText = regionLum >= 0.55;
    const textColor = darkText ? '#1A1D24' : '#FFFFFF';

    let fontSize = w >= 0.6 ? 40 : w >= 0.4 ? 34 : 30;
    if (analysis.complexity > 0.12) fontSize += 4;

    const needBackdrop = regionStd > 0.16 || analysis.complexity > 0.15;
    const brightnessZh = { dark: '偏暗', light: '偏亮', mixed: '明暗混合' }[analysis.brightness];
    const reason = `画面整体${brightnessZh}（平均亮度 ${analysis.meanLuminance.toFixed(2)}），`
        + `复杂度 ${analysis.complexity.toFixed(2)}；`
        + `候选区域中 ${anchor} 留白评分最高且与疑似主体避让区`
        + `（${analysis.avoidRegions.length} 处）重叠最少，故歌词置于此处；`
        + `该区域亮度 ${regionLum.toFixed(2)}，选用${darkText ? '深色' : '白色'}字`
        + (needBackdrop ? '并加半透明底衬保证可读性。' : '并以阴影保证可读性。');

    return validateAndNormalize({
        schemaVersion: 1,
        layout: { anchor, x, y, width: w, height: h, alignment, maxLines: 2, safeMargin: 0.03 },
        typography: {
            fontFamily: 'Microsoft YaHei UI, sans-serif',
            fontSizePx: fontSize, fontWeight: 600,
            color: textColor,
            accentColor: accentColor(analysis, darkText),
            lineHeight: 1.35, letterSpacing: 0.5,
        },
        effects: {
            shadow: {
                enabled: true, color: darkText ? '#FFFFFF' : '#000000',
                opacity: darkText ? 0.45 : 0.6, blur: 8, offsetX: 0, offsetY: 2,
            },
            stroke: {
                enabled: !needBackdrop, color: darkText ? '#FFFFFF' : '#000000',
                opacity: 0.35, width: 1,
            },
            background: {
                enabled: needBackdrop, color: darkText ? '#FFFFFF' : '#000000',
                opacity: needBackdrop ? 0.35 : 0, radius: 16,
            },
        },
        avoidRegions: analysis.avoidRegions,
        reason,
    });
}

/** 无壁纸感知时的默认排版（底部居中白字 + 阴影），与候选表 bottom-center 一致。 */
function defaultLayout(reason = '未感知到壁纸，使用默认排版。') {
    return validateAndNormalize({
        schemaVersion: 1,
        layout: {
            anchor: 'bottom-center', x: 0.15, y: 0.72, width: 0.70, height: 0.20,
            alignment: 'center', maxLines: 2, safeMargin: 0.03,
        },
        typography: {
            fontFamily: 'Microsoft YaHei UI, sans-serif',
            fontSizePx: 40, fontWeight: 600, color: '#FFFFFF', accentColor: '#FFD166',
            lineHeight: 1.35, letterSpacing: 0.5,
        },
        effects: {
            shadow: { enabled: true, color: '#000000', opacity: 0.6, blur: 8, offsetX: 0, offsetY: 2 },
            stroke: { enabled: true, color: '#000000', opacity: 0.35, width: 1 },
            background: { enabled: false, color: '#000000', opacity: 0, radius: 16 },
        },
        avoidRegions: [],
        reason,
        meta: { source: 'default', cached: false },
    });
}

// ---------------------------------------------------------------- PNG 解码子集
// 无第三方库约束下的兜底：非交错、位深 8/16、颜色类型 0(灰)/2(RGB)/3(调色板)/
// 4(灰+alpha)/6(RGBA)。交错(Adam7)与低位深明确抛 unsupported，调用方回退。
// 主路径是 Electron nativeImage（见 index.cjs），JPEG 等格式靠它；本解码器只保 PNG。

const PNG_SIGNATURE = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
const isPng = (buf) => Buffer.isBuffer(buf) && buf.length > 8 && buf.subarray(0, 8).equals(PNG_SIGNATURE);

function paeth(a, b, c) {
    const p = a + b - c;
    const pa = Math.abs(p - a);
    const pb = Math.abs(p - b);
    const pc = Math.abs(p - c);
    if (pa <= pb && pa <= pc) return a;
    return pb <= pc ? b : c;
}

function decodePng(buf) {
    if (!isPng(buf)) throw new Error('not-png');
    let offset = 8;
    let ihdr = null;
    let palette = null;
    const idat = [];
    while (offset + 8 <= buf.length) {
        const length = buf.readUInt32BE(offset);
        const type = buf.toString('ascii', offset + 4, offset + 8);
        const dataStart = offset + 8;
        const dataEnd = dataStart + length;
        if (dataEnd > buf.length) throw new Error('png-truncated');
        const chunk = buf.subarray(dataStart, dataEnd);
        if (type === 'IHDR') {
            ihdr = {
                width: chunk.readUInt32BE(0),
                height: chunk.readUInt32BE(4),
                bitDepth: chunk[8],
                colorType: chunk[9],
                interlace: chunk[12],
            };
        } else if (type === 'PLTE') {
            palette = chunk;
        } else if (type === 'IDAT') {
            idat.push(chunk);
        } else if (type === 'IEND') {
            break;
        }
        offset = dataEnd + 4; // 跳过 CRC（不校验，分析用途可容忍）
    }
    if (!ihdr) throw new Error('png-no-ihdr');
    const { width, height, bitDepth, colorType, interlace } = ihdr;
    if (width < 1 || height < 1 || width * height > 64 * 1024 * 1024) {
        throw new Error(`png-unsupported-size:${width}x${height}`);
    }
    if (interlace !== 0) throw new Error('png-unsupported-interlace');
    if (bitDepth !== 8 && bitDepth !== 16) throw new Error(`png-unsupported-bit-depth:${bitDepth}`);
    const channels = { 0: 1, 2: 3, 3: 1, 4: 2, 6: 4 }[colorType];
    if (!channels) throw new Error(`png-unsupported-color-type:${colorType}`);
    if (colorType === 3 && !palette) throw new Error('png-no-palette');

    const bytesPerSample = bitDepth / 8;
    const bpp = channels * bytesPerSample; // 每像素字节数（过滤器步长）
    const rowBytes = width * bpp;
    const raw = zlib.inflateSync(Buffer.concat(idat), { maxOutputLength: (rowBytes + 1) * height + 1024 });
    if (raw.length < (rowBytes + 1) * height) throw new Error('png-truncated-data');

    const rows = Buffer.alloc(rowBytes * height);
    for (let y = 0; y < height; y += 1) {
        const filter = raw[y * (rowBytes + 1)];
        const src = raw.subarray(y * (rowBytes + 1) + 1, (y + 1) * (rowBytes + 1));
        const dst = rows.subarray(y * rowBytes, (y + 1) * rowBytes);
        const prev = y > 0 ? rows.subarray((y - 1) * rowBytes, y * rowBytes) : null;
        for (let i = 0; i < rowBytes; i += 1) {
            const left = i >= bpp ? dst[i - bpp] : 0;
            const up = prev ? prev[i] : 0;
            const upLeft = prev && i >= bpp ? prev[i - bpp] : 0;
            let predictor = 0;
            if (filter === 1) predictor = left;
            else if (filter === 2) predictor = up;
            else if (filter === 3) predictor = Math.floor((left + up) / 2);
            else if (filter === 4) predictor = paeth(left, up, upLeft);
            else if (filter !== 0) throw new Error(`png-bad-filter:${filter}`);
            dst[i] = (src[i] + predictor) & 0xff;
        }
    }

    const out = new Uint8ClampedArray(width * height * 4);
    const sample = (pixel, channel) => rows[pixel * bpp + channel * bytesPerSample]; // 16 位取高字节
    for (let p = 0; p < width * height; p += 1) {
        const o = p * 4;
        if (colorType === 0) {
            const v = sample(p, 0);
            out[o] = v; out[o + 1] = v; out[o + 2] = v; out[o + 3] = 255;
        } else if (colorType === 2) {
            out[o] = sample(p, 0); out[o + 1] = sample(p, 1); out[o + 2] = sample(p, 2); out[o + 3] = 255;
        } else if (colorType === 3) {
            const idx = sample(p, 0) * 3;
            out[o] = palette[idx] ?? 0; out[o + 1] = palette[idx + 1] ?? 0;
            out[o + 2] = palette[idx + 2] ?? 0; out[o + 3] = 255;
        } else if (colorType === 4) {
            const v = sample(p, 0);
            out[o] = v; out[o + 1] = v; out[o + 2] = v; out[o + 3] = sample(p, 1);
        } else {
            out[o] = sample(p, 0); out[o + 1] = sample(p, 1);
            out[o + 2] = sample(p, 2); out[o + 3] = sample(p, 3);
        }
    }
    return { data: out, width, height, format: 'PNG' };
}

// ---------------------------------------------------------------- 指纹与缓存
// 移植 fingerprint.py。缓存文件 {sha256: config}，读写由调用方注入（main 里落
// api.storage.paths.cache 下、原子写）；损坏/缺失视为未命中。

function fingerprintBuffer(buf, width, height, format) {
    const sha256 = crypto.createHash('sha256').update(buf).digest('hex');
    return {
        fingerprint: `sha256:${sha256}:${width}x${height}:${buf.length}`,
        sha256,
        fileSize: buf.length,
        width,
        height,
        format: format || 'UNKNOWN',
    };
}

class LayoutCache {
    /** read: () => string|null；write: (string) => void。maxEntries 防无限增长。 */
    constructor(read, write, maxEntries = 64) {
        this.read = read;
        this.write = write;
        this.maxEntries = maxEntries;
    }

    load() {
        try {
            const data = JSON.parse(this.read() ?? '');
            return data && typeof data === 'object' && !Array.isArray(data) ? data : {};
        } catch {
            return {};
        }
    }

    get(sha256) {
        const value = this.load()[sha256];
        return value && typeof value === 'object' && !Array.isArray(value) ? value : null;
    }

    put(sha256, config) {
        const data = this.load();
        delete data[sha256]; // 重新插入到末尾，兼作 LRU 顺序
        data[sha256] = config;
        const keys = Object.keys(data);
        while (keys.length > this.maxEntries) delete data[keys.shift()];
        this.write(JSON.stringify(data, null, 2));
    }
}

// ---------------------------------------------------------------- Wallpaper Engine 纯逻辑
// 依据 research/WALLPAPER_ENGINE_RESEARCH.md：官方 CLI
//   wallpaper64.exe -control getWallpaper [-monitor N]
// 把当前壁纸路径输出到 stdout；无事件订阅，只能轮询比路径。
// 返回路径形态官方未写明（Scene 可能是 project.json 或 scene.pkg），故分类容错。

const winPath = path.win32;

const IMAGE_EXTS = new Set(['.png', '.jpg', '.jpeg', '.gif', '.bmp', '.webp']);
const VIDEO_EXTS = new Set(['.mp4', '.webm', '.mov', '.m4v', '.avi', '.wmv']);

/** 解析 getWallpaper 的 stdout：取第一条非空行，去掉首尾引号。无输出返回 null。 */
function parseGetWallpaperOutput(stdout) {
    if (typeof stdout !== 'string') return null;
    for (const line of stdout.split(/\r?\n/)) {
        const trimmed = line.trim().replace(/^"+|"+$/g, '').trim();
        if (trimmed) return trimmed;
    }
    return null;
}

/**
 * wallpaper64.exe 候选路径（按优先级）：用户设置项 > 常见 Steam 库位置。
 * 设置项可以是 exe 本身，也可以是 wallpaper_engine 目录。
 * env 注入以便单测（ProgramFiles / ProgramFiles(x86)）。
 */
function weExeCandidates({ configured = '', env = {} } = {}) {
    const candidates = [];
    const push = (p) => { if (p && !candidates.includes(p)) candidates.push(p); };
    const cfg = typeof configured === 'string' ? configured.trim() : '';
    if (cfg) {
        if (/\.exe$/i.test(cfg)) push(cfg);
        else {
            push(winPath.join(cfg, 'wallpaper64.exe'));
            push(winPath.join(cfg, 'wallpaper32.exe'));
        }
    }
    const steamRoots = [];
    if (env['ProgramFiles(x86)']) steamRoots.push(winPath.join(env['ProgramFiles(x86)'], 'Steam'));
    if (env.ProgramFiles) steamRoots.push(winPath.join(env.ProgramFiles, 'Steam'));
    steamRoots.push(
        'C:\\Program Files (x86)\\Steam',
        'C:\\Program Files\\Steam',
        'D:\\SteamLibrary',
        'D:\\Steam',
        'E:\\SteamLibrary',
        'E:\\Steam',
        'F:\\SteamLibrary',
    );
    for (const root of steamRoots) {
        push(winPath.join(root, 'steamapps', 'common', 'wallpaper_engine', 'wallpaper64.exe'));
    }
    for (const root of steamRoots) {
        push(winPath.join(root, 'steamapps', 'common', 'wallpaper_engine', 'wallpaper32.exe'));
    }
    return candidates;
}

/** 按扩展名粗分 getWallpaper 返回的路径。 */
function classifyWallpaperPath(wallpaperPath) {
    const ext = winPath.extname(wallpaperPath || '').toLowerCase();
    const base = winPath.basename(wallpaperPath || '').toLowerCase();
    if (IMAGE_EXTS.has(ext)) return { kind: 'image', ext };
    if (VIDEO_EXTS.has(ext)) return { kind: 'video', ext };
    if (base === 'project.json') return { kind: 'project', ext };
    if (ext === '.pkg') return { kind: 'scene', ext };
    if (ext === '.html' || ext === '.htm') return { kind: 'web', ext };
    if (ext === '.exe') return { kind: 'app', ext };
    return { kind: 'unknown', ext };
}

/** 容错解析 project.json 文本（去 BOM、字段类型不对就当没有）。 */
function parseProjectJson(text) {
    try {
        const data = JSON.parse(String(text).replace(/^\uFEFF/, ''));
        if (!data || typeof data !== 'object' || Array.isArray(data)) return null;
        const str = (v) => (typeof v === 'string' && v.trim() ? v.trim() : null);
        return {
            type: str(data.type),
            file: str(data.file),
            preview: str(data.preview),
            title: str(data.title),
        };
    } catch {
        return null;
    }
}

/**
 * 给定壁纸路径与（可能为 null 的）project.json 内容，排出取图候选（绝对路径，按序试）：
 * - 静态图：原图直读；
 * - 视频：仅预览图兜底（无抽帧，见 README 注明）；
 * - Scene/Web/App/未知：project.json 的 preview，及目录下常见 preview.* 兜底。
 * 返回 [{ path, source: 'file'|'preview'|'video-preview' }]。
 */
function imageCandidates(wallpaperPath, project) {
    const { kind } = classifyWallpaperPath(wallpaperPath);
    const dir = winPath.dirname(wallpaperPath);
    const out = [];
    const push = (p, source) => {
        if (p && !out.some((c) => c.path.toLowerCase() === p.toLowerCase())) out.push({ path: p, source });
    };
    if (kind === 'image') {
        push(wallpaperPath, 'file');
        return out;
    }
    const previewSource = kind === 'video' ? 'video-preview' : 'preview';
    if (project?.preview) push(winPath.join(dir, project.preview), previewSource);
    // project.json 的 file 若指向静态图（如图片类工程），也值得一试
    if (project?.file && IMAGE_EXTS.has(winPath.extname(project.file).toLowerCase())) {
        push(winPath.join(dir, project.file), 'file');
    }
    for (const name of ['preview.jpg', 'preview.png', 'preview.gif', 'preview.jpeg']) {
        push(winPath.join(dir, name), previewSource);
    }
    return out;
}

/**
 * 路径变化防抖：新路径需连续出现 required 次才算稳定切换，
 * 避免播放列表/加载途中的瞬时值触发分析。feed 返回 { stable, changed }。
 */
function createPathDebouncer(required = 2) {
    let stable = null;
    let pending = null;
    let seen = 0;
    return {
        feed(next) {
            if (next === stable) { pending = null; seen = 0; return { stable, changed: false }; }
            if (next === pending) seen += 1;
            else { pending = next; seen = 1; }
            if (seen >= required) {
                stable = pending;
                pending = null;
                seen = 0;
                return { stable, changed: true };
            }
            return { stable, changed: false };
        },
        get stable() { return stable; },
        reset() { stable = null; pending = null; seen = 0; },
    };
}

// ---------------------------------------------------------------- 设置

const LOCK_POSITIONS = ['auto', ...ANCHORS];

const DEFAULT_SETTINGS = Object.freeze({
    enabled: true,
    wePath: '',
    pollSec: 5,
    lockPosition: 'auto',
    strength: 1,
});

/** 把 client 传来 / 存储里读到的设置钳制成合法形状（未知键丢弃）。 */
function normalizeSettings(raw, prev = DEFAULT_SETTINGS) {
    const src = raw && typeof raw === 'object' ? raw : {};
    const base = { ...DEFAULT_SETTINGS, ...prev };
    const pollSec = Number(src.pollSec ?? base.pollSec);
    const strength = Number(src.strength ?? base.strength);
    return {
        enabled: src.enabled === undefined ? Boolean(base.enabled) : Boolean(src.enabled),
        wePath: typeof src.wePath === 'string' ? src.wePath.trim() : String(base.wePath ?? ''),
        pollSec: Number.isFinite(pollSec) ? clamp(Math.round(pollSec), 2, 60) : DEFAULT_SETTINGS.pollSec,
        lockPosition: LOCK_POSITIONS.includes(src.lockPosition) ? src.lockPosition : base.lockPosition,
        strength: Number.isFinite(strength) ? clamp01(strength) : DEFAULT_SETTINGS.strength,
    };
}

module.exports = {
    ANCHORS,
    ALIGNMENTS,
    CANDIDATES,
    DEFAULT_SETTINGS,
    LOCK_POSITIONS,
    LayoutCache,
    analyzePixels,
    classifyWallpaperPath,
    createPathDebouncer,
    decodePng,
    defaultLayout,
    fingerprintBuffer,
    generateLayout,
    imageCandidates,
    isPng,
    normalizeSettings,
    parseGetWallpaperOutput,
    parseProjectJson,
    validateAndNormalize,
    weExeCandidates,
    // 供测试/复用的小工具
    _internals: { clamp01, downscaleRgba, hsvToRgb, rgbToHsv, scoreCandidate },
};
