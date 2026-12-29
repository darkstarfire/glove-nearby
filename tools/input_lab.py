#!/usr/bin/env python3
"""input_lab.py [--netem]: two paired computers of pretend, each with its glove-nearby and a false
compositor, and the checks of the one keyboard and mouse. --netem: 20 ms and 1% of loss."""
import random
from pretend import *

NET = "--netem" in sys.argv


class Desk:
    """The compositor: takes the connection, keeps the lines and when each came."""
    def __init__(self, pc):
        p = pc.dir + "/glove-input-lab"
        self.l = socket.socket(socket.AF_UNIX); self.l.bind(p); self.l.listen(); self.got, self.cv, self.s = [], threading.Condition(), None
        self.edges = {}
        threading.Thread(target=self.hear, daemon=True).start()
    def hear(self):
        while True:
            self.s, _ = self.l.accept()
            for l in self.s.makefile():
                t, m = time.monotonic(), json.loads(l)
                with self.cv:
                    if m["do"] == "edges": self.edges = m
                    elif m["do"] != "beat": self.got.append((t, m))
                    self.cv.notify_all()
    def say(self, do, **k): self.s.sendall((json.dumps(dict(do=do, **k)) + "\n").encode())
    def until(self, f, seconds=5):
        with self.cv: return self.cv.wait_for(f, seconds)
    def has(self, do, seconds=5, **k):
        f = lambda: next((x for x in self.got if x[1]["do"] == do and all(x[1].get(a) == b for a, b in k.items())), None)
        return self.until(f, seconds)
    def clear(self): self.got = []


try:
    A, B = Pc(1, "Mesa"), Pc(2, "Sala"); da, db = Desk(A), Desk(B)
    A.up(); B.up(); a, b = A.client(), B.client(); a.do(do="open"); b.do(do="open"); a.until(sees("Sala")); b.until(sees("Mesa"))
    a.do(do="pair", id=dev(a, "Sala")); a.until(coded); b.until(coded); a.do(do="answer", yes=True); b.do(do="answer", yes=True)
    a.until(sees("Sala", paired=True)); b.until(sees("Mesa", paired=True)); a.close(); b.close(); a, b = A.client(), B.client()
    a.until(sees("Sala", near=True)); b.until(sees("Mesa", near=True)); ida, idb = dev(b, "Mesa"), dev(a, "Sala")
    check("no place: no link and nothing at the compositor", da.s is None and not a.state["devices"][0]["linked"])
    t = time.time(); a.do(do="place", id=idb, side="right")
    ok = a.until(sees("Sala", side="right", linked=True), 9) is not None and b.until(sees("Mesa", side="left", linked=True), 9) is not None
    check(f"placed at the right here, at the left there ({time.time() - t:.2f} s)", ok, (a.state, b.state))
    ok = da.until(lambda: da.edges.get("right") == "Sala") and db.until(lambda: db.edges.get("left") == "Mesa")
    check("the two compositors know", ok and db.has("placed", name="Mesa", side="left"), (da.edges, db.edges))

    # 10 thousand events, as from a mouse of 1000 Hz with a person typing.
    random.seed(4); wire.clear()
    da.say("cross", side="right", at=0.25); e = db.has("enter")
    check("it comes in by the left, at the same height", e and e[1]["side"] == "left" and e[1]["at"] == 0.25, db.got)
    db.clear(); x = y = 0.0; down, sent, places = set(), [], []; t0 = time.monotonic()
    for k in range(10000):
        while time.monotonic() < t0 + k / 1000: time.sleep(0.0002)
        if k % 25 == 24:
            c = random.choice([38, 39, 40, 41, 50, 272])
            on = c not in down; (down.add if on else down.remove)(c)
            sent.append((c, on, x, y)); da.say("button" if c == 272 else "key", code=c, down=on, t=time.monotonic())
        else:
            dx, dy = random.randint(-9, 9), random.randint(-9, 9); x += dx; y += dy; da.say("motion", x=dx, y=dy)
    for c in sorted(down): sent.append((c, False, x, y)); da.say("button" if c == 272 else "key", code=c, down=False, t=time.monotonic())
    db.until(lambda: sum(m["do"] in ("key", "button") for _, m in db.got) == len(sent)); time.sleep(0.6)
    got, gx, gy, late = [], 0.0, 0.0, []
    for t, m in db.got:
        if m["do"] == "motion": gx += m["x"]; gy += m["y"]
        elif m["do"] in ("key", "button"): got.append((m["code"], m["down"], gx, gy)); late.append((t - m["t"]) * 1000)
    check(f"every key and click, in order, each where it was given ({len(got)})", got == sent, (len(got), len(sent)))
    check("the arrow ends in the same place", (gx, gy) == (x, y), ((gx, gy), (x, y)))
    late.sort(); p50, p99 = late[len(late) // 2], late[int(len(late) * 0.99)]
    check(f"from one compositor to the other: {p50:.2f} ms in the middle, {p99:.2f} ms at the 99th percentile", p99 < (15 if not NET else 200))
    raw = b"".join(wire); check(f"nothing in clear on the wire ({len(wire)} packets)", len(wire) > 1000 and b'"key"' not in raw and b"button" not in raw)

    # Coming back: by the edge, by the person, by a refusal.
    db.say("out", at=0.75); h = da.has("home"); check("back by the edge, at the same height", h and h[1]["at"] == 0.75 and not h[1]["why"], da.got)
    da.clear(); db.clear(); da.say("cross", side="right", at=0.5); db.has("enter"); da.say("key", code=38, down=True); db.has("key"); da.say("home")
    check("Super+Esc: the other one lets go", db.has("leave", 1), db.got)
    da.clear(); db.clear(); da.say("cross", side="right", at=0.5); db.has("enter"); db.say("refuse", why="locked")
    check("a locked one sends it back and says why", da.has("home", 1, why="locked"), da.got)
    da.clear(); db.clear(); da.say("cross", side="top", at=0.5); check("nobody at that side: it comes back", da.has("home", 1, why="lost"), da.got)
    # Two at the same time.
    da.clear(); db.clear(); da.say("cross", side="right", at=0.5); db.say("cross", side="left", at=0.5)
    ok = (da.has("home", 2) or da.has("enter", .1)) and (db.has("home", 2) or db.has("enter", .1)); check("the two cross at once: nobody gets stuck", ok, (da.got, db.got))
    da.say("home"); db.say("home"); db.say("out", at=0); time.sleep(0.5)

    # The network falls with a key down.
    da.clear(); db.clear(); da.say("cross", side="right", at=0.5); db.has("enter"); da.say("key", code=38, down=True); db.has("key")
    B.sh("ip link set eth0 down"); t = time.monotonic(); h, l = da.has("home", 3, why="lost"), db.has("leave", 3)
    check("the network falls: each takes its own back " + (f"({h[0] - t:.2f} s and {l[0] - t:.2f} s)" if h and l else ""), h and l and max(h[0], l[0]) - t <= 1.05, (da.got, db.got))
    B.sh("ip link set eth0 up; ip route add default dev eth0")
    if NET: B.sh("tc qdisc replace dev eth0 root netem delay 20ms loss 1%")
    t = time.time(); ok = a.until(sees("Sala", linked=True), 25) is not None and da.until(lambda: "right" in da.edges, 5)
    for _ in range(12 if ok else 0):
        da.clear(); db.clear(); da.say("cross", side="right", at=0.5); ok = db.has("enter", 1) and not da.has("home", 1.2)
        if ok: break
    check(f"it links again by itself ({time.time() - t:.1f} s)", ok, a.state)
    # The other program dies.
    B.p.kill(); t = time.monotonic(); h = da.has("home", 3, why="lost"); check(f"the other one dies: back in {(h[0] if h else 9e9) - t:.2f} s", h and h[0] - t <= 1.05, da.got)

    # At rest, linked.
    b.close(); B.p.wait(); B.up(); b = B.client(); a.until(lambda s: not s["devices"][0]["linked"], 12); a.until(sees("Sala", linked=True), 30); a.close(); time.sleep(2)
    n = lambda p: sum(int(re.search(r"^voluntary_ctxt_switches:\s*(\d+)", open(f"/proc/{p.p.pid}/task/{t}/status").read(), re.M)[1]) for t in os.listdir(f"/proc/{p.p.pid}/task"))
    n0, g0 = n(A), len(da.got); time.sleep(8); w = (n(A) - n0) / 8
    check(f"linked, at rest: {w:.1f} wakes a second, and nothing to the compositor", w <= 5 and len(da.got) == g0)
    # The place taken away on the other side, and away from the network.
    a = A.client(); b.do(do="place", id=ida, side=None)
    ok = a.until(sees("Sala", side=None, linked=False), 6) is not None and da.until(lambda: "right" not in da.edges); check("taken away there, it leaves here too", ok, a.state)
    B.down(); a.until(sees("Sala", near=False), 12); a.do(do="place", id=idb, side="top"); B.up(); b = B.client()
    check("placed while it was away: it learns when it comes", b.until(sees("Mesa", side="bottom", linked=True), 15) is not None, b.state)
    a.do(do="forget", id=idb); check("forgotten: no link", b.until(lambda s: not any(d["linked"] or d["paired"] for d in s["devices"])) is not None and da.until(lambda: "top" not in da.edges), b.state)
except Exception:
    import traceback; traceback.print_exc(); check("the bench ran to the end", False)
finally:
    leave()
