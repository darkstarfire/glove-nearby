#!/usr/bin/env python3
"""files_lab.py [--netem]: what was copied and files, between two paired computers of pretend, each
with its glove-nearby and a false compositor."""
import hashlib, random
from pretend import *

NET = "--netem" in sys.argv


def tree(d):
    """All that is in d, to compare: names, contents, links, modes and times."""
    out = {}
    for r, ds, fs in os.walk(d):
        for n in ds + fs:
            p = os.path.join(r, n); k = os.path.relpath(p, d); st = os.lstat(p)
            if os.path.islink(p): out[k] = os.readlink(p)
            elif os.path.isdir(p): out[k] = "dir"
            else: out[k] = (hashlib.sha256(open(p, "rb").read()).hexdigest(), st.st_mode & 0o111, int(st.st_mtime))
    return out


def copy(desk, side, files=None, **types):
    m = dict(side=side, data=[], files=files or [])
    if types:
        p = desk.dir + "/out"; open(p, "wb").write(b"".join(types.values())); m |= dict(path=p, data=[dict(mime=k, len=len(v)) for k, v in types.items()])
    desk.say("clip", **m)


def paste(desk, side, id, seconds=30):
    desk.got = [g for g in desk.got if g[1]["do"] != "fetched"]; desk.say("fetch", side=side, id=id); r = desk.has("fetched", seconds); return r and r[1]


moving = lambda **k: lambda s: any(all(t[x] == v for x, v in k.items()) for t in s["transfers"])
turn = lambda c: c.state["transfers"][-1]["turn"]
try:
    A, B = Pc(1, "Mesa"), Pc(2, "Sala"); da, db = Desk(A), Desk(B); da.dir, db.dir = A.dir, B.dir
    A.up(); B.up(); a, b = A.client(), B.client(); check("paired", pair(a, b, "Mesa", "Sala")); idb = dev(a, "Sala")
    src, down = A.dir + "/src", B.dir + "/home/Downloads"; os.makedirs(src + "/Pasta/vazia"); os.makedirs(down)
    random.seed(3); R = random.randbytes
    for n, size in [("foto ção.png", 300000), ("zero", 0), ("um", 1), ("sub.bin", 262144)]: open(f"{src}/Pasta/{n}", "wb").write(R(size))
    os.makedirs(src + "/Pasta/x/y"); open(src + "/Pasta/x/y/run", "w").write("#!/bin/sh\n"); os.chmod(src + "/Pasta/x/y/run", 0o755); os.symlink("../um", src + "/Pasta/x/link")
    for k in range(400): open(f"{src}/Pasta/x/{k}", "wb").write(R(500))
    open(src + "/solto.txt", "w").write("oi")

    # Sending, with no place beside each other.
    a.do(do="send", id=idb, paths=[src + "/Pasta", src + "/solto.txt"])
    ok = b.until(moving(phase="asking", incoming=True), 10) is not None and a.until(moving(phase="asking", incoming=False)) is not None; t = b.state["transfers"][-1] if ok else {}; time.sleep(.3)
    check("sending asks there, with what it is", ok and t["name"] == "Mesa" and t["names"] == ["Pasta", "solto.txt"] and t["files"] == 407 and t["total"] > 560000 and os.path.exists(B.dir + "/window"), b.state)
    check("nothing goes before the yes", os.listdir(down) == [])
    b.do(do="accept", turn=turn(b), yes=True); ok = b.until(moving(phase="done"), 40) is not None and a.until(moving(phase="done")) is not None
    check("it arrives whole in Downloads", ok and tree(down) == tree(src), b.state["transfers"])
    a.do(do="stop", turn=turn(a)); b.do(do="stop", turn=turn(b))
    a.do(do="send", id=idb, paths=[src + "/solto.txt"]); b.until(moving(phase="asking"), 10); b.do(do="accept", turn=turn(b), yes=True); b.until(moving(phase="done"))
    check("the same name again: a number, and nothing is lost", sorted(x for x in os.listdir(down) if x[0] == "s") == ["solto 2.txt", "solto.txt"], os.listdir(down))
    b.do(do="stop", turn=turn(b)); a.do(do="stop", turn=turn(a)); a.do(do="send", id=idb, paths=[src + "/solto.txt"]); b.until(moving(phase="asking"), 10); b.do(do="accept", turn=turn(b), yes=False)
    check("a no", a.until(moving(phase="failed", why="refused")) is not None and len(os.listdir(down)) == 3, a.state["transfers"])
    b.do(do="stop", turn=turn(b)); a.do(do="stop", turn=turn(a)); a.do(do="send", id=idb, paths=[src + "/solto.txt"]); b.until(moving(phase="asking"), 10); a.do(do="stop", turn=turn(a))
    check("given up before the answer", b.until(moving(phase="failed", why="cancelled")) is not None, b.state["transfers"])
    check("with nothing more to send, the link goes", a.until(sees("Sala", linked=False), 5) is not None)

    # What was copied.
    a.do(do="place", id=idb, side="right"); a.until(sees("Sala", linked=True), 9); da.until(lambda: "right" in da.edges); db.until(lambda: "left" in db.edges)
    img = R(3 << 20); copy(da, "right", **{"text/plain": "olá".encode(), "image/png": img}); g = db.has("clip", 10)
    ok = g and g[1]["side"] == "left" and [d["len"] for d in g[1]["data"]] == [4, len(img)] and open(g[1]["path"], "rb").read() == "olá".encode() + img
    check("a text and a picture go whole", ok, str(db.got)[:300]); check("only for the person", ok and os.stat(g[1]["path"]).st_mode & 0o777 == 0o600 and not os.path.exists(A.dir + "/out"))
    db.clear(); copy(da, "right", files=[src + "/Pasta"]); g = db.has("clip"); id = g[1]["id"]
    check("of a folder, only its name", g[1]["files"] == 1 and g[1]["names"] == ["Pasta"] and not os.path.exists(B.dir + "/home/.cache/glove/nearby"), db.got)
    r = paste(db, "left", id); check("pasted: it comes whole", r and tree(r["paths"][0]) == tree(src + "/Pasta"), r)
    r2 = paste(db, "left", id); check("pasted again: another copy", r2 and r2["paths"] != r["paths"] and tree(r2["paths"][0]) == tree(src + "/Pasta"), r2)
    check("a number that was not given: nothing", paste(db, "left", 12345)["why"] == "source")
    os.rename(src + "/Pasta", src + "/Outra"); check("no longer there: it says so", paste(db, "left", id)["why"] == "source"); os.rename(src + "/Outra", src + "/Pasta")
    copy(da, "right", files=[src + "/solto.txt"]); time.sleep(.5); check("copied something else: the older one is not given", paste(db, "left", id)["why"] == "source")
    a.do(do="clipboard", value=False); a.until(lambda s: not s["clipboard"]); db.clear(); copy(da, "right", **{"text/plain": b"x"}); check("turned off: nothing goes", not db.has("clip", 1)); a.do(do="clipboard", value=True)

    # Something big: the speed, the arrow at the same time, stopping, and the network falling.
    size = (30 if NET else 800) << 20; big = src + "/grande"; open(big, "wb").write(R(1 << 20) * (size >> 20))
    copy(da, "right", files=[big]); id = [db.has("clip"), time.sleep(.5), db.got[-1][1]["id"]][2]; db.clear()
    da.say("cross", side="right", at=.5); db.has("enter"); t = time.monotonic(); db.say("fetch", side="left", id=id); late = []; k = 0
    while not db.has("fetched", 0) and time.monotonic() - t < 60:
        k += 1; da.say("key", code=38, down=k % 2 == 1, t=time.monotonic()); time.sleep(.01)
    took = time.monotonic() - t; r = db.has("fetched", 1); late = sorted((x - m["t"]) * 1000 for x, m in db.got if m["do"] == "key"); p99 = late[int(len(late) * .99)] if late else 9e9
    check(f"{size >> 20} MB in {took:.1f} s ({size / took / 1e6:.0f} MB/s)", r and os.path.getsize(r[1]["paths"][0]) == size, r)
    check(f"the keys in the meantime: {p99:.1f} ms at the 99th percentile", p99 < (400 if NET else 40)); da.say("home")
    window = B.dir + "/window"; os.path.exists(window) and os.remove(window); part = B.dir + "/home/.cache/glove/nearby"; n = len(os.listdir(part))
    db.clear(); db.say("fetch", side="left", id=id); b.until(lambda s: any(t["phase"] == "going" and t["done"] > 1 << 20 for t in s["transfers"]), 10); g = b.state["transfers"][-1]
    b.do(do="stop", turn=g["turn"]); r = db.has("fetched", 3); time.sleep(.5); check("stopped in the middle: nothing stays", r and r[1].get("why") == "cancelled" and len(os.listdir(part)) == n and g["total"] == size, (r, g))
    db.clear(); db.say("fetch", side="left", id=id); time.sleep(.35); B.sh("ip link set eth0 down"); r = db.has("fetched", 15); check("the network falls: it says so", r and r[1].get("why") == "lost", r)
except Exception:
    import traceback; traceback.print_exc(); check("the bench ran to the end", False)
finally:
    leave()
