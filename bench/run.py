#!/usr/bin/env python3
"""Runs each bench/*.cfl next to its bench/*.c twin and prints a table.

    python3 bench/run.py CORFLI

Each program is built with corfli (optimizer and --no-opt) and with
gcc -O2; the best of 5 runs counts. The outputs have to match.
"""
import os
import subprocess
import sys
import tempfile
import time

here = os.path.dirname(os.path.abspath(__file__))
corfli = sys.argv[1]


def best(exe):
    out, t = None, 1e9
    for _ in range(5):
        s = time.perf_counter()
        r = subprocess.run([exe], capture_output=True, text=True)
        t = min(t, time.perf_counter() - s)
        out = r.stdout
    return out, t


rows = []
with tempfile.TemporaryDirectory() as tmp:
    for name in sorted(f[:-4] for f in os.listdir(here) if f.endswith('.cfl')):
        src = os.path.join(here, name + '.cfl')
        exes = {}
        for kind, flags in [('opt', []), ('plain', ['--no-opt'])]:
            exe = os.path.join(tmp, f'{name}-{kind}')
            subprocess.run([corfli, 'build', src, '-o', exe] + flags, check=True, capture_output=True)
            exes[kind] = exe
        gcc = os.path.join(tmp, f'{name}-gcc')
        subprocess.run(['gcc', '-O2', os.path.join(here, name + '.c'), '-o', gcc], check=True)
        res = {k: best(e) for k, e in [('opt', exes['opt']), ('plain', exes['plain']), ('gcc', gcc)]}
        same = res['opt'][0] == res['gcc'][0] == res['plain'][0]
        rows.append((name, res['plain'][1], res['opt'][1], res['gcc'][1], same, os.path.getsize(exes['opt']), os.path.getsize(gcc)))

print(f"{'program':12} {'no optimizer':>13} {'optimizer':>10} {'gcc -O2':>9} {'vs gcc':>7}  {'size':>7} {'gcc size':>9}  output")
for name, p, o, g, same, so, sg in rows:
    print(f"{name:12} {p:12.3f}s {o:9.3f}s {g:8.3f}s {o / g:6.2f}x  {so:6}B {sg:8}B  {'same' if same else 'DIFFERENT'}")
