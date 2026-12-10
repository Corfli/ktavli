// A small x86-64 machine-code encoder with labels and fixups.
// Everything (code, read-only data, imports) ends up in one section, so all
// references are RIP-relative and the output is position-independent.

use std::collections::HashMap;

#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum R {
    Rax = 0,
    Rcx,
    Rdx,
    Rbx,
    Rsp,
    Rbp,
    Rsi,
    Rdi,
    R8,
    R9,
    R10,
    R11,
    R12,
    R13,
    R14,
    R15,
}
pub use R::*;

impl R {
    fn n(self) -> u8 {
        self as u8
    }
}

/// SSE registers. In the optimizing backend doubles that don't live across
/// a call stay in xmm0-xmm13 (xmm14 and xmm15 are for instructions to use
/// freely); the runtime uses the low ones for its own work.
#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum X {
    X0 = 0,
    X1,
    X2,
    X3,
    X4,
    X5,
    X6,
    X7,
    X8,
    X9,
    X10,
    X11,
    X12,
    X13,
    X14,
    X15,
}
pub use X::*;

impl X {
    pub const ALL: [X; 16] = [X0, X1, X2, X3, X4, X5, X6, X7, X8, X9, X10, X11, X12, X13, X14, X15];
    pub fn n(i: u8) -> X {
        X::ALL[i as usize]
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Label(pub u32);

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Target {
    Label(Label),
    Data(u32),
    Import(u32),
    /// Zero-filled writable memory (globals, allocator state, buffers).
    Bss(u32),
}

#[derive(Clone, Copy, Debug)]
pub enum Base {
    Reg(R),
    Rip(Target),
}

#[derive(Clone, Copy, Debug)]
pub struct Mem {
    pub base: Base,
    pub index: Option<(R, u8)>,
    pub disp: i32,
}

/// [reg + disp]
pub fn m(base: R, disp: i32) -> Mem {
    Mem { base: Base::Reg(base), index: None, disp }
}
/// [base + index*scale + disp]
pub fn mi(base: R, index: R, scale: u8, disp: i32) -> Mem {
    Mem { base: Base::Reg(base), index: Some((index, scale)), disp }
}
/// [rip + target]
pub fn rip(t: Target) -> Mem {
    Mem { base: Base::Rip(t), index: None, disp: 0 }
}
/// [rip + target + disp]
pub fn ripd(t: Target, disp: i32) -> Mem {
    Mem { base: Base::Rip(t), index: None, disp }
}

#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Cc {
    O = 0,
    No,
    B,
    Ae,
    E,
    Ne,
    Be,
    A,
    S,
    Ns,
    P,
    Np,
    L,
    Ge,
    Le,
    G,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Alu {
    Add = 0,
    Or = 1,
    And = 4,
    Sub = 5,
    Xor = 6,
    Cmp = 7,
}

#[derive(Clone, Copy, Debug)]
enum FixKind {
    Rel32,
    /// 32-bit offset of the target from another label (jump tables)
    Table(Label),
}

#[derive(Clone, Copy, Debug)]
struct Fixup {
    at: u32,
    end: u32,
    target: Target,
    addend: i32,
    kind: FixKind,
}

#[derive(Default)]
pub struct Asm {
    pub code: Vec<u8>,
    labels: Vec<Option<u32>>,
    fixups: Vec<Fixup>,
    pub data: Vec<u8>,
    data_map: HashMap<Vec<u8>, u32>,
    pub imports: Vec<&'static str>,
}

impl Asm {
    pub fn new() -> Asm {
        Asm::default()
    }

    pub fn pos(&self) -> u32 {
        self.code.len() as u32
    }

    pub fn label(&mut self) -> Label {
        self.labels.push(None);
        Label(self.labels.len() as u32 - 1)
    }

    pub fn bind(&mut self, l: Label) {
        assert!(self.labels[l.0 as usize].is_none(), "label bound twice");
        self.labels[l.0 as usize] = Some(self.pos());
    }


    pub fn here(&mut self) -> Label {
        let l = self.label();
        self.bind(l);
        l
    }

    /// Read-only bytes (deduplicated). Returns their offset in the data area.
    pub fn bytes(&mut self, b: &[u8]) -> Target {
        if b.is_empty() {
            return Target::Data(0);
        }
        if let Some(&o) = self.data_map.get(b) {
            return Target::Data(o);
        }
        let o = self.data.len() as u32;
        self.data.extend_from_slice(b);
        self.data_map.insert(b.to_vec(), o);
        Target::Data(o)
    }

    pub fn data_aligned(&mut self, b: &[u8], align: usize) -> Target {
        while self.data.len() % align != 0 {
            self.data.push(0);
        }
        let o = self.data.len() as u32;
        self.data.extend_from_slice(b);
        Target::Data(o)
    }

    pub fn import(&mut self, name: &'static str) -> Target {
        if let Some(i) = self.imports.iter().position(|&n| n == name) {
            return Target::Import(i as u32);
        }
        self.imports.push(name);
        Target::Import(self.imports.len() as u32 - 1)
    }

    fn b(&mut self, x: u8) {
        self.code.push(x);
    }
    fn d32(&mut self, x: i32) {
        self.code.extend_from_slice(&x.to_le_bytes());
    }

    fn rex(&mut self, w: bool, r: u8, x: u8, b: u8, force: bool) {
        let v = 0x40 | ((w as u8) << 3) | (((r >> 3) & 1) << 2) | (((x >> 3) & 1) << 1) | ((b >> 3) & 1);
        if v != 0x40 || force {
            self.b(v);
        }
    }

    fn rex_mem(&mut self, w: bool, reg: u8, mem: &Mem, force: bool) {
        let x = mem.index.map(|(i, _)| i.n()).unwrap_or(0);
        let b = match mem.base {
            Base::Reg(r) => r.n(),
            Base::Rip(_) => 0,
        };
        self.rex(w, reg, x, b, force);
    }

    /// ModRM (+SIB, disp) for a memory operand. `imm_after` = bytes that follow.
    fn modrm_mem(&mut self, reg: u8, mem: Mem, imm_after: u32) {
        let reg = (reg & 7) << 3;
        match mem.base {
            Base::Rip(t) => {
                self.b(reg | 0b101);
                let at = self.pos();
                self.d32(0);
                self.fixups.push(Fixup { at, end: at + 4 + imm_after, target: t, addend: mem.disp, kind: FixKind::Rel32 });
            }
            Base::Reg(base) => {
                let b3 = base.n() & 7;
                let need_sib = mem.index.is_some() || b3 == 4;
                let md = if mem.disp == 0 && b3 != 5 {
                    0
                } else if (-128..=127).contains(&mem.disp) {
                    1
                } else {
                    2
                };
                if need_sib {
                    self.b((md << 6) | reg | 0b100);
                    let (idx, scale) = match mem.index {
                        Some((i, s)) => (i.n() & 7, s),
                        None => (0b100, 1),
                    };
                    let ss = match scale {
                        1 => 0,
                        2 => 1,
                        4 => 2,
                        8 => 3,
                        _ => panic!("bad scale"),
                    };
                    self.b((ss << 6) | (idx << 3) | b3);
                } else {
                    self.b((md << 6) | reg | b3);
                }
                match md {
                    1 => self.b(mem.disp as i8 as u8),
                    2 => self.d32(mem.disp),
                    _ => {}
                }
            }
        }
    }

    fn op_rr(&mut self, w: bool, op: &[u8], reg: u8, rm: u8) {
        self.rex(w, reg, 0, rm, false);
        self.code.extend_from_slice(op);
        self.b(0xC0 | ((reg & 7) << 3) | (rm & 7));
    }

    fn op_rm(&mut self, w: bool, op: &[u8], reg: u8, mem: Mem, imm_after: u32) {
        self.rex_mem(w, reg, &mem, false);
        self.code.extend_from_slice(op);
        self.modrm_mem(reg, mem, imm_after);
    }

    // ---- moves ----

    pub fn mov(&mut self, dst: R, src: R) {
        if dst != src {
            self.op_rr(true, &[0x89], src.n(), dst.n());
        }
    }
    pub fn mov32(&mut self, dst: R, src: R) {
        self.op_rr(false, &[0x89], src.n(), dst.n());
    }
    pub fn load(&mut self, dst: R, mem: Mem) {
        self.op_rm(true, &[0x8B], dst.n(), mem, 0);
    }
    pub fn load32(&mut self, dst: R, mem: Mem) {
        self.op_rm(false, &[0x8B], dst.n(), mem, 0);
    }
    pub fn load_u8(&mut self, dst: R, mem: Mem) {
        self.op_rm(false, &[0x0F, 0xB6], dst.n(), mem, 0);
    }
    pub fn load_u16(&mut self, dst: R, mem: Mem) {
        self.op_rm(false, &[0x0F, 0xB7], dst.n(), mem, 0);
    }
    pub fn store(&mut self, mem: Mem, src: R) {
        self.op_rm(true, &[0x89], src.n(), mem, 0);
    }
    pub fn store32(&mut self, mem: Mem, src: R) {
        self.op_rm(false, &[0x89], src.n(), mem, 0);
    }
    pub fn store16(&mut self, mem: Mem, src: R) {
        self.b(0x66);
        self.op_rm(false, &[0x89], src.n(), mem, 0);
    }
    pub fn store8(&mut self, mem: Mem, src: R) {
        // sil/dil etc. need a REX prefix to be addressable as bytes
        let force = matches!(src, Rsp | Rbp | Rsi | Rdi);
        self.rex_mem(false, src.n(), &mem, force);
        self.b(0x88);
        self.modrm_mem(src.n(), mem, 0);
    }
    pub fn store_imm(&mut self, mem: Mem, imm: i32) {
        self.op_rm(true, &[0xC7], 0, mem, 4);
        self.d32(imm);
    }
    pub fn store8_imm(&mut self, mem: Mem, imm: u8) {
        self.op_rm(false, &[0xC6], 0, mem, 1);
        self.b(imm);
    }
    pub fn movi(&mut self, dst: R, imm: i64) {
        if imm == 0 {
            self.op_rr(false, &[0x31], dst.n(), dst.n());
        } else if imm > 0 && imm <= u32::MAX as i64 {
            self.rex(false, 0, 0, dst.n(), false);
            self.b(0xB8 + (dst.n() & 7));
            self.d32(imm as u32 as i32);
        } else if imm >= i32::MIN as i64 && imm <= i32::MAX as i64 {
            self.op_rr(true, &[0xC7], 0, dst.n());
            self.d32(imm as i32);
        } else {
            self.rex(true, 0, 0, dst.n(), false);
            self.b(0xB8 + (dst.n() & 7));
            self.code.extend_from_slice(&imm.to_le_bytes());
        }
    }
    pub fn lea(&mut self, dst: R, mem: Mem) {
        self.op_rm(true, &[0x8D], dst.n(), mem, 0);
    }
    pub fn movsx16(&mut self, dst: R, src: R) {
        self.op_rr(true, &[0x0F, 0xBF], dst.n(), src.n());
    }
    pub fn movsxd(&mut self, dst: R, src: R) {
        self.op_rr(true, &[0x63], dst.n(), src.n());
    }
    pub fn movsxd_m(&mut self, dst: R, mem: Mem) {
        self.op_rm(true, &[0x63], dst.n(), mem, 0);
    }
    pub fn movzx8(&mut self, dst: R, src: R) {
        let force = matches!(src, Rsp | Rbp | Rsi | Rdi);
        self.rex(false, dst.n(), 0, src.n(), force);
        self.code.extend_from_slice(&[0x0F, 0xB6]);
        self.b(0xC0 | ((dst.n() & 7) << 3) | (src.n() & 7));
    }
    pub fn movzx16(&mut self, dst: R, src: R) {
        self.op_rr(false, &[0x0F, 0xB7], dst.n(), src.n());
    }

    // ---- arithmetic ----

    pub fn alu(&mut self, op: Alu, dst: R, src: R) {
        self.op_rr(true, &[(op as u8) * 8 + 1], src.n(), dst.n());
    }
    pub fn alu32(&mut self, op: Alu, dst: R, src: R) {
        self.op_rr(false, &[(op as u8) * 8 + 1], src.n(), dst.n());
    }
    pub fn alu_m(&mut self, op: Alu, dst: R, mem: Mem) {
        self.op_rm(true, &[(op as u8) * 8 + 3], dst.n(), mem, 0);
    }
    pub fn alu_m32(&mut self, op: Alu, dst: R, mem: Mem) {
        self.op_rm(false, &[(op as u8) * 8 + 3], dst.n(), mem, 0);
    }
    pub fn alu_mr(&mut self, op: Alu, mem: Mem, src: R) {
        self.op_rm(true, &[(op as u8) * 8 + 1], src.n(), mem, 0);
    }
    pub fn alui(&mut self, op: Alu, dst: R, imm: i32) {
        if (-128..=127).contains(&imm) {
            self.op_rr(true, &[0x83], op as u8, dst.n());
            self.b(imm as i8 as u8);
        } else {
            self.op_rr(true, &[0x81], op as u8, dst.n());
            self.d32(imm);
        }
    }
    pub fn alui32(&mut self, op: Alu, dst: R, imm: i32) {
        if (-128..=127).contains(&imm) {
            self.op_rr(false, &[0x83], op as u8, dst.n());
            self.b(imm as i8 as u8);
        } else {
            self.op_rr(false, &[0x81], op as u8, dst.n());
            self.d32(imm);
        }
    }
    pub fn alui_m(&mut self, op: Alu, mem: Mem, imm: i32) {
        if (-128..=127).contains(&imm) {
            self.op_rm(true, &[0x83], op as u8, mem, 1);
            self.b(imm as i8 as u8);
        } else {
            self.op_rm(true, &[0x81], op as u8, mem, 4);
            self.d32(imm);
        }
    }
    pub fn cmp8_mi(&mut self, mem: Mem, imm: u8) {
        self.op_rm(false, &[0x80], 7, mem, 1);
        self.b(imm);
    }
    pub fn test(&mut self, a: R, b: R) {
        self.op_rr(true, &[0x85], b.n(), a.n());
    }
    pub fn test32(&mut self, a: R, b: R) {
        self.op_rr(false, &[0x85], b.n(), a.n());
    }
    /// test r, imm: a mask that fits a byte tests the low byte
    pub fn test_i(&mut self, r: R, imm: i32) {
        if (0..=255).contains(&imm) {
            // sil/dil/spl/bpl need a REX prefix (without one they're ah..bh)
            self.rex(false, 0, 0, r.n(), (4..8).contains(&r.n()));
            self.code.extend_from_slice(&[0xF6, 0xC0 | (r.n() & 7)]);
            self.b(imm as u8);
        } else {
            self.op_rr(true, &[0xF7], 0, r.n());
            self.d32(imm);
        }
    }
    pub fn imul(&mut self, dst: R, src: R) {
        self.op_rr(true, &[0x0F, 0xAF], dst.n(), src.n());
    }
    /// dst = src * imm
    pub fn imul_i(&mut self, dst: R, src: R, imm: i32) {
        if (-128..=127).contains(&imm) {
            self.op_rr(true, &[0x6B], dst.n(), src.n());
            self.b(imm as i8 as u8);
        } else {
            self.op_rr(true, &[0x69], dst.n(), src.n());
            self.d32(imm);
        }
    }
    /// rdx:rax = rax * r (signed)
    /// edx:eax = the CPU's time stamp counter
    pub fn rdtsc(&mut self) {
        self.b(0x0F);
        self.b(0x31);
    }
    pub fn imul1(&mut self, r: R) {
        self.grp3(5, r);
    }
    fn grp3(&mut self, n: u8, r: R) {
        self.op_rr(true, &[0xF7], n, r.n());
    }
    pub fn not(&mut self, r: R) {
        self.grp3(2, r);
    }
    pub fn neg(&mut self, r: R) {
        self.grp3(3, r);
    }
    pub fn mul(&mut self, r: R) {
        self.grp3(4, r);
    }
    pub fn div(&mut self, r: R) {
        self.grp3(6, r);
    }
    pub fn idiv(&mut self, r: R) {
        self.grp3(7, r);
    }
    pub fn cdq(&mut self) {
        self.b(0x99);
    }
    pub fn idiv32(&mut self, r: R) {
        self.op_rr(false, &[0xF7], 7, r.n());
    }
    pub fn div32(&mut self, r: R) {
        self.op_rr(false, &[0xF7], 6, r.n());
    }
    pub fn cqo(&mut self) {
        self.code.extend_from_slice(&[0x48, 0x99]);
    }
    pub fn inc(&mut self, r: R) {
        self.op_rr(true, &[0xFF], 0, r.n());
    }
    pub fn dec(&mut self, r: R) {
        self.op_rr(true, &[0xFF], 1, r.n());
    }
    pub fn inc_m(&mut self, mem: Mem) {
        self.op_rm(true, &[0xFF], 0, mem, 0);
    }
    pub fn dec_m(&mut self, mem: Mem) {
        self.op_rm(true, &[0xFF], 1, mem, 0);
    }
    pub fn shl_cl(&mut self, r: R) {
        self.op_rr(true, &[0xD3], 4, r.n());
    }
    pub fn shr_cl(&mut self, r: R) {
        self.op_rr(true, &[0xD3], 5, r.n());
    }
    pub fn sar_cl(&mut self, r: R) {
        self.op_rr(true, &[0xD3], 7, r.n());
    }
    pub fn shl_i(&mut self, r: R, n: u8) {
        self.op_rr(true, &[0xC1], 4, r.n());
        self.b(n);
    }
    pub fn shr_i(&mut self, r: R, n: u8) {
        self.op_rr(true, &[0xC1], 5, r.n());
        self.b(n);
    }
    pub fn sar_i(&mut self, r: R, n: u8) {
        self.op_rr(true, &[0xC1], 7, r.n());
        self.b(n);
    }
    pub fn shr32_i(&mut self, r: R, n: u8) {
        self.op_rr(false, &[0xC1], 5, r.n());
        self.b(n);
    }
    pub fn shl32_i(&mut self, r: R, n: u8) {
        self.op_rr(false, &[0xC1], 4, r.n());
        self.b(n);
    }
    pub fn setcc(&mut self, cc: Cc, r: R) {
        let force = matches!(r, Rsp | Rbp | Rsi | Rdi);
        self.rex(false, 0, 0, r.n(), force);
        self.code.extend_from_slice(&[0x0F, 0x90 + cc as u8]);
        self.b(0xC0 | (r.n() & 7));
    }
    pub fn cmov(&mut self, cc: Cc, dst: R, src: R) {
        self.op_rr(true, &[0x0F, 0x40 + cc as u8], dst.n(), src.n());
    }

    // ---- control flow ----

    fn rel32(&mut self, t: Target) {
        let at = self.pos();
        self.d32(0);
        self.fixups.push(Fixup { at, end: at + 4, target: t, addend: 0, kind: FixKind::Rel32 });
    }
    pub fn jmp(&mut self, l: Label) {
        self.b(0xE9);
        self.rel32(Target::Label(l));
    }
    /// n bytes of NOPs, in as few instructions as possible.
    pub fn nops(&mut self, mut n: u32) {
        const NOPS: [&[u8]; 9] = [
            &[0x90],
            &[0x66, 0x90],
            &[0x0F, 0x1F, 0x00],
            &[0x0F, 0x1F, 0x40, 0x00],
            &[0x0F, 0x1F, 0x44, 0x00, 0x00],
            &[0x66, 0x0F, 0x1F, 0x44, 0x00, 0x00],
            &[0x0F, 0x1F, 0x80, 0x00, 0x00, 0x00, 0x00],
            &[0x0F, 0x1F, 0x84, 0x00, 0x00, 0x00, 0x00, 0x00],
            &[0x66, 0x0F, 0x1F, 0x84, 0x00, 0x00, 0x00, 0x00, 0x00],
        ];
        while n > 0 {
            let k = n.min(9);
            self.code.extend_from_slice(NOPS[k as usize - 1]);
            n -= k;
        }
    }
    pub fn jcc(&mut self, cc: Cc, l: Label) {
        self.code.extend_from_slice(&[0x0F, 0x80 + cc as u8]);
        self.rel32(Target::Label(l));
    }
    pub fn call(&mut self, l: Label) {
        self.b(0xE8);
        self.rel32(Target::Label(l));
    }
    pub fn call_import(&mut self, name: &'static str) {
        let t = self.import(name);
        self.code.extend_from_slice(&[0xFF, 0x15]);
        self.rel32(t);
    }
    pub fn jmp_r(&mut self, r: R) {
        self.op_rr(false, &[0xFF], 4, r.n());
    }
    pub fn call_r(&mut self, r: R) {
        self.op_rr(false, &[0xFF], 2, r.n());
    }
    // ---------- SSE (doubles) ----------

    fn sse(&mut self, prefix: u8, w: bool, op: u8, reg: u8, rm: u8) {
        self.b(prefix);
        self.rex(w, reg, 0, rm, false);
        self.code.extend_from_slice(&[0x0F, op]);
        self.b(0xC0 | ((reg & 7) << 3) | (rm & 7));
    }
    /// xmm = the bits in r
    pub fn movq_xr(&mut self, x: X, r: R) {
        self.sse(0x66, true, 0x6E, x as u8, r.n());
    }
    /// r = the bits in xmm
    pub fn movq_rx(&mut self, r: R, x: X) {
        self.sse(0x66, true, 0x7E, x as u8, r.n());
    }
    pub fn addsd(&mut self, d: X, s: X) {
        self.sse(0xF2, false, 0x58, d as u8, s as u8);
    }
    pub fn mulsd(&mut self, d: X, s: X) {
        self.sse(0xF2, false, 0x59, d as u8, s as u8);
    }
    pub fn subsd(&mut self, d: X, s: X) {
        self.sse(0xF2, false, 0x5C, d as u8, s as u8);
    }
    pub fn divsd(&mut self, d: X, s: X) {
        self.sse(0xF2, false, 0x5E, d as u8, s as u8);
    }
    pub fn sqrtsd(&mut self, d: X, s: X) {
        self.sse(0xF2, false, 0x51, d as u8, s as u8);
    }
    /// Compares a with b: flags like an unsigned compare; unordered (NaN)
    /// sets ZF, PF and CF.
    pub fn ucomisd(&mut self, a: X, b: X) {
        self.sse(0x66, false, 0x2E, a as u8, b as u8);
    }
    /// two doubles: movupd load and store, and lane-by-lane arithmetic
    pub fn movupd_load(&mut self, x: X, mem: Mem) {
        self.sse_m(0x66, 0x10, x as u8, mem);
    }
    pub fn movupd_store(&mut self, mem: Mem, x: X) {
        self.sse_m(0x66, 0x11, x as u8, mem);
    }
    /// op: 0x58 add, 0x59 mul, 0x5C sub, 0x5E div
    pub fn pd(&mut self, op: u8, d: X, s: X) {
        self.sse(0x66, false, op, d as u8, s as u8);
    }
    /// both lanes = the low double of s (SSE3)
    pub fn movddup(&mut self, d: X, s: X) {
        self.sse(0xF2, false, 0x12, d as u8, s as u8);
    }
    pub fn movddup_m(&mut self, d: X, mem: Mem) {
        self.sse_m(0xF2, 0x12, d as u8, mem);
    }
    pub fn ucomisd_m(&mut self, a: X, mem: Mem) {
        self.sse_m(0x66, 0x2E, a as u8, mem);
    }
    /// xmm = the signed 64-bit number in r. It's cleared first: cvtsi2sd
    /// keeps the register's upper half, so it would otherwise wait for
    /// whatever wrote that register last (a slow division, say).
    pub fn cvtsi2sd(&mut self, x: X, r: R) {
        self.xorps(x, x);
        self.sse(0xF2, true, 0x2A, x as u8, r.n());
    }
    /// d = d ^ s (all 128 bits); xorps x, x makes x 0.0
    pub fn xorps(&mut self, d: X, s: X) {
        self.rex(false, d as u8, 0, s as u8, false);
        self.code.extend_from_slice(&[0x0F, 0x57, 0xC0 | (((d as u8) & 7) << 3) | ((s as u8) & 7)]);
    }
    /// d = s (the whole register: no wait on d's old upper half)
    pub fn movaps(&mut self, d: X, s: X) {
        if d != s {
            self.rex(false, d as u8, 0, s as u8, false);
            self.code.extend_from_slice(&[0x0F, 0x28, 0xC0 | (((d as u8) & 7) << 3) | ((s as u8) & 7)]);
        }
    }
    /// An SSE instruction with a memory operand: prefix, REX, 0F op, ModRM.
    fn sse_m(&mut self, prefix: u8, op: u8, reg: u8, mem: Mem) {
        self.b(prefix);
        self.rex_mem(false, reg, &mem, false);
        self.code.extend_from_slice(&[0x0F, op]);
        self.modrm_mem(reg, mem, 0);
    }
    /// x = the double at mem
    pub fn movsd_load(&mut self, x: X, mem: Mem) {
        self.sse_m(0xF2, 0x10, x as u8, mem);
    }
    /// the double at mem = x
    pub fn movsd_store(&mut self, mem: Mem, x: X) {
        self.sse_m(0xF2, 0x11, x as u8, mem);
    }
    /// two 64-bit lanes: d += s
    pub fn paddq(&mut self, d: X, s: X) {
        self.sse(0x66, false, 0xD4, d as u8, s as u8);
    }
    pub fn pxor(&mut self, d: X, s: X) {
        self.sse(0x66, false, 0xEF, d as u8, s as u8);
    }
    /// d = s's 32-bit lanes picked by imm (2 bits each)
    pub fn pshufd(&mut self, d: X, s: X, imm: u8) {
        self.sse(0x66, false, 0x70, d as u8, s as u8);
        self.b(imm);
    }
    /// x = the 16 bytes at mem (no alignment needed)
    pub fn movdqu_load(&mut self, x: X, mem: Mem) {
        self.sse_m(0xF3, 0x6F, x as u8, mem);
    }
    /// x = two whole numbers of w bytes at mem, widened to two 64-bit
    /// lanes, signed or not (SSE4.1 pmovsx / pmovzx)
    pub fn pmov_x(&mut self, x: X, mem: Mem, w: u8, signed: bool) {
        let op = match (w, signed) {
            (1, true) => 0x22,
            (2, true) => 0x24,
            (4, true) => 0x25,
            (1, false) => 0x32,
            (2, false) => 0x34,
            _ => 0x35,
        };
        self.b(0x66);
        self.rex_mem(false, x as u8, &mem, false);
        self.code.extend_from_slice(&[0x0F, 0x38, op]);
        self.modrm_mem(x as u8, mem, 0);
    }
    pub fn addsd_m(&mut self, d: X, mem: Mem) {
        self.sse_m(0xF2, 0x58, d as u8, mem);
    }
    pub fn mulsd_m(&mut self, d: X, mem: Mem) {
        self.sse_m(0xF2, 0x59, d as u8, mem);
    }
    pub fn subsd_m(&mut self, d: X, mem: Mem) {
        self.sse_m(0xF2, 0x5C, d as u8, mem);
    }
    pub fn divsd_m(&mut self, d: X, mem: Mem) {
        self.sse_m(0xF2, 0x5E, d as u8, mem);
    }
    /// r = xmm cut toward zero (0x8000... if it doesn't fit)
    pub fn cvttsd2si(&mut self, r: R, x: X) {
        self.sse(0xF2, true, 0x2C, r.n(), x as u8);
    }

    // ---------- x87 (only for the exact remainder of doubles) ----------

    pub fn fld_m64(&mut self, mem: Mem) {
        self.op_rm(false, &[0xDD], 0, mem, 0);
    }
    pub fn fstp_m64(&mut self, mem: Mem) {
        self.op_rm(false, &[0xDD], 3, mem, 0);
    }
    /// st0 = partial remainder of st0 / st1 (C2 set: not done yet)
    pub fn fprem(&mut self) {
        self.code.extend_from_slice(&[0xD9, 0xF8]);
    }
    pub fn fnstsw_ax(&mut self) {
        self.code.extend_from_slice(&[0xDF, 0xE0]);
    }
    /// st1 = st0, pop
    pub fn fstp_st1(&mut self) {
        self.code.extend_from_slice(&[0xDD, 0xD9]);
    }
    /// A two-byte x87 instruction with no operands (fsin = D9 FE, ...).
    pub fn x87(&mut self, a: u8, b: u8) {
        self.code.extend_from_slice(&[a, b]);
    }
    /// st0 *= the double at mem
    pub fn fmul_m64(&mut self, mem: Mem) {
        self.op_rm(false, &[0xDC], 1, mem, 0);
    }
    /// push the 64-bit whole number at mem (exactly)
    pub fn fild_m64(&mut self, mem: Mem) {
        self.op_rm(false, &[0xDF], 5, mem, 0);
    }
    /// mem = st0 rounded to a 64-bit whole number, pop
    pub fn fistp_m64(&mut self, mem: Mem) {
        self.op_rm(false, &[0xDF], 7, mem, 0);
    }
    pub fn fnstcw(&mut self, mem: Mem) {
        self.op_rm(false, &[0xD9], 7, mem, 0);
    }
    pub fn fldcw(&mut self, mem: Mem) {
        self.op_rm(false, &[0xD9], 5, mem, 0);
    }

    /// Copy backwards with rep movsb (set the direction flag).
    pub fn std(&mut self) {
        self.code.push(0xFD);
    }
    pub fn cld(&mut self) {
        self.code.push(0xFC);
    }
    /// r = fs:[0]: on Linux a thread's own block starts with a pointer to
    /// itself, and fs points there (threads in Corfli programs).
    pub fn load_fs0(&mut self, r: R) {
        self.b(0x64);
        self.rex(true, r.n(), 0, 0, false);
        self.code.extend_from_slice(&[0x8B, ((r.n() & 7) << 3) | 0b100, 0x25]);
        self.d32(0);
    }
    /// r = gs:[disp] (absolute). The Windows PEB is at gs:[0x60].
    pub fn load_gs(&mut self, r: R, disp: i32) {
        self.b(0x65);
        self.rex(true, r.n(), 0, 0, false);
        self.code.extend_from_slice(&[0x8B, ((r.n() & 7) << 3) | 0b100, 0x25]);
        self.d32(disp);
    }
    /// r = gs:[0x1480 + idx*8]: on Windows the thread's TLS slot idx (one
    /// of the first 64, kept in the thread's own block of the system).
    pub fn load_gs_slot(&mut self, r: R, idx: R) {
        self.b(0x65);
        self.rex(true, r.n(), idx.n(), 0, false);
        self.code.extend_from_slice(&[0x8B, ((r.n() & 7) << 3) | 0b100, 0b11_000_101 | ((idx.n() & 7) << 3)]);
        self.d32(0x1480);
    }
    /// Spin-wait hint for the CPU.
    /// swap r and the 8 bytes at mem (atomic: xchg locks by itself)
    pub fn xchg_m(&mut self, r: R, mem: Mem) {
        self.op_rm(true, &[0x87], r.n(), mem, 0);
    }
    pub fn pause(&mut self) {
        self.code.extend_from_slice(&[0xF3, 0x90]);
    }
    pub fn ret(&mut self) {
        self.b(0xC3);
    }
    pub fn push(&mut self, r: R) {
        self.rex(false, 0, 0, r.n(), false);
        self.b(0x50 + (r.n() & 7));
    }
    pub fn pop(&mut self, r: R) {
        self.rex(false, 0, 0, r.n(), false);
        self.b(0x58 + (r.n() & 7));
    }
    pub fn cpuid(&mut self) {
        self.code.extend_from_slice(&[0x0F, 0xA2]);
    }
    pub fn syscall(&mut self) {
        self.code.extend_from_slice(&[0x0F, 0x05]);
    }
    pub fn rep_movsb(&mut self) {
        self.code.extend_from_slice(&[0xF3, 0xA4]);
    }
    pub fn rep_stosb(&mut self) {
        self.code.extend_from_slice(&[0xF3, 0xAA]);
    }
    pub fn repe_cmpsb(&mut self) {
        self.code.extend_from_slice(&[0xF3, 0xA6]);
    }
    pub fn repne_scasb(&mut self) {
        self.code.extend_from_slice(&[0xF2, 0xAE]);
    }
    /// dst = index of the highest set bit of src
    pub fn bsr(&mut self, dst: R, src: R) {
        self.op_rr(true, &[0x0F, 0xBD], dst.n(), src.n());
    }
    pub fn push_i(&mut self, imm: i32) {
        if (-128..=127).contains(&imm) {
            self.b(0x6A);
            self.b(imm as i8 as u8);
        } else {
            self.b(0x68);
            self.d32(imm);
        }
    }
    /// mov dword [mem], imm32
    pub fn store32_imm(&mut self, mem: Mem, imm: i32) {
        self.op_rm(false, &[0xC7], 0, mem, 4);
        self.d32(imm);
    }
    /// A 32-bit jump-table entry: target minus `base`.
    pub fn table_entry(&mut self, target: Label, base: Label) {
        let at = self.pos();
        self.d32(0);
        self.fixups.push(Fixup { at, end: at, target: Target::Label(target), addend: 0, kind: FixKind::Table(base) });
    }
    /// sub rsp, imm32 that can be patched once the frame size is known.
    pub fn sub_rsp_patchable(&mut self) -> u32 {
        self.code.extend_from_slice(&[0x48, 0x81, 0xEC]);
        let at = self.pos();
        self.d32(0);
        at
    }
    pub fn patch32(&mut self, at: u32, v: i32) {
        self.code[at as usize..at as usize + 4].copy_from_slice(&v.to_le_bytes());
    }

    pub fn label_pos(&self, l: Label) -> u32 {
        self.labels[l.0 as usize].unwrap_or_else(|| panic!("unbound label {}", l.0))
    }

    /// Resolves every fixup. `data_off`/`iat_off`/`bss_off` are offsets from
    /// the start of the code in the loaded image.
    /// Resolves every fixup; `iat` is where each import's address slot is.
    pub fn finish(&mut self, data_off: u32, iat: &[u32], bss_off: u32) {
        for f in self.fixups.clone() {
            let target = match f.target {
                Target::Label(l) => self.label_pos(l) as i64,
                Target::Data(o) => (data_off + o) as i64,
                Target::Import(i) => iat[i as usize] as i64,
                Target::Bss(o) => (bss_off + o) as i64,
            } + f.addend as i64;
            match f.kind {
                FixKind::Rel32 => {
                    let rel = target - f.end as i64;
                    self.patch32(f.at, rel as i32);
                }
                FixKind::Table(base) => {
                    let b = self.labels[base.0 as usize].unwrap() as i64;
                    self.patch32(f.at, (target - b) as i32);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(f: impl Fn(&mut Asm)) -> Vec<u8> {
        let mut a = Asm::new();
        f(&mut a);
        a.code
    }

    #[test]
    fn thread_block_loads() {
        assert_eq!(bytes(|a| a.load_fs0(Rdx)), [0x64, 0x48, 0x8B, 0x14, 0x25, 0, 0, 0, 0]);
        assert_eq!(bytes(|a| a.load_fs0(R11)), [0x64, 0x4C, 0x8B, 0x1C, 0x25, 0, 0, 0, 0]);
        assert_eq!(bytes(|a| a.load_gs_slot(Rax, Rcx)), [0x65, 0x48, 0x8B, 0x04, 0xCD, 0x80, 0x14, 0, 0]);
        assert_eq!(bytes(|a| a.load_gs_slot(R11, R11)), [0x65, 0x4E, 0x8B, 0x1C, 0xDD, 0x80, 0x14, 0, 0]);
    }
}
