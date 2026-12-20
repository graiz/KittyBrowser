"""Run kb in a pty behind a slow link, pass it through to this terminal,
and note when its output got here.

    RATE=250000 DELAY=30 python3 slowlink.py LOG -- kb https://example.com

RATE is how many bytes a second the link carries (unset: as fast as the
terminal reads), DELAY how many ms each byte takes to cross it, and BUFFER
how many bytes it holds in flight before kb's writes wait (64 KB). Like a
terminal busy elsewhere, or an ssh connection, kb then finds its writes
taking time, and can't tell why.

LOG gets a line per chunk of output, as relay.py writes it: when this
terminal took it, how many bytes had come in all, and when it left kb.

REPLAY, a file of `tick` and `key` lines, is typed in once REPLAY.go exists,
at the times it gives, and noted in INJECT: a tick as the terminal sends the
wheel (`ms tick dx dy x,y`), a key by name (`ms key down`).
"""

import collections
import fcntl
import os
import pty
import signal
import sys
import termios
import threading
import time
import tty

KEYS = {"down": b"\x1b[B", "up": b"\x1b[A", "pagedown": b"\x1b[6~", "pageup": b"\x1b[5~", "space": b" "}


def now():
    return time.time() * 1000


def replay(fd, path, inject_path):
    events = []
    for line in open(path):
        f = line.rstrip("\n").split("\t")
        if len(f) > 4 and f[1] == "tick":
            x, y = f[4].split(",")
            events.append((float(f[0]), "tick", int(f[2]), int(f[3]), int(x), int(y)))
        elif len(f) > 2 and f[1] == "key":
            events.append((float(f[0]), "key", f[2]))
    while not os.path.exists(path + ".go"):
        time.sleep(0.05)
    inject = open(inject_path, "w", buffering=1)
    start, first = now(), events[0][0]
    for event in events:
        wait = start + (event[0] - first) - now()
        if wait > 0:
            time.sleep(wait / 1000)
        if event[1] == "tick":
            _, _, dx, dy, x, y = event
            button = 65 if dy > 0 else 64 if dy < 0 else 67 if dx > 0 else 66
            os.write(fd, f"\x1b[<{button};{x};{y}M".encode())
            inject.write(f"{now():.1f}\t{dx}\t{dy}\n")
        else:
            os.write(fd, KEYS[event[2]])
            inject.write(f"{now():.1f}\tkey\t{event[2]}\n")
    inject.write(f"{now():.1f}\tdone\n")


def main():
    log = open(sys.argv[1], "w", buffering=1)
    command = sys.argv[sys.argv.index("--") + 1 :]
    rate = float(os.environ.get("RATE", "0"))
    delay = float(os.environ.get("DELAY", "0")) / 1000
    limit = int(os.environ.get("BUFFER", str(64 * 1024)))
    pid, fd = pty.fork()
    if pid == 0:
        os.execvp(command[0], command)

    def resize(*_):
        try:
            fcntl.ioctl(fd, termios.TIOCSWINSZ, fcntl.ioctl(0, termios.TIOCGWINSZ, b"\0" * 8))
            os.kill(pid, signal.SIGWINCH)
        except OSError:
            pass

    resize()
    signal.signal(signal.SIGWINCH, resize)
    if os.environ.get("REPLAY"):
        threading.Thread(target=replay, args=(fd, os.environ["REPLAY"], os.environ["INJECT"]), daemon=True).start()

    # In flight: (when it may be delivered, bytes, when it left kb).
    flight = collections.deque()
    held = [0]
    cv = threading.Condition()
    done = threading.Event()

    def reader():
        free = now() / 1000
        while True:
            with cv:
                while held[0] >= limit:
                    cv.wait()
            try:
                data = os.read(fd, 16384)
            except OSError:
                data = b""
            if not data:
                break
            came = time.time()
            if rate:
                free = max(free, came) + len(data) / rate
                due = free + delay
            else:
                due = came + delay
            with cv:
                flight.append((due, data, came * 1000))
                held[0] += len(data)
                cv.notify_all()
        done.set()
        with cv:
            cv.notify_all()

    def writer():
        total = 0
        while True:
            with cv:
                while not flight and not done.is_set():
                    cv.wait()
                if not flight:
                    return
                due, data, came = flight[0]
            wait = due - time.time()
            if wait > 0:
                time.sleep(wait)
            view = memoryview(data)
            while view:
                view = view[os.write(1, view) :]
            total += len(data)
            log.write(f"{now():.1f}\t{total}\t{came:.1f}\n")
            with cv:
                flight.popleft()
                held[0] -= len(data)
                cv.notify_all()

    saved = termios.tcgetattr(0)
    tty.setraw(0)
    threading.Thread(target=reader, daemon=True).start()
    out = threading.Thread(target=writer, daemon=True)
    out.start()

    def keyboard():
        while True:
            try:
                data = os.read(0, 65536)
            except OSError:
                return
            if not data:
                return
            os.write(fd, data)

    threading.Thread(target=keyboard, daemon=True).start()
    try:
        out.join()
    finally:
        termios.tcsetattr(0, termios.TCSADRAIN, saved)


main()
