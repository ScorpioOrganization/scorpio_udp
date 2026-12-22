#!/usr/bin/env python3
"""Random simulation of the send scheduler of ScorpioUdp v2 (section 8 of ../spec.md: priorities, window reserve, rate limit per stream).

One sender, one link that carries one fragment at a time, a window counted in packets, one fragment per packet.
Checked in every run:
  Q1 a level that has something to send never sees more than its bound of foreign bytes before its next turn
  Q2 with every level always busy each lower level gets about its share, and HIGH gets the rest
  Q3 a HIGH fragment that becomes ready overtakes everything except fragments that are already due
  Q4 a stream with a rate limit never starts more than rate * (time + burst) + one message
Usage: scheduler_model.py [--broken-share|reserve]
  share: no guaranteed share     reserve: a due fragment may not use the reserved part of the window
"""
import random, sys
BROKEN = {a[9:] for a in sys.argv if a.startswith('--broken-')}
HIGH, NORMAL, LOW = 0, 1, 2
SHARE, RESERVE, BURST = 9, 4, 0.010       # 9 foreign bytes for each own byte = 10%
class Bad(Exception): pass
class Stream:
    def __init__(s, level, rate=None): s.level, s.rate, s.next, s.q, s.left, s.bytes, s.max = level, rate, 0.0, [], [], 0, 0
    def ready(s, now):
        """size of the next fragment or None. A message starts only when the rate limit allows it, then it is sent to its end"""
        if not s.left and s.q and (s.rate is None or s.next <= now + BURST):
            s.left = s.q.pop(0); n = sum(s.left)
            if s.rate: s.next = max(s.next, now) + n / s.rate; s.bytes += n; s.max = max(s.max, n)
        return s.left[0] if s.left else None
class Scheduler:
    def __init__(s, streams): s.streams, s.foreign, s.turn = streams, [0, 0, 0], [0, 0, 0]
    def pick(s, now, inflight, window):
        """-> (stream, was due) or None"""
        first = [None] * 3
        for l in range(3):
            own = [x for x in s.streams if x.level == l]
            for k in range(len(own)):
                x = own[(s.turn[l] + k) % len(own)]
                if x.ready(now) is not None: first[l] = (x, (s.turn[l] + k + 1) % len(own)); break
            if first[l] is None: s.foreign[l] = 0
        due = [l for l in (NORMAL, LOW) if first[l] and s.foreign[l] >= SHARE * first[l][0].left[0] and 'share' not in BROKEN]
        for l in due + [l for l in range(3) if first[l]]:
            full = l == HIGH or (l in due and 'reserve' not in BROKEN)
            if inflight < window - (0 if full else RESERVE):
                x, s.turn[l] = first[l]; n = x.left.pop(0)
                for o in range(3):
                    if o == l: s.foreign[o] = 0
                    elif first[o]: s.foreign[o] += n
                if any(s.foreign[o] > SHARE * F + 2 * F for o in (NORMAL, LOW)): raise Bad('Q1 a level starves')
                return l, n, x, l in due
F = 107                                       # largest STREAM frame on the radio: 97 + 10
def run(seed, saturate):
    r = random.Random(seed); rate = r.choice((500, 4000, 1e6)); window = r.choice((32, 40, 100)); rtt = r.choice((.001, .05, 2))
    st = [Stream(l) for l in range(3) for _ in range(r.randint(1, 5))]
    if not saturate: st += [Stream(r.randrange(3), rate * r.uniform(.05, .5)) for _ in range(3)]
    s = Scheduler(st); now = 0.0; fly = []; sent = [0, 0, 0]
    for _ in range(4000):
        for x in st:
            if (saturate and len(x.q) < 2) or (not saturate and len(x.q) < 5 and r.random() < .1):
                x.q.append([F] * (1 if saturate else r.choice((0, 0, 1, 5))) + [F if saturate else r.randint(10, F)])
        fly = [t for t in fly if t > now]
        high = any(x.level == HIGH and x.ready(now) for x in st)
        p = s.pick(now, len(fly), window)
        if p is None: now = min(fly) if fly else now + .01; continue
        l, n, x, due = p
        if high and l != HIGH and not due: raise Bad('Q3 HIGH had to wait')
        sent[l] += n; now += n / rate; fly.append(now + rtt)
    for x in st:
        if x.rate and x.bytes > x.rate * (now + BURST) + x.max + 1e-6: raise Bad('Q4 rate limit')
    if saturate:
        t = sum(sent); share = [v / t for v in sent]
        if not (.08 < share[LOW] < .12 and .08 < share[NORMAL] < .12): raise Bad(f'Q2 shares {share}')
        return share
try:
    shares = [run(i, True) for i in range(60)]
    for i in range(400): run(i, False)
except Bad as e: print('VIOLATION', e); sys.exit(1)
print('OK: 460 random runs, no violation. Mean shares when all levels are busy: HIGH %.1f%%, NORMAL %.1f%%, LOW %.1f%%'
      % tuple(100 * sum(s[i] for s in shares) / len(shares) for i in range(3)))
