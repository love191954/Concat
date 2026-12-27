/* SPDX-License-Identifier: AGPL-3.0-or-later */
import fs from 'node:fs';
import path from 'node:path';
import {spawnSync} from 'node:child_process';
import {fileURLToPath} from 'node:url';
const home=path.dirname(fileURLToPath(import.meta.url));
const dest=path.resolve(process.argv[2]);
const config=JSON.parse(fs.readFileSync(path.join(dest,'motion.json'),'utf8'));
const {width:w,height:h,seconds:d,fps}=config;
if(![w,h].every(v=>Number.isInteger(v)&&v>0&&v<=8192) || !(d>=2&&d<=12)|| !/^\d+(\/\d+)?$/.test(fps)) throw Error('Invalid dimensions or rate');
const safe=JSON.stringify(config).replaceAll('<','\\u003c');
const motion=fs.readFileSync(path.join(home,'node_modules/motion/dist/motion.js'),'utf8')
 .replaceAll('</script','<\\/script');
const html=fs.readFileSync(path.join(home,'overlay.html'),'utf8')
 .replaceAll('@@WIDTH@@',String(w)).replaceAll('@@HEIGHT@@',String(h)).replaceAll('@@TIME@@',String(d))
 .replace('@@MOTION@@',()=>motion)
 .replace('@@DATA@@',()=>safe);
fs.writeFileSync(path.join(dest,'index.html'),html);
const browser=[process.env.HYPERFRAMES_BROWSER_PATH,...['ProgramFiles(x86)','ProgramFiles','LOCALAPPDATA'].flatMap(k=>
 process.env[k]?['Microsoft/Edge/Application/msedge.exe','Google/Chrome/Application/chrome.exe'].map(x=>path.join(process.env[k],x)):[])].find(x=>x&&fs.existsSync(x));
if(!browser) throw Error('请安装 Microsoft Edge 或 Chrome 后重试');
const win=process.platform==='win32';
const env={...process.env,HYPERFRAMES_BROWSER_PATH:browser,HYPERFRAMES_NO_TELEMETRY:'1',DO_NOT_TRACK:'1',NO_COLOR:'1'};
if(win){
 env.HYPERFRAMES_FFMPEG_PATH=path.join(home,'ffmpeg.exe');
 env.HYPERFRAMES_FFPROBE_PATH=path.join(home,'ffprobe.exe');
 env.PATH=home+';'+process.env.PATH;
}
const child=spawnSync(process.execPath,[path.join(home,'node_modules/hyperframes/bin/hyperframes.mjs'),'render',dest,
 '--output',path.join(dest,'overlay.mov'),'--format','mov','--workers','1','--fps',fps,'--quiet'],
 {env,stdio:'inherit',windowsHide:true,cwd:home,timeout:900000});
if(child.status!==0)process.exit(1);
