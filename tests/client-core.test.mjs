// tests/client-core.test.mjs — lib/client-core.mjs 单元测试（node --test）。
// 覆盖：排版防御性钳制、锁定位置/适配强度、逐字时间轴、颜色工具。

import assert from 'node:assert/strict';
import test from 'node:test';

import {
  DEFAULT_LAYOUT,
  applyAdaptation,
  charProgress,
  charTimings,
  clampLayout,
  hexToRgba,
} from '../lib/client-core.mjs';

test('clampLayout: 坏载荷回退默认、越界钳制', () => {
  assert.equal(clampLayout(null).layout.anchor, 'bottom-center');
  assert.equal(clampLayout('nope').typography.color, '#FFFFFF');
  const out = clampLayout({
    layout: { anchor: 'left-middle', x: 0.9, y: 0.3, width: 0.9, height: 0.3, alignment: 'left' },
    typography: { color: 'red', fontSizePx: 9999 },
    effects: { background: { enabled: true, color: '#000', opacity: 5 } },
  });
  assert.ok(out.layout.x + out.layout.width <= 1);
  assert.equal(out.typography.color, '#FFFFFF', '非法颜色回退');
  assert.equal(out.typography.fontSizePx, 96);
  assert.equal(out.effects.background.opacity, 1);
  assert.equal(out.effects.background.color, '#000');
});

test('applyAdaptation: 锁定位置覆盖锚点矩形，字色保留', () => {
  const adapted = clampLayout({
    ...structuredClone(DEFAULT_LAYOUT),
    layout: { anchor: 'left-middle', x: 0.04, y: 0.34, width: 0.38, height: 0.32, alignment: 'left', maxLines: 2, safeMargin: 0.03 },
    typography: { ...DEFAULT_LAYOUT.typography, color: '#1A1D24' },
  });
  const locked = applyAdaptation(adapted, { strength: 1, lockPosition: 'top-right' });
  assert.equal(locked.layout.anchor, 'top-right');
  assert.equal(locked.layout.alignment, 'right');
  assert.equal(locked.typography.color, '#1A1D24');
});

test('applyAdaptation: strength 0 回默认位置、0.5 居中插值', () => {
  const adapted = clampLayout({
    ...structuredClone(DEFAULT_LAYOUT),
    layout: { anchor: 'left-middle', x: 0.04, y: 0.34, width: 0.38, height: 0.32, alignment: 'left', maxLines: 2, safeMargin: 0.03 },
  });
  const zero = applyAdaptation(adapted, { strength: 0, lockPosition: 'auto' });
  assert.equal(zero.layout.x, DEFAULT_LAYOUT.layout.x);
  assert.equal(zero.layout.anchor, 'bottom-center');
  const half = applyAdaptation(adapted, { strength: 0.5, lockPosition: 'auto' });
  assert.ok(half.layout.x > adapted.layout.x && half.layout.x < DEFAULT_LAYOUT.layout.x);
  const full = applyAdaptation(adapted, { strength: 1, lockPosition: 'auto' });
  assert.equal(full.layout.x, adapted.layout.x);
});

test('charTimings: words 逐字均分、无 words 整行均分', () => {
  const withWords = charTimings({
    fullText: '你好 world',
    startTime: 10,
    endTime: 14,
    words: [
      { text: '你好', startTime: 10, endTime: 11 },
      { text: ' world', startTime: 11, endTime: 14 },
    ],
  });
  assert.equal(withWords.map((t) => t.char).join(''), '你好 world');
  assert.equal(withWords[0].start, 10);
  assert.equal(withWords[1].start, 10.5);
  assert.ok(Math.abs(withWords.at(-1).end - 14) < 1e-9);

  const plain = charTimings({ fullText: 'abcd', startTime: 0, endTime: 4, words: [] });
  assert.deepEqual(plain.map((t) => t.start), [0, 1, 2, 3]);
  assert.deepEqual(charTimings(null), []);
});

test('charProgress / hexToRgba', () => {
  const timing = { start: 10, end: 12 };
  assert.equal(charProgress(timing, 9), 0);
  assert.equal(charProgress(timing, 11), 0.5);
  assert.equal(charProgress(timing, 13), 1);
  assert.equal(hexToRgba('#FFD166', 0.5), 'rgba(255,209,102,0.5)');
  assert.equal(hexToRgba('#fff'), 'rgba(255,255,255,1)');
  assert.equal(hexToRgba('red', 2), 'rgba(0,0,0,1)');
});
