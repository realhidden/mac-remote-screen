"""replay.py HOST CLIP SECS SOUND(0/1/2) [WINDOW]: a recorded stream (.mrsr) as fast as the screen takes it, WINDOW pictures
under way, without sound, with it (+-1 step, not heard) or with compressed sound (as good as silent). Quit the Mac app first: a screen takes one stream, the next one waits."""
import socket, struct, sys, time, threading, random, statistics
host, clip, secs, sound = sys.argv[1], sys.argv[2], float(sys.argv[3]), int(sys.argv[4]); win = int(sys.argv[5]) if len(sys.argv) > 5 else 2
d = open(clip, "rb").read(); fr = []; o = 0
while o + 16 <= len(d):
    n = struct.unpack(">I", d[o+4:o+8])[0]; fr.append(d[o+16:o+16+n]); o += 16 + n
s = socket.create_connection((host, 4920), 10); s.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1); lock = threading.Lock()
s.sendall(b"MRS1\nres=768x600\nfps=30\nkind=display\ncodec=h264-annexb\naudio=s16le48000\n\n")
t0 = time.time(); ms = lambda: int((time.time() - t0) * 1000) + 1
def rec(m, fl, ts, p):
    with lock: s.sendall(m + struct.pack(">BII", fl, ts, len(p)) + p)
rec(b"E", 0x10, 0, b""); acks = {}; cv = threading.Condition(); last = 0; stop = False
def rd():
    global last; b = b""
    while not stop:
        try: x = s.recv(4096)
        except OSError: return
        if not x: return
        b += x
        while len(b) >= 10:
            n = struct.unpack(">I", b[6:10])[0]
            if len(b) < 10 + n: break
            if b[0:1] == b"E" and b[1] & 0x80:
                v = struct.unpack(">Q", b[10:18])[0] if n >= 8 else struct.unpack(">I", b[2:6])[0]
                with cv: acks.setdefault(v, time.time()); last = max(last, v); cv.notify()
            b = b[10+n:]
threading.Thread(target=rd, daemon=True).start()
def snd():
    r = random.Random(1); p = b"".join(struct.pack("<h", r.choice((-1, 1))) for _ in range(1920))
    if sound == 2: p = bytes(8) + bytes(r.choice((0, 8)) | r.choice((0, 8)) << 4 for _ in range(960)) # the smallest step, up or down
    k = 0; a = time.time()
    while not stop:
        rec(b"A", sound - 1, 0, p); k += 1; time.sleep(max(0, a + k * .02 - time.time()))
if sound: threading.Thread(target=snd, daemon=True).start()
sent = []; i = 0; end = time.time() + secs
while time.time() < end:
    with cv:
        while sum(1 for t in sent[-win:] if t > last) >= win:
            w0 = time.time()
            if not cv.wait(12): print("no answer"); sys.exit(1)
            if time.time() - w0 > .6: print("  at %.1f s: waited %.2f s for picture %d" % (time.time() - t0, time.time() - w0, i - win))
    t = ms(); t = max(t, sent[-1] + 1 if sent else 1); rec(b"F", 1 if i % len(fr) == 0 else 0, t, fr[i % len(fr)]); sent.append(t); i += 1
time.sleep(.3); stop = True; got = [t for t in sent if t in acks]; late = [(acks[t] - t0) * 1000 - t for t in got]
print("sound %d: %d pictures, %.1f fps, sent to decoded median %.0f ms" % (sound, len(got), (len(got) - 1) / (acks[got[-1]] - acks[got[0]]), statistics.median(late))); s.close()
