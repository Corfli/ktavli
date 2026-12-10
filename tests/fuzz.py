#!/usr/bin/env python3
"""Differential fuzzing: random Corfli programs are built with the optimizer
and with the simple backend (--no-opt); both must print the same thing and
exit the same way.

    python3 tests/fuzz.py CORFLI [count] [seed]

Programs that disagree are kept in tests/fuzz-failures/.
"""
import os
import random
import subprocess
import sys
import tempfile

INT_TYPES = ['int', 'int.long', 'int.short', 'byte', 'unsigned int', 'unsigned int.long']
LIST_TYPES = ['int', 'int.long', 'int.short', 'byte', 'double']
# the struct every program declares: field -> type
PT_FIELDS = {'x': 'int', 'y': 'int.long', 'd': 'double', 's': 'string', 'b': 'byte', 'h': 'int[]'}
LIMITS = {
    'int': (-2**31, 2**31 - 1), 'int.long': (-2**63, 2**63 - 1), 'int.short': (-2**15, 2**15 - 1),
    'byte': (0, 255), 'unsigned int': (0, 2**32 - 1), 'unsigned int.long': (0, 2**64 - 1),
}


class Gen:
    def __init__(self, rng):
        self.r = rng
        self.funcs = []  # (name, [param types], return type)
        self.lines = []
        self.n = 0

    def uid(self):
        # every variable gets its own name: := on a top-level name inside a
        # function would replace that top-level variable
        self.n += 1
        return self.n

    def lit(self, t):
        if t == 'double':
            return self.dlit()
        lo, hi = LIMITS[t]
        r = self.r.random()
        if r < 0.5:
            v = self.r.randint(max(lo, -20), min(hi, 20))
        elif r < 0.8:
            v = self.r.randint(max(lo, -100000), min(hi, 100000))
        else:
            v = self.r.choice([lo, hi, lo + 1, hi - 1, 0, 1])
        if v < 0:
            return f'({v})' if v != lo or t != 'int.long' else f'({v + 1} - 1)'
        return str(v)

    def dlit(self):
        r = self.r.random()
        if r < 0.6:
            return self.r.choice(['0.5', '1.0', '2.5', '0.1', '3.0', '10.0', '0.0', '1e10', '1e-3',
                                  '100.25', '7.75', '(-1.5)', '(-0.25)', '1e300', '0.3'])
        v = self.r.uniform(-1000, 1000)
        return f'({v:.4f})' if v < 0 else f'{v:.4f}'

    def fields(self, vars, t):
        """`r.x`-style reads of struct fields of type t."""
        return [f'{n}.{f}' for n, vt in vars.items() if vt == 'Pt' for f, ft in PT_FIELDS.items() if ft == t]

    def dexpr(self, vars, depth=0):
        """A double: arithmetic, math builtins and conversions, where nan,
        inf and -0 can all show up."""
        cands = [n for n, vt in vars.items() if vt == 'double'] + self.fields(vars, 'double')
        r = self.r.random()
        if depth > 3 or r < 0.25:
            if cands and self.r.random() < 0.7:
                return self.r.choice(cands)
            return self.dlit()
        if r < 0.6:
            op = self.r.choice(['+', '-', '*', '/', '%'])
            return f'({self.dexpr(vars, depth + 1)} {op} {self.dexpr(vars, depth + 1)})'
        if r < 0.75:
            f = self.r.choice(['sqrt', 'abs', 'floor', 'ceil', 'round', 'sin', 'cos', 'atan', 'exp', 'log'])
            a = self.dexpr(vars, depth + 1)
            if f == 'sqrt' or f == 'log':
                a = f'abs({a})'
            return f'{f}({a})'
        if r < 0.82:
            f = self.r.choice(['min', 'max', 'atan2', 'pow'])
            return f'{f}({self.dexpr(vars, depth + 1)}, {self.dexpr(vars, depth + 1)})'
        if r < 0.9:
            t = self.r.choice(INT_TYPES)
            return f'double({self.expr(t, vars, depth + 1)})'
        if r < 0.95:
            # small whole numbers turn into doubles by themselves
            t = self.r.choice(['int', 'int.short', 'byte'])
            return f'({self.dexpr(vars, depth + 1)} {self.r.choice(["+", "*", "-"])} {self.expr(t, vars, depth + 1)})'
        return f'(-{self.dexpr(vars, depth + 1)})'

    def expr(self, t, vars, depth=0, need_var=False):
        """A value of type t (vars: name -> type). With need_var it always
        involves a variable, so it can't fold into a constant that doesn't fit."""
        if t == 'double':
            return self.dexpr(vars, depth)
        cands = [n for n, vt in vars.items() if vt == t] + self.fields(vars, t)
        r = self.r.random()
        if depth > 3 or r < 0.25:
            if cands and (need_var or self.r.random() < 0.7):
                return self.r.choice(cands)
            return self.lit(t)
        if r < 0.75:
            op = self.r.choice(['+', '-', '*', '/', '%', '&', '|', '^', '<<', '>>'])
            a = self.expr(t, vars, depth + 1, True)
            if op in ('<<', '>>'):
                return f'({a} {op} {self.r.randint(0, 9)})'
            if op in ('/', '%') and self.r.random() < 0.7:
                return f'({a} {op} {self.r.choice(["3", "7", "10", "16", "1", "2", "100"])})'
            b = self.expr(t, vars, depth + 1)
            if op in ('/', '%'):
                # mostly not zero, so most programs run to the end
                return f'({a} {op} ({b} | {self.r.choice(["1", "1", "1", "0"])}))'
            return f'({a} {op} {b})'
        if r < 0.85:
            fs = [f for f in self.funcs if f[2] == t]
            if fs:
                name, params, _ = self.r.choice(fs)
                args = ', '.join(self.expr(p, vars, depth + 1) for p in params)
                return f'{name}({args})'
        if r < 0.88 and t == 'int':
            if self.r.random() < 0.2:
                # seeded, so both builds draw the same numbers
                lo = self.r.randint(-50, 50)
                return f'random({lo}, {lo + self.r.randint(0, 100)})'
            lists = [n for n, vt in vars.items() if vt.endswith('[]')]
            if lists:
                return f'{self.r.choice(lists)}.len'
        if r < 0.9 and t in ('int', 'int.long') and self.r.random() < 0.3:
            # can stop the program (nan, too big): both builds must agree how
            return f'{t}(floor({self.dexpr(vars, depth + 1)}) % 1000.0)'
        if r < 0.92 and t in ('int', 'int.long'):
            other = self.r.choice(INT_TYPES)
            if other != t and LIMITS[other][0] >= LIMITS[t][0] and LIMITS[other][1] <= LIMITS[t][1]:
                return f'{t}({self.expr(other, vars, depth + 1, True)})'
        if t in ('int', 'int.long', 'int.short'):
            return f'(-{self.expr(t, vars, depth + 1, True)})'
        return self.r.choice(cands) if cands else self.lit(t)

    def seed_vars(self, vars, pad, out):
        """One variable of every type, so expressions always have some."""
        for t in INT_TYPES + ['double']:
            name = f'k{self.uid()}'
            out.append(f'{pad}{t} {name} := {self.lit(t)}')
            vars[name] = t

    def cond(self, vars, depth=0):
        t = self.r.choice(INT_TYPES + ['double', 'double'])
        a, b = self.expr(t, vars, 2), self.expr(t, vars, 2)
        c = f'{a} {self.r.choice(["<", "<=", ">", ">=", "==", "!="])} {b}'
        if depth < 1 and self.r.random() < 0.3:
            c = f'({c}) {self.r.choice(["and", "or"])} ({self.cond(vars, depth + 1)})'
        if self.r.random() < 0.15:
            c = f'not ({c})'
        return c

    def block(self, vars, indent, depth, out, in_loop=False, ret=None):
        for _ in range(self.r.randint(1, 5 if depth < 2 else 2)):
            self.stmt(vars, indent, depth, out, in_loop, ret)

    def stmt(self, vars, indent, depth, out, in_loop, ret):
        pad = '    ' * indent
        if self.r.random() < 0.3:
            return self.typed_stmt(vars, indent, depth, out, ret)
        r = self.r.random()
        # loop counters (i.., w..) are read but never changed, so loops end
        ints = [n for n, t in vars.items() if t in LIMITS and not n.startswith(('i', 'w', 'p'))]
        if r < 0.2 or not ints:
            t = self.r.choice(INT_TYPES)
            name = f'v{self.uid()}'
            out.append(f'{pad}{t} {name} := {self.expr(t, vars)}')
            vars[name] = t
        elif r < 0.35:
            n = self.r.choice(ints)
            op = self.r.choice(['=', '+=', '-=', '*=', '/=', '%='])
            e = self.expr(vars[n], vars)
            out.append(f'{pad}{n} {op} ' + (f'({e} | 1)' if op in ('/=', '%=') else e))
        elif r < 0.42:
            n = self.r.choice(ints)
            out.append(f'{pad}{n}{self.r.choice(["++", "--"])}')
        elif r < 0.52:
            n = self.r.choice(ints)
            out.append(f'{pad}print("{n}=", {n})')
        elif r < 0.6 and depth < 3:
            out.append(f'{pad}if {self.cond(vars)} {{')
            self.block(dict(vars), indent + 1, depth + 1, out, in_loop, ret)
            if self.r.random() < 0.5:
                out.append(f'{pad}}} else {{')
                self.block(dict(vars), indent + 1, depth + 1, out, in_loop, ret)
            out.append(f'{pad}}}')
        elif r < 0.68 and depth < 3:
            lv = f'i{indent}'
            if lv in vars:
                return
            hi = self.r.randint(0, 12)
            out.append(f'{pad}for {lv} in {self.r.randint(-3, 3)}{self.r.choice([" to ", ".."])}{hi} {{')
            inner = dict(vars)
            inner[lv] = 'int'
            self.block(inner, indent + 1, depth + 1, out, True, ret)
            if self.r.random() < 0.3:
                out.append(f'{pad}    if {self.cond(inner)} {{ {self.r.choice(["break", "continue"])} }}')
            out.append(f'{pad}}}')
        elif r < 0.74 and depth < 3:
            c = f'w{indent}'
            if c in vars:
                return
            out.append(f'{pad}int {c} := 0')
            out.append(f'{pad}while {c} < {self.r.randint(1, 8)} {{')
            out.append(f'{pad}    {c}++')
            inner = dict(vars)
            inner[c] = 'int'
            self.block(inner, indent + 1, depth + 1, out, True, ret)
            out.append(f'{pad}}}')
        elif r < 0.8 and depth < 3:
            n = self.r.choice(ints)
            t = vars[n]
            vals = sorted(set(self.r.randint(-5, 30) for _ in range(self.r.randint(1, 8))))
            vals = [v for v in vals if LIMITS[t][0] <= v <= LIMITS[t][1]]
            if not vals:
                return
            out.append(f'{pad}switch {n} {{')
            used = set()
            for v in vals:
                if v in used:
                    continue
                used.add(v)
                if self.r.random() < 0.3 and v + 3 not in used and all(x not in used for x in range(v + 1, v + 4)):
                    for x in range(v + 1, v + 4):
                        used.add(x)
                    out.append(f'{pad}    case {v} to {v + 3}:')
                else:
                    out.append(f'{pad}    case {v}:')
                self.block(dict(vars), indent + 2, depth + 1, out, in_loop, ret)
            if self.r.random() < 0.6:
                out.append(f'{pad}    default:')
                self.block(dict(vars), indent + 2, depth + 1, out, in_loop, ret)
            out.append(f'{pad}}}')
        elif r < 0.85:
            n = self.r.choice(ints)
            out.append(f'{pad}{n} := {self.expr(vars[n], vars)}')
        elif r < 0.9:
            n = self.r.choice(ints)
            sn = f's{self.uid()}'
            out.append(f'{pad}{sn} := "{n}={{{n}}}"')
            out.append(f'{pad}print({sn} + "!", "[{{{n}:{self.r.choice(["", "<", ">", "^", "0"])}{self.r.randint(1, 12)}}}|{{{sn}:^{self.r.randint(1, 15)}}}]")')
            if self.r.random() < 0.5:
                out.append(f'{pad}print({sn}[0], {sn}.slice({self.r.randint(-1, 3)}, {self.r.randint(0, 9)}), {sn}.slice(2, {sn}.len - 1))')
                out.append(f'{pad}print({sn}.upper(), {sn}.find("="), {sn}.contains("1"), {sn}.replace("=", "<>"), '
                           f'{sn}.split("=").len, {sn}.chars().len, {sn}.repeat({self.r.randint(0, 3)}), '
                           f'{sn}.ends_with("0"), {sn}.split("=")[1].is_int(), {sn}.split("=")[0])')
            vars[sn] = 'string'
        elif r < 0.93:
            n = self.r.choice(ints)
            an = f'a{self.uid()}'
            out.append(f'{pad}{an} := {n}.address')
            out.append(f'{pad}{n} := {self.expr(vars[n], vars)}')
            out.append(f'{pad}print({n}.address != {an})')
            vars[an] = 'address'
        elif ret is not None and r < 0.96 and depth > 0:
            out.append(f'{pad}return {self.expr(ret, vars)}')
        else:
            n = self.r.choice(ints)
            out.append(f'{pad}print({n} * 2, {n} / 3, {n} % 5)')

    def typed_stmt(self, vars, indent, depth, out, ret):
        """Doubles, lists and string methods."""
        pad = '    ' * indent
        own = lambda n: not n.startswith(('i', 'w', 'p', 'x'))
        dbls = [n for n, t in vars.items() if t == 'double' and own(n)]
        lists = [n for n, t in vars.items() if t.endswith('[]') and t != 'Pt[]' and own(n)]
        strs = [n for n, t in vars.items() if t == 'string']
        pts = [n for n, t in vars.items() if t == 'Pt' and own(n)]
        if self.r.random() < 0.35:
            return self.struct_stmt(vars, pad, out, pts)
        r = self.r.random()
        if r < 0.12 or not dbls:
            name = f'd{self.uid()}'
            out.append(f'{pad}double {name} := {self.dexpr(vars)}')
            vars[name] = 'double'
        elif r < 0.22:
            n = self.r.choice(dbls)
            out.append(f'{pad}{n} {self.r.choice(["=", "+=", "-=", "*=", "/=", "%="])} {self.dexpr(vars)}')
        elif r < 0.3:
            n = self.r.choice(dbls)
            out.append(f'{pad}print("{n}", {n}, {n} * 3.0, "{{{n} / 7.0}}", "[{{{n}:.{self.r.randint(0, 6)}}}|{{{n}:{self.r.choice(["", "<", "^", "0"])}{self.r.randint(1, 12)}.{self.r.randint(0, 3)}}}]")')
        elif r < 0.4 or not lists:
            t = self.r.choice(LIST_TYPES)
            name = f'l{self.uid()}'
            items = ', '.join(self.lit(t) for _ in range(self.r.randint(0, 5)))
            out.append(f'{pad}{t}[] {name} := [{items}]' if items else f'{pad}{t}[] {name}')
            vars[name] = t + '[]'
        else:
            n = self.r.choice(lists)
            t = vars[n][:-2]
            k = self.r.randint(0, 4)
            r = self.r.random()
            if r < 0.15:
                out.append(f'{pad}{n}.add({self.expr(t, vars, 1)})')
            elif r < 0.27:
                # inside the check the index is known to fit
                out.append(f'{pad}if {n}.len > {k} {{')
                out.append(f'{pad}    print({n}[{k}])')
                op = self.r.choice(['=', '+=', '-=', '*='])
                out.append(f'{pad}    {n}[{k}] {op} {self.expr(t, vars, 2)}')
                out.append(f'{pad}}}')
            elif r < 0.33:
                # may be outside the list: the program stops, both builds the same way
                out.append(f'{pad}print({n}[{self.expr("int", vars, 2, True)} % 8])')
            elif r < 0.43:
                same = [m for m, mt in vars.items() if mt == vars[n]]
                out.append(f'{pad}print({n}, {n}.len, {n}.contains({self.expr(t, vars, 2)}), {n} == {self.r.choice(same)})')
            elif r < 0.5:
                out.append(f'{pad}{n}.sort()')
            elif r < 0.56:
                out.append(f'{pad}if {n}.len > 0 {{ print({n}.pop()) }}')
            elif r < 0.62:
                out.append(f'{pad}if {n}.len > {k} {{ print({n}.remove({k})) }}')
            elif r < 0.68:
                out.append(f'{pad}if {n}.len >= {k} {{ {n}.insert({k}, {self.expr(t, vars, 2)}) }}')
            elif r < 0.7:
                out.append(f'{pad}{n}.clear()')
            elif r < 0.74:
                out.append(f'{pad}{n}.{self.r.choice(["reverse", "shuffle"])}()')
                out.append(f'{pad}print({n}.slice({self.r.randint(-1, 3)}, {self.r.randint(0, 6)}), {n}.slice(1, {n}.len))')
            elif r < 0.8:
                c = f'{n}c{self.uid()}'
                out.append(f'{pad}{c} := {n}')
                out.append(f'{pad}{c}.add({self.expr(t, vars, 2)})')
                out.append(f'{pad}print({n}.len, {c}.len, {c})')
                vars[c] = vars[n]
            elif r < 0.88 and depth < 3:
                x = f'x{self.uid()}'
                ix = f'i{indent}'
                if ix in vars:
                    return
                out.append(f'{pad}for {ix}, {x} in {n} {{')
                out.append(f'{pad}    print({ix}, {x})')
                if self.r.random() < 0.5:
                    out.append(f'{pad}    {n}[{ix}] = {self.expr(t, {**vars, x: t, ix: "int"}, 2)}')
                out.append(f'{pad}}}')
            elif r < 0.94 and depth < 3:
                ix = f'i{indent}'
                if ix in vars:
                    return
                out.append(f'{pad}for {ix} in 0..{n}.len {{')
                out.append(f'{pad}    {n}[{ix}] = {self.expr(t, {**vars, ix: "int"}, 2)}')
                out.append(f'{pad}}}')
                out.append(f'{pad}print({n})')
            elif t == 'int':
                out.append(f'{pad}fill({n}, {self.r.randint(0, 4)})')
                out.append(f'{pad}print(total({n}))')
            else:
                out.append(f'{pad}print({n}.len)')
        return

    def pt(self, vars):
        """A new Pt, by position or by name."""
        if self.r.random() < 0.5:
            vals = [self.field_val(t, vars) for t in PT_FIELDS.values()]
            return f'Pt({", ".join(vals)})'
        some = [f for f in PT_FIELDS if self.r.random() < 0.5 and PT_FIELDS[f] not in ('string', 'int[]')]
        return f'Pt({", ".join(f"{f} = {self.expr(PT_FIELDS[f], vars, 2)}" for f in some)})'

    def field_val(self, t, vars):
        if t == 'string':
            return f'"s{self.n}"'
        if t == 'int[]':
            return '[' + ', '.join(self.expr('int', vars, 2) for _ in range(self.r.randint(0, 3))) + ']'
        return self.expr(t, vars, 2)

    def h_stmt(self, n, vars, pad, out):
        """Changes the list in field h of `n` (a Pt, maybe a list item) in place."""
        r = self.r.random()
        k = self.r.randint(0, 3)
        if r < 0.35:
            out.append(f'{pad}{n}.h.add({self.expr("int", vars, 2)})')
        elif r < 0.55:
            out.append(f'{pad}if {n}.h.len > {k} {{ {n}.h[{k}] {self.r.choice(["=", "+=", "-="])} {self.expr("int", vars, 2)} }}')
        elif r < 0.65:
            out.append(f'{pad}{n}.h.sort()')
        elif r < 0.75:
            out.append(f'{pad}if {n}.h.len > 0 {{ print({n}.h.pop()) }}')
        elif r < 0.82:
            out.append(f'{pad}if {n}.h.len >= {k} {{ {n}.h.insert({k}, {self.expr("int", vars, 2)}) }}')
        elif r < 0.88:
            out.append(f'{pad}if {n}.h.len > {k} {{ print({n}.h.remove({k})) }}')
        elif r < 0.92:
            out.append(f'{pad}{n}.h.clear()')
        else:
            out.append(f'{pad}print({n}.h, {n}.h.len)')

    def pt_list_stmt(self, vars, pad, out):
        own = lambda n: not n.startswith(('i', 'w', 'p', 'x'))
        lps = [n for n, t in vars.items() if t == 'Pt[]' and own(n)]
        r = self.r.random()
        if r < 0.2 or not lps:
            name = f'q{self.uid()}'
            items = ', '.join(self.pt(vars) for _ in range(self.r.randint(0, 3)))
            out.append(f'{pad}Pt[] {name} := [{items}]' if items else f'{pad}Pt[] {name}')
            vars[name] = 'Pt[]'
            return
        n = self.r.choice(lps)
        k = self.r.randint(0, 3)
        if r < 0.35:
            out.append(f'{pad}{n}.add({self.pt(vars)})')
        elif r < 0.55:
            f = self.r.choice(['x', 'y', 'b', 'd'])
            out.append(f'{pad}if {n}.len > {k} {{')
            out.append(f'{pad}    {n}[{k}].{f} {self.r.choice(["=", "+=", "-="])} {self.expr(PT_FIELDS[f], vars, 2)}')
            out.append(f'{pad}    {n}[{k}].s += "q"')
            out.append(f'{pad}    print({n}[{k}], {n}[{k}].x)')
            out.append(f'{pad}}}')
        elif r < 0.6:
            out.append(f'{pad}print({n}, {n}.len, {n} == {self.r.choice(lps)}, {n}.contains({self.pt(vars)}))')
        elif r < 0.66:
            out.append(f'{pad}if {n}.len > {k} {{')
            self.h_stmt(f'{n}[{k}]', vars, pad + '    ', out)
            out.append(f'{pad}    {n}[{k}].grow({k})')
            out.append(f'{pad}    print({n}[{k}].sum())')
            out.append(f'{pad}}}')
        elif r < 0.73:
            x = f'x{self.uid()}'
            out.append(f'{pad}for {x} in {n} {{ print({x}.x, {x}.s) }}')
        elif r < 0.82:
            c = f'{n}c{self.uid()}'
            out.append(f'{pad}{c} := {n}')
            out.append(f'{pad}if {c}.len > 0 {{ {c}[0].y = {self.expr("int.long", vars, 2)} }}')
            out.append(f'{pad}print({n}, {c})')
            vars[c] = 'Pt[]'
        elif r < 0.88:
            out.append(f'{pad}if {n}.len > 0 {{ print({n}.pop()) }}')
        elif r < 0.94:
            out.append(f'{pad}if {n}.len > {k} {{ print({n}.remove({k}).s) }}')
        elif r < 0.97:
            out.append(f'{pad}if {n}.len > {k} {{ {n}[{k}] = {self.pt(vars)} }}')
            out.append(f'{pad}{n}.sort_by({self.r.choice(["x", "y", "d", "s", "b"])})')
            out.append(f'{pad}print({n})')
        else:
            out.append(f'{pad}{n}.clear()')

    def struct_stmt(self, vars, pad, out, pts):
        if self.r.random() < 0.35:
            return self.pt_list_stmt(vars, pad, out)
        r = self.r.random()
        if r < 0.2 or not pts:
            name = f'r{self.uid()}'
            out.append(f'{pad}Pt {name} := {self.pt(vars)}' if self.r.random() < 0.5 else f'{pad}{name} := {self.pt(vars)}')
            vars[name] = 'Pt'
            return
        n = self.r.choice(pts)
        if r < 0.45:
            return self.h_stmt(n, vars, pad, out)
        if r < 0.55:
            f = self.r.choice(['x', 'y', 'b', 'd'])
            t = PT_FIELDS[f]
            ops = ['=', '+=', '-=', '*='] + (['/='] if t == 'double' else [])
            out.append(f'{pad}{n}.{f} {self.r.choice(ops)} {self.expr(t, vars, 2)}')
        elif r < 0.52:
            out.append(f'{pad}{n}.{self.r.choice(["x", "y", "b", "d"])}{self.r.choice(["++", "--"])}')
        elif r < 0.58:
            out.append(f'{pad}{n}.s += "{self.r.choice(["a", "b", "="])}"')
        elif r < 0.7:
            out.append(f'{pad}print({n})')
        elif r < 0.8:
            c = f'{n}c{self.uid()}'
            out.append(f'{pad}{c} := {n}')
            out.append(f'{pad}print({c} == {n})')
            out.append(f'{pad}{c}.x += 1')
            out.append(f'{pad}{c}.s += "!"')
            out.append(f'{pad}print({n}.x, {c}.x, {n}.s, {c}.s, {c} == {n}, {c} != {self.r.choice(pts)})')
            vars[c] = 'Pt'
        elif r < 0.85:
            out.append(f'{pad}bump_pt({n}, {self.expr("int", vars, 2)})')
            out.append(f'{pad}print(sum_pt({n}), {n}.s)')
        elif r < 0.9:
            out.append(f'{pad}{n}.grow({self.expr("int", vars, 2)})')
            out.append(f'{pad}print({n}.sum(), {n}.s, {n}.h)')
        else:
            out.append(f'{pad}print(Pt(y = {self.expr("int.long", vars, 2)}).y, Pt(s = "t").s)')

    def function(self, i):
        types = INT_TYPES + ['double']
        params = [self.r.choice(types) for _ in range(self.r.randint(0, 4))]
        ret = self.r.choice(types)
        name = f'f{i}'
        vars = {f'p{k}': t for k, t in enumerate(params)}
        out = [f'fn {name}({", ".join(f"{t} p{k}" for k, t in enumerate(params))}) -> {ret} {{']
        self.seed_vars(vars, '    ', out)
        # recursion that always ends
        if params and params[0] in ('int', 'int.long') and self.r.random() < 0.4:
            # recursion that always ends: only this call may call f itself
            out.append(f'    if p0 <= 0 or p0 > 12 {{ return {self.lit(ret)} }}')
            rest = ', '.join(self.expr(p, vars, 3) for p in params[1:])
            rest = (', ' + rest) if rest else ''
            extra = self.expr(ret, vars, 2)
            if self.r.random() < 0.5:
                out.append(f'    return {name}(p0 - 1{rest}) {self.r.choice(["+", "*", "-"])} {extra}')
            else:
                out.append(f'    return {extra} {self.r.choice(["+", "*"])} {name}(p0 - 1{rest})')
            self.funcs.append((name, params, ret))
        else:
            self.block(vars, 1, 0, out, False, ret)
            out.append(f'    return {self.expr(ret, vars)}')
            self.funcs.append((name, params, ret))
        out.append('}')
        return out

    def program(self):
        out = []
        out.append(f'seed({self.r.randint(0, 1000)})')
        out.append('count := 0')
        out.append('fn bump(mut int x, int by) { x += by }')
        out.append('fn tick() { count := count + 1 }')
        out.append('fn total(int[] xs) -> int.long {')
        out.append('    int.long t := 0')
        out.append('    for x in xs { t += x }')
        out.append('    return t')
        out.append('}')
        out.append('struct Pt { int x; int.long y; double d; string s; byte b; int[] h }')
        out.append('fn bump_pt(mut Pt p, int by) {')
        out.append('    p.x += by')
        out.append('    p.s += "+"')
        out.append('}')
        out.append('fn sum_pt(Pt p) -> int.long { return int.long(p.x) + p.y + p.b }')
        out.append('fn Pt.grow(mut self, int by) {')
        out.append('    self.x += by')
        out.append('    self.h.add(by)')
        out.append('    self.s += "*"')
        out.append('}')
        out.append('fn Pt.sum(self) -> int.long { return sum_pt(self) + self.h.len }')
        out.append('fn fill(mut int[] xs, int n) {')
        out.append('    for i in 1 to n { xs.add(i * 3) }')
        out.append('}')
        for i in range(self.r.randint(1, 5)):
            out.extend(self.function(i))
        vars = {'count': 'int'}
        body = []
        self.seed_vars(vars, '', body)
        self.block(vars, 0, 0, body)
        body.append('tick()')
        body.append('int z := 5')
        body.append('bump(z, 3)')
        body.append('print(z, count)')
        for name, params, _ in self.funcs:
            args = ', '.join(self.lit(p) for p in params)
            body.append(f'print("{name}", {name}({args}))')
        return '\n'.join(out + body) + '\n'


def run(cmd, timeout=10):
    try:
        r = subprocess.run(cmd, capture_output=True, timeout=timeout)
        return r.returncode, r.stdout, r.stderr
    except subprocess.TimeoutExpired:
        return 'timeout', b'', b''


def main():
    corfli = sys.argv[1]
    count = int(sys.argv[2]) if len(sys.argv) > 2 else 200
    seed = int(sys.argv[3]) if len(sys.argv) > 3 else 1
    keep = os.path.join(os.path.dirname(os.path.abspath(__file__)), 'fuzz-failures')
    bad = 0
    skipped = 0
    with tempfile.TemporaryDirectory() as tmp:
        for n in range(count):
            rng = random.Random(seed * 100003 + n)
            src = Gen(rng).program()
            path = os.path.join(tmp, 'main.cfl')
            with open(path, 'w') as f:
                f.write(src)
            results = []
            for flags, exe in [([], 'opt'), (['--no-opt'], 'plain')]:
                b = run([corfli, 'build', path, '-o', os.path.join(tmp, exe)] + flags)
                if b[0] != 0:
                    results.append(('no-compile', b[2]))
                    continue
                results.append(run([os.path.join(tmp, exe)]))
            if results[0][0] == 'no-compile' and results[1][0] == 'no-compile':
                skipped += 1
                continue
            if results[0] != results[1]:
                bad += 1
                os.makedirs(keep, exist_ok=True)
                with open(os.path.join(keep, f'case{seed}_{n}.cfl'), 'w') as f:
                    f.write(src)
                print(f'MISMATCH program {n} (seed {seed}): opt={results[0][:2]!r:.200} plain={results[1][:2]!r:.200}')
    print(f'{count} programs, {skipped} rejected by the checker, {bad} mismatches')
    sys.exit(1 if bad else 0)


if __name__ == '__main__':
    main()
