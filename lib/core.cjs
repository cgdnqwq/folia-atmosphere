// lib/core.cjs — JS 薄壳：全部核心逻辑在 Rust 里（rust-core/，编译为
// lib/folia_atmosphere_core.wasm），这里只做 WASM 加载与 ABI 搬运。
//
// 为什么还有 JS：Folium 的 main/client 入口本身就是 JS（mod.json 的
// main/client 指向 .cjs/.mjs），宿主没有原生模块接口；WASM 是唯一能把
// Rust 核心带进模组的方式。client 侧渲染（client.mjs / client-core.mjs）
// 仍是 JS——渲染进程同步编译大 WASM 受限，且那部分是 DOM/钳制薄层。
//
// ABI：fa_alloc/fa_free/fa_call(op, json) -> [u32 长度][JSON 信封]。

'use strict';

const fs = require('fs');
const path = require('path');

let instance = null;
function wasm() {
    if (!instance) {
        const bytes = fs.readFileSync(path.join(__dirname, 'folia_atmosphere_core.wasm'));
        instance = new WebAssembly.Instance(new WebAssembly.Module(bytes), {});
    }
    return instance.exports;
}

function call(op, input) {
    const ex = wasm();
    const opBytes = Buffer.from(op, 'utf8');
    const inBytes = Buffer.from(JSON.stringify(input ?? {}), 'utf8');
    const opPtr = ex.fa_alloc(opBytes.length);
    const inPtr = ex.fa_alloc(inBytes.length);
    try {
        new Uint8Array(ex.memory.buffer, opPtr, opBytes.length).set(opBytes);
        new Uint8Array(ex.memory.buffer, inPtr, inBytes.length).set(inBytes);
        const outPtr = ex.fa_call(opPtr, opBytes.length, inPtr, inBytes.length);
        const view = new DataView(ex.memory.buffer);
        const len = view.getUint32(outPtr, true);
        const text = Buffer.from(new Uint8Array(ex.memory.buffer, outPtr + 4, len)).toString('utf8');
        ex.fa_free(outPtr, 4 + len);
        const envelope = JSON.parse(text);
        if (!envelope.ok) throw new Error(envelope.error);
        return envelope.result;
    } finally {
        ex.fa_free(opPtr, opBytes.length);
        ex.fa_free(inPtr, inBytes.length);
    }
}

const b64 = (buf) => Buffer.from(buf.buffer ?? buf, buf.byteOffset ?? 0, buf.byteLength ?? buf.length)
    .toString('base64');
const round = (v, d) => Math.round(v * 10 ** d) / 10 ** d;

// analyzePixels 的像素留底：generateLayout / regionStats 要回 Rust 重算，
// 用 WeakMap 挂在分析对象上，不污染 JSON 形状。
const pixelsOf = new WeakMap();

function analyzePixels(data, width, height) {
    if (!data || width < 1 || height < 1 || data.length < width * height * 4) {
        throw new Error('analyzePixels: 像素数据不完整');
    }
    const analysis = call('analyze', { width, height, data_b64: b64(data) });
    pixelsOf.set(analysis, { data, width, height });
    analysis.regionStats = (x, y, w, h) => call('region_stats', {
        width, height, data_b64: b64(data), x, y, w, h,
    });
    analysis.toJSON = function toJSON() {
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
    };
    return analysis;
}

function generateLayout(analysis) {
    const px = pixelsOf.get(analysis);
    if (!px) throw new Error('generateLayout: 分析对象不是 analyzePixels 的结果');
    return call('layout_from_pixels', {
        width: px.width, height: px.height, data_b64: b64(px.data),
    });
}

class LayoutCache {
    constructor(read, write, maxEntries = 64) {
        this.read = read;
        this.write = write;
        this.maxEntries = maxEntries;
    }

    get(sha256) {
        return call('cache_get', { text: this.read(), sha256 });
    }

    put(sha256, config) {
        const { text } = call('cache_put', {
            text: this.read(), sha256, config, maxEntries: this.maxEntries,
        });
        this.write(text);
    }
}

function createPathDebouncer(required = 2) {
    let state = null;
    return {
        feed(next) {
            const out = call('debounce_feed', { state, required, next });
            state = out.state;
            return { stable: out.stable, changed: out.changed };
        },
        get stable() { return state ? state.stable : null; },
        reset() { state = null; },
    };
}

const ANCHORS = new Set([
    'bottom-center', 'bottom-left', 'bottom-right',
    'top-center', 'top-left', 'top-right',
    'left-middle', 'right-middle', 'center',
]);
const ALIGNMENTS = new Set(['left', 'center', 'right']);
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
const LOCK_POSITIONS = ['auto', ...ANCHORS];
const DEFAULT_SETTINGS = Object.freeze({
    enabled: true, wePath: '', pollSec: 5, lockPosition: 'auto', strength: 1,
});

module.exports = {
    ANCHORS,
    ALIGNMENTS,
    CANDIDATES,
    DEFAULT_SETTINGS,
    LOCK_POSITIONS,
    LayoutCache,
    analyzePixels,
    classifyWallpaperPath: (p) => call('classify', { path: p }),
    createPathDebouncer,
    decodePng: (buf) => {
        const out = call('decode_png', { data_b64: b64(buf) });
        return {
            data: new Uint8ClampedArray(Buffer.from(out.data_b64, 'base64')),
            width: out.width, height: out.height, format: out.format,
        };
    },
    defaultLayout: (reason) => call('default_layout', { reason }),
    fingerprintBuffer: (buf, width, height, format) => call('fingerprint', {
        width, height, format, data_b64: b64(buf),
    }),
    generateLayout,
    imageCandidates: (p, project) => call('image_candidates', { path: p, project }),
    isPng: (buf) => Buffer.isBuffer(buf) && call('is_png', { data_b64: b64(buf) }),
    normalizeSettings: (raw, prev) => call('normalize_settings', { raw, prev }),
    parseGetWallpaperOutput: (stdout) => call('we_parse', { stdout }).path,
    parseProjectJson: (text) => call('parse_project', { text }),
    validateAndNormalize: (config) => call('validate', { config }),
    weExeCandidates: ({ configured = '', env = {} } = {}) => call('we_candidates', { configured, env }),
};
