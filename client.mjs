// client.mjs — Folia Atmosphere 的 client 入口（渲染进程 ESM，Folium 1）。
//
// 注册一个歌词动画（visualizers，无需权限）：按 main 入口经 rpc 推来的排版
// JSON（相对坐标 0~1）定位，渲染当前行（逐字高亮）+ 下一行，字色/字号/
// 阴影/描边/底衬全部来自排版；布局变化时 CSS transition 平滑过渡。
// 设置分区（settingsSections，无需权限）：启用、WE 路径、轮询间隔、
// 手动锁定位置、适配强度；设置下发 main（rpc setSettings）并本地即时生效
// （锁定/强度在 client 侧应用，见 lib/client-core.mjs applyAdaptation）。
//
// 依据样本：sample-aurora-visualizer（visualizer mount/逐字时间）、
// sample-progress-bar（settingsSections）、sample-transparent-mov-export
// （folium.rpc.call）；rpc.on 为 Folium 1.7（folia >=0.7.22），仍做存在性检查。

import {
  ANCHOR_RECTS,
  DEFAULT_LAYOUT,
  applyAdaptation,
  charProgress,
  charTimings,
  clampLayout,
  hexToRgba,
} from './lib/client-core.mjs';

const LOCK_OPTIONS = [
  { value: 'auto', label: { 'zh-CN': '自动（按壁纸）', en: 'Auto (wallpaper-aware)' } },
  ...Object.keys(ANCHOR_RECTS).map((anchor) => ({ value: anchor, label: { 'zh-CN': anchor, en: anchor } })),
];

const STATUS_LABELS = {
  starting: '壁纸感知启动中',
  disabled: '壁纸感知已关闭',
  'unsupported-platform': '仅 Windows 支持壁纸感知',
  'we-not-found': '未找到 Wallpaper Engine',
  'we-not-running': 'Wallpaper Engine 未运行',
  'image-unavailable': '未取到壁纸图片',
  'decode-failed': '壁纸图片解码失败',
  error: '壁纸分析出错',
};

export default function activate(folium) {
  // ---- 共享状态：排版（main 推送）+ 设置（settingsSections） ----
  const listeners = new Set();
  const state = {
    layout: clampLayout(DEFAULT_LAYOUT),
    status: { state: 'starting', detail: '' },
  };
  const notify = () => listeners.forEach((listener) => listener());
  const setPayload = (payload) => {
    if (!payload || typeof payload !== 'object') return;
    state.layout = clampLayout(payload.layout);
    state.status = payload.status && typeof payload.status === 'object'
      ? payload.status
      : { state: 'ok', detail: '' };
    notify();
  };

  const section = folium.registries.settingsSections.register({
    id: 'atmosphere',
    label: { 'zh-CN': 'Folia Atmosphere', en: 'Folia Atmosphere' },
    description: {
      'zh-CN': '感知 Wallpaper Engine 当前壁纸，自动决定歌词位置与配色（仅 Windows；其它平台回退默认排版）。',
      en: 'Senses the current Wallpaper Engine wallpaper and adapts lyric placement and colors (Windows only; default layout elsewhere).',
    },
    settings: [
      {
        key: 'enabled',
        type: 'boolean',
        label: { 'zh-CN': '启用壁纸感知', en: 'Enable wallpaper sensing' },
        description: {
          'zh-CN': '关闭后停止轮询 Wallpaper Engine，歌词回到默认位置。',
          en: 'When off, polling stops and lyrics return to the default layout.',
        },
        defaultValue: true,
      },
      {
        key: 'wePath',
        type: 'text',
        label: { 'zh-CN': 'Wallpaper Engine 路径', en: 'Wallpaper Engine path' },
        description: {
          'zh-CN': '留空自动探测常见 Steam 安装位置；探测不到时填 wallpaper64.exe 的完整路径或 wallpaper_engine 目录。',
          en: 'Leave empty to auto-detect common Steam locations; otherwise the full path to wallpaper64.exe or its folder.',
        },
        placeholder: 'C:\\Program Files (x86)\\Steam\\steamapps\\common\\wallpaper_engine\\wallpaper64.exe',
        defaultValue: '',
      },
      {
        key: 'pollSec',
        type: 'number',
        label: { 'zh-CN': '壁纸检测间隔（秒）', en: 'Wallpaper check interval (s)' },
        description: {
          'zh-CN': '官方 CLI 无事件订阅，只能轮询；间隔越小切换响应越快。',
          en: 'The official CLI has no events, so the mod polls; smaller is more responsive.',
        },
        min: 2,
        max: 60,
        defaultValue: 5,
      },
      {
        key: 'lockPosition',
        type: 'select',
        label: { 'zh-CN': '手动锁定位置', en: 'Lock lyric position' },
        description: {
          'zh-CN': '锁定后位置不再随壁纸变化（字色与效果仍适配）；自动则完全按壁纸排版。',
          en: 'Locks placement (colors/effects still adapt); Auto follows the wallpaper layout.',
        },
        options: LOCK_OPTIONS,
        defaultValue: 'auto',
      },
      {
        key: 'strength',
        type: 'number',
        label: { 'zh-CN': '适配强度', en: 'Adaptation strength' },
        description: {
          'zh-CN': '1 为完全按壁纸排版，0 为默认位置；中间值在两者之间插值。',
          en: '1 = fully wallpaper-adapted, 0 = default placement; values in between blend.',
        },
        min: 0,
        max: 1,
        step: 0.05,
        defaultValue: 1,
      },
    ],
  });

  const readSettings = () => {
    const values = section.settings.get();
    return {
      enabled: values.enabled !== false,
      wePath: typeof values.wePath === 'string' ? values.wePath : '',
      pollSec: Number(values.pollSec) || 5,
      lockPosition: typeof values.lockPosition === 'string' ? values.lockPosition : 'auto',
      strength: Number.isFinite(Number(values.strength)) ? Number(values.strength) : 1,
    };
  };

  // 设置下发 main（它负责轮询/取图/分析）；失败只记日志，本地渲染照常。
  const pushSettings = () => {
    folium.rpc.call('setSettings', readSettings())
      .then(setPayload)
      .catch((error) => folium.log.warn('setSettings 失败（main 入口可能未加载）', error));
  };
  section.settings.onChange(() => {
    notify(); // 锁定/强度/启用先本地即时生效
    pushSettings();
  });

  // 先订阅推送再拉取当前值（rpc.on 不重放订阅前的消息，见 FoliumRpc 注释）。
  if (typeof folium.rpc.on === 'function') {
    folium.rpc.on('layoutChanged', setPayload);
  }
  pushSettings();
  folium.rpc.call('getLayout')
    .then(setPayload)
    .catch((error) => folium.log.warn('getLayout 失败，使用默认排版', error));

  folium.registries.visualizers.register({
    id: 'atmosphere',
    label: { 'zh-CN': 'Folia Atmosphere', en: 'Folia Atmosphere' },
    order: 430,
    mount: (container, ctx) => mountAtmosphere(folium, container, ctx, state, listeners, readSettings),
  });
}

function mountAtmosphere(folium, container, ctx, state, listeners, readSettings) {
  const shell = document.createElement('div');
  shell.style.cssText = 'position:absolute;inset:0;overflow:hidden;pointer-events:none;';

  // 排版盒：相对坐标定位，布局变化平滑过渡
  const box = document.createElement('div');
  box.style.cssText = [
    'position:absolute', 'box-sizing:border-box',
    'transition:left .6s ease,top .6s ease,width .6s ease,height .6s ease,background-color .6s ease',
    'display:flex', 'flex-direction:column', 'justify-content:center',
  ].join(';');

  const currentLineEl = document.createElement('div');
  currentLineEl.style.cssText = 'line-height:1.35;word-break:break-word;';
  const nextLineEl = document.createElement('div');
  nextLineEl.style.cssText = 'line-height:1.35;word-break:break-word;opacity:.55;margin-top:.35em;';
  box.append(currentLineEl, nextLineEl);

  // 状态小字：仅非 ok 时在角落低调提示（默认排版的原因），不挡歌词
  const badge = document.createElement('div');
  badge.style.cssText = [
    'position:absolute', 'right:12px', 'bottom:10px', 'font-size:11px',
    'opacity:.45', 'color:#fff', 'text-shadow:0 1px 4px rgba(0,0,0,.8)',
    'pointer-events:none', 'display:none',
  ].join(';');

  shell.append(box, badge);
  container.appendChild(shell);

  let containerSize = { width: 0, height: 0 };
  let spans = []; // 当前行逐字 span：{ el, start, end }
  let renderedIndex = -2;
  let applied = applyAdaptation(state.layout, readSettings());

  const applyLayout = () => {
    const settings = readSettings();
    applied = settings.enabled
      ? applyAdaptation(state.layout, settings)
      : clampLayout(DEFAULT_LAYOUT);
    const { layout, typography, effects } = applied;
    box.style.left = `${layout.x * 100}%`;
    box.style.top = `${layout.y * 100}%`;
    box.style.width = `${layout.width * 100}%`;
    box.style.height = `${layout.height * 100}%`;
    box.style.textAlign = layout.alignment;
    box.style.alignItems = layout.alignment === 'left'
      ? 'flex-start' : layout.alignment === 'right' ? 'flex-end' : 'center';
    const bg = effects.background;
    box.style.backgroundColor = bg.enabled ? hexToRgba(bg.color, bg.opacity) : 'transparent';
    box.style.borderRadius = `${bg.radius}px`;
    box.style.padding = bg.enabled ? '0.6em 0.9em' : '0';

    const theme = ctx.getTheme();
    const heightScale = containerSize.height > 0 ? containerSize.height / 1080 : 1;
    const fontSize = typography.fontSizePx * heightScale * ctx.getDisplay().lyricsFontScale;
    box.style.fontFamily = folium.theme.resolveFontStack(theme);
    box.style.fontWeight = String(folium.theme.resolveFontWeight(theme, typography.fontWeight));
    box.style.letterSpacing = `${typography.letterSpacing}px`;
    currentLineEl.style.fontSize = `${fontSize}px`;
    currentLineEl.style.lineHeight = String(typography.lineHeight);
    nextLineEl.style.fontSize = `${fontSize * 0.55}px`;
    nextLineEl.style.color = typography.color;

    const shadow = effects.shadow;
    const stroke = effects.stroke;
    const textShadow = shadow.enabled
      ? `${shadow.offsetX}px ${shadow.offsetY}px ${shadow.blur}px ${hexToRgba(shadow.color, shadow.opacity)}`
      : 'none';
    for (const el of [currentLineEl, nextLineEl]) {
      el.style.textShadow = textShadow;
      el.style.webkitTextStroke = stroke.enabled && stroke.width > 0
        ? `${stroke.width}px ${hexToRgba(stroke.color, stroke.opacity)}`
        : '0px transparent';
    }

    const statusState = settings.enabled ? state.status.state : 'disabled';
    if (statusState && statusState !== 'ok') {
      badge.textContent = STATUS_LABELS[statusState] ?? statusState;
      badge.title = state.status.detail ?? '';
      badge.style.display = 'block';
    } else {
      badge.style.display = 'none';
    }
  };

  const renderLines = (index) => {
    renderedIndex = index;
    currentLineEl.replaceChildren();
    spans = [];
    const line = index >= 0 ? ctx.lines[index] : null;
    if (line) {
      for (const timing of charTimings(line)) {
        const span = document.createElement('span');
        span.textContent = timing.char;
        span.style.cssText = 'display:inline-block;white-space:pre;transition:none;';
        currentLineEl.appendChild(span);
        spans.push({ el: span, start: timing.start, end: timing.end });
      }
    }
    const next = index >= 0 && index + 1 < ctx.lines.length ? ctx.lines[index + 1] : null;
    nextLineEl.textContent = next ? next.fullText : '';
    nextLineEl.style.display = next && applied.layout.maxLines >= 2 ? 'block' : 'none';
  };

  const paint = (timeSec) => {
    const index = ctx.staticMode && ctx.staticLineIndex !== null
      ? ctx.staticLineIndex
      : ctx.getLineIndex();
    if (index !== renderedIndex) renderLines(index);
    const { color, accentColor } = applied.typography;
    const showText = ctx.getDisplay().showText;
    box.style.visibility = showText ? 'visible' : 'hidden';
    for (const span of spans) {
      const progress = charProgress(span, timeSec);
      if (progress >= 1) {
        span.el.style.color = accentColor;
        span.el.style.opacity = '1';
        span.el.style.transform = 'none';
      } else if (progress > 0) {
        span.el.style.color = accentColor;
        span.el.style.opacity = String(0.55 + 0.45 * progress);
        span.el.style.transform = 'translateY(-2px)';
      } else {
        span.el.style.color = color;
        span.el.style.opacity = '0.55';
        span.el.style.transform = 'none';
      }
    }
  };

  const repaintAll = () => {
    applyLayout();
    renderedIndex = -2; // 字号/颜色变了，整行重建保证 next 行显隐等一致
    paint(ctx.lyricTime.get());
  };

  applyLayout();
  paint(ctx.lyricTime.get());
  ctx.onLyricTime(paint);
  ctx.onChange(repaintAll);
  ctx.onResize((size) => {
    containerSize = size;
    applyLayout();
  });
  const onState = () => repaintAll();
  listeners.add(onState);

  return () => {
    listeners.delete(onState);
    shell.remove();
    spans = [];
  };
}
