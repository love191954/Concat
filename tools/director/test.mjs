// SPDX-License-Identifier: AGPL-3.0-or-later
import test from 'node:test';
import assert from 'node:assert/strict';
import {spawnSync} from 'node:child_process';
import {fileURLToPath} from 'node:url';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import {run,parse} from './director.mjs';

const input={action:'draft',style:0,pace:1,source:'清晨的运河。师傅开始制作毛绒玩具。\n\n今年同比增长12.5%。'};
test('中文工程、编辑排序、校验、回读、配音和字幕',t=>{
 const dir=fs.mkdtempSync(path.join(os.tmpdir(),'扬州 工程'));
 t.after(()=>fs.rmSync(dir,{recursive:true,force:true}));
 function cli(args){
  const r=spawnSync(process.execPath,[fileURLToPath(new URL('director.mjs',import.meta.url)),dir],
   {encoding:'utf8',input:JSON.stringify({...input,...args}),timeout:15000});
  assert.equal(r.status,0,r.stderr);
  return JSON.parse(r.stdout);
 }
 const draft=cli({});
 const rows=draft.board.split('\n');
 assert.equal(rows.length,3);
 assert.match(rows[2],/^3 .*12.5%/);
 assert.equal(fs.readdirSync(dir).length,0);
 const board=rows.reverse().join('\n').replace(/^3 \| [\d.]+/,'3 | 6');
 cli({board,action:'save'});
 const placed=cli({board,action:'place'});
 assert.equal(placed.captions[1].start,6);
 assert.equal(cli({action:'load'}).board,board);
 assert.equal(fs.readdirSync(path.join(dir,'director')).length,2);
 assert.equal(cli({action:'speech',board}).speech,placed.captions.map(c=>c.words).join('\n'));
});
test('拒绝无效时长、空稿和错误行号',async()=>{
 for(const line of ['1 | 0','1 | 61','4 | 5','1 | NaN'])assert.throws(()=>parse(line+' | 稿 | 景 | 字',input.source,0),/第 1 镜/);
 await assert.rejects(run({...input,source:' '}),/文稿/);
});
test('三种风格、三档速度，字幕连续且保留正文',async()=>{
 const source='清晨的运河边，沿着小巷走进去，有一家做了三十年毛绒玩具的小工厂。'.repeat(6);
 for(const style of [0,1,2])for(const pace of [0,1,2]){
  const r=await run({...input,style,pace,source});
  const {cues}=await import('./director.mjs');
  const plan=parse(r.board,source,style);
  let end=0;
  const parts=cues(plan);
  assert.equal(parts.map(c=>c.words).join(''),source);
  for(const c of parts){assert.ok(Math.abs(c.start-end)<1e-6 && c.len>0);end+=c.len;}
  assert.ok(Math.abs(end-plan.target_duration_seconds)<1e-6);
 }
});
test('模拟 Ollama，仅采纳画面建议和原文关键词',async t=>{
 t.mock.method(globalThis,'fetch',async url=>{
  assert.ok(url.startsWith('http://127.0.0.1:11434/api/'));
  return {ok:true,json:async()=>url.endsWith('tags')?{models:[{name:'local:latest'}]}:
   {message:{content:JSON.stringify({shots:[{visual:'特写船桨',key:'虚构',voiceover:'改稿'}]})}}};
 });
 const args={...input,ai:true,source:'运河。',model:'local'};
 const r=await run(args);
 assert.equal(r.speech,args.source);
 assert.match(r.board,/特写船桨/);
 assert.ok(!r.board.includes('虚构'));
 await assert.rejects(run({...args,model:'cloud'}));
 await assert.rejects(run({...args,source:input.source}),/条数/);
});
