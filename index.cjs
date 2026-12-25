// index.cjs — Folia Atmosphere 的 main 入口（Electron 主进程 Node，Folium 1）。
//
// 职责（壁纸感知只能放 main：宿主没有现成 API，见 research/FOLIA_RESEARCH.md）：
//   1. Windows 上轮询 Wallpaper Engine 官方 CLI
//        wallpaper64.exe -control getWallpaper
//      比较返回路径检测壁纸切换（官方无事件订阅，只能轮询；路径防抖见 core）。
//   2. 取图：静态图直读原图；Scene/Web/App/视频用同目录 project.json 的
//      preview 预览图兜底（视频无抽帧——预览图可能与当前帧不一致，状态里注明）。
//   3. 解码：优先 Electron nativeImage（main 可 require('electron')，
//      mods/folium.d.ts FoliumMainApi 注释 + whisper-align 样本实证），
//      PNG/JPEG/GIF/BMP/WebP 都能解；nativeImage 不可用时用 core 的纯 JS
//      PNG 解码子集兜底，JPEG 等明确不支持并回退默认布局。
//   4. 本地 CV 分析 + 排版生成（lib/core.cjs，移植 Python 原型），
//      sha256 指纹缓存落 api.storage.paths.cache（需 filesystem.data 权限）。
//   5. rpc.handle('getLayout' / 'setSettings') 供 client 拉取/下发设置，
//      rpc.send('layoutChanged', …) 主动推送（Folium 1.7，故 folia >=0.7.22）。
//
// 非 Windows / WE 未找到 / WE 未运行 / 取图或解码失败：一律回退默认布局并
// 在 status 里报明状态，绝不抛错拖垮模组加载。

'use strict';

const { execFile } = require('child_process');
const fs = require('fs');
const path = require('path');

const core = require('./lib/core.cjs');

const SETTINGS_KEY = 'atmosphere-settings';
const CACHE_FILE = 'layout-cache.json';
const MAX_IMAGE_BYTES = 64 * 1024 * 1024;
const EXEC_TIMEOUT_MS = 4000;

/** @param {import('../folium').FoliumMainApi} api */
module.exports = function activate(api) {
    let settings = core.normalizeSettings(null);
    let current = {
        layout: core.defaultLayout('正在等待壁纸感知…'),
        status: { state: 'starting', detail: '模组刚加载，尚未完成第一次壁纸检测。' },
    };
    let timer = null;
    let polling = false; // 一轮轮询未结束时不重入
    let disposed = false;
    let lastWallpaperPath = null; // 已处理（分析或回退）的稳定路径
    let lastImageKey = null; // 已处理图片的 路径+mtime+size，避免同图重复读
    const debouncer = core.createPathDebouncer(2);

    const publish = (layout, status) => {
        current = { layout, status: { ...status, updatedAt: new Date().toISOString() } };
        try {
            api.rpc.send('layoutChanged', current);
        } catch (error) {
            // rpc.send 载荷上限 64KB（宿主 modApi.cjs）；超限只记日志，client 仍可 rpc 拉取
            api.log.warn('layoutChanged 推送失败', String(error?.message ?? error));
        }
    };

    const publishFallback = (state, detail, extra = {}) => {
        publish(core.defaultLayout(detail), { state, detail, ...extra });
    };

    // ---- 指纹缓存：落 api.storage.paths.cache（filesystem.data 权限守卫） ----
    let cache = null;
    const getCache = () => {
        if (cache) return cache;
        const cachePath = path.join(api.storage.paths.cache, CACHE_FILE);
        cache = new core.LayoutCache(
            () => { try { return fs.readFileSync(cachePath, 'utf8'); } catch { return null; } },
            (text) => {
                const tmp = `${cachePath}.tmp`;
                fs.writeFileSync(tmp, text, 'utf8');
                fs.renameSync(tmp, cachePath); // 原子写，损坏只会丢缓存
            },
        );
        return cache;
    };

    // ---- 图片解码：nativeImage 优先，纯 JS PNG 子集兜底 ----
    const decodeImage = (buf) => {
        try {
            // main 入口在 Electron 主进程，require('electron') 可用（见文件头注释）。
            // 只取 nativeImage，不碰 globalShortcut 等宿主规则面。
            const { nativeImage } = require('electron');
            const image = nativeImage.createFromBuffer(buf);
            if (image && !image.isEmpty()) {
                const size = image.getSize();
                if (size.width > 0 && size.height > 0) {
                    // toBitmap() 是 BGRA 序（Electron 文档）；转成 RGBA 给 core。
                    const bitmap = image.toBitmap();
                    const rgba = new Uint8ClampedArray(bitmap.length);
                    for (let i = 0; i < bitmap.length; i += 4) {
                        rgba[i] = bitmap[i + 2];
                        rgba[i + 1] = bitmap[i + 1];
                        rgba[i + 2] = bitmap[i];
                        rgba[i + 3] = bitmap[i + 3];
                    }
                    return { data: rgba, width: size.width, height: size.height, format: 'nativeImage' };
                }
            }
        } catch (error) {
            api.log.warn('nativeImage 解码不可用，尝试纯 JS PNG 解码', String(error?.message ?? error));
        }
        if (core.isPng(buf)) return core.decodePng(buf);
        throw new Error('unsupported-image-format（无 nativeImage 时仅支持 PNG，JPEG/GIF/BMP/WebP 需 Electron 解码）');
    };

    // ---- 取图：壁纸路径 -> 图片文件（静态图直读，其余 preview 兜底） ----
    const resolveImage = async (wallpaperPath) => {
        const { kind } = core.classifyWallpaperPath(wallpaperPath);
        let project = null;
        if (kind !== 'image') {
            const projectPath = kind === 'project'
                ? wallpaperPath
                : path.win32.join(path.win32.dirname(wallpaperPath), 'project.json');
            try {
                project = core.parseProjectJson(await fs.promises.readFile(projectPath, 'utf8'));
            } catch { /* 没有 project.json 就只试目录下常见 preview.* */ }
        }
        for (const candidate of core.imageCandidates(wallpaperPath, project)) {
            try {
                const stat = await fs.promises.stat(candidate.path);
                if (stat.isFile() && stat.size > 0 && stat.size <= MAX_IMAGE_BYTES) {
                    return { ...candidate, mtimeMs: stat.mtimeMs, size: stat.size, kind };
                }
            } catch { /* 试下一个候选 */ }
        }
        return null;
    };

    const analyzeWallpaper = async (wallpaperPath) => {
        const image = await resolveImage(wallpaperPath);
        if (!image) {
            publishFallback(
                'image-unavailable',
                '没找到可分析的壁纸图片（静态图原图或 project.json 预览图），使用默认排版。',
                { wallpaper: path.win32.basename(wallpaperPath) },
            );
            return;
        }
        const imageKey = `${image.path}|${image.mtimeMs}|${image.size}`;
        if (imageKey === lastImageKey && current.status.state === 'ok') return;
        lastImageKey = imageKey;

        const buf = await fs.promises.readFile(image.path);
        const sha256 = require('crypto').createHash('sha256').update(buf).digest('hex');

        const cached = getCache().get(sha256);
        if (cached) {
            try {
                const layout = core.validateAndNormalize(cached);
                layout.meta = { ...(layout.meta ?? {}), cached: true };
                publish(layout, {
                    state: 'ok',
                    detail: '命中指纹缓存，复用已有排版。',
                    wallpaper: path.win32.basename(wallpaperPath),
                    imageSource: image.source,
                    cached: true,
                });
                return;
            } catch { /* 缓存内容已不合法，重新分析并覆盖 */ }
        }

        let decoded;
        try {
            decoded = decodeImage(buf);
        } catch (error) {
            publishFallback(
                'decode-failed',
                `壁纸图片解码失败（${String(error?.message ?? error)}），使用默认排版。`,
                { wallpaper: path.win32.basename(wallpaperPath), imageSource: image.source },
            );
            return;
        }

        const analysis = core.analyzePixels(decoded.data, decoded.width, decoded.height);
        const layout = core.generateLayout(analysis);
        const fingerprint = core.fingerprintBuffer(buf, decoded.width, decoded.height, decoded.format);
        layout.meta = {
            wallpaper: fingerprint,
            source: 'local-cv',
            imageSource: image.source,
            cached: false,
            generatedAt: new Date().toISOString(),
            analysis: analysis.toJSON(),
        };
        const normalized = core.validateAndNormalize(layout);
        try {
            getCache().put(sha256, normalized);
        } catch (error) {
            api.log.warn('排版缓存写入失败（不影响本次排版）', String(error?.message ?? error));
        }
        const sourceNote = image.source === 'file'
            ? '已按壁纸原图分析。'
            : image.source === 'video-preview'
                ? '视频壁纸仅按预览图分析（无抽帧，预览可能与当前帧不一致）。'
                : '已按壁纸预览图分析（预览可能与实际画面不完全一致）。';
        publish(normalized, {
            state: 'ok',
            detail: sourceNote,
            wallpaper: path.win32.basename(wallpaperPath),
            imageSource: image.source,
            cached: false,
        });
        api.log.info(`壁纸排版已更新：${normalized.layout.anchor}（${image.source}）`);
    };

    // ---- WE CLI 轮询 ----
    const findWeExe = () => {
        for (const candidate of core.weExeCandidates({ configured: settings.wePath, env: process.env })) {
            try {
                if (fs.existsSync(candidate)) return candidate;
            } catch { /* 继续试 */ }
        }
        return null;
    };

    const pollOnce = async () => {
        if (disposed || polling) return;
        if (!settings.enabled) {
            if (current.status.state !== 'disabled') {
                publishFallback('disabled', '壁纸感知已在设置中关闭，使用默认排版。');
            }
            return;
        }
        if (process.platform !== 'win32') {
            if (current.status.state !== 'unsupported-platform') {
                publishFallback('unsupported-platform', 'Wallpaper Engine 壁纸感知仅支持 Windows，使用默认排版。');
            }
            return;
        }
        const exe = findWeExe();
        if (!exe) {
            if (current.status.state !== 'we-not-found') {
                publishFallback(
                    'we-not-found',
                    '没找到 wallpaper64.exe（常见 Steam 路径都试过了）；可在模组设置里填写 Wallpaper Engine 路径。',
                );
            }
            return;
        }
        polling = true;
        try {
            const stdout = await new Promise((resolve, reject) => {
                execFile(exe, ['-control', 'getWallpaper'], {
                    timeout: EXEC_TIMEOUT_MS,
                    windowsHide: true,
                    maxBuffer: 64 * 1024,
                }, (error, out) => (error ? reject(error) : resolve(out)));
            }).catch((error) => {
                // WE 未运行时 CLI 的确切行为（退出码/输出）官方未写明，未实机验证；
                // 统一按「WE 未运行或无壁纸」回退，不弹窗打扰。
                if (current.status.state !== 'we-not-running') {
                    publishFallback(
                        'we-not-running',
                        'Wallpaper Engine 未运行或当前没有壁纸（getWallpaper 调用失败），使用默认排版。',
                    );
                    api.log.warn('getWallpaper 调用失败', String(error?.message ?? error));
                }
                return null;
            });
            if (stdout === null || disposed) return;
            const wallpaperPath = core.parseGetWallpaperOutput(stdout);
            if (!wallpaperPath) {
                if (current.status.state !== 'we-not-running') {
                    publishFallback('we-not-running', 'Wallpaper Engine 未返回当前壁纸路径，使用默认排版。');
                }
                return;
            }
            const { stable, changed } = debouncer.feed(wallpaperPath);
            if (!changed && stable === lastWallpaperPath) return;
            if (!changed) return; // 等下一次轮询确认稳定
            lastWallpaperPath = stable;
            lastImageKey = null;
            await analyzeWallpaper(stable);
        } catch (error) {
            // 取图/读文件等意外失败：回退默认并报状态，不让轮询崩掉
            publishFallback('error', `壁纸分析失败（${String(error?.message ?? error)}），使用默认排版。`);
            api.log.error('壁纸分析失败', String(error?.stack ?? error));
        } finally {
            polling = false;
        }
    };

    const restartTimer = () => {
        if (timer) clearInterval(timer);
        timer = setInterval(() => { void pollOnce(); }, settings.pollSec * 1000);
        if (typeof timer.unref === 'function') timer.unref();
    };

    // ---- rpc：client 拉取排版 / 下发设置 ----
    api.rpc.handle('getLayout', async () => current);
    api.rpc.handle('setSettings', async (raw) => {
        const prev = settings;
        settings = core.normalizeSettings(raw, prev);
        try {
            await api.storage.set(SETTINGS_KEY, settings);
        } catch (error) {
            api.log.warn('设置持久化失败', String(error?.message ?? error));
        }
        if (settings.pollSec !== prev.pollSec) restartTimer();
        if (settings.wePath !== prev.wePath || settings.enabled !== prev.enabled) {
            debouncer.reset();
            lastWallpaperPath = null;
            lastImageKey = null;
        }
        void pollOnce();
        return current;
    });

    api.onDispose(() => {
        disposed = true;
        if (timer) clearInterval(timer);
        timer = null;
    });

    // 启动：先读回上次设置（client 未挂载时也能按用户配置轮询），再开始轮询。
    void (async () => {
        try {
            const saved = await api.storage.get(SETTINGS_KEY);
            if (saved) settings = core.normalizeSettings(saved);
        } catch (error) {
            api.log.warn('读取已保存设置失败，使用默认设置', String(error?.message ?? error));
        }
        if (disposed) return;
        restartTimer();
        void pollOnce();
        api.log.info(`folia-atmosphere ${api.manifest.version} loaded (folium ${api.host.folium.major}.${api.host.folium.minor}, platform ${process.platform})`);
    })();
};
