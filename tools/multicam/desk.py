"""Local Concat multicamera desk. Only paths chosen in native dialogs are accepted."""
import os, json, math, subprocess, time, threading, secrets, sys, webbrowser
from pathlib import Path
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from fractions import Fraction
# In isolated mode the bundled runtime omits the script directory.
sys.path.insert(0,str(Path(__file__).resolve().parent))
from engine import EXE, export, run

HERE=Path(__file__).resolve().parent
def project_root():
    if os.getenv('CONCAT_MULTI_ROOT'):
        return Path(os.environ['CONCAT_MULTI_ROOT'])
    previous=EXE.resolve().parent.parent/'MulticamProjects'
    if previous.is_dir() and not previous.is_symlink() and not previous.is_junction():
        return previous
    return Path.home()/'Videos'/'Concat Multicam'

ROOT=project_root()


def probe(path):
    info=json.loads(run(['ffprobe','-v','error','-show_streams','-show_format','-of','json',str(path)],stdout=subprocess.PIPE).stdout)
    streams=info['streams']
    v=next((x for x in streams if x['codec_type']=='video' and not x.get('disposition',{}).get('attached_pic')),None)
    if not v:raise ValueError('请选择含画面的视频')
    rate=Fraction(v['avg_frame_rate'] if v.get('avg_frame_rate','0/0')!='0/0' else v['r_frame_rate']).limit_denominator(1001)
    if not 1<=rate<=240:raise ValueError('无法确定素材帧率')
    w,h=v['width'],v['height']
    if any(int(x.get('rotation',0))%180 for x in v.get('side_data_list',[])):w,h=h,w
    return dict(path=str(path),name=Path(path).name,duration=float(v.get('duration') or info['format']['duration']),
                audio=any(x['codec_type']=='audio' for x in streams),offset=0,
                video=dict(width=w,height=h,rateNum=rate.numerator,rateDen=rate.denominator))

def samples(c):
    import numpy as np
    if not c['audio']:raise ValueError(c['name']+' 没有音轨，请手动设置偏移')
    pcm=run(['ffmpeg','-v','error','-nostdin','-i',c['path'],'-t','180','-map','0:a:0','-ac','1','-ar','2000','-f','f32le','pipe:1'],stdout=subprocess.PIPE).stdout
    x=np.frombuffer(pcm,dtype='<f4').astype(float)
    if len(x)<2000 or x.std()<1e-5:raise ValueError('音轨太短或过于安静，请手动对齐')
    return (x-x.mean())/x.std()

def lag(a,b):
    import numpy as np
    n=1<<(len(a)+len(b)-2).bit_length()
    z=np.fft.rfft(b,n)*np.fft.rfft(a,n).conj()
    score=np.fft.irfft(z/np.maximum(np.abs(z),1e-9),n)
    i=int(np.argmax(abs(score)))
    x=i if i<=n//2 else i-n
    if min(len(a)+min(x,0),len(b)-max(x,0))<1500 or abs(score[i])<max(.022,9*score.std()):
        raise ValueError('未找到可靠的共同声音，请手动对齐')
    return round(x/2000,4)

def sync_details(cams,master):
    if not 0<=master<len(cams):raise ValueError('主机位无效')
    fps=cams[master]['video']['rateNum']/cams[master]['video']['rateDen']
    a=samples(cams[master])
    raw=[0.0 if i==master else lag(a,samples(c)) for i,c in enumerate(cams)]
    frames=[int(round(x*fps)) for x in raw]
    offsets=[f/fps for f in frames]
    residual=max(abs(x*fps-f) for x,f in zip(raw,frames))
    return dict(offsets=offsets,frames=frames,residualFrames=round(residual,3),residualMs=round(residual/fps*1000,1))

def sync(cams,master):
    return sync_details(cams,master)['offsets']

def prepare(cams,offsets,master):
    if not 2<=len(cams)<=9 or len(cams)!=len(offsets) or not 0<=master<len(cams):raise ValueError('请选择 2 至 9 个机位')
    if not all(math.isfinite(x) for x in offsets):raise ValueError('偏移无效')
    v=cams[master]['video']
    fps=v['rateNum']/v['rateDen']
    base=min(offsets)
    adjusted=[round((x-base)*fps)/fps for x in offsets]
    seconds=math.floor(min(c['duration']-o for c,o in zip(cams,adjusted))*fps+1e-6)/fps
    if seconds<.2:raise ValueError('没有足够的共同画面，请检查偏移量')
    return [dict(c,offset=o) for c,o in zip(cams,adjusted)],seconds,v

def preview(cams,master,seconds,target):
    side=2 if len(cams)<=4 else 3
    w,h=960//side,540//side
    video=cams[master]['video']
    rate=f"{video['rateNum']}/{video['rateDen']}"
    args=['ffmpeg','-v','error','-nostdin','-y']
    filters=[]
    for i,c in enumerate(cams):
        args+=['-threads','2','-ss',str(c['offset']),'-i',c['path']]
        filters.append(f'[{i}:v:0]setpts=PTS-STARTPTS,fps={rate},scale={w}:{h}:force_original_aspect_ratio=decrease,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2,setsar=1[v{i}]')
    layout='|'.join(f'{i%side*w}_{i//side*h}' for i in range(len(cams)))
    filters.append(''.join(f'[v{i}]' for i in range(len(cams)))+f'xstack=inputs={len(cams)}:layout={layout}:fill=black,pad=960:540:0:0[out]')
    args+=['-filter_complex',';'.join(filters),'-map','[out]','-map',f'{master}:a:0?','-t',str(seconds),'-c:v','libx264','-threads','4','-preset','veryfast','-crf','24','-pix_fmt','yuv420p','-c:a','aac','-movflags','+faststart',str(target)]
    run(args)

def pick_paths():
    ps=Path(os.environ['SystemRoot'])/'System32/WindowsPowerShell/v1.0/powershell.exe'
    code=r'''
$ErrorActionPreference='Stop'
[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false)
Add-Type -AssemblyName System.Windows.Forms
$picker=New-Object Windows.Forms.OpenFileDialog
$picker.Multiselect=$true
$picker.Filter='Video|*.mp4;*.mov;*.mkv;*.mxf;*.avi;*.m4v;*.mts;*.m2ts;*.webm|All|*.*'
if($picker.ShowDialog() -eq 'OK'){
    ConvertTo-Json -InputObject @($picker.FileNames) -Compress
}else{'[]'}
$picker.Dispose()
'''
    return json.loads(run([str(ps),'-NoProfile','-STA','-Command',code],stdout=subprocess.PIPE).stdout)

class Desk:
    def __init__(self):
        ROOT.mkdir(parents=True,exist_ok=True)
        self.cams=[]
        self.saved=None
        self.file=ROOT/'last.json'
        self.proxy=ROOT/'preview.mp4'
        self.project=None
        self.lock=threading.Lock()
        if self.file.exists():
            try:
                self.saved=json.loads(self.file.read_text('utf8'))
                if isinstance(self.saved,dict):self.saved.setdefault('lock_audio',True)
            except (OSError,ValueError):pass
    def public(self):
        return dict(cams=self.cams,session=self.saved,ready=self.proxy.is_file() and bool(self.saved))
    def action(self,op,d):
        if op=='state':return self.public()
        if op=='restore':self.cams=self.saved['cams'];return True
        if op=='new':
            self.saved=None;self.cams=[];self.project=None
            try:self.file.unlink()
            except OSError:pass
            return self.public()
        if op=='pick':
            paths=pick_paths()
            if not paths:return dict(cancelled=True)
            if paths:
                if not 2<=len(paths)<=9:raise ValueError('一次选择 2 至 9 条视频')
                self.cams=[probe(p) for p in paths]
            return self.public()
        if op=='sync':return sync_details(self.cams,int(d['master']))
        if op=='prepare':
            master=int(d['master'])
            cams,seconds,video=prepare(self.cams,d['offsets'],master)
            temp=ROOT/'rendering.mp4'
            preview(cams,master,seconds,temp)
            temp.replace(self.proxy)
            self.saved=dict(cams=cams,seconds=seconds,video=video,master=master,tabs=[dict(name='主剪',cuts=[[0,master]])],active=0,lock_audio=True)
            self.project=None
            self.save()
            return self.public()
        if op=='save':
            if not self.saved or not 1<=len(d['tabs'])<=50:raise ValueError('时间线无效')
            self.saved.update(tabs=d['tabs'],active=int(d['active']))
            if 'lock_audio' in d:self.saved['lock_audio']=bool(d['lock_audio'])
            self.saved.setdefault('lock_audio',True)
            self.save()
            return True
        if op=='export':
            s=self.saved
            self.project=export(ROOT,s['cams'],s['tabs'],s['video'],s['seconds'],s['master'],bool(s.get('lock_audio',True)))
            return self.project
        if op=='open' and self.project:
            subprocess.Popen([str(EXE),'--project',self.project],cwd=str(EXE.parent))
            return True
        raise ValueError('没有可用工程')
    def save(self):
        t=self.file.with_suffix('.tmp')
        t.write_text(json.dumps(self.saved,ensure_ascii=False),encoding='utf8')
        t.replace(self.file)

class Handler(BaseHTTPRequestHandler):
    def log_message(self,*a):pass
    def respond(self,obj,status=200):
        data=json.dumps(obj).encode()
        self.send_response(status)
        self.send_header('Content-Type','application/json')
        self.send_header('Content-Length',str(len(data)))
        self.end_headers()
        self.wfile.write(data)
    def valid(self):
        return self.headers.get('Host')==address and self.path.startswith('/'+token+'/')
    def do_POST(self):
        global last
        if not self.valid() or self.headers.get('Origin')!='http://'+address:return self.send_error(403)
        last=time.monotonic()
        op=self.path.split('/')[-1]
        if op=='ping':return self.respond(True)
        if op=='leave':last-=177;return self.respond(True)
        try:
            size=int(self.headers.get('Content-Length',0))
            if not 0<size<=4000000:raise ValueError('记录过大')
            data=json.loads(self.rfile.read(size))
            with desk.lock:result=desk.action(op,data)
            self.respond(result)
        except Exception as exc:self.respond({'error':str(exc)[:400]},400)
    def do_GET(self):
        if not self.valid():return self.send_error(403)
        key=self.path.split('?')[0].split('/')[-1]
        if key not in ('','preview.mp4','desk-core.js'):return self.send_error(404)
        path=desk.proxy if key=='preview.mp4' else HERE/('desk.html' if not key else key)
        if not path.is_file():return self.send_error(404)
        size=path.stat().st_size
        r=self.headers.get('Range','')
        a,b=0,size-1
        if r:
            try:
                x,y=r.removeprefix('bytes=').split('-')
                a=int(x);b=min(int(y or b),b,a+2097151)
                if not 0<=a<=b:raise ValueError()
            except ValueError:return self.send_error(416)
        self.send_response(206 if r else 200)
        ctype='video/mp4' if key=='preview.mp4' else ('text/javascript; charset=utf-8' if key=='desk-core.js' else 'text/html; charset=utf-8')
        self.send_header('Content-Type',ctype)
        self.send_header('Cache-Control','no-store')
        self.send_header('Referrer-Policy','no-referrer')
        self.send_header('X-Frame-Options','DENY')
        self.send_header('Accept-Ranges','bytes')
        if r:self.send_header('Content-Range',f'bytes {a}-{b}/{size}')
        self.send_header('Content-Length',str(b-a+1))
        self.end_headers()
        with path.open('rb') as f:
            f.seek(a)
            try:
                while a<=b:
                    chunk=f.read(min(65536,b-a+1))
                    if not chunk:break
                    self.wfile.write(chunk);a+=len(chunk)
            except OSError:pass

def start(open_window=True):
    global desk,token,address,last
    desk=Desk()
    server=ThreadingHTTPServer(('127.0.0.1',0),Handler)
    token=secrets.token_urlsafe(24)
    address='127.0.0.1:'+str(server.server_port)
    url='http://'+address+'/'+token+'/'
    if open_window:
        edge=Path(os.environ['ProgramFiles(x86)'])/'Microsoft/Edge/Application/msedge.exe'
        if edge.exists():subprocess.Popen([str(edge),'--app='+url])
        else:webbrowser.open(url)
    last=time.monotonic()
    server.timeout=2
    return server,url

if __name__=='__main__':
    import msvcrt
    ROOT.mkdir(parents=True,exist_ok=True)
    guard=(ROOT/'desk.lock').open('a+b')
    guard.seek(0)
    try:msvcrt.locking(guard.fileno(),msvcrt.LK_NBLCK,1)
    except OSError:
        import ctypes
        ctypes.windll.user32.MessageBoxW(0,'导播正在运行，请切换到导播窗口。关闭后请稍候再启动。','Concat 多机位',64)
        sys.exit()
    server,url=start()
    while time.monotonic()-last<180 or desk.lock.locked():server.handle_request()
