// tests/core.test.cjs — lib/core.cjs 单元测试（node --test）。
// 覆盖：本地 CV 分析、排版生成、校验钳制、指纹缓存、PNG 解码子集、
// Wallpaper Engine 路径/输出解析、防抖、设置规范化。无外部文件依赖。

'use strict';

const assert = require('node:assert/strict');
const test = require('node:test');
const zlib = require('node:zlib');

const core = require('../lib/core.cjs');

// ---- 合成图工具 ----
function makeImage(width, height, painter) {
    const data = new Uint8ClampedArray(width * height * 4);
    for (let y = 0; y < height; y += 1) {
        for (let x = 0; x < width; x += 1) {
            const [r, g, b] = painter(x / width, y / height, x, y);
            const i = (y * width + x) * 4;
            data[i] = r; data[i + 1] = g; data[i + 2] = b; data[i + 3] = 255;
        }
    }
    return { data, width, height };
}

// 右侧主体：左 2/3 平静浅色，右 1/3 高饱和棋盘（模拟 prototype subject-right）
const subjectRight = () => makeImage(480, 270, (fx, fy, x, y) => {
    if (fx < 0.66) return [200, 220, 230];
    return ((x >> 3) + (y >> 3)) % 2 === 0 ? [240, 30, 30] : [20, 20, 220];
});
const darkCalm = () => makeImage(320, 180, () => [18, 20, 28]);
const lightCalm = () => makeImage(320, 180, () => [235, 238, 240]);

// ---- 分析 ----
test('analyzePixels: 暗色平静图明暗/复杂度/主色', () => {
    const img = darkCalm();
    const a = core.analyzePixels(img.data, img.width, img.height);
    assert.equal(a.brightness, 'dark');
    assert.ok(a.meanLuminance < 0.35);
    assert.equal(a.complexity, 0);
    assert.equal(a.cells.length, 9);
    assert.equal(a.avoidRegions.length, 0);
    assert.match(a.dominantColors[0].color, /^#[0-9A-F]{6}$/);
    assert.ok(a.dominantColors[0].proportion > 0.9);
    const json = a.toJSON();
    assert.equal(json.grid.length, 9);
    assert.equal(json.brightness, 'dark');
});

test('analyzePixels: 右侧主体产生右侧避让区，左侧留白更高', () => {
    const img = subjectRight();
    const a = core.analyzePixels(img.data, img.width, img.height);
    assert.ok(a.avoidRegions.length >= 1, '应检出避让区');
    for (const r of a.avoidRegions) assert.ok(r.x >= 0.66, `避让区应在右侧: ${JSON.stringify(r)}`);
    const leftCell = a.cells.find((c) => c.col === 0 && c.row === 1);
    const rightCell = a.cells.find((c) => c.col === 2 && c.row === 1);
    assert.ok(leftCell.whitespaceScore > rightCell.whitespaceScore);
    assert.ok(a.complexity > 0.03);
});

test('analyzePixels: 像素不完整抛错', () => {
    assert.throws(() => core.analyzePixels(new Uint8ClampedArray(4), 10, 10));
});

// ---- 排版 ----
test('generateLayout: 右侧主体避让到左侧、浅色区用深色字', () => {
    const img = subjectRight();
    const layout = core.generateLayout(core.analyzePixels(img.data, img.width, img.height));
    assert.ok(layout.layout.x + layout.layout.width <= 0.66,
        `歌词不应压到右侧主体: ${JSON.stringify(layout.layout)}`);
    assert.equal(layout.typography.color, '#1A1D24');
    assert.ok(layout.reason.includes(layout.layout.anchor));
    assert.equal(layout.schemaVersion, 1);
});

test('generateLayout: 暗色图用白字并落在底部候选', () => {
    const img = darkCalm();
    const layout = core.generateLayout(core.analyzePixels(img.data, img.width, img.height));
    assert.equal(layout.typography.color, '#FFFFFF');
    assert.ok(layout.layout.anchor.startsWith('bottom-'));
    assert.equal(layout.effects.background.enabled, false);
});

test('generateLayout: 浅色图用深色字', () => {
    const img = lightCalm();
    const layout = core.generateLayout(core.analyzePixels(img.data, img.width, img.height));
    assert.equal(layout.typography.color, '#1A1D24');
});

test('defaultLayout: 合法且为 bottom-center 白字', () => {
    const layout = core.defaultLayout();
    assert.equal(layout.layout.anchor, 'bottom-center');
    assert.equal(layout.typography.color, '#FFFFFF');
    assert.doesNotThrow(() => core.validateAndNormalize(layout));
});

// ---- 校验 ----
const validConfig = () => JSON.parse(JSON.stringify(core.defaultLayout()));

test('validateAndNormalize: 数值越界钳制、矩形不出画面', () => {
    const cfg = validConfig();
    cfg.layout.x = 0.9; cfg.layout.width = 0.9; cfg.layout.y = -1; cfg.layout.height = 2;
    cfg.typography.fontSizePx = 500;
    cfg.typography.color = '#fff';
    cfg.effects.shadow.opacity = 7;
    cfg.avoidRegions = [{ x: 0.99, y: 0.99, width: 0.5, height: 0.5, confidence: 3 }];
    const out = core.validateAndNormalize(cfg);
    assert.ok(out.layout.x + out.layout.width <= 1);
    assert.ok(out.layout.y + out.layout.height <= 1);
    assert.equal(out.typography.fontSizePx, 96);
    assert.equal(out.typography.color, '#FFFFFF');
    assert.equal(out.effects.shadow.opacity, 1);
    assert.ok(out.avoidRegions[0].x + out.avoidRegions[0].width <= 1);
    assert.equal(out.avoidRegions[0].confidence, 1);
});

test('validateAndNormalize: 结构错误拒绝', () => {
    assert.throws(() => core.validateAndNormalize(null));
    assert.throws(() => core.validateAndNormalize({ schemaVersion: 2 }));
    const badAnchor = validConfig(); badAnchor.layout.anchor = 'nowhere';
    assert.throws(() => core.validateAndNormalize(badAnchor), /anchor/);
    const badColor = validConfig(); badColor.typography.color = 'red';
    assert.throws(() => core.validateAndNormalize(badColor), /颜色/);
    const nanCfg = validConfig(); nanCfg.layout.x = NaN;
    assert.throws(() => core.validateAndNormalize(nanCfg));
    const noSection = validConfig(); delete noSection.effects;
    assert.throws(() => core.validateAndNormalize(noSection), /effects/);
});

// ---- 指纹与缓存 ----
test('fingerprintBuffer: sha256 与 id 格式', () => {
    const fp = core.fingerprintBuffer(Buffer.from('hello'), 2, 3, 'PNG');
    assert.equal(fp.sha256, '2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824');
    assert.equal(fp.fingerprint, `sha256:${fp.sha256}:2x3:5`);
    assert.equal(fp.fileSize, 5);
});

test('LayoutCache: 存取、损坏重建、上限修剪', () => {
    let stored = null;
    const cache = new core.LayoutCache(() => stored, (text) => { stored = text; }, 3);
    assert.equal(cache.get('a'), null);
    cache.put('a', { layout: { anchor: 'center' } });
    assert.deepEqual(cache.get('a'), { layout: { anchor: 'center' } });
    stored = '{broken json';
    assert.equal(cache.get('a'), null, '损坏缓存视为未命中');
    cache.put('b', { n: 1 }); // 损坏后 put 应重写
    assert.deepEqual(cache.get('b'), { n: 1 });
    cache.put('c', { n: 2 }); cache.put('d', { n: 3 }); cache.put('e', { n: 4 });
    assert.equal(cache.get('b'), null, '超过上限淘汰最旧');
    assert.deepEqual(cache.get('e'), { n: 4 });
});

// ---- PNG 解码子集 ----
const CRC_TABLE = (() => {
    const table = new Int32Array(256);
    for (let n = 0; n < 256; n += 1) {
        let c = n;
        for (let k = 0; k < 8; k += 1) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
        table[n] = c;
    }
    return table;
})();
function crc32(buf) {
    let c = 0xffffffff;
    for (const byte of buf) c = CRC_TABLE[(c ^ byte) & 0xff] ^ (c >>> 8);
    return (c ^ 0xffffffff) >>> 0;
}
function chunk(type, data) {
    const len = Buffer.alloc(4); len.writeUInt32BE(data.length);
    const body = Buffer.concat([Buffer.from(type, 'ascii'), data]);
    const crc = Buffer.alloc(4); crc.writeUInt32BE(crc32(body));
    return Buffer.concat([len, body, crc]);
}
/** 测试用 PNG 编码器：rows 为每行原始字节（不含过滤字节），filterType 逐行指定。 */
function encodePng({ width, height, bitDepth = 8, colorType, interlace = 0, palette = null, rows, filters }) {
    const ihdr = Buffer.alloc(13);
    ihdr.writeUInt32BE(width, 0); ihdr.writeUInt32BE(height, 4);
    ihdr[8] = bitDepth; ihdr[9] = colorType; ihdr[12] = interlace;
    const bpp = rows[0].length / width;
    const filtered = [];
    rows.forEach((row, y) => {
        const filter = filters ? filters[y % filters.length] : 0;
        const out = Buffer.alloc(row.length);
        for (let i = 0; i < row.length; i += 1) {
            const left = i >= bpp ? row[i - bpp] : 0;
            const up = y > 0 ? rows[y - 1][i] : 0;
            const upLeft = y > 0 && i >= bpp ? rows[y - 1][i - bpp] : 0;
            let predictor = 0;
            if (filter === 1) predictor = left;
            else if (filter === 2) predictor = up;
            else if (filter === 3) predictor = Math.floor((left + up) / 2);
            else if (filter === 4) {
                const p = left + up - upLeft;
                const pa = Math.abs(p - left); const pb = Math.abs(p - up); const pc = Math.abs(p - upLeft);
                predictor = pa <= pb && pa <= pc ? left : pb <= pc ? up : upLeft;
            }
            out[i] = (row[i] - predictor) & 0xff;
        }
        filtered.push(Buffer.from([filter]), out);
    });
    const parts = [Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]), chunk('IHDR', ihdr)];
    if (palette) parts.push(chunk('PLTE', palette));
    parts.push(chunk('IDAT', zlib.deflateSync(Buffer.concat(filtered))), chunk('IEND', Buffer.alloc(0)));
    return Buffer.concat(parts);
}

test('decodePng: RGB 8 位 + 全部过滤器', () => {
    const width = 4; const height = 5;
    const rows = [];
    for (let y = 0; y < height; y += 1) {
        const row = Buffer.alloc(width * 3);
        for (let x = 0; x < width; x += 1) {
            row[x * 3] = x * 60; row[x * 3 + 1] = y * 50; row[x * 3 + 2] = 128;
        }
        rows.push(row);
    }
    const png = encodePng({ width, height, colorType: 2, rows, filters: [0, 1, 2, 3, 4] });
    assert.ok(core.isPng(png));
    const decoded = core.decodePng(png);
    assert.equal(decoded.width, width);
    assert.equal(decoded.height, height);
    // 像素 (3,4): r=180 g=200 b=128
    const i = (4 * width + 3) * 4;
    assert.deepEqual([...decoded.data.subarray(i, i + 4)], [180, 200, 128, 255]);
});

test('decodePng: RGBA / 灰度 / 调色板 / 16 位取高字节', () => {
    const rgba = encodePng({
        width: 1, height: 1, colorType: 6, rows: [Buffer.from([10, 20, 30, 40])],
    });
    assert.deepEqual([...core.decodePng(rgba).data], [10, 20, 30, 40]);

    const gray = encodePng({ width: 2, height: 1, colorType: 0, rows: [Buffer.from([77, 200])] });
    assert.deepEqual([...core.decodePng(gray).data], [77, 77, 77, 255, 200, 200, 200, 255]);

    const pal = encodePng({
        width: 2, height: 1, colorType: 3,
        palette: Buffer.from([255, 0, 0, 0, 255, 0]),
        rows: [Buffer.from([0, 1])],
    });
    assert.deepEqual([...core.decodePng(pal).data], [255, 0, 0, 255, 0, 255, 0, 255]);

    const deep = encodePng({
        width: 1, height: 1, colorType: 2, bitDepth: 16,
        rows: [Buffer.from([0xab, 0xcd, 0x12, 0x34, 0xff, 0x00])],
    });
    assert.deepEqual([...core.decodePng(deep).data], [0xab, 0x12, 0xff, 255]);
});

test('decodePng: 交错/低位深明确不支持，非 PNG 抛错', () => {
    const interlaced = encodePng({
        width: 1, height: 1, colorType: 2, interlace: 1, rows: [Buffer.from([1, 2, 3])],
    });
    assert.throws(() => core.decodePng(interlaced), /interlace/);
    assert.throws(() => core.decodePng(Buffer.from('not a png at all')), /not-png/);
    assert.equal(core.isPng(Buffer.from([0xff, 0xd8, 0xff])), false, 'JPEG 不是 PNG');
});

// ---- Wallpaper Engine 纯逻辑 ----
test('parseGetWallpaperOutput: 路径/引号/空输出', () => {
    assert.equal(
        core.parseGetWallpaperOutput('C:\\Steam\\steamapps\\workshop\\content\\431960\\123\\project.json\r\n'),
        'C:\\Steam\\steamapps\\workshop\\content\\431960\\123\\project.json',
    );
    assert.equal(core.parseGetWallpaperOutput('"D:\\壁纸\\a b.mp4"\n'), 'D:\\壁纸\\a b.mp4');
    assert.equal(core.parseGetWallpaperOutput(''), null);
    assert.equal(core.parseGetWallpaperOutput('\r\n  \n'), null);
    assert.equal(core.parseGetWallpaperOutput(null), null);
});

test('weExeCandidates: 设置项优先、目录补 exe、含常见 Steam 路径', () => {
    const withExe = core.weExeCandidates({ configured: 'X:\\WE\\wallpaper64.exe', env: {} });
    assert.equal(withExe[0], 'X:\\WE\\wallpaper64.exe');
    const withDir = core.weExeCandidates({ configured: 'X:\\WE', env: {} });
    assert.equal(withDir[0], 'X:\\WE\\wallpaper64.exe');
    const auto = core.weExeCandidates({ env: { 'ProgramFiles(x86)': 'C:\\Program Files (x86)' } });
    assert.ok(auto.some((p) => p.endsWith('steamapps\\common\\wallpaper_engine\\wallpaper64.exe')));
    assert.ok(auto.some((p) => p.startsWith('D:\\SteamLibrary')));
    assert.equal(new Set(auto).size, auto.length, '候选不重复');
});

test('classifyWallpaperPath / parseProjectJson', () => {
    assert.equal(core.classifyWallpaperPath('C:\\w\\a.JPG').kind, 'image');
    assert.equal(core.classifyWallpaperPath('C:\\w\\a.mp4').kind, 'video');
    assert.equal(core.classifyWallpaperPath('C:\\w\\project.json').kind, 'project');
    assert.equal(core.classifyWallpaperPath('C:\\w\\scene.pkg').kind, 'scene');
    assert.equal(core.classifyWallpaperPath('C:\\w\\index.html').kind, 'web');
    assert.deepEqual(
        core.parseProjectJson('﻿{"type":"video","file":"a.mp4","preview":"preview.jpg","title":"T"}'),
        { type: 'video', file: 'a.mp4', preview: 'preview.jpg', title: 'T' },
    );
    assert.equal(core.parseProjectJson('not json'), null);
    assert.deepEqual(core.parseProjectJson('{"preview":123}'),
        { type: null, file: null, preview: null, title: null });
});

test('imageCandidates: 静态图直读、视频/Scene 预览兜底', () => {
    assert.deepEqual(
        core.imageCandidates('C:\\pics\\wall.png', null),
        [{ path: 'C:\\pics\\wall.png', source: 'file' }],
    );
    const video = core.imageCandidates(
        'C:\\Steam\\workshop\\123\\movie.mp4',
        { type: 'video', file: 'movie.mp4', preview: 'preview.jpg', title: null },
    );
    assert.equal(video[0].source, 'video-preview');
    assert.ok(video[0].path.endsWith('preview.jpg'));
    const scene = core.imageCandidates('C:\\Steam\\workshop\\456\\scene.pkg', null);
    assert.ok(scene.length >= 3 && scene.every((c) => c.source === 'preview'));
    assert.ok(scene[0].path.endsWith('preview.jpg'));
});

test('createPathDebouncer: 连续两次相同才算切换', () => {
    const d = core.createPathDebouncer(2);
    assert.deepEqual(d.feed('A'), { stable: null, changed: false });
    assert.deepEqual(d.feed('A'), { stable: 'A', changed: true });
    assert.deepEqual(d.feed('A'), { stable: 'A', changed: false });
    assert.deepEqual(d.feed('B'), { stable: 'A', changed: false });
    assert.deepEqual(d.feed('A'), { stable: 'A', changed: false }, '闪回旧值不触发');
    d.feed('B');
    assert.deepEqual(d.feed('B'), { stable: 'B', changed: true });
});

test('normalizeSettings: 钳制与未知值回退', () => {
    assert.deepEqual(core.normalizeSettings(null), { ...core.DEFAULT_SETTINGS });
    const s = core.normalizeSettings({
        enabled: false, wePath: '  X:\\WE  ', pollSec: 999, lockPosition: 'bogus', strength: 2,
    });
    assert.equal(s.enabled, false);
    assert.equal(s.wePath, 'X:\\WE');
    assert.equal(s.pollSec, 60);
    assert.equal(s.lockPosition, 'auto');
    assert.equal(s.strength, 1);
    assert.equal(core.normalizeSettings({ pollSec: 1 }).pollSec, 2);
    assert.equal(core.normalizeSettings({ lockPosition: 'top-left' }).lockPosition, 'top-left');
});
