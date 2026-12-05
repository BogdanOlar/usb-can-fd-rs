#!/usr/bin/env python3
"""Tests of the gs_usb interface through Linux's mainline `gs_usb` driver.

Both CAN ports of one adapter wired together (can0 = CAN1, can1 = CAN2), nothing else on the bus. Needs root
(ip link). Standard library only.

usage: sudo python3 tools/scripts/gs_usb_test.py [--if0 can0 --if1 can1] [test ...]
tests: roundtrip timestamps noack oneshot loopback listenonly buserror burst   (default: all of these)
       bench: the benchmark (bursts and the echo window test, 3 runs each, medians; a few minutes)
       window: the window test alone; burststd: bursts of standard-ID frames (the window test's frames)
       burstboth: one burst of 8000 standard-ID frames each way at once (for profiling)
"""
import argparse
import errno
import os
import re
import socket
import struct
import subprocess
import sys
import threading
import time

IF = ["can0", "can1"]
CLASSIC_FMT, FD_FMT = "=IB3x8s", "=IBB2x64s"
EFF, RTR, ERR = 0x80000000, 0x40000000, 0x20000000
BRS = 0x01

# linux/can/error.h
ERR_TX_TIMEOUT, ERR_CRTL, ERR_PROT, ERR_ACK = 0x0001, 0x0004, 0x0008, 0x0020
ERR_BUSOFF, ERR_BUSERROR, ERR_RESTARTED, ERR_CNT = 0x0040, 0x0080, 0x0100, 0x0200
ERR_MASK = 0x1FFFFFFF
CRTL_RX_WARNING, CRTL_TX_WARNING, CRTL_RX_PASSIVE, CRTL_TX_PASSIVE, CRTL_ACTIVE = 0x04, 0x08, 0x10, 0x20, 0x40
PROT_TX = 0x80

# linux/net_tstamp.h, asm-generic/socket.h
SO_TIMESTAMPING = 37
TS_FLAGS = (1 << 2) | (1 << 3) | (1 << 4) | (1 << 6)  # RX hardware, RX software, software, raw hardware

results = []


def sh(cmd):
    subprocess.run(cmd, shell=True, check=True)


def check(name, ok, detail=""):
    results.append((name, ok))
    print(f"  [{'PASS' if ok else 'FAIL'}] {name}" + (f": {detail}" if detail else ""), flush=True)


def setup(rate=1_000_000, drate=None, extra=("", ""), up=(True, True)):
    """Both interfaces down, configured, then up where asked. `extra`: more `ip link ... type can` options each."""
    for ifn in IF:
        sh(f"ip link set {ifn} down")
    for i, ifn in enumerate(IF):
        fd = f"dbitrate {drate} fd on" if drate else "fd off"
        opts = f"bitrate {rate} {fd} berr-reporting on one-shot off loopback off listen-only off {extra[i]}"
        sh(f"ip link set {ifn} type can {opts}")
        sh(f"ip link set {ifn} txqueuelen 1000")
        if up[i]:
            sh(f"ip link set {ifn} up")
    time.sleep(0.2)


def details(ifn):
    """State, TEC, REC (GET_STATE) and the error statistics from `ip -details -statistics`."""
    out = subprocess.run(f"ip -details -statistics link show {ifn}", shell=True, capture_output=True,
                         text=True).stdout
    d = {}
    m = re.search(r"state (\S+) \(berr-counter tx (\d+) rx (\d+)\)", out)
    if m:
        d["state"], d["tec"], d["rec"] = m.group(1), int(m.group(2)), int(m.group(3))
    m = re.search(r"re-started bus-errors arbit-lost error-warn error-pass bus-off\s+((?:\d+\s+){6})", out)
    if m:
        keys = ("restarts", "bus_errors", "arbit_lost", "error_warn", "error_pass", "bus_off")
        d.update(zip(keys, map(int, m.group(1).split())))
    return d


def stats(ifn):
    d = f"/sys/class/net/{ifn}/statistics/"
    return {k: int(open(d + k).read()) for k in ("tx_packets", "tx_dropped", "tx_errors", "rx_packets",
                                                    "rx_errors", "rx_over_errors")}


def sock(ifn, errors=False, timestamps=False):
    s = socket.socket(socket.AF_CAN, socket.SOCK_RAW, socket.CAN_RAW)
    s.setsockopt(socket.SOL_CAN_RAW, socket.CAN_RAW_FD_FRAMES, 1)
    if errors:
        s.setsockopt(socket.SOL_CAN_RAW, socket.CAN_RAW_ERR_FILTER, ERR_MASK)
    if timestamps:
        s.setsockopt(socket.SOL_SOCKET, SO_TIMESTAMPING, TS_FLAGS)
    s.bind((ifn,))
    return s


def pack(can_id, data=b"", fd=False, brs=False, rtr_len=None):
    if fd:
        return struct.pack(FD_FMT, can_id, len(data), BRS if brs else 0, data.ljust(64, b"\0"))
    if rtr_len is not None:
        return struct.pack(CLASSIC_FMT, can_id | RTR, rtr_len, b"\0" * 8)
    return struct.pack(CLASSIC_FMT, can_id, len(data), data.ljust(8, b"\0"))


class Frame:
    def __init__(self, buf):
        self.fd = len(buf) == 72
        if self.fd:
            self.id, self.len, fl, data = struct.unpack(FD_FMT, buf)
            self.brs = bool(fl & BRS)
        else:
            self.id, self.len, data = struct.unpack(CLASSIC_FMT, buf)
            self.brs = False
        self.err = bool(self.id & ERR)
        self.data = data[:8] if self.err else (b"" if self.id & RTR else data[:self.len])
        self.raw = data

    def __repr__(self):
        if self.err:
            return f"ERR({self.id & ERR_MASK:#05x} {self.raw[:8].hex(' ')})"
        return f"{self.id:#x}[{self.len}]{'FD' if self.fd else ''}{'B' if self.brs else ''}"


def send(s, frame, deadline=10.0):
    end = time.monotonic() + deadline
    while True:
        try:
            s.send(frame)
            return
        except OSError as e:
            if e.errno != errno.ENOBUFS or time.monotonic() > end:
                raise
            time.sleep(0.0002)


class Monitor:
    """Everything seen on one interface, in order: ('rx' | 'echo' | 'err', host time, Frame, hw time or None).

    Echoes of frames sent from other sockets come with MSG_DONTROUTE; the driver only delivers them on the device's
    echo, so an echo here means the device reported the frame as sent."""

    def __init__(self, ifn):
        self.s = sock(ifn, errors=True, timestamps=True)
        self.s.settimeout(0.1)
        self.ev = []
        self.stop = threading.Event()
        self.t = threading.Thread(target=self.run, daemon=True)
        self.t.start()

    def run(self):
        while not self.stop.is_set():
            try:
                buf, anc, flags, _ = self.s.recvmsg(72, 256)
            except socket.timeout:
                continue
            except OSError as e:
                if e.errno != errno.ENETDOWN:
                    raise
                time.sleep(0.05)
                continue
            now = time.time()
            hw = None
            for level, typ, data in anc:
                if level == socket.SOL_SOCKET and typ == SO_TIMESTAMPING and len(data) >= 48:
                    sec, nsec = struct.unpack_from("=qq", data, 32)
                    if sec or nsec:
                        hw = sec + nsec / 1e9
            f = Frame(buf)
            kind = "err" if f.err else ("echo" if flags & socket.MSG_DONTROUTE else "rx")
            self.ev.append((kind, now, f, hw))

    def of(self, kind):
        return [e for e in self.ev if e[0] == kind]

    def close(self):
        self.stop.set()
        self.t.join()
        self.s.close()


def settle(mons, quiet=0.3, limit=30):
    end = time.monotonic() + limit
    last = -1
    while time.monotonic() < end:
        n = sum(len(m.ev) for m in mons)
        if n == last:
            return
        last = n
        time.sleep(quiet)


def wait_for(cond, timeout):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        if cond():
            return True
        time.sleep(0.002)
    return cond()


def err_class(f):
    return f.id & ERR_MASK


def describe(events, t0):
    out = []
    for kind, t, f, _ in events:
        out.append(f"{t - t0:7.3f} {kind:4} {f}")
    return "\n    ".join(out)


# ---------------------------------------------------------------- tests

def t_roundtrip():
    print("\n== roundtrip, classic 1M and FD 1M/5M, both directions")
    bad = []
    total = 0
    for drate in (None, 5_000_000):
        setup(1_000_000, drate)
        cases = [(0x123, bytes(range(n)), False, False, None) for n in range(9)]
        cases += [(0x1ABCDEF | EFF, bytes(range(8)), False, False, None), (0x000, b"", False, False, None),
                  (0x321, b"", False, False, 0), (0x322, b"", False, False, 4), (0x1234567 | EFF, b"", False, False, 8)]
        if drate:
            for n in (0, 1, 8, 12, 20, 32, 48, 64):
                cases += [(0x400 + n, bytes((i * 7) & 0xFF for i in range(n)), True, brs, None) for brs in (False, True)]
            cases += [(0x1FFFFFFF | EFF, bytes(range(64)), True, True, None)]
        mons = [Monitor(i) for i in IF]
        txs = [sock(i) for i in IF]
        for src in (0, 1):
            dst = 1 - src
            for cid, data, fd, brs, rtr_len in cases:
                for m in mons:
                    m.ev.clear()
                send(txs[src], pack(cid, data, fd, brs, rtr_len))
                want_id = cid | (RTR if rtr_len is not None else 0)
                want_len = rtr_len if rtr_len is not None else len(data)
                wait_for(lambda: mons[dst].of("rx") and mons[src].of("echo"), 0.5)
                time.sleep(0.005)
                got = [e[2] for e in mons[dst].of("rx")]
                ech = [e[2] for e in mons[src].of("echo")]
                errs = [e[2] for m in mons for e in m.of("err")]
                ok = (len(got) == 1 and got[0].id == want_id and got[0].len == want_len and got[0].brs == brs
                      and got[0].fd == fd and got[0].data == data and len(ech) == 1 and ech[0].id == want_id
                      and not errs)
                total += 1
                if not ok:
                    bad.append(f"can{src}->can{dst} id {cid:#x} fd={fd} brs={brs} len={want_len}: "
                               f"rx={got} echo={ech} err={errs}")
        for m in mons:
            m.close()
        for s in txs:
            s.close()
    check(f"roundtrip: {total} frames, each received once with its echo, no error frames", not bad,
          "; ".join(bad[:4]))


def t_timestamps():
    print("\n== hardware timestamps: 50 frames 10 ms apart, can0 -> can1")
    setup(1_000_000)
    mons = [Monitor(i) for i in IF]
    tx = sock(IF[0])
    for k in range(50):
        send(tx, pack(0x200 + k, bytes([k])))
        time.sleep(0.01)
    settle(mons)
    rx = mons[1].of("rx")
    ech = mons[0].of("echo")
    hw_rx = [e[3] for e in rx]
    have = len(rx) == 50 and len(ech) == 50 and all(h is not None for h in hw_rx + [e[3] for e in ech])
    check("every frame and echo carries a hardware timestamp", have, f"rx {len(rx)}, echoes {len(ech)}")
    if have:
        mono = all(b > a for a, b in zip(hw_rx, hw_rx[1:]))
        gaps = [b - a for a, b in zip(hw_rx, hw_rx[1:])]
        host_gaps = [b[1] - a[1] for a, b in zip(rx, rx[1:])]
        worst = max(abs(g - h) for g, h in zip(gaps, host_gaps))
        check("receive timestamps increase, gaps close to the host's (< 2 ms apart)", mono and worst < 0.002,
              f"gaps {min(gaps) * 1e3:.2f}..{max(gaps) * 1e3:.2f} ms, worst difference {worst * 1e3:.2f} ms")
        offset = [e[1] - e[3] for e in rx]
        check("timestamps close to the host clock (frame received < 5 ms after its timestamp)",
              all(-0.001 < o < 0.005 for o in offset),
              f"host - hw: {min(offset) * 1e3:.2f}..{max(offset) * 1e3:.2f} ms")
        # Each echo is the ACK of a frame can1 received: the same moment on the bus, give or take task latency.
        pairs = [abs(e[3] - r[3]) for e, r in zip(ech, rx)]
        check("echo and reception of the same frame: timestamps < 0.5 ms apart", max(pairs) < 0.0005,
              f"max {max(pairs) * 1e6:.0f} us")
    for m in mons:
        m.close()
    tx.close()


def t_noack():
    print("\n== no ACK: can1 down, 3 frames from can0")
    setup(1_000_000, up=(True, False))
    mon = Monitor(IF[0])
    tx = sock(IF[0])
    before = stats(IF[0])
    t0 = time.time()
    for k in range(3):
        send(tx, pack(0x700 + k, bytes([k] * 8)))
    time.sleep(2.0)
    d = details(IF[0])
    print(f"  {describe(mon.ev[:40], t0)}" + (f"\n    ... {len(mon.ev) - 40} more" if len(mon.ev) > 40 else ""))
    errs = [e for e in mon.ev if e[0] == "err"]
    berr = [e for e in errs if err_class(e[2]) & ERR_BUSERROR]
    check("bus errors: ACK, while sending", berr and all(err_class(e[2]) & ERR_ACK and e[2].raw[2] & PROT_TX
                                                          for e in berr), f"{len(berr)} frames")
    ctrl = [e[2].raw[1] for e in errs if err_class(e[2]) & ERR_CRTL]
    check("state changes: TX warning, then TX passive", ctrl[:2] == [CRTL_TX_WARNING, CRTL_TX_PASSIVE],
          f"CRTL data[1]: {[hex(c) for c in ctrl]}")
    # Each frame: an error frame TX_TIMEOUT | ACK (+ CNT), then its echo.
    # All three are cancelled at once: their echoes may come in any order.
    seq = [(e[0], err_class(e[2]) if e[0] == "err" else 0) for e in mon.ev
           if e[0] == "echo" or err_class(e[2]) & ERR_TX_TIMEOUT]
    ids = sorted(e[2].id for e in mon.of("echo"))
    want = [("err", ERR_TX_TIMEOUT | ERR_ACK | ERR_CNT), ("echo", 0)] * 3
    check("each frame dropped: TX_TIMEOUT|ACK|CNT, then its echo", seq == want and ids == [0x700, 0x701, 0x702],
          f"{seq}, echo ids {[hex(i) for i in ids]}")
    drop_t = [e[1] - t0 for e in mon.ev if e[0] == "echo"]
    check("dropped after the 1 s ACK timeout", drop_t and all(0.9 < t < 1.5 for t in drop_t),
          f"at {[round(t, 2) for t in drop_t]} s")
    check("GET_STATE: error passive, TEC 128", d.get("state") == "ERROR-PASSIVE" and d.get("tec") == 128, f"{d}")
    s = stats(IF[0])
    print(f"  stats delta: { {k: s[k] - before[k] for k in s} }")
    mon.close()
    print("  both up again, 40 frames from can0")
    tx.close()  # a CAN socket reports ENETDOWN once after its interface went down: start afresh
    setup(1_000_000)
    mon = Monitor(IF[0])
    tx = sock(IF[0])
    for k in range(40):
        send(tx, pack(0x710, bytes([k])))
    settle([mon])
    d = details(IF[0])
    check("after a restart of the interface, frames go through", len(mon.of("echo")) == 40, f"{d}")
    mon.close()
    tx.close()


def t_oneshot():
    print("\n== one-shot: can1 down, 2 frames from can0")
    setup(1_000_000, extra=("one-shot on", ""), up=(True, False))
    mon = Monitor(IF[0])
    tx = sock(IF[0])
    t0 = time.time()
    for k in range(2):
        send(tx, pack(0x720 + k, b"\x01"))
    time.sleep(0.5)
    print(f"  {describe(mon.ev, t0)}")
    seq = [(e[0], err_class(e[2]) if e[0] == "err" else e[2].id) for e in mon.ev
           if e[0] == "echo" or err_class(e[2]) & ERR_TX_TIMEOUT]
    want = [("err", ERR_TX_TIMEOUT | ERR_CNT), ("echo", 0x720), ("err", ERR_TX_TIMEOUT | ERR_CNT), ("echo", 0x721)]
    check("each frame fails once: TX_TIMEOUT|CNT (no ACK flag), then its echo", seq == want, f"{seq}")
    # The failed attempt's ACK error happened first on the bus, so its bus-error frame comes before the drop.
    order = [("berr" if err_class(e[2]) & ERR_BUSERROR else "drop") for e in mon.of("err")
             if err_class(e[2]) & (ERR_BUSERROR | ERR_TX_TIMEOUT)]
    check("bus error reported before each drop, as on the bus", order == ["berr", "drop"] * 2, f"{order}")
    times = [e[1] - t0 for e in mon.of("echo")]
    check("reported at once, not after the ACK timeout", times and max(times) < 0.1,
          f"at {[round(t * 1e3, 1) for t in times]} ms")
    mon.close()
    tx.close()


def t_loopback():
    print("\n== loopback")
    setup(1_000_000, extra=("loopback on", ""))
    mons = [Monitor(i) for i in IF]
    tx = sock(IF[0])
    send(tx, pack(0x730, b"\xAA\x55"))
    time.sleep(0.3)
    own, echo, other = mons[0].of("rx"), mons[0].of("echo"), mons[1].of("rx")
    errs = [e[2] for m in mons for e in m.of("err")]
    check("external loopback: can0 receives its own frame and the echo; can1 receives it too",
          len(own) == 1 and len(echo) == 1 and len(other) == 1 and not errs,
          f"can0 rx {len(own)}, echo {len(echo)}, can1 rx {len(other)}, errors {errs}")
    for m in mons:
        m.close()
    tx.close()
    # Internal loopback (loopback with listen-only) can't be used from Linux: the kernel refuses to send on a
    # listen-only interface.
    setup(1_000_000, extra=("loopback on listen-only on", ""))
    tx = sock(IF[0])
    try:
        tx.send(pack(0x730, b"\xAA\x55"))
        refused = None
    except OSError as e:
        refused = e.errno
    check("internal loopback: the kernel refuses to send (listen-only)", refused == errno.EACCES,
          f"errno {refused}")
    tx.close()
    print("  external loopback with can1 down: the frame needs no other node")
    setup(1_000_000, extra=("loopback on", ""), up=(True, False))
    mon = Monitor(IF[0])
    tx = sock(IF[0])
    send(tx, pack(0x731, b"\x01"))
    time.sleep(0.3)
    check("external loopback, nobody else on the bus: echo", len(mon.of("echo")) == 1 and not mon.of("err"),
          f"{mon.ev}")
    mon.close()
    tx.close()


def t_listenonly():
    print("\n== listen-only: can1 listen-only, 1 frame from can0")
    setup(1_000_000, extra=("", "listen-only on"))
    mons = [Monitor(i) for i in IF]
    tx = sock(IF[0])
    send(tx, pack(0x750, b"\x01\x02"))
    time.sleep(0.3)
    other = mons[1].of("rx")
    check("can1 sees the frame but doesn't ACK it: can0 gets no echo",
          len(other) >= 1 and all(e[2].id == 0x750 for e in other) and not mons[0].of("echo"),
          f"can1 rx {len(other)}, can0 echoes {len(mons[0].of('echo'))}")
    for m in mons:
        m.close()
    tx.close()


def t_buserror():
    print("\n== bus errors and bus-off: can0 at 1M, can1 at 500k, 1 frame from can0")
    setup(1_000_000)
    sh(f"ip link set {IF[1]} down")
    sh(f"ip link set {IF[1]} type can bitrate 500000")
    sh(f"ip link set {IF[1]} up")
    time.sleep(0.2)
    before = [details(i) for i in IF]
    mons = [Monitor(i) for i in IF]
    tx = sock(IF[0])
    t0 = time.time()
    send(tx, pack(0x740, b"\x12\x34\x56\x78"))
    time.sleep(1.5)
    after = [details(i) for i in IF]
    for i, m in enumerate(mons):
        print(f"  {IF[i]}: {len(m.ev)} events\n    {describe(m.ev[:30], t0)}"
              + (f"\n    ... {len(m.ev) - 30} more" if len(m.ev) > 30 else ""))
        print(f"  {IF[i]}: {after[i]}")
    ev = mons[0].ev
    errs = [(e[1], err_class(e[2]), e[2]) for e in ev if e[0] == "err"]
    berr0 = [c for _, c, _ in errs if c & ERR_BUSERROR]
    berr1 = [e for e in mons[1].of("err") if err_class(e[2]) & ERR_BUSERROR]
    check("bus errors reported on both channels", berr0 and berr1, f"can0 {len(berr0)}, can1 {len(berr1)}")
    busoff = [t for t, c, _ in errs if c & ERR_BUSOFF]
    restarted = [t for t, c, _ in errs if c & ERR_RESTARTED]
    check("can0 went bus-off once, reported once", len(busoff) == 1, f"{len(busoff)} BUSOFF frames")
    seq = [(k, c) for k, c in [(e[0], err_class(e[2]) if e[0] == "err" else e[2].id) for e in ev]
           if k == "echo" or c & (ERR_BUSOFF | ERR_TX_TIMEOUT | ERR_RESTARTED)]
    want = [("err", ERR_BUSOFF | ERR_CNT), ("err", ERR_TX_TIMEOUT | ERR_CNT), ("echo", 0x740), ("err", ERR_RESTARTED)]
    check("sequence: BUSOFF, TX_TIMEOUT (no BUSOFF flag), echo, RESTARTED", seq == want, f"{seq}")
    if busoff and restarted:
        dt = restarted[0] - busoff[0]
        check("restarted at least 100 ms after bus-off", 0.1 <= dt < 0.5, f"{dt * 1e3:.0f} ms")
    st = {k: after[0].get(k, 0) - before[0].get(k, 0) for k in ("bus_off", "restarts")}
    check("driver statistics: bus-off 1, re-started 1; state back to error active",
          st == {"bus_off": 1, "restarts": 1} and after[0].get("state") == "ERROR-ACTIVE", f"{st}, {after[0]}")
    for m in mons:
        m.close()
    tx.close()


def burst(label, srcs, drate, n, count=2000):
    setup(1_000_000, drate)
    mons = [Monitor(i) for i in IF]
    txs = [sock(i) for i in IF]
    before = {i: stats(i) for i in IF}
    fd = drate is not None

    def tx(src):
        for k in range(count):
            data = (k.to_bytes(2, "big") * 32)[:n]
            send(txs[src], pack(((src << 16) | k) | EFF, data, fd, fd))
    t0 = time.monotonic()
    ths = [threading.Thread(target=tx, args=(s,)) for s in srcs]
    for t in ths:
        t.start()
    for t in ths:
        t.join()
    settle(mons)
    t1 = max([e[1] for m in mons for e in m.of("rx")] or [time.time()])
    t1 = time.monotonic() - (time.time() - t1)
    rates = []
    for src in srcs:
        dst = 1 - src
        got = [e[2].id & 0xFFFF for e in mons[dst].of("rx") if (e[2].id & 0x1FFFFFFF) >> 16 == src]
        ech = mons[src].of("echo")
        errs = [e[2] for m in mons for e in m.of("err")]
        d = {k: stats(IF[src])[k] - before[IF[src]][k] for k in ("tx_packets", "tx_dropped", "tx_errors")}
        ok = (len(got) == count and got == sorted(got) and len(set(got)) == count and len(ech) == count
              and d["tx_packets"] == count and d["tx_dropped"] == 0 and d["tx_errors"] == 0 and not errs)
        check(f"burst {label} can{src}->can{dst}{' (both)' if len(srcs) == 2 else ''}", ok,
              f"{count / (t1 - t0):.0f} fr/s, delivered {len(got)}/{count} in order {got == sorted(got)}, "
              f"echoes {len(ech)}, stats {d}, error frames {len(errs)}")
        rates.append(count / (t1 - t0))
    for m in mons:
        m.close()
    for s in txs:
        s.close()
    return rates


BURSTS = [("classic 8B 1M", None, 8), ("FD 64B BRS 1M/5M", 5_000_000, 64)]
DIRECTIONS = ((0,), (1,), (0, 1))


def t_burst():
    print("\n== unpaced bursts of 2000 frames")
    for srcs in DIRECTIONS:
        for label, drate, n in BURSTS:
            burst(label, srcs, drate, n)


def t_burststd(count=4000, directions=DIRECTIONS):
    """Unpaced bursts of part A's frames (classic, standard ID 0x100 + sender, 8 bytes: frame number, 4 zero bytes):
    about 125 us each on the bus, so 8000 frames/s is the limit."""
    print(f"\n== unpaced bursts of {count} classic frames with standard IDs, 1M")
    for srcs in directions:
        setup(1_000_000)
        mons = [Monitor(i) for i in IF]
        txs = [sock(i) for i in IF]

        def tx(src):
            for k in range(count):
                send(txs[src], pack(0x100 + src, k.to_bytes(4, "little") + bytes(4)))
        t0 = time.monotonic()
        ths = [threading.Thread(target=tx, args=(s,)) for s in srcs]
        for t in ths:
            t.start()
        for t in ths:
            t.join()
        settle(mons)
        t1 = max([e[1] for m in mons for e in m.of("rx")] or [time.time()])
        t1 = time.monotonic() - (time.time() - t1)
        total = 0
        for src in srcs:
            got = [int.from_bytes(e[2].data[:4], "little") for e in mons[1 - src].of("rx") if e[2].id == 0x100 + src]
            ech = mons[src].of("echo")
            total += len(got)
            check(f"burst std-ID can{src}->can{1 - src}{' (both)' if len(srcs) == 2 else ''}",
                  got == list(range(count)) and len(ech) == count,
                  f"{count / (t1 - t0):.0f} fr/s, delivered {len(got)}/{count}, echoes {len(ech)}")
        print(f"  in all: {total / (t1 - t0):.0f} frames/s")
        for m in mons:
            m.close()
        for s in txs:
            s.close()


def window(w, count=2000):
    """Classic 8 bytes at 1M, can0 -> can1, at most `w` frames waiting for their echo. Returns frames/s and the
    median echo latency (s), or None if frames went missing. The frames are part A's (`can_selftest.py window`):
    ID 0x100, the frame number (4 bytes, little endian), 4 zero bytes."""
    setup(1_000_000)
    mon = Monitor(IF[1])
    tx = sock(IF[0])
    tx.setsockopt(socket.SOL_CAN_RAW, socket.CAN_RAW_RECV_OWN_MSGS, 1)
    tx.settimeout(2.0)
    sent_at = {}
    lat = []
    outstanding = 0
    k = 0
    t0 = time.monotonic()
    while len(lat) < count:
        while outstanding < w and k < count:
            sent_at[k] = time.monotonic()
            send(tx, pack(0x100, k.to_bytes(4, "little") + bytes(4)))
            outstanding += 1
            k += 1
        try:
            buf, _, flags, _ = tx.recvmsg(72)
        except socket.timeout:
            break
        if flags & socket.MSG_CONFIRM:  # our own frame, sent: its echo
            lat.append(time.monotonic() - sent_at[int.from_bytes(Frame(buf).data[:4], "little")])
            outstanding -= 1
    t1 = time.monotonic()
    settle([mon])
    got = len(mon.of("rx"))
    mon.close()
    tx.close()
    if len(lat) != count or got != count:
        print(f"  window {w}: {len(lat)} echoes, {got} received of {count}")
        return None
    lat.sort()
    return count / (t1 - t0), lat[count // 2]


def median(xs):
    xs = sorted(xs)
    return xs[len(xs) // 2]


RUNS = 3


def t_bench():
    """The benchmark: bursts and the window test, 3 runs each, medians. A run that loses frames fails."""
    print(f"\n== benchmark: {RUNS} runs, medians")
    burst_rates = {}
    for r in range(RUNS):
        for srcs in DIRECTIONS:
            for label, drate, n in BURSTS:
                for src, rate in zip(srcs, burst(label, srcs, drate, n)):
                    burst_rates.setdefault((label, srcs, src), []).append(rate)
    print("\n  bursts, frames/s (median of runs):")
    for (label, srcs, src), rates in burst_rates.items():
        both = " (both)" if len(srcs) == 2 else ""
        print(f"    {label:18} can{src}->can{1 - src}{both:7} {median(rates):6.0f}   runs {[round(x) for x in rates]}")
    t_window()


def t_window():
    """The window part of the benchmark alone."""
    runs = RUNS
    print(f"\n== window test: {runs} runs, medians")
    win = {}
    for r in range(runs):
        for w in (1, 2, 4, 8, 10):
            res = window(w)
            check(f"window {w}, run {r + 1}", res is not None,
                  f"{res[0]:.0f} fr/s, echo latency median {res[1] * 1e3:.2f} ms" if res else "")
            if res:
                win.setdefault(w, []).append(res)
    print("  window, classic 8B 1M can0->can1 (median of runs):")
    for w, res in win.items():
        print(f"    window {w:2}: {median([x[0] for x in res]):6.0f} fr/s, echo latency "
              f"{median([x[1] for x in res]) * 1e3:.2f} ms")


TESTS = {"roundtrip": t_roundtrip, "timestamps": t_timestamps, "noack": t_noack, "oneshot": t_oneshot,
         "loopback": t_loopback, "listenonly": t_listenonly, "buserror": t_buserror, "burst": t_burst,
         "bench": t_bench, "window": t_window, "burststd": t_burststd,
         "burstboth": lambda: t_burststd(8000, ((0, 1),))}

if __name__ == "__main__":
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--if0", default="can0")
    ap.add_argument("--if1", default="can1")
    ap.add_argument("tests", nargs="*", help=" ".join(TESTS))
    args = ap.parse_args()
    unknown = [t for t in args.tests if t not in TESTS]
    if unknown:
        ap.error(f"unknown tests {unknown}; tests: {' '.join(TESTS)}")
    IF[:] = [args.if0, args.if1]
    if os.geteuid() != 0:
        sys.exit("run as root (ip link)")
    for ifn in IF:
        drv = os.path.basename(os.readlink(f"/sys/class/net/{ifn}/device/driver"))
        if drv != "gs_usb":
            sys.exit(f"{ifn} is driven by {drv}, not gs_usb")
    try:
        for n in args.tests or [t for t in TESTS if t not in ("bench", "window", "burststd", "burstboth")]:
            TESTS[n]()
    finally:
        for ifn in IF:
            subprocess.run(f"ip link set {ifn} down", shell=True)
    failed = [n for n, ok in results if not ok]
    print(f"\n{len(results) - len(failed)}/{len(results)} passed" + (f"; FAILED: {failed}" if failed else ""))
    sys.exit(1 if failed else 0)
