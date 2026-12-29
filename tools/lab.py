#!/usr/bin/env python3
"""lab.py [--netem]: computers of pretend (network namespaces joined by a virtual switch,
with no root and without touching the real network), each with its glove-nearby, and the checks of
finding and pairing. Uses target/debug/glove-nearby, or $BIN. --netem: 20 ms and 1% of loss."""
from pretend import *

try:
    A, B, C = Pc(1, "Mesa"), Pc(2, "Sala"), Pc(3, "Intruso")
    A.up("--session"); check("nothing paired: in the session it does not stay", A.p.wait(3) == 0)
    for p in (A, B, C): p.up()
    a = A.client(); b = B.client(); time.sleep(1.5)
    check("closed screens: nobody is announced", not A.ask() and not C.ask(), A.ask())
    a.do(do="open"); b.do(do="open"); t = time.time()
    ta, tb = a.until(sees("Sala")), b.until(sees("Mesa"))
    check(f"they find each other in less than 3 s ({time.time() - t:.2f} s)", ta is not None and tb is not None and time.time() - t < 3, a.state)
    seen = "\n".join(C.ask())
    check("another program sees the two", "Mesa" in seen and "Sala" in seen and "10.9.0.1" in seen and "10.9.0.2" in seen, seen)
    check("the announcement does not have the person", os.environ.get("USER", "?") not in seen, seen)

    a.do(do="pair", id=dev(a, "Sala"))
    ok = a.until(coded) is not None and b.until(coded) is not None
    check("the same code on the two", ok and a.state["pairing"]["code"] == b.state["pairing"]["code"] and b.state["pairing"]["incoming"], (a.state, b.state))
    b.do(do="answer", yes=False)
    check("a no ends it on the two", a.until(lambda s: s["last"] and s["last"]["end"] == "refused") is not None and b.until(lambda s: not s["pairing"]) is not None and not A.saved() and not B.saved(), a.state)
    a.do(do="pair", id=dev(a, "Sala"))
    check("who was turned down waits", a.until(lambda s: s["last"] and s["last"]["end"] == "busy") is not None, a.state)

    # The other way around, and with C, that asks with nobody at the screen.
    c = C.client(); c.do(do="open"); a.until(sees("Intruso"))
    b.do(do="pair", id=dev(b, "Mesa")); a.until(coded); b.until(coded); code = a.state["pairing"]["code"]
    a.do(do="answer", yes=True); time.sleep(0.4)
    check("one yes is not enough", not A.saved() and not B.saved() and a.state["pairing"]["answered"], a.state)
    b.do(do="answer", yes=True)
    ok = a.until(sees("Sala", paired=True, near=True)) is not None and b.until(sees("Mesa", paired=True, near=True)) is not None
    check("paired on the two", ok and A.saved()[0]["secret"] == B.saved()[0]["secret"], (a.state, b.state))
    idb = dev(a, "Sala")
    c.do(do="pair", id=dev(c, "Mesa")); a.until(coded); c.until(coded)
    a.do(do="answer", yes=True); time.sleep(0.2); a.do(do="cancel")
    check("a yes taken back", c.until(lambda s: s["last"] and s["last"]["end"] == "refused") is not None and len(A.saved()) == 1 and not C.saved(), c.state)

    # Closed screens: only the paired ones know who it is.
    a.close(); b.close(); c.close(); time.sleep(1.5); a, b, c = A.client(), B.client(), C.client()
    seen = "\n".join(C.ask())
    check("hidden: announced with no name and no key", "TXT" in seen and not any(x in seen for x in ("Mesa", "Sala", idb[:16])), seen)
    check("hidden: the paired ones see each other", a.until(sees("Sala", near=True)) is not None and b.until(sees("Mesa", near=True)) is not None, a.state)
    check("hidden: the others see nobody", c.until(lambda s: not s["devices"]) is not None, c.state)

    # The name of B with another key, B away.
    B.down(); C.down(); C.name = "Sala"
    check("it leaves the list when it goes", a.until(sees("Sala", near=False)) is not None, a.state)
    C.up(); c = C.client(); c.do(do="open")
    check("the same name with another key: a warning, and not paired", a.until(sees("Sala", paired=False, changed=True)) is not None, a.state)
    a.do(do="visibility", value="everyone"); a.until(lambda s: s["visibility"] == "everyone"); c.until(sees("Mesa"))
    if os.path.exists(A.dir + "/window"): os.remove(A.dir + "/window")
    D = Pc(4, "Quarto"); D.up(); d = D.client(); d.do(do="open"); d.until(sees("Mesa"))
    d.do(do="pair", id=dev(d, "Mesa"))
    check("asked with no screen open: the window opens", a.until(coded) is not None and not time.sleep(0.3) and os.path.exists(A.dir + "/window"), a.state)
    a.do(do="answer", yes=False); d.until(lambda s: not s["pairing"]); d.close(); D.down()
    a.do(do="visibility", value="nobody")
    check("nobody: it leaves the lists", c.until(lambda s: not s["devices"]) is not None and "Mesa" not in "\n".join(C.ask()), c.state)
    a.do(do="visibility", value="paired")

    B.up("--session"); b = B.client()
    check("back, with the pairing kept", a.until(sees("Sala", paired=True, near=True)) is not None and b.until(sees("Mesa", paired=True, near=True)) is not None, a.state)
    # At rest: how many times it wakes up.
    n = lambda p: sum(int(re.search(r"^voluntary_ctxt_switches:\s*(\d+)", open(f"/proc/{p.p.pid}/task/{t}/status").read(), re.M)[1]) for t in os.listdir(f"/proc/{p.p.pid}/task"))
    cpu = lambda p: sum(map(int, open(f"/proc/{p.p.pid}/stat").read().split()[13:15]))
    c.close(); C.down(); time.sleep(3); n0, c0 = n(A), cpu(A); time.sleep(10)
    w, u = (n(A) - n0) / 10, cpu(A) - c0
    rss = int(re.search(r"VmRSS:\s*(\d+)", open(f"/proc/{A.p.pid}/status").read())[1]) // 1024
    check(f"at rest: {w:.1f} wakes a second, {u * 10} ms of CPU in 10 s, {rss} MB", w <= 2 and u <= 2)
    a.do(do="forget", id=idb)
    check("forgotten on the two", b.until(lambda s: not any(d["paired"] for d in s["devices"])) is not None and not A.saved() and not B.saved(), b.state)
    a.close(); b.close(); check("with nothing to do it leaves by itself", A.p.wait(13) == 0)
    raw = b"".join(wire)
    check(f"on the wire ({len(wire)} packets): no code, no secret", len(wire) > 200 and code.encode() not in raw and b"commit" not in raw and b'"do"' not in raw)
finally:
    leave()
