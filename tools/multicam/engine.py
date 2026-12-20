import json, os, subprocess
from pathlib import Path
EXE=Path(os.environ.get('CONCAT_EXE',Path(os.environ['USERPROFILE'])/'AppData/Local/Programs/Concat Personal/concat.exe'))
def run(args,**kw):
    bundled=EXE.parent/'motion'/(args[0]+'.exe')
    if bundled.is_file():
        args=[str(bundled),*args[1:]]
    return subprocess.run(args,creationflags=subprocess.CREATE_NO_WINDOW,check=True,**kw)
class Engine:
    def __init__(self,root):
        self.p=subprocess.Popen([str(EXE),'--mcp','headless'],stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.DEVNULL,creationflags=subprocess.CREATE_NO_WINDOW,env={**os.environ,'CONCAT_MCP_ROOTS':str(root)})
        self.i=0
        self.rpc('initialize',dict(protocolVersion='2025-06-18',capabilities={},clientInfo=dict(name='Multicam',version='1')))
        self.p.stdin.write(b'{"jsonrpc":"2.0","method":"notifications/initialized","params":{}}\n')
    def rpc(self,m,p):
        self.i+=1
        self.p.stdin.write((json.dumps(dict(jsonrpc='2.0',id=self.i,method=m,params=p))+'\n').encode())
        self.p.stdin.flush()
        while True:
            line=self.p.stdout.readline()
            if not line:raise RuntimeError('Concat 引擎已退出')
            r=json.loads(line)
            if r.get('id')==self.i:break
        if 'error' in r: raise RuntimeError(str(r['error']))
        return r['result']
    def call(self,name,/,**args):
        r=self.rpc('tools/call',dict(name=name,arguments=args))
        t=r['content'][0].get('text','')
        if r.get('isError'):raise RuntimeError(t)
        try:return json.loads(t)
        except ValueError:return t
    def close(self):
        self.p.stdin.close()
        self.p.wait(timeout=15)


def cut_plan(cameras,cuts,last,fps):
    try:pairs=sorted({int(f):int(k) for f,k in cuts}.items())
    except (TypeError,ValueError):raise ValueError('切点无效')
    if not pairs or pairs[0][0]!=0 or pairs[-1][0]>=last:raise ValueError('切点超出片长')
    spans=[]
    for i,(frame,k) in enumerate(pairs):
        if not 0<=k<len(cameras):raise ValueError('机位不存在')
        end=pairs[i+1][0] if i+1<len(pairs) else last
        start=frame/fps
        length=(end-frame)/fps
        source=start+cameras[k].get('offset',0)
        spans.append(dict(frame=frame,end=end,camera=k,start=start,length=length,source=source))
    return spans

def export(root, cameras, tabs, video, seconds, master, lock_audio=True):
    import time
    from uuid import uuid4
    root=Path(root).resolve()
    root.mkdir(parents=True,exist_ok=True)
    name=time.strftime('多机位-%Y%m%d-%H%M%S-')+uuid4().hex[:5]
    path=str(root/name)
    fps=video['rateNum']/video['rateDen']
    last=int(round(seconds*fps))
    if not 1<=len(tabs)<=50 or last<1 or not 0<=master<len(cameras):raise ValueError('时间线数量或时长无效')
    lock_audio=bool(lock_audio)
    e=Engine(root)
    def call(method,**kw):return e.call(method,path=path,**kw)
    def edit(op,**kw):return call('edit_apply',command=dict(op=op,**kw))
    try:
        v=e.call('project_create',location=str(root),name=name,video=video)
        first=v['timeline']['id']
        ids=[call('media_import',file=c['path'])['createdId'] for c in cameras]
        audio=None
        if lock_audio and cameras[master]['audio']:
            wav=Path(path)/'master.flac'
            run(['ffmpeg','-v','error','-nostdin','-ss',str(cameras[master]['offset']),'-i',cameras[master]['path'],'-t',str(last/fps),'-map','0:a:0','-vn','-ar','48000','-c:a','flac',str(wav)])
            audio=call('media_import',file=str(wav))['createdId']
        records=[]
        for num,tab in enumerate(tabs):
            if num:
                v=edit('addTimeline')
                edit('setTimelineVideo',timelineId=v['timeline']['id'],video=video)
            tl=v['timeline']
            tl_id=tl['id']
            title=tab['name'].strip()[:60] or '时间线 '+str(num+1)
            edit('renameTimeline',timelineId=tl_id,name=title)
            tracks=tl['tracks']
            # The default timeline has four lanes: two above the main video
            # lane (tracks[-2]) and the audio lane at the bottom (tracks[-1]).
            # New angle lanes are added below everything, so capture both ids
            # before any more lanes exist.
            shot_lane=tracks[-2]['id']
            audio_lane=tracks[-1]['id']
            if audio:edit('addClip',mediaId=audio,trackId=audio_lane,start=0)
            shots=[]
            for span in cut_plan(cameras,tab['cuts'],last,fps):
                k=span['camera'];start=span['start'];length=span['length'];source=span['source']
                added=edit('addClip',mediaId=ids[k],trackId=shot_lane,start=start)
                cid=added['createdId']
                clip=next(x for x in added['timeline']['clips'] if x['id']==cid)
                tail=source+length-clip['duration']
                cmds=[]
                if tail>0.5/fps:raise ValueError('素材有效时长不足，请检查同步偏移')
                if tail< -0.00001:cmds.append(dict(op='trimClip',clipId=cid,edge='end',delta=tail))
                if source>0.00001:
                    cmds.extend([dict(op='trimClip',clipId=cid,edge='start',delta=source),dict(op='moveClips',moves=[dict(clipId=cid,start=start)])])
                if lock_audio:cmds.append(dict(op='updateClip',clipId=cid,patch={'muted':True}))
                result=edit('batch',commands=cmds) if cmds else added
                out=next(x for x in result['timeline']['clips'] if x['id']==cid)
                if max(abs(out['start']-start),abs(out['sourceStart']-source),abs(out['duration']-length))>0.51/fps:
                    raise RuntimeError('引擎返回的切点与导播记录不一致')
                shots.append(dict(clipId=cid,start=start,end=span['end']/fps,angle=k))
            # One lane per angle, beneath the cut lane: the original angle
            # sources, full length and aligned. Folded away by default
            # (hidden and muted) so the cut lane alone is what plays;
            # Multicam panel -> 展开组合 makes them visible again.
            angle_lanes=[]
            for k,cam in enumerate(cameras):
                made=edit('addTrack',bottom=True)
                lane=made.get('createdId')
                if not lane:raise RuntimeError('无法创建机位轨道')
                off=float(cam.get('offset',0))
                added=edit('addClip',mediaId=ids[k],trackId=lane,start=0)
                aid=added['createdId']
                aclip=next(x for x in added['timeline']['clips'] if x['id']==aid)
                tail=off+seconds-aclip['duration']
                acmds=[]
                if tail>0.5/fps:raise ValueError('素材有效时长不足，请检查同步偏移')
                if tail< -0.00001:acmds.append(dict(op='trimClip',clipId=aid,edge='end',delta=tail))
                if off>0.00001:acmds.extend([dict(op='trimClip',clipId=aid,edge='start',delta=off),dict(op='moveClips',moves=[dict(clipId=aid,start=0)])])
                ares=edit('batch',commands=acmds) if acmds else added
                aout=next(x for x in ares['timeline']['clips'] if x['id']==aid)
                if max(abs(aout['start']),abs(aout['sourceStart']-off),abs(aout['duration']-seconds))>0.51/fps:
                    raise RuntimeError('引擎返回的机位素材与导播记录不一致')
                edit('setTrackFlag',trackId=lane,flag='visible',value=False)
                edit('setTrackFlag',trackId=lane,flag='muted',value=True)
                angle_lanes.append(lane)
            records.append(dict(timelineId=tl_id,name=title,shotLane=shot_lane,angleLanes=angle_lanes,shots=shots,folded=True))
        edit('selectTimeline',timelineId=first)
        meta=dict(version=1,fps=dict(num=video['rateNum'],den=video['rateDen']),seconds=seconds,master=master,lockAudio=lock_audio,
                  angles=[dict(name=c['name'],path=c['path'],mediaId=ids[i],offset=float(c.get('offset',0)),
                               offsetFrames=int(round(float(c.get('offset',0))*fps))) for i,c in enumerate(cameras)],
                  tabs=records)
        (Path(path)/'multicam.json').write_text(json.dumps(meta,ensure_ascii=False,indent=1),encoding='utf8')
        call('project_close',save=True)
        return path
    finally:e.close()