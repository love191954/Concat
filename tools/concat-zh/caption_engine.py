import re, os, json, subprocess, unicodedata, tempfile
from pathlib import Path

def clean(text):
    pairs={i for m in re.finditer(r"《[^《》\n]+》",text) for i in (m.start(),m.end()-1)}
    text="".join(ch for i,ch in enumerate(text) if i in pairs or unicodedata.category(ch)[0] in "LN" or ch==" ")
    return re.sub(r"(?<![a-zA-Z0-9]) +| +(?![a-zA-Z0-9])","",text).replace("《》","").strip()

def suggestions(text, rules):
    out=[]
    def add(m,new,why):
        if (m.group()!=new or why=="专名待核对") and not any(a["i"]<m.end() and a["j"]>m.start() for a in out):
            out.append(dict(i=m.start(),j=m.end(),old=m.group(),new=new,why=why,
                context=text[max(0,m.start()-10):m.start()]+"【"+m.group()+"】"+text[m.end():m.end()+10]))
    common={"再接再励":"再接再厉","迫不急待":"迫不及待","一如继往":"一如既往","既然如此的话的话":"既然如此的话","帐号":"账号","剪映软体件":"剪映软件","按步就班":"按部就班","不径而走":"不胫而走","一愁莫展":"一筹莫展","莫明其妙":"莫名其妙","不知所错":"不知所措","因该":"应该","以经":"已经","的的":"的","及以及":"以及","从通过":"通过"}
    if "猫贩子" in text and "猫车" in text and "毛孩子" in text:
        common.update({"包犯子":"猫贩子","运包车":"运猫车","包车":"猫车","老孩子们":"毛孩子们"})
    for old,new in {**common,**rules}.items():
        if old:
            for m in re.finditer(re.escape(old),text):
                add(m,new,"词库" if old in rules else "疑似误识别")
    for m in re.finditer(r"([\u4e00-\u9fff])\1{2,}",text):
        add(m,m.group(1)*2,"重复字")
    for m in re.finditer(r"([\u4e00-\u9fff])\1([\u4e00-\u9fff])",text):
        if text.replace(m.group(),"").count(m.group()[1:])>=1 and m.group(1) not in "看想慢好大小多每家常天个一姐哥弟妹爸妈猫狗宝人年点":
            add(m,m.group()[1:],"可能口吃")
    try:
        from pypinyin import lazy_pinyin
        import jieba
        jieba.setLogLevel(40)
        groups={}
        for m in re.finditer(r"[\u4e00-\u9fff]{3,}",text):
            for word,a,b in jieba.tokenize(m.group()):
                if len(word)>=3:
                    groups.setdefault(tuple(lazy_pinyin(word)),set()).add(word)
        for group in groups.values():
            if len(group)<2: continue
            best=max(group,key=text.count)
            for word in group:
                if text.count(best)>text.count(word):
                    for m in re.finditer(re.escape(word),text): add(m,best,"同音异写")
        for suffix in ("庄园","猫舍","医院","大学","公司","小区","小学","中学","集团","公园"):
            matches=list(re.finditer(r"[A-Za-z\u4e00-\u9fff]{2}"+suffix,text))
            for m in matches:
                w=m.group()
                if w[:2] in ("我们","这个","来到","到了","这些","他们","那个","我的","照顾","一个","所有","就是","一些","里面","发现","进入","因为","很多","这里"): continue
                def sound(v): return ['qiu' if x.lower()=='q' else x for x in lazy_pinyin(v[:2])]
                similar=[x.group() for x in matches if x.group()!=w and
                    (sound(x.group())[0]==sound(w)[0])]
                if similar:
                    best=max(similar,key=text.count)
                    add(m,best if text.count(best)>text.count(w) else w,"专名待核对")
    except ImportError: pass
    return sorted(out,key=lambda x:x["i"])

def review(rows):
    if not rows or os.getenv("CONCAT_NO_REVIEW")=="1": return {}
    exe=Path(os.environ["SystemRoot"])/"System32/WindowsPowerShell/v1.0/powershell.exe"
    with tempfile.TemporaryDirectory() as temp:
        path=Path(temp)/"rows.json"
        path.write_text(json.dumps(rows,ensure_ascii=False),encoding="utf-8-sig")
        try:
            subprocess.run([str(exe),"-NoProfile","-STA","-File",str(Path(__file__).with_name("caption-review.ps1")),str(path)],
                creationflags=subprocess.CREATE_NO_WINDOW,check=True)
            reply=path.with_suffix(".out")
            if reply.exists(): return json.loads(reply.read_text(encoding="utf-8-sig"))
        except Exception as exc: print("review unavailable",type(exc).__name__)
    return {}

def segment(words,limit,ask=True):
    if not words:return []
    limit=max(6,min(36,int(limit)))
    chars=[]
    for w in words:
        raw=w["text"]
        if not raw:continue
        a,b=w["start"],w["end"]
        for i,ch in enumerate(raw):
            chars.append([ch,a+(b-a)*i/len(raw),a+(b-a)*(i+1)/len(raw)])
    text="".join(x[0] for x in chars)
    rules={}
    path=Path(__file__).with_name("caption-terms.json")
    if path.exists():
        try:rules=json.loads(path.read_text(encoding="utf-8-sig"))
        except ValueError:pass
    if not isinstance(rules,dict):
        rules={}
    rules={k:v for k,v in rules.items() if k and isinstance(v,str) and v.strip()}
    if rules:
        for m in reversed(list(re.finditer("|".join(map(re.escape,sorted(rules,key=len,reverse=True))),text))):
            new=clean(rules[m.group()])
            if not new:continue
            i,j=m.span()
            a,b=chars[i][1],chars[j-1][2]
            chars[i:j]=[[ch,a+(b-a)*t/len(new),a+(b-a)*(t+1)/len(new)] for t,ch in enumerate(new)]
        text="".join(x[0] for x in chars)
    if ask:
        rows=[r for r in suggestions(text,{}) if r["old"] not in rules.values()]
        for r in rows:r["time"]="%02d:%02d"%divmod(int(chars[r["i"]][1]),60)
        changes=review(rows)
        for k,r in reversed(list(enumerate(rows))):
            new=clean(str(changes.get(str(k),"")))[:64]
            if not new:continue
            i,j=r["i"],r["j"]
            a,b=chars[i][1],chars[j-1][2]
            chars[i:j]=[[ch,a+(b-a)*t/len(new),a+(b-a)*(t+1)/len(new)] for t,ch in enumerate(new)]
    text="".join(x[0] for x in chars)
    titles={i for m in re.finditer(r"《[^《》]+》",text) for i in (m.start(),m.end()-1)}
    seq=[]
    for i,(ch,a,b) in enumerate(chars):
        if i in titles or unicodedata.category(ch)[0] in "LN" or (ch==" " and i and i+1<len(text) and text[i-1].isascii() and text[i+1].isascii() and text[i-1].isalnum() and text[i+1].isalnum()):
            seq.append([ch,a,b,0])
        elif seq:
            seq[-1][2]=b
            seq[-1][3]=max(seq[-1][3],14 if ch in "。？！!?；;" else 7 if ch in "，、：,:" else 0)
    if not seq:return []
    s="".join(c[0] for c in seq)
    n=len(seq)
    cost=[0]*(n+1)
    try:
        import jieba
        jieba.setLogLevel(40)
        for token,i,j in jieba.tokenize(s):
            for x in range(i+1,j):cost[x]=24
    except ImportError:pass
    for m in re.finditer(r"《[^《》]+》|[A-Za-z0-9]+(?:年(?:\d+月(?:\d+[日号])?)?|多只|点钟|分钟|小时|个|只|岁|万|元|月|号)?|这个位置|那个位置|这些毛孩子|也都是|小小流浪猫猫|也是|都是|我是|是在|我在|救回来|流浪猫猫|专科医院|庄园|小小|志愿者|就是说|的时候|我们|工作人员|全身心|照顾|救助|毛孩子们?|小猫咪|小狗狗|直播间|猫猫",s):
        for x in range(m.start()+1,m.end()):cost[x]=10000
    for m in re.finditer(r"《[^《》]+》",s):
        for x in range(m.start()+1,m.end()): cost[x]=10000
    for term in set(rules.values()):
        for m in re.finditer(re.escape(term),s):
            for x in range(m.start()+1,m.end()): cost[x]=10000
    best=[0]+[float("inf")]*n
    prev=[0]*(n+1)
    for j in range(1,n+1):
        pause=seq[j][1]-seq[j-1][2] if j<n else 0
        edge=cost[j]
        if j<n:
            if s[j-1] in "的也是都在把从和与让给被向到就又很第为对比也还要将没及或":edge+=14
            if s[j] in "的了着过们呢吗啊呀吧嘛哈":edge+=12
            if s.startswith(("我是在","像这样","都是以","然后","但是","所以","因为","如果","就是说","我们","而且","或者","其实","后来","当时","还有","都是","我在","来到","给我","这个"),j):edge-=7
            edge-=seq[j-1][3]*1.55+min(12,max(0,pause)*21)
        for i in range(j-1,-1,-1):
            length=j-i
            dur=seq[j-1][2]-seq[i][1]
            if length>limit and (cost[i+1]<10000 or cost[j-1]<10000):break
            if i+1<j and seq[i+1][1]-seq[i][2]>=0.85 and cost[i+1]<10000:break
            score=best[i]+edge+9+((length-limit*.73)/limit)**2*16+max(0,4-length)*4+max(0,dur-5)**2*4+max(0,length-limit)*10
            if score<best[j]:best[j],prev[j]=score,i
    spans=[]
    while n:
        i=prev[n]
        spans.append((i,n))
        n=i
    cues=[]
    for i,j in reversed(spans):
        ws=[dict(text=c,start=round(a,3),end=round(b,3),confidence=0.0) for c,a,b,_ in seq[i:j]]
        line="".join(w["text"] for w in ws).strip()
        if not line:continue
        if ws[-1]["end"]<=ws[0]["start"] and cues:
            cues[-1]["text"]+=line
            cues[-1]["words"].extend(ws)
        else:cues.append(dict(text=line,start=ws[0]["start"],end=ws[-1]["end"],words=ws))
    return cues
