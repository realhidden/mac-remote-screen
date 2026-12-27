import random
RATES=[12,18,24,36,48,72,96,108]
W=48; DOWN=24; UP=19; UPOK=2; QUP=32; QDOWN=16; PMAX=3; FLOOR=12
def sim(psucc, n=60000, start=48, seed=1):
    random.seed(seed)
    idx=RATES.index(start); wn=wsum=good=quiet=pen=0; up=down=0; upneed=UPOK<<pen
    t_air=0.0; bits=0; hist={}
    for f in range(n):
        r=RATES[idx]; hist[r]=hist.get(r,0)+1
        p=psucc[r]; tries=0; ok=False
        while tries<8:
            tries+=1; t_air+=1500*8/(r*0.5e6)+0.0003
            if random.random()<p: ok=True; break
        if ok: bits+=1448*8
        a=8 if not ok else tries
        wsum+=a; wn+=1
        if quiet>0: quiet-=1; wn=wsum=0; continue
        if wn<W: continue
        avg=wsum*16//wn; wn=wsum=0
        if avg>=DOWN:
            good=0
            if idx==0 or RATES[idx]<=FLOOR: continue
            idx-=1; down+=1
            if pen<PMAX: pen+=1; upneed=UPOK<<pen
            quiet=QDOWN
        elif avg<=UP:
            good+=1
            if good<upneed: continue
            good=0
            if idx+1>=len(RATES): continue
            idx+=1; up+=1
            if pen>0: pen-=1; upneed=UPOK<<pen
            quiet=QUP
        else: good=0
    tot=sum(hist.values())
    return bits/t_air/1e6, up, down, {k:round(v/tot*100) for k,v in sorted(hist.items())}
links={
 "ours (24M loses 34%/try)":{12:.97,18:.9,24:.66,36:.3,48:.08,72:.01,96:.0,108:.0},
 "clean link":{12:1,18:1,24:1,36:1,48:1,72:.99,96:.98,108:.97},
 "weak link":{12:.8,18:.5,24:.2,36:.02,48:0,72:0,96:0,108:0},
 "dead above 12":{12:.95,18:.1,24:0,36:0,48:0,72:0,96:0,108:0},
}
for n,l in links.items():
    best=max(l, key=lambda r: l[r]*r)
    th,u,d,h=sim(l)
    fixed=sim(l,start=48)  # reference computed below
    print(f"{n:28s} goodput {th:5.1f} Mb/s  ups {u:4d} downs {d:4d}  time at rate % {h}")
