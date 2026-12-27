#!/usr/bin/env python3
"""compare.py EXPECTED ACTUAL [-v N]   compare two chip traces.

Effects (must match): the trace is cut into segments at every delay and every step marker. In each
segment the set of registers and table entries changed, with their final values, must be the same,
and so must the delay that starts the segment, the results ("=" lines) and the chip state hash
after each step. Order inside a segment is free.

Order (reported only): segments whose effects match but whose writes come in another order. Order
matters to hardware for enables, resets and triggers, so each such place needs a look.
"""
import sys
from collections import Counter

def segs(path):
    out, step, cur, delay = [], "start", [], 0
    for n, l in enumerate(open(path), 1):
        l = l.rstrip("\n")
        if l[0] in "#=":
            if cur or delay:
                out.append((step, n, delay, cur))
            cur, delay = [], 0
            if l[0] == "#":
                step = l if l.startswith("##") else (step.split(" / ")[0] + " / " + l[2:])
            else:
                out.append((step, n, 0, l))
            continue
        if " +" in l:
            if cur:
                out.append((step, n, delay, cur))
            l, d = l.split(" +"); cur, delay = [], int(d)
        cur.append(l)
    if cur: out.append((step, 0, delay, cur))
    return out

def effects(ev):
    """final value per register/table entry; triggers and GPIO calls counted"""
    d, trig = {}, Counter()
    for e in ev:
        f = e.split()
        if f[0] == "G" or (f[0] == "P" and f[1] == "402") or (f[0] == "P" and f[1] == "270" and int(f[2], 16) & 1):
            trig[e] += 1
        key = tuple(f[:3]) if f[0] == "T" else tuple(f[:2])
        d[key] = f[-1]
    return d, trig

def main():
    a, b = segs(sys.argv[1]), segs(sys.argv[2])
    show = int(sys.argv[sys.argv.index("-v") + 1]) if "-v" in sys.argv else 5
    bad, order, seen = 0, Counter(), {}
    for x, y in zip(a, b):
        msg = None
        if isinstance(x[3], str) or isinstance(y[3], str):
            if x[3] != y[3]:
                msg = "expected %r\n     got %r" % (x[3] if isinstance(x[3], str) else "%d writes" % len(x[3]), y[3] if isinstance(y[3], str) else "%d writes: %s" % (len(y[3]), y[3][:6]))
        else:
            (dx, tx), (dy, ty) = effects(x[3]), effects(y[3])
            if x[2] != y[2]:
                msg = "delay before this segment: expected %d us, got %d us" % (x[2], y[2])
            elif dx != dy or tx != ty:
                miss = [k + (v,) for k, v in dx.items() if k not in dy]
                extra = [k + (v,) for k, v in dy.items() if k not in dx]
                diff = [(k, "expected", dx[k], "got", dy[k]) for k in dx if k in dy and dx[k] != dy[k]]
                msg = "missing %s\n     extra %s\n     wrong %s%s" % (miss[:8], extra[:8], diff[:8], "" if tx == ty else "\n     triggers %s vs %s" % (dict(tx), dict(ty)))
            elif [e for e in x[3]] != [e for e in y[3]]:
                i = next((i for i, (p, q) in enumerate(zip(x[3], y[3])) if p != q), min(len(x[3]), len(y[3])))
                k = (x[3][i] if i < len(x[3]) else "-").split()[:2], (y[3][i] if i < len(y[3]) else "-").split()[:2]
                k = str(k); order[k] += 1; seen.setdefault(k, (x[0], x[1], y[1], x[3][max(0, i-1):i+4], y[3][max(0, i-1):i+4]))
        if msg:
            bad += 1
            if bad <= show:
                print("EFFECT %s (expected line %d, actual line %d)\n     %s" % (x[0], x[1], y[1], msg))
            if bad > 200: break
    if len(a) != len(b): print("segment count: expected %d, got %d" % (len(a), len(b))); bad += 1
    print("order differences: %d places of %d kinds" % (sum(order.values()), len(order)))
    for k, n in order.most_common(show):
        s = seen[k]; print("  ORDER x%d first at %s (lines %d / %d)\n     expected %s\n     got      %s" % ((n,) + s))
    print("effects: %s" % ("MATCH in %d segments" % len(a) if not bad else "%d mismatches" % bad))
    sys.exit(bad != 0)
main()
