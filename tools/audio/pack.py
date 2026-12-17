# SPDX-License-Identifier: AGPL-3.0-or-later
"""Prepare Concat's offline shelf at build time. No interpreter needed for playback."""
import concurrent.futures
import hashlib
import json
import os
from pathlib import Path
import sys
import time
import urllib.request
import wave
import numpy as np

OUT = Path(sys.argv[1])
OUT.mkdir(parents=True, exist_ok=True)
RATE = 48000
RNG = np.random.default_rng(441)
TAU = 2*np.pi
catalogue = []


def obtain(item):
    target = OUT / item['file']
    assert item['license'] == 'CC0-1.0' and item['url'].startswith('https://cdn.freesound.org/previews/')
    for attempt in range(3):
        try:
            if target.is_file():
                data = target.read_bytes()
            else:
                with urllib.request.urlopen(item['url'], timeout=45) as response:
                    data = response.read(item['bytes'] + 1)
            if len(data) != item['bytes'] or hashlib.sha256(data).hexdigest() != item['sha256']:
                raise ValueError('changed source')
            if not target.exists():
                target.write_bytes(data)
            return dict(item, id='pack-'+item['id'])
        except (OSError, ValueError) as exc:
            print(item['id'], exc)
            time.sleep(1 << attempt)
    return None


def write(name, category, y):
    # The generated effects use only oscillators and noise. Released under CC0.
    y = y.copy()
    fade = min(240, len(y)//4)
    y[:fade] *= np.linspace(0,1,fade)
    y[-fade:] *= np.linspace(1,0,fade)
    assert np.isfinite(y).all() and np.max(abs(y)) > 0.001
    y = np.tanh(y/np.max(abs(y))*1.6)*.72
    samples = (32767*y).astype('<i2')
    key = 'fx-' + hashlib.sha256(samples.tobytes()).hexdigest()[:12]
    p = OUT / (key+'.wav')
    with wave.open(str(p), 'wb') as f:
        f.setparams((1,2,RATE,0,'NONE','not compressed'))
        f.writeframes(samples.tobytes())
    catalogue.append(dict(id='pack-'+key, file=p.name, name=name, category=category,
                          duration=len(y)/RATE, bytes=p.stat().st_size, sha256=hashlib.sha256(p.read_bytes()).hexdigest(),
                          license='CC0-1.0', author='Concat Personal', source='tools/audio/pack.py'))


def clock(seconds):
    return np.arange(round(RATE*seconds))/RATE


def tone(t,hz):
    return np.sin(TAU*hz*t)


def effects():
    for label,notes in [('消息提示',[880]),('完成确认',[659,988]),('金币到账',[1320,1760,2093]),
                        ('按钮轻触',[520]),('出错警告',[392,294]),('倒计时',[880,880,1320]),
                        ('开场标识',[523,659,784,1047]),('灵光一闪',[1568,2093])]:
        dt = .52 if label=='倒计时' else .105
        t = clock(len(notes)*dt+.48)
        y = np.zeros_like(t)
        for j,f in enumerate(notes):
            u = np.maximum(t-j*dt,0)
            y += (tone(u,f)+.19*tone(u,2.01*f))*np.exp(-u*(48 if label=='按钮轻触' else 11))
        write(label,'Impact',y)
    for j,label in enumerate(['低频重击','鼓点落版','悬疑顿击','气泡弹出','卡点短击','深沉尾音']):
        t = clock([1.8,.7,2,.32,.22,3][j])
        f = [45,69,53,360,120,37][j]
        y = np.sin(TAU*(f*t+(3 if j!=3 else -4)*(.99-np.exp(-t*38))))
        y += .28*RNG.normal(size=t.size)*np.exp(-80*t)
        write(label,'Impact',y*np.exp(-6*t/t[-1]))
    for j,label in enumerate(['快速闪白','字幕飞入','反向吸入','鼓点前奏','紧张推进','科技加速','悬念揭晓','片头蓄力']):
        t = clock([.28,.44,.78,1,1.6,2,3,4][j])
        x=t/t[-1]
        noise = RNG.normal(size=t.size)
        y=np.convolve(noise,np.ones(10+j*3),'same')/np.sqrt(10+j*3)
        if j>2:
            for k in (1,1.005,1.5):
                y += .46*np.sin(TAU*k*t*(84+j*6+(38+21*j)*x**2))
        env = np.sin(np.pi*x)**3 if j<2 else x**2*np.minimum(1,(1-x)*25)
        write(label,'Whoosh' if j<3 else 'Riser',y*env)


if __name__=='__main__':
    sources = json.loads(Path(__file__).with_name('sources.json').read_text(encoding='utf8'))
    with concurrent.futures.ThreadPoolExecutor(4) as pool:
        catalogue.extend(item for item in pool.map(obtain,sources) if item)
    if len(catalogue)!=len(sources):
        raise RuntimeError('Incomplete offline bank')
    effects()
    assert len(set(item['id'] for item in catalogue)) == len(catalogue)
    (OUT/'catalogue.json').write_text(json.dumps(dict(version=1,sounds=catalogue),ensure_ascii=False,indent=2),encoding='utf8')
    print(len(catalogue),'tracks')
