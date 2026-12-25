// lib/client-core.mjs — client 侧纯函数（相对 import，见 visualizer52hz 样本的
// 多文件 client 写法）。不碰 DOM、不碰 folium，可在 Node 下单测。
//
// 职责：防御性钳制 rpc 传来的排版、应用「手动锁定位置 / 适配强度」设置、
// 逐字时间轴、颜色工具。排版的权威校验在 main 的 lib/core.cjs
// validateAndNormalize；这里的钳制只保证渲染不因坏数据崩掉。

export const ANCHOR_RECTS = {
  'bottom-center': { x: 0.15, y: 0.72, width: 0.70, height: 0.20, alignment: 'center' },
  'bottom-left': { x: 0.05, y: 0.70, width: 0.45, height: 0.22, alignment: 'left' },
  'bottom-right': { x: 0.50, y: 0.70, width: 0.45, height: 0.22, alignment: 'right' },
  'top-center': { x: 0.15, y: 0.06, width: 0.70, height: 0.20, alignment: 'center' },
  'top-left': { x: 0.05, y: 0.06, width: 0.45, height: 0.22, alignment: 'left' },
  'top-right': { x: 0.50, y: 0.06, width: 0.45, height: 0.22, alignment: 'right' },
  'left-middle': { x: 0.04, y: 0.34, width: 0.38, height: 0.32, alignment: 'left' },
  'right-middle': { x: 0.58, y: 0.34, width: 0.38, height: 0.32, alignment: 'right' },
  center: { x: 0.25, y: 0.38, width: 0.50, height: 0.24, alignment: 'center' },
};

export const DEFAULT_LAYOUT = {
  schemaVersion: 1,
  layout: { anchor: 'bottom-center', ...ANCHOR_RECTS['bottom-center'], maxLines: 2, safeMargin: 0.03 },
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
  reason: '未感知到壁纸，使用默认排版。',
  meta: { source: 'default', cached: false },
};

const clamp = (v, lo, hi) => Math.max(lo, Math.min(hi, v));
const numOr = (v, fallback) => (typeof v === 'number' && Number.isFinite(v) ? v : fallback);
const COLOR_RE = /^#(?:[0-9a-fA-F]{3}|[0-9a-fA-F]{6})$/;
const colorOr = (v, fallback) => (typeof v === 'string' && COLOR_RE.test(v.trim()) ? v.trim() : fallback);

function clampEffect(raw, fallback) {
  const src = raw && typeof raw === 'object' ? raw : {};
  return {
    enabled: src.enabled === undefined ? fallback.enabled : Boolean(src.enabled),
    color: colorOr(src.color, fallback.color),
    opacity: clamp(numOr(src.opacity, fallback.opacity), 0, 1),
    blur: clamp(numOr(src.blur, fallback.blur ?? 0), 0, 64),
    offsetX: clamp(numOr(src.offsetX, fallback.offsetX ?? 0), -32, 32),
    offsetY: clamp(numOr(src.offsetY, fallback.offsetY ?? 0), -32, 32),
    width: clamp(numOr(src.width, fallback.width ?? 0), 0, 16),
    radius: clamp(numOr(src.radius, fallback.radius ?? 0), 0, 64),
  };
}

/** 把任意 rpc 载荷钳制成可渲染的排版；坏到不可用时整体回退默认排版。 */
export function clampLayout(raw) {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return structuredClone(DEFAULT_LAYOUT);
  const d = DEFAULT_LAYOUT;
  const layout = raw.layout && typeof raw.layout === 'object' ? raw.layout : {};
  const typo = raw.typography && typeof raw.typography === 'object' ? raw.typography : {};
  const effects = raw.effects && typeof raw.effects === 'object' ? raw.effects : {};
  const anchor = ANCHOR_RECTS[layout.anchor] ? layout.anchor : d.layout.anchor;
  const alignment = ['left', 'center', 'right'].includes(layout.alignment)
    ? layout.alignment : d.layout.alignment;
  let x = clamp(numOr(layout.x, d.layout.x), 0, 0.95);
  let y = clamp(numOr(layout.y, d.layout.y), 0, 0.95);
  let width = clamp(numOr(layout.width, d.layout.width), 0.05, 1);
  let height = clamp(numOr(layout.height, d.layout.height), 0.05, 1);
  if (x + width > 1) { width = 1 - x; if (width < 0.05) { width = 0.05; x = 0.95; } }
  if (y + height > 1) { height = 1 - y; if (height < 0.05) { height = 0.05; y = 0.95; } }
  return {
    schemaVersion: 1,
    layout: {
      anchor, x, y, width, height, alignment,
      maxLines: Math.trunc(clamp(numOr(layout.maxLines, 2), 1, 5)),
      safeMargin: clamp(numOr(layout.safeMargin, 0.03), 0, 0.2),
    },
    typography: {
      fontFamily: typeof typo.fontFamily === 'string' && typo.fontFamily.trim()
        ? typo.fontFamily : d.typography.fontFamily,
      fontSizePx: clamp(numOr(typo.fontSizePx, d.typography.fontSizePx), 12, 96),
      fontWeight: clamp(Math.round(numOr(typo.fontWeight, 600) / 100) * 100, 100, 900),
      color: colorOr(typo.color, d.typography.color),
      accentColor: colorOr(typo.accentColor, d.typography.accentColor),
      lineHeight: clamp(numOr(typo.lineHeight, 1.35), 1, 2.5),
      letterSpacing: clamp(numOr(typo.letterSpacing, 0), -2, 10),
    },
    effects: {
      shadow: clampEffect(effects.shadow, d.effects.shadow),
      stroke: clampEffect(effects.stroke, d.effects.stroke),
      background: clampEffect(effects.background, d.effects.background),
    },
    avoidRegions: Array.isArray(raw.avoidRegions) ? raw.avoidRegions : [],
    reason: typeof raw.reason === 'string' ? raw.reason : '',
    meta: raw.meta && typeof raw.meta === 'object' ? raw.meta : {},
  };
}

/**
 * 应用用户设置到排版（纯函数，返回新对象）：
 * - lockPosition != 'auto'：位置锁定到该锚点矩形（字色/效果仍按壁纸适配）；
 * - strength 0..1：位置在默认矩形与适配矩形之间插值，底衬/阴影/描边不透明度
 *   按 strength 缩放；strength=0 等价于默认位置。锁定位置时 strength 不再移动位置。
 */
export function applyAdaptation(layout, { strength = 1, lockPosition = 'auto' } = {}) {
  const out = clampLayout(layout);
  const s = clamp(numOr(strength, 1), 0, 1);
  if (lockPosition !== 'auto' && ANCHOR_RECTS[lockPosition]) {
    Object.assign(out.layout, ANCHOR_RECTS[lockPosition], { anchor: lockPosition });
  } else if (s < 1) {
    const d = DEFAULT_LAYOUT.layout;
    for (const k of ['x', 'y', 'width', 'height']) {
      out.layout[k] = d[k] + (out.layout[k] - d[k]) * s;
    }
    if (s === 0) { out.layout.anchor = d.anchor; out.layout.alignment = d.alignment; }
  }
  for (const name of ['shadow', 'stroke', 'background']) {
    out.effects[name].opacity = clamp(out.effects[name].opacity * (0.35 + 0.65 * s), 0, 1);
  }
  return out;
}

/**
 * 逐字时间轴：优先用 line.words 的逐字/逐词时间（词内按字均分，
 * 与 sample-aurora-visualizer 同口径），无 words 时整行均分。
 * 返回 [{ char, start, end }]，时间为歌词时钟秒。
 */
export function charTimings(line) {
  const timings = [];
  if (!line) return timings;
  const words = Array.isArray(line.words) ? line.words.filter((w) => w && typeof w.text === 'string') : [];
  if (words.length > 0) {
    for (const word of words) {
      const chars = Array.from(word.text);
      if (chars.length === 0) continue;
      const start = numOr(word.startTime, line.startTime ?? 0);
      const duration = Math.max(0.001, numOr(word.endTime, start) - start);
      chars.forEach((char, index) => {
        timings.push({
          char,
          start: start + (duration * index) / chars.length,
          end: start + (duration * (index + 1)) / chars.length,
        });
      });
    }
    if (timings.length > 0) return timings;
  }
  const chars = Array.from(typeof line.fullText === 'string' ? line.fullText : '');
  const start = numOr(line.startTime, 0);
  const duration = Math.max(0.001, numOr(line.endTime, start) - start);
  return chars.map((char, index) => ({
    char,
    start: start + (duration * index) / Math.max(1, chars.length),
    end: start + (duration * (index + 1)) / Math.max(1, chars.length),
  }));
}

/** #RGB/#RRGGBB + alpha -> rgba() 字符串；非法颜色回退黑色。 */
export function hexToRgba(hex, alpha = 1) {
  const a = clamp(numOr(alpha, 1), 0, 1);
  if (typeof hex !== 'string' || !COLOR_RE.test(hex.trim())) return `rgba(0,0,0,${a})`;
  let v = hex.trim().slice(1);
  if (v.length === 3) v = [...v].map((c) => c + c).join('');
  const r = parseInt(v.slice(0, 2), 16);
  const g = parseInt(v.slice(2, 4), 16);
  const b = parseInt(v.slice(4, 6), 16);
  return `rgba(${r},${g},${b},${a})`;
}

/** 当前字进度 0..1（未唱 0、唱完 1）。 */
export function charProgress(timing, timeSec) {
  const span = Math.max(0.001, timing.end - timing.start);
  return clamp((timeSec - timing.start) / span, 0, 1);
}
