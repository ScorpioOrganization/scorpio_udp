#!/usr/bin/env python3
"""Exhaustive model of the ScorpioUdp v2 handshake (section 5.2 of ../spec.md) between two addresses A and B.

Every packet ever sent may arrive at any later time, any number of times, in any order, or never.
Each side calls connect() at most once per life. B may crash and start again once (--crash).
Checked in every reachable state:
  H1 when the network works from now on, both sides end up on the same connection, if at least one side dials and the
     other one accepts or dials too. Checked with every packet that is still on its way lost, and with all of them
     arriving first.
  H2 without a crash and without a retry timer that fired, no established connection ever ends.
Usage: handshake_model.py [--crash] [--broken-attach|adopt|reject|retry|drop]
  attach: connect() ignores a known record of the peer     adopt: a pending connect() ignores an accepted connection
  reject: REJECT ends the attempt                          retry: a side that waits never sends INIT again
  drop: other half open records survive a new connection
"""
import sys
from itertools import permutations
CRASH = '--crash' in sys.argv
BROKEN = {a[9:] for a in sys.argv if a.startswith('--broken-')}
# side: called, att (nonce of the own attempt), wait (attempt waits for the peer), half, live
NEW = (False, None, False, frozenset(), None)
class Bad(Exception): pass
def connected(called, half, n, att, wait):
    keep = half - {n} if 'drop' in BROKEN else frozenset()
    if 'adopt' in BROKEN and att is not None and att != n: return (called, att, wait, keep, n)
    return (called, None, False, keep, n)
def connect(s, n):
    called, att, wait, half, live = s
    if 'attach' not in BROKEN:
        if live is not None: return (True, None, False, half, live), []
        if half: return (True, n, True, half, live), []
    return (True, n, False, half, live), [('INIT', n)]
def recv(s, acc, m):
    """-> (side, answers, connection that ended)"""
    called, att, wait, half, live = s; k, n = m
    if k == 'INIT':
        if n == live or n in half: return s, [('OK', n)], None
        if att is not None:
            if n > att: return (called, att, True, half | {n}, live), [('OK', n)], None
            return s, [], None
        if acc: return (called, att, wait, half | {n}, live), [('OK', n)], None
        return s, [('REJ', n)], None
    if k == 'OK' and att == n and not wait: return connected(called, half, n, att, wait), [('DATA', n)], live
    if k == 'REJ' and att == n and 'reject' in BROKEN: return (called, None, False, half, live), [], None
    if k == 'DATA' and n != live:
        if n in half: return connected(called, half, n, att, wait), [('DATA', n)], live
        return s, [('GONE', n)], None
    if k == 'GONE' and n == live: return (called, att, wait, half, None), [], n
    return s, [], None
def settle(sides, net, acc, first):
    """The network works from now on and applications whose connection ended dial again."""
    sides = list(sides); fresh = [100, 200] if first % 2 else [-100, -200]
    def give(i, m):                       # m was sent by side i
        q = [(i, m)]
        while q:
            i, m = q.pop(0); sides[1 - i], out, _ = recv(sides[1 - i], acc[1 - i], m); q += [(1 - i, o) for o in out]
    if first >= 2:
        for i in (0, 1):
            for m in sorted(net[i]): give(i, m)
    for r in range(60):
        for i in (0, 1):
            s = sides[i]
            if s[0] and s[1] is None and s[4] is None and not (s[3] and r % 5):
                fresh[i] += 1; sides[i], out = connect((True, None, False, s[3], None), fresh[i])
                for m in out: give(i, m)
                s = sides[i]
            if s[2] and r % 5 == 4 and 'retry' not in BROKEN: s = sides[i] = s[:2] + (False,) + s[3:]
            if s[1] is not None and not s[2]: give(i, ('INIT', s[1]))
            if sides[i][4] is not None: give(i, ('DATA', sides[i][4]))
    a, b = sides
    if a[4] is None or a[4] != b[4] or a[1] is not None or b[1] is not None: raise Bad(f'H1 A={a} B={b}')
def run(acc, non):
    start = (NEW, NEW, frozenset(), frozenset(), False, False); seen = {start: None}; todo = [start]
    def fail(e, st, name):
        path = [name]
        while seen[st]: st, x = seen[st]; path.append(x)
        print('VIOLATION', e, 'accept', acc, 'nonces', non); [print('  ', p) for p in path[::-1] if p]; return None
    while todo:
        st = todo.pop(0) if len(todo) < 2000 else todo.pop(); sides, net, crashed, fired = st[:2], st[2:4], st[4], st[5]
        if any(sides[i][0] and (acc[1 - i] or sides[1 - i][0]) for i in (0, 1)):
            for first in range(4):
                try: settle(sides, net, acc, first)
                except Bad as e: return fail(e, st, '')
        def push(name, i, s, out, cr=crashed, fi=fired):
            ns = list(sides); nn = list(net); ns[i] = s; nn[i] = nn[i] | set(out); n = (*ns, *nn, cr, fi)
            if n not in seen: seen[n] = (st, name); todo.append(n)
        for i in (0, 1):
            s = sides[i]; me = 'AB'[i]
            if not s[0]:
                n = non[2] if i and crashed else non[i]; push(f'{me} connect() {n}', i, *connect(s, n))
            if s[2] and 'retry' not in BROKEN: push(f'{me} retry timer', i, s[:2] + (False,) + s[3:], [('INIT', s[1])], fi=True)
            if i and CRASH and not crashed: push('B restarts', i, NEW, [], cr=True)
            for m in net[1 - i]:
                n, out, ended = recv(s, acc[i], m)
                if ended is not None and not crashed and not fired: return fail(f'H2 connection {ended} ended', st, f'{me} gets {m}')
                push(f'{me} gets {m}', i, n, out)
    return len(seen)
total = 0
for acc in ((True, True), (True, False), (False, True), (False, False)):
    for non in (permutations((1, 2, 3)) if CRASH else ((1, 2, 0), (2, 1, 0))):
        r = run(acc, non)
        if r is None: sys.exit(1)
        total += r
print(f'OK: {total} states over all accept and nonce combinations{", B restarts once" if CRASH else ""}, no violation')
