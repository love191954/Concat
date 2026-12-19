/* SPDX-License-Identifier: AGPL-3.0-or-later */
// Renders a Lottie animation (.json or .lottie) to a transparent MOV
// overlay through HyperFrames, the same renderer the built-in motion
// templates use. Usage: node lottie.mjs <scratch dir>; reads
// <scratch>/lottie.json { file, width, height, fps, seconds? } and writes
// <scratch>/overlay.mov.
import fs from 'node:fs';
import path from 'node:path';
import {spawnSync} from 'node:child_process';
import {fileURLToPath} from 'node:url';

const home = path.dirname(fileURLToPath(import.meta.url));
const dest = path.resolve(process.argv[2]);
const config = JSON.parse(fs.readFileSync(path.join(dest, 'lottie.json'), 'utf8'));
const w = config.width;
const h = config.height;
if (![w, h].every(v => Number.isInteger(v) && v > 0 && v <= 8192)) throw new Error('Invalid dimensions');
const fps = String(config.fps);
if (!/^\d+(\/\d+)?$/.test(fps) || Number(fps.split('/')[1] || 1) === 0) throw new Error('Invalid fps');
const maxSeconds = 30;

// The animation data: a plain .json, or a .lottie archive (a zip holding
// manifest.json + animations/*.json; some .lottie files are plain JSON).
let animData;
const source = config.file;
if (/\.json$/i.test(source)) {
  animData = JSON.parse(fs.readFileSync(source, 'utf8'));
} else if (/\.lottie$/i.test(source)) {
  const unpack = path.join(dest, 'unpacked');
  fs.rmSync(unpack, {recursive: true, force: true});
  fs.mkdirSync(unpack, {recursive: true});
  // Expand-Archive only accepts .zip paths: unpack a copy under that name.
  const zipCopy = path.join(dest, 'archive.zip');
  fs.copyFileSync(source, zipCopy);
  const ps = spawnSync('powershell.exe', ['-NoProfile', '-NonInteractive', '-Command',
    `Expand-Archive -LiteralPath '${zipCopy}' -DestinationPath '${unpack}' -Force`],
    {windowsHide: true, encoding: 'utf8'});
  if (ps.status === 0) {
    const animations = path.join(unpack, 'animations');
    const dir = fs.existsSync(animations) ? animations : unpack;
    const file = fs.readdirSync(dir).find(name => name.toLowerCase().endsWith('.json'));
    if (!file) throw new Error('这个 .lottie 文件里没有动画 JSON');
    animData = JSON.parse(fs.readFileSync(path.join(dir, file), 'utf8'));
  } else {
    try {
      animData = JSON.parse(fs.readFileSync(source, 'utf8'));
    } catch {
      throw new Error('无法解包 .lottie 文件：' + String(ps.stderr || '').slice(0, 200));
    }
  }
} else {
  throw new Error('只支持 .json 与 .lottie 文件');
}
if (!animData || typeof animData !== 'object' || !Array.isArray(animData.layers)) {
  throw new Error('这不是有效的 Lottie 动画 JSON');
}
const inRate = Number(animData.fr) > 0 ? Number(animData.fr) : 30;
const start = Number.isFinite(animData.ip) ? Number(animData.ip) : 0;
const end = Number.isFinite(animData.op) ? Number(animData.op) : start + inRate;
const span = end - start;
if (!(span > 0)) throw new Error('动画没有帧');
const natural = span / inRate;
const asked = Number(config.seconds);
const seconds = Math.min(asked > 0 ? asked : natural, maxSeconds);

const lottieJs = fs.readFileSync(path.join(home, 'lottie.min.js'), 'utf8').replaceAll('</script', '<\\/script');
const safe = JSON.stringify(animData).replaceAll('<', '\\u003c').replaceAll('</script', '<\\/script');
const html = fs.readFileSync(path.join(home, 'lottie.html'), 'utf8')
  .replaceAll('@@WIDTH@@', String(w))
  .replaceAll('@@HEIGHT@@', String(h))
  .replaceAll('@@TIME@@', String(seconds))
  .replaceAll('@@START@@', String(start))
  .replaceAll('@@INRATE@@', String(inRate))
  .replaceAll('@@NATURAL@@', String(natural))
  .replace('@@LOTTIE@@', () => lottieJs)
  .replace('@@DATA@@', () => safe);
fs.writeFileSync(path.join(dest, 'index.html'), html);

const browser = [process.env.HYPERFRAMES_BROWSER_PATH, ...['ProgramFiles(x86)', 'ProgramFiles', 'LOCALAPPDATA'].flatMap(k =>
  process.env[k] ? ['Microsoft/Edge/Application/msedge.exe', 'Google/Chrome/Application/chrome.exe'].map(x => path.join(process.env[k], x)) : [])
].find(x => x && fs.existsSync(x));
if (!browser) throw new Error('请安装 Microsoft Edge 或 Chrome 后重试');
const win = process.platform === 'win32';
const env = {...process.env, HYPERFRAMES_BROWSER_PATH: browser, HYPERFRAMES_NO_TELEMETRY: '1', DO_NOT_TRACK: '1', NO_COLOR: '1'};
if (win) {
  env.HYPERFRAMES_FFMPEG_PATH = path.join(home, 'ffmpeg.exe');
  env.HYPERFRAMES_FFPROBE_PATH = path.join(home, 'ffprobe.exe');
  env.PATH = home + ';' + process.env.PATH;
}
const child = spawnSync(process.execPath, [path.join(home, 'node_modules/hyperframes/bin/hyperframes.mjs'), 'render', dest,
  '--output', path.join(dest, 'overlay.mov'), '--format', 'mov', '--workers', '1', '--fps', fps, '--quiet'],
  {env, stdio: 'inherit', windowsHide: true, cwd: home, timeout: 900000});
if (child.status !== 0) process.exit(1);
if (!fs.existsSync(path.join(dest, 'overlay.mov'))) throw new Error('渲染完成但没有生成 overlay.mov');