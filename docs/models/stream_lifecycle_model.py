#!/usr/bin/env python3
"""Exhaustive model of the ScorpioUdp v2 stream lifecycle (one stream number, two peers).

Network: every frame ever sent can be delivered at any later time, any number of times, in any order, or not yet
(loss). A frame counts as acknowledged only after the peer processed it, and the sender may learn that at any later time.
Checked in every reachable state:
  S1 a peer epoch is taken at most once                  S2 no OPEN for a live, unterminated incarnation
  S3 a graceful close completes only after both sides delivered all data of the incarnation
  S4 data of an epoch is delivered at most once
  S5 once everything sent is delivered and acknowledged, the two sides agree (no half open stream)
  S6 then a stream that one side closed has ended
Usage: stream_lifecycle_model.py [epochs per side] [qos values] [--broken-X]   [--walk=seed,seconds]   X: reply | waitack | openack | early | done
"""
import sys
args = [a for a in sys.argv[1:] if not a.startswith('--')]
E = int(args[0]) if args else 2
Q = int(args[1]) if len(args) > 1 else 1
BROKEN = {a[9:] for a in sys.argv if a.startswith('--broken-')}
FREE, OPENING, OPEN = 'free', 'opening', 'open'
# side = (my_next, peer_next, st, me, pe, q, closing, fin_acked, data, peer_final, got, slot, unacked, delivered_epochs,
#         done_sent, done_received)
#  data: messages I sent (0/1), peer_final: None or count, got: messages received
#  slot: OPEN of the peer that waits for the application, unacked: my reliable frames nobody acknowledged yet
I = (0, 0, FREE, None, None, 0, False, False, 0, None, 0, None, frozenset(), frozenset(), False, False)
N = ('my', 'pn', 'st', 'me', 'pe', 'q', 'cl', 'fa', 'data', 'pf', 'got', 'slot', 'un', 'dl', 'dn', 'pd')
class Bad(Exception): pass
def D(t): return dict(zip(N, t))
def T(d): return tuple(d[k] for k in N)
def idle(s): s.update(st=FREE, me=None, pe=None, q=0, cl=False, fa=False, data=0, pf=None, got=0, dn=False, pd=False)
def send(s, out, f, rel=True):
    out.append(f)
    if rel: s['un'] = s['un'] | {f}
def free(s): return s['st'] == FREE and (not s['un'] or 'waitack' in BROKEN)
def reset_own(s, out):
    # a RESET never overtakes the OPEN of its epoch: it waits until that is acknowledged
    e = s['me']; wait = not open_acked(s) and 'early' not in BROKEN; idle(s)
    if wait: s['un'] = s['un'] | {('RESET_LATER', e)}
    else: send(s, out, ('RESET', e))
def open_acked(s): return not any(f[0] == 'OPEN' and f[1] == s['me'] for f in s['un'])
def progress(s, out):
    """Steps the library takes by itself. FIN goes out as soon as the application (or the peer) closed."""
    if s['st'] == OPEN and s['cl'] and not s['fa'] and (open_acked(s) or 'openack' in BROKEN):
        s['fa'] = 'sent'; send(s, out, ('FIN', s['me'], s['data']))
    if s['st'] == OPEN and s['pf'] is not None and s['got'] == s['pf'] and not s['cl']:
        s['cl'] = True; progress(s, out)
    if s['st'] == OPEN and s['pf'] is not None and s['got'] == s['pf'] and not s['dn']:
        s['dn'] = True; send(s, out, ('DONE', s['pe']))
    if s['st'] == OPEN and s['fa'] == 'sent' and s['dn'] and (s['pd'] or 'done' in BROKEN) \
       and ('done' not in BROKEN or not any(f[1] == s['me'] and f[0] in ('FIN', 'DATA') for f in s['un'])):
        idle(s); return 'finished'
def recv(s, f, out):
    k, e = f[0], f[1]
    if k == 'OPEN':
        q = f[2]
        if e < s['pn']: return
        if e > s['pn']: raise Bad('S1 epoch skipped')
        s['pn'] += 1
        if s['st'] == OPENING:
            s['pe'] = e
            if q != s['q']: reset_own(s, out)
            else: s['st'] = OPEN
        else:
            if s['st'] == OPEN and s['pf'] is None: raise Bad('S2 OPEN while the incarnation before is live')
            if s['slot'] is not None: raise Bad('S2 two OPEN wait')
            s['slot'] = (e, q)
    elif k == 'REFUSE':
        if s['st'] == OPENING and s['me'] == e: idle(s)
    elif k == 'RESET':
        if e >= s['pn']:
            if 'early' in BROKEN: s['pn'] += 1; return
            raise Bad('S1 RESET overtook its OPEN')
        if s['slot'] and s['slot'][0] == e: s['slot'] = None; return
        if s['st'] == OPEN and s['pe'] == e:
            if 'reply' in BROKEN: idle(s)
            else: reset_own(s, out)
    elif k == 'FIN':
        if s['st'] == OPEN and s['pe'] == e: s['pf'] = f[2]
    elif k == 'DONE':
        if s['st'] == OPEN and s['me'] == e: s['pd'] = True
    elif k == 'DATA':
        if s['st'] == OPEN and s['pe'] == e and s['got'] == 0:
            if e in s['dl']: raise Bad('S4 delivered twice')
            s['got'] = 1; s['dl'] = s['dl'] | {e}
def app(s):
    """(name, new side, frames) for everything the application may do now"""
    r = []
    def go(name, fn):
        d = dict(s); out = []; fn(d, out); progress(d, out); r.append((name, d, out))
    if free(s) and s['my'] < E:
        if s['slot'] is None:
            for q in range(Q):
                def f(d, o, q=q): d.update(st=OPENING, me=d['my'], q=q, my=d['my'] + 1); send(d, o, ('OPEN', d['me'], q))
                go('open', f)
        else:
            def f(d, o):
                e, q = d['slot']; d.update(st=OPEN, me=d['my'], pe=e, q=q, my=d['my'] + 1, slot=None)
                send(d, o, ('OPEN', d['me'], q))
            go('accept', f)
    if s['slot'] is not None and free(s):
        def f(d, o): e = d['slot'][0]; d['slot'] = None; send(d, o, ('REFUSE', e))
        go('refuse', f)
    if s['st'] in (OPENING, OPEN): go('reset', reset_own)
    if s['st'] == OPEN and not s['cl']:
        go('close', lambda d, o: d.update(cl=True))
        if s['data'] == 0 and (open_acked(s) or 'openack' in BROKEN):
            def f(d, o): d['data'] = 1; send(d, o, ('DATA', d['me'], 0))
            go('send', f)
    return r
def deliver(state, i, f):
    """side 1-i gets frame f of side i"""
    sides, net, done = [D(state[0]), D(state[1])], [state[2], state[3]], [state[4], state[5]]
    s, out = sides[1 - i], []
    recv(s, f, out); fin = progress(s, out)
    if fin: check_finished(sides, 1 - i, state)
    net[1 - i] = net[1 - i] | frozenset(out); done[i] = done[i] | {f}
    return (T(sides[0]), T(sides[1]), net[0], net[1], done[0], done[1])
def ack(state, i, f):
    sides, net = [D(state[0]), D(state[1])], [state[2], state[3]]
    s, out = sides[i], []
    s['un'] = s['un'] - {f}
    if f[0] == 'OPEN' and ('RESET_LATER', f[1]) in s['un']:
        s['un'] = s['un'] - {('RESET_LATER', f[1])}; send(s, out, ('RESET', f[1]))
    fin = progress(s, out)
    if fin: check_finished(sides, i, state)
    net[i] = net[i] | frozenset(out)
    return (T(sides[0]), T(sides[1]), net[0], net[1], state[4], state[5])
def check_finished(sides, i, state):
    me = D(state[i])          # before the step: the incarnation that finished gracefully
    if me['data'] and me['me'] not in sides[1 - i]['dl']: raise Bad('S3 finished without its data delivered')
def settle(state):
    for _ in range(200):
        n = state
        for i in (0, 1):
            for f in sorted(state[2 + i], key=str):
                if f not in n[4 + i]: n = deliver(n, i, f)
            for f in sorted(D(n[i])['un'], key=str):
                if f in n[4 + i]: n = ack(n, i, f)
        if n == state: return n
        state = n
    raise Bad('S5 does not settle')
def agree(state):
    a, b = D(state[0]), D(state[1])
    if a['un'] or b['un']: raise Bad('S5 frame never acknowledged')
    for x, y in ((a, b), (b, a)):
        if x['st'] == OPEN and not (y['st'] == OPEN and y['pe'] == x['me'] and x['pe'] == y['me']): raise Bad('S5 half open')
        if x['st'] == OPEN and x['cl']: raise Bad('S6 closed stream never ends')
        if x['st'] == OPENING and not (y['slot'] and y['slot'][0] == x['me']): raise Bad('S5 opening, but the peer does not know')
def main():
    start = (I, I, frozenset(), frozenset(), frozenset(), frozenset()); seen = {start: None}; todo = [start]
    while todo:
        nxt = []
        for st in todo:
            def step(name, fn):
                try: n = fn()
                except Bad as e: return report(e, seen, st, name)
                if n not in seen: seen[n] = (st, name); nxt.append(n)
            try: agree(settle(st))
            except Bad as e: return report(e, seen, st, 'settle')
            for i in (0, 1):
                for name, d, out in app(D(st[i])):
                    sides = [st[0], st[1]]; sides[i] = T(d); net = [st[2], st[3]]; net[i] = net[i] | frozenset(out)
                    step(f'{"AB"[i]} {name}', lambda: (sides[0], sides[1], net[0], net[1], st[4], st[5]))
                for f in st[2 + i]: step(f'{"BA"[i]} receives {f}', lambda: deliver(st, i, f))
                for f in D(st[i])['un']:
                    if f in st[4 + i]: step(f'{"AB"[i]} gets the ack of {f}', lambda: ack(st, i, f))
        todo = nxt
    print(f'OK: {len(seen)} states, {E} epochs per side, {Q} QoS value(s), no violation')
def walk(seed, seconds):
    """Random runs with more epochs than the exhaustive search can cover"""
    import random, time
    r = random.Random(seed); t = time.time(); runs = steps = 0
    while time.time() - t < seconds:
        st = (I, I, frozenset(), frozenset(), frozenset(), frozenset()); path = []; runs += 1
        for _ in range(r.randint(10, 80)):
            m = []
            for i in (0, 1):
                for name, d, out in app(D(st[i])): m.append((f'{"AB"[i]} {name}', 'app', i, (d, out)))
                for f in sorted(st[2 + i], key=str):
                    if f not in st[4 + i] or r.random() < .1: m.append((f'{"BA"[i]} receives {f}', 'rx', i, f))
                for f in sorted(D(st[i])['un'], key=str):
                    if f in st[4 + i]: m.append((f'{"AB"[i]} gets the ack of {f}', 'ack', i, f))
            if not m: break
            name, k, i, f = r.choice(m); path.append(name); steps += 1
            try:
                if k == 'app':
                    sides = [st[0], st[1]]; sides[i] = T(f[0]); net = [st[2], st[3]]; net[i] = net[i] | frozenset(f[1])
                    st = (sides[0], sides[1], net[0], net[1], st[4], st[5])
                else: st = (deliver if k == 'rx' else ack)(st, i, f)
                agree(settle(st))
            except Bad as e:
                print('VIOLATION', e); [print('  ', p) for p in path]; return 1
    print(f'OK: {runs} random runs, {steps} steps, {E} epochs per side, {Q} QoS value(s), seed {seed}, no violation')
def report(e, seen, st, last):
    path = [last]
    while seen[st]: st, name = seen[st]; path.append(name)
    print('VIOLATION', e); [print('  ', p) for p in reversed(path)]; return 1
if __name__ == '__main__':
    w = [a for a in sys.argv if a.startswith('--walk=')]      # --walk=<seed>,<seconds>
    sys.exit(walk(*map(int, w[0][7:].split(','))) if w else main())
