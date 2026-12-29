"""What the benches share: computers of pretend, in networks of their own (see lab.py)."""
import json, os, re, shutil, signal, socket, subprocess, sys, tempfile, threading, time

HERE = os.path.dirname(os.path.abspath(__file__))
if os.environ.get("NEARBY_LAB") != "1":
    os.environ["NEARBY_LAB"] = "1"
    os.environ["PATH"] += ":/usr/sbin:/sbin"
    os.execvp("unshare", ["unshare", "-Urn", "--kill-child", "-pf", "--mount-proc", sys.executable, *sys.argv])

BIN = os.environ.get("BIN", os.path.join(HERE, "../target/debug/glove-nearby"))
top, bad = tempfile.mkdtemp(prefix="nearby-lab-"), 0


def sh(c): subprocess.run(c, shell=True, check=True)
def check(what, ok, seen=""):
    global bad
    print("ok  " if ok else "FAIL", what, "" if ok else seen, flush=True)
    bad |= not ok
def leave():
    shutil.rmtree(top, ignore_errors=True); sys.stdout.flush(); os._exit(bad)


class Client:
    def __init__(self, path):
        self.s = socket.socket(socket.AF_UNIX); self.s.connect(path)
        self.state, self.cv = {}, threading.Condition()
        threading.Thread(target=self.hear, daemon=True).start()
    def hear(self):
        for l in self.s.makefile():
            with self.cv: self.state = json.loads(l); self.cv.notify_all()
    def do(self, **k): self.s.sendall((json.dumps(k) + "\n").encode())
    def until(self, f, seconds=5):
        t = time.time()
        with self.cv:
            ok = self.cv.wait_for(lambda: self.state and f(self.state), seconds)
        return time.time() - t if ok else None
    def close(self): self.s.shutdown(socket.SHUT_RDWR); self.s.close()


class Pc:
    def __init__(self, n, name):
        self.n, self.name, self.dir = n, name, f"{top}/{n}"
        os.makedirs(self.dir, exist_ok=True)
        self.ns = subprocess.Popen(["unshare", "-n", "sleep", "infinity"]); time.sleep(0.15)
        sh(f"ip link add name v{n} type veth peer name eth0 netns {self.ns.pid} && ip link set v{n} master sw up")
        self.sh(f"ip link set lo up; ip addr add 10.9.0.{n}/24 dev eth0; ip link set eth0 up; ip route add default dev eth0")
        if "--netem" in sys.argv: self.sh("tc qdisc add dev eth0 root netem delay 20ms loss 1%")
        self.p = None
    def sh(self, c): return subprocess.run(["nsenter", "-t", str(self.ns.pid), "-n", "sh", "-c", c], capture_output=True, text=True).stdout
    def up(self, *a):
        env = os.environ | dict(XDG_RUNTIME_DIR=self.dir, WAYLAND_DISPLAY="lab", GLOVE_NEARBY_DIR=self.dir + "/data", GLOVE_NEARBY_NAME=self.name, GLOVE_NEARBY_WINDOW=f"touch {self.dir}/window")
        self.p = subprocess.Popen(["nsenter", "-t", str(self.ns.pid), "-n", BIN, *a], env=env)
    def client(self):
        for _ in range(100):
            try: return Client(self.dir + "/glove-nearby.sock")
            except OSError: time.sleep(0.03)
        raise SystemExit("no socket")
    def down(self): self.p.send_signal(signal.SIGTERM); return self.p.wait(5)
    def saved(self):
        try: return json.load(open(self.dir + "/data/devices.json"))["paired"]
        except FileNotFoundError: return []
    def ask(self): return [l for l in self.sh(f"{sys.executable} {HERE}/ask.py 10.9.0.{self.n}").splitlines()]


sees = lambda name, **k: lambda s: any(d["name"] == name and all(d[x] == v for x, v in k.items()) for d in s["devices"])
dev = lambda c, name: next(d["id"] for d in c.state["devices"] if d["name"] == name)
coded = lambda s: s["pairing"] and s["pairing"]["code"]

sh("ip link set lo up; ip link add name sw type bridge mcast_snooping 0; ip addr add 10.9.0.254/24 dev sw; ip link set sw up")
# Everything that goes through the switch.
wire, tap = [], socket.socket(socket.AF_PACKET, socket.SOCK_RAW, socket.htons(3)); tap.bind(("sw", 0))
sh("ip link set sw promisc on")
threading.Thread(target=lambda: [wire.append(tap.recv(65535)) for _ in iter(int, 1)], daemon=True).start()
