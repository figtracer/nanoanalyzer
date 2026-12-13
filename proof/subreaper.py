#!/usr/bin/env python3
"""usage: subreaper.py <label> <bin> <repo>: this process becomes a child subreaper
(PR_SET_CHILD_SUBREAPER), runs `index` of <repo>, kills the command 1 s into its parse and
measures how long its parse process runs. The orphan is reparented to this process, not to 1,
so getppid() in it changes to this pid. Also runs one `index` of <repo>'s HEAD to the end
under the subreaper and prints its root."""
import ctypes, os, signal, subprocess, sys, tempfile, time

label, na, repo = sys.argv[1:4]
libc = ctypes.CDLL(None, use_errno=True)
assert libc.prctl(36, 1, 0, 0, 0) == 0, "PR_SET_CHILD_SUBREAPER"
env = dict(os.environ, NANOANALYZER_STORE=tempfile.mkdtemp())


def ppid(pid):
    try:
        with open(f"/proc/{pid}/stat") as f:
            return int(f.read().rsplit(")", 1)[1].split()[1])
    except OSError:
        return None


def worker_of(parent):
    for d in os.listdir("/proc"):
        if d.isdigit() and ppid(d) == parent:
            try:
                if b"__parse-worker" in open(f"/proc/{d}/cmdline", "rb").read():
                    return int(d)
            except OSError:
                pass
    return None


p = subprocess.Popen([na, "-C", repo, "index", "HEAD"], env=env,
                     stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
t = time.monotonic()
c = None
while c is None and time.monotonic() - t < 30:
    c = worker_of(p.pid)
    time.sleep(0.02)
assert c, "no parse process"
time.sleep(1)
os.kill(p.pid, signal.SIGKILL)
p.wait()
t0 = time.monotonic()
after = ppid(c)
os.waitpid(c, 0)  # this process is its parent now
dt = time.monotonic() - t0
print(f"{label}: subreaper {os.getpid()}, command {p.pid} killed, its parse process {c} "
      f"reparented to {after}, ended {dt:.2f} s later")

# A whole run under the subreaper: getppid() does not change while the command lives.
small = sys.argv[4] if len(sys.argv) > 4 else None
if small:
    r = subprocess.run([na, "-C", small, "index", "HEAD"], env=dict(env, NANOANALYZER_STORE=tempfile.mkdtemp()),
                       capture_output=True, text=True)
    print(f"{label}: full run under the subreaper: exit {r.returncode} {r.stdout.strip()} {r.stderr.strip()}")
