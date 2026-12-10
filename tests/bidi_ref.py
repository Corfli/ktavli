"""Reference for the console bidi pass in Ktavli's Windows runtime (rt_bidi).
Same steps as the assembly, on a list of UTF-16 code units, line by line.
Types: N=0 R=1 L=2 EN=3 CS=5 ES=6 ET=7; MARK=0x80 flag (takes the previous
char's type)."""
N, R, L, EN, CS, ES, ET, MARK = 0, 1, 2, 3, 5, 6, 7, 0x80
MIRROR = {0x28: 0x29, 0x29: 0x28, 0x5B: 0x5D, 0x5D: 0x5B, 0x7B: 0x7D, 0x7D: 0x7B, 0x3C: 0x3E, 0x3E: 0x3C}


def classify(c):
    if 0x30 <= c <= 0x39: return EN
    if 0x41 <= c <= 0x5A or 0x61 <= c <= 0x7A: return L
    if c < 0x80:
        if c in (0x2E, 0x2C, 0x3A, 0x2F): return CS
        if c in (0x2B, 0x2D): return ES
        if c in (0x25, 0x24, 0x23): return ET
        return N
    if c < 0xC0: return ET if c == 0xB0 else N
    if 0x300 <= c <= 0x36F: return MARK
    if 0x591 <= c <= 0x5C7: return R if c in (0x5BE, 0x5C0, 0x5C3, 0x5C6) else MARK
    if 0x5C8 <= c <= 0x8FF: return R
    if c in (0x20AA, 0x20AC): return ET
    if c == 0x200D: return MARK
    if 0x2000 <= c <= 0x2BFF or 0x3000 <= c <= 0x303F: return N
    if 0xD800 <= c <= 0xDBFF: return N
    if 0xDC00 <= c <= 0xDFFF or 0xFE00 <= c <= 0xFE0F: return MARK
    if 0xFB1D <= c <= 0xFDFF or 0xFE70 <= c <= 0xFEFF: return R
    return L


def line(buf, s, e):
    n = e - s
    cls = [0] * n
    has_r = False
    para = -1
    prev = N
    for i in range(n):
        t = classify(buf[s + i])
        if t == MARK:
            t = prev | MARK
        else:
            prev = t
        cls[i] = t
        tt = t & 0x7F
        if tt == R: has_r = True
        if para < 0 and tt in (R, L): para = 1 if tt == R else 0
    if not has_r:
        return
    sos = R if para == 1 else L
    ty = [c & 0x7F for c in cls]
    # W4: one separator between two EN
    for i in range(1, n - 1):
        if ty[i] in (CS, ES) and ty[i - 1] == EN and ty[i + 1] == EN: ty[i] = EN
    # W5: ET next to EN
    for i in range(1, n):
        if ty[i] == ET and ty[i - 1] == EN: ty[i] = EN
    for i in range(n - 2, -1, -1):
        if ty[i] == ET and ty[i + 1] == EN: ty[i] = EN
    # W7 (after W4/W5): EN after L (last strong) is L
    last = sos
    for i in range(n):
        if ty[i] in (R, L): last = ty[i]
        elif ty[i] == EN and last == L: ty[i] = L
    # W6 + N1/N2: neutrals take the side they agree on, else the paragraph's
    i = 0
    while i < n:
        if ty[i] in (R, L, EN):
            i += 1
            continue
        j = i
        while j < n and ty[j] not in (R, L, EN): j += 1
        left = sos if i == 0 else (R if ty[i - 1] == EN else ty[i - 1])
        right = sos if j == n else (R if ty[j] == EN else ty[j])
        v = left if left == right else sos
        for k in range(i, j): ty[k] = v
        i = j
    # levels
    lvl = [0] * n
    for i in range(n):
        t = ty[i]
        if para == 1: lvl[i] = 1 if t == R else 2
        else: lvl[i] = 0 if t == L else (1 if t == R else 2)
    seg = buf[s:e]
    # L2: reverse runs at level >= 2, then >= 1
    for lv in (2, 1):
        i = 0
        while i < n:
            if lvl[i] < lv:
                i += 1
                continue
            j = i
            while j < n and lvl[j] >= lv: j += 1
            seg[i:j] = seg[i:j][::-1]
            cls[i:j] = cls[i:j][::-1]
            lvl[i:j] = lvl[i:j][::-1]
            i = j
    for i in range(n):
        if lvl[i] & 1 and seg[i] in MIRROR: seg[i] = MIRROR[seg[i]]
    # marks after their base again (odd levels were reversed once)
    i = 0
    while i < n:
        if cls[i] & MARK and lvl[i] & 1:
            j = i
            while j < n and cls[j] & MARK: j += 1
            if j < n:
                seg[i:j + 1] = seg[i:j + 1][::-1]
                i = j + 1
                continue
        i += 1
    buf[s:e] = seg


def visual(text):
    b = list(text.encode('utf-16-le'))
    buf = [b[i] | b[i + 1] << 8 for i in range(0, len(b), 2)]
    s = 0
    for i in range(len(buf) + 1):
        if i == len(buf) or buf[i] in (10, 13):
            if i > s: line(buf, s, i)
            s = i + 1
    return b''.join(c.to_bytes(2, 'little') for c in buf).decode('utf-16-le')


if __name__ == '__main__':
    for t in ["שלום, עולם!", "1 — אי-זוגי", "ניחשת ב-7 ניסיונות.", "x=2", "j=1 שלום",
              "יש 3.14 תפוחים (טריים)", "שגיאה: המקום 5 מחוץ לרשימה (אורך 3: המקומות הם 0 עד 2)",
              "hello עולם world", "בְּרֵאשִׁית", "שלום 😀 עולם", "מחיר: 50% הנחה, 10:30", "abc 123 שלום"]:
        print(repr(t), '->', repr(visual(t)))
