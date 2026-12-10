// Doubles: printing them and a few conversions, in machine code, linked in
// only when used. A double travels in a general register as its 64 bits and
// visits an SSE register (xmm0-xmm2) only for a calculation.

use crate::codegen::{Gen, Rt};
use crate::x86::*;


/// pi/2 in pieces of at most 14 significant bits each (made exactly from
/// pi by Machin's formula): a whole number below 2^50 times one is exact
/// in the x87's 64 bits. What's left after them is about 7e-39.
const PI_2_PIECES: [f64; 9] = [
    1.5706787109375,
    0.00011761486530303955,
    9.918039722833782e-10,
    2.896016759734721e-13,
    5.7208605257555445e-18,
    3.2818390803041373e-22,
    1.6446172152047654e-26,
    8.474091755303838e-32,
    4.3352231658325963e-35,
];

impl<'a> Gen<'a> {
    pub(crate) fn emit_double_rt(&mut self, r: Rt) {
        match r {
            Rt::SbDouble => self.rt_sb_double(),
            Rt::FmtFixed => self.rt_fmt_fixed(),
            Rt::WaitMsF => {
                // rdi = milliseconds as a double: to nanoseconds (below 0 or
                // NaN = 0, huge = forever), then like wait(ns)
                let (zero, max) = (self.a.label(), self.a.label());
                let ns = self.rt_label(Rt::WaitNs);
                self.a.movq_xr(X0, Rdi);
                self.dconst(X1, 1e6);
                self.a.mulsd(X0, X1);
                self.dconst(X1, 0.0);
                self.a.ucomisd(X0, X1);
                self.a.jcc(Cc::Be, zero);
                self.dconst(X1, 9.2e18);
                self.a.ucomisd(X0, X1);
                self.a.jcc(Cc::Ae, max);
                self.a.cvttsd2si(Rdi, X0);
                self.a.jmp(ns);
                self.a.bind(zero);
                self.a.movi(Rdi, 0);
                self.a.jmp(ns);
                self.a.bind(max);
                self.a.movi(Rdi, i64::MAX);
                self.a.jmp(ns);
            }
            Rt::U64ToF64 => {
                // rdi = unsigned 64-bit number -> rax = the double
                let (big, done) = (self.a.label(), self.a.label());
                self.a.test(Rdi, Rdi);
                self.a.jcc(Cc::S, big);
                self.a.cvtsi2sd(X0, Rdi);
                self.a.jmp(done);
                // halve (keeping the lowest bit so it rounds right), double again
                self.a.bind(big);
                self.a.mov(Rcx, Rdi);
                self.a.shr_i(Rcx, 1);
                self.a.alui32(Alu::And, Rdi, 1);
                self.a.alu(Alu::Or, Rcx, Rdi);
                self.a.cvtsi2sd(X0, Rcx);
                self.a.addsd(X0, X0);
                self.a.bind(done);
                self.a.movq_rx(Rax, X0);
                self.a.ret();
            }
            Rt::F64ToU64 => {
                // rdi = a double from 0 to below 2^64 -> rax, cut toward zero
                let small = self.a.label();
                self.a.movq_xr(X0, Rdi);
                self.dconst(X1, 9223372036854775808.0);
                self.a.ucomisd(X0, X1);
                self.a.jcc(Cc::B, small);
                self.a.subsd(X0, X1);
                self.a.cvttsd2si(Rax, X0);
                self.a.movi(Rcx, i64::MIN);
                self.a.alu(Alu::Xor, Rax, Rcx);
                self.a.ret();
                self.a.bind(small);
                self.a.cvttsd2si(Rax, X0);
                self.a.ret();
            }
            Rt::Scale10 => self.rt_scale10(),
            Rt::FMod => {
                // rdi % rsi for doubles, exact: x87's fprem, which cuts the
                // quotient toward zero like C's fmod (the sign of x)
                self.a.alui(Alu::Sub, Rsp, 16);
                self.a.store(m(Rsp, 0), Rsi);
                self.a.store(m(Rsp, 8), Rdi);
                self.a.fld_m64(m(Rsp, 0));
                self.a.fld_m64(m(Rsp, 8));
                let again = self.a.here();
                self.a.fprem();
                self.a.fnstsw_ax();
                self.a.alui32(Alu::And, Rax, 0x400);
                self.a.jcc(Cc::Ne, again);
                self.a.fstp_st1();
                self.a.fstp_m64(m(Rsp, 0));
                self.a.load(Rax, m(Rsp, 0));
                self.a.alui(Alu::Add, Rsp, 16);
                self.a.ret();
            }
            Rt::ParseDouble => self.rt_parse_double(),
            Rt::StrIsDouble => {
                self.call_rt(Rt::ParseDouble);
                self.a.mov(Rax, Rdx);
                self.a.ret();
            }
            Rt::MSqrt => {
                self.a.movq_xr(X0, Rdi);
                self.a.sqrtsd(X0, X0);
                self.a.movq_rx(Rax, X0);
                self.a.ret();
            }
            Rt::MAbsF => {
                self.a.movi(Rax, i64::MAX);
                self.a.alu(Alu::And, Rax, Rdi);
                self.a.ret();
            }
            Rt::MAbsI => {
                // (int.long's lowest stays itself)
                self.a.mov(Rax, Rdi);
                self.a.neg(Rax);
                self.a.cmov(Cc::S, Rax, Rdi);
                self.a.ret();
            }
            Rt::MMinI | Rt::MMaxI | Rt::MMinU | Rt::MMaxU => {
                // rdi, rsi -> rax = the smaller / bigger
                let cc = match r {
                    Rt::MMinI => Cc::G,
                    Rt::MMaxI => Cc::L,
                    Rt::MMinU => Cc::A,
                    _ => Cc::B,
                };
                self.a.mov(Rax, Rdi);
                self.a.alu(Alu::Cmp, Rdi, Rsi);
                self.a.cmov(cc, Rax, Rsi);
                self.a.ret();
            }
            Rt::MMinF | Rt::MMaxF => {
                // the other one if it's smaller / bigger (a NaN stays a)
                self.a.movq_xr(X0, Rdi);
                self.a.movq_xr(X1, Rsi);
                if r == Rt::MMinF {
                    self.a.ucomisd(X0, X1);
                } else {
                    self.a.ucomisd(X1, X0);
                }
                self.a.mov(Rax, Rdi);
                self.a.cmov(Cc::A, Rax, Rsi);
                self.a.ret();
            }
            Rt::MFloor | Rt::MCeil | Rt::MRound => {
                // rdi = x -> rax; t = x cut toward zero, then one step down
                // (floor) / up (ceil) / away from zero at .5 (round)
                let (whole, have, done) = (self.a.label(), self.a.label(), self.a.label());
                self.a.movq_xr(X0, Rdi);
                self.a.movi(Rax, i64::MAX);
                self.a.alu(Alu::And, Rax, Rdi);
                // 2^52 and up (and inf, NaN) have no fraction
                self.a.movi(Rcx, 0x4330_0000_0000_0000);
                self.a.alu(Alu::Cmp, Rax, Rcx);
                self.a.jcc(Cc::Ae, whole);
                self.a.cvttsd2si(Rcx, X0);
                self.a.cvtsi2sd(X1, Rcx);
                self.a.jmp(have);
                self.a.bind(whole);
                self.a.movq_xr(X1, Rdi);
                self.a.bind(have);
                match r {
                    Rt::MFloor => {
                        self.a.ucomisd(X1, X0);
                        self.a.jcc(Cc::Be, done);
                        self.dconst(X2, 1.0);
                        self.a.subsd(X1, X2);
                    }
                    Rt::MCeil => {
                        self.a.ucomisd(X0, X1);
                        self.a.jcc(Cc::Be, done);
                        self.dconst(X2, 1.0);
                        self.a.addsd(X1, X2);
                    }
                    _ => {
                        let (up, down) = (self.a.label(), self.a.label());
                        // x - t is exact
                        self.a.subsd(X0, X1);
                        self.dconst(X2, 0.5);
                        self.a.ucomisd(X0, X2);
                        self.a.jcc(Cc::Ae, up);
                        self.dconst(X2, -0.5);
                        self.a.ucomisd(X2, X0);
                        self.a.jcc(Cc::Ae, down);
                        self.a.jmp(done);
                        self.a.bind(up);
                        self.dconst(X2, 1.0);
                        self.a.addsd(X1, X2);
                        self.a.jmp(done);
                        self.a.bind(down);
                        self.dconst(X2, 1.0);
                        self.a.subsd(X1, X2);
                    }
                }
                self.a.bind(done);
                self.a.movq_rx(Rax, X1);
                self.a.ret();
            }
            Rt::MSin | Rt::MCos | Rt::MTan => {
                // rdi = x (radians). The x87 reduces by pi with 66 bits of
                // it, which loses digits from about 10^4 on, so x is brought
                // to within pi/4 here first (Cody-Waite): k = round(x * 2/pi),
                // r = x - k * pi/2 with pi/2 in 14-bit pieces (each k * piece
                // exact in 64 bits while |k| < 2^50, about 10^15); k mod 4
                // picks the function and the sign. Up to pi/4 as it is;
                // beyond 2^50 (and inf, NaN) the x87's own way, then fprem1
                // by 2pi.
                let (plain, big, done) = (self.a.label(), self.a.label(), self.a.label());
                self.x87_in();
                self.a.mov(Rax, Rdi);
                self.a.shl_i(Rax, 1);
                self.a.shr_i(Rax, 1);
                self.a.movi(Rcx, (2f64.powi(50)).to_bits() as i64);
                self.a.alu(Alu::Cmp, Rax, Rcx);
                self.a.jcc(Cc::Ae, big);
                self.a.movi(Rcx, std::f64::consts::FRAC_PI_4.to_bits() as i64);
                self.a.alu(Alu::Cmp, Rax, Rcx);
                self.a.jcc(Cc::Be, plain);
                // k (kept as a whole number at [rsp + 16] for its quadrant)
                self.a.x87(0xD9, 0xC0); // fld st0
                self.a.movi(Rax, std::f64::consts::FRAC_2_PI.to_bits() as i64);
                self.a.store(m(Rsp, 8), Rax);
                self.a.fmul_m64(m(Rsp, 8));
                self.a.x87(0xD9, 0xFC); // frndint
                self.a.x87(0xD9, 0xC0);
                self.a.fistp_m64(m(Rsp, 16));
                // st: k, x -> k, x - k * piece, for each piece
                for piece in PI_2_PIECES {
                    self.a.x87(0xD9, 0xC0);
                    self.a.movi(Rax, piece.to_bits() as i64);
                    self.a.store(m(Rsp, 8), Rax);
                    self.a.fmul_m64(m(Rsp, 8));
                    self.a.x87(0xDE, 0xEA); // fsubp st2, st0
                }
                self.a.x87(0xDD, 0xD8); // drop k: st0 = r
                self.a.load(Rax, m(Rsp, 16));
                if r == Rt::MCos {
                    // cos x = sin(x + pi/2): a quadrant on
                    self.a.inc(Rax);
                }
                if r == Rt::MTan {
                    // tan, and in odd quadrants -1/tan
                    let even = self.a.label();
                    self.a.x87(0xD9, 0xF2); // fptan
                    self.a.x87(0xDD, 0xD8); // (its 1.0)
                    self.a.alui32(Alu::And, Rax, 1);
                    self.a.jcc(Cc::E, even);
                    self.a.x87(0xD9, 0xE8); // fld1
                    self.a.x87(0xDE, 0xF1); // fdivrp st1, st0: 1 / tan
                    self.a.x87(0xD9, 0xE0); // fchs
                    self.a.bind(even);
                } else {
                    // quadrant 0 sin r, 1 cos r, 2 -sin r, 3 -cos r
                    let (by_cos, sign) = (self.a.label(), self.a.label());
                    self.a.mov(Rcx, Rax);
                    self.a.alui32(Alu::And, Rcx, 1);
                    self.a.jcc(Cc::Ne, by_cos);
                    self.a.x87(0xD9, 0xFE); // fsin
                    self.a.jmp(sign);
                    self.a.bind(by_cos);
                    self.a.x87(0xD9, 0xFF); // fcos
                    self.a.bind(sign);
                    self.a.alui32(Alu::And, Rax, 2);
                    self.a.jcc(Cc::E, done);
                    self.a.x87(0xD9, 0xE0); // fchs
                }
                self.a.jmp(done);
                let op = match r {
                    Rt::MSin => 0xFE,
                    Rt::MCos => 0xFF,
                    _ => 0xF2,
                };
                self.a.bind(plain);
                self.a.x87(0xD9, op);
                if r == Rt::MTan {
                    self.a.x87(0xDD, 0xD8); // drop the 1.0 fptan pushes
                }
                self.a.jmp(done);
                self.a.bind(big);
                self.a.x87(0xD9, op);
                let reduced = self.a.label();
                self.x87_ok(reduced);
                self.a.x87(0xD9, 0xEB); // fldpi
                self.a.x87(0xD8, 0xC0); // fadd st0, st0: 2pi
                self.a.x87(0xD9, 0xC9); // fxch
                let again = self.a.here();
                self.a.x87(0xD9, 0xF5); // fprem1
                self.a.fnstsw_ax();
                self.a.alui32(Alu::And, Rax, 0x400);
                self.a.jcc(Cc::Ne, again);
                self.a.fstp_st1();
                self.a.x87(0xD9, op);
                self.a.bind(reduced);
                if r == Rt::MTan {
                    self.a.x87(0xDD, 0xD8);
                }
                self.a.bind(done);
                self.x87_out();
            }
            Rt::MAtan | Rt::MAtan2 => {
                // atan(x) = atan2(x, 1); fpatan = atan(st1 / st0), quadrant right
                self.x87_in();
                if r == Rt::MAtan {
                    self.a.x87(0xD9, 0xE8); // fld1
                } else {
                    self.a.fld_m64(m(Rsp, 8));
                }
                self.a.x87(0xD9, 0xF3);
                self.x87_out();
            }
            Rt::MLog | Rt::MLog2 | Rt::MLog10 => {
                // fyl2x = st1 * log2(st0)
                self.x87_in2();
                let k = match r {
                    Rt::MLog => 0xED, // ln 2
                    Rt::MLog2 => 0xE8, // 1
                    _ => 0xEC, // log10 2
                };
                self.a.x87(0xD9, k);
                self.a.fld_m64(m(Rsp, 0));
                self.a.x87(0xD9, 0xF1);
                self.x87_out();
            }
            Rt::MExp => {
                // e^x = 2^(x log2 e)
                self.x87_in2();
                self.a.x87(0xD9, 0xEA); // fldl2e
                self.a.fmul_m64(m(Rsp, 0));
                self.exp2_tail();
                self.x87_out();
            }
            Rt::MPow => self.rt_pow(),
            _ => unreachable!("not a double routine"),
        }
    }

    /// xmm = a double constant (through rax).
    fn dconst(&mut self, x: X, v: f64) {
        self.a.movi(Rax, v.to_bits() as i64);
        self.a.movq_xr(x, Rax);
    }

    /// Appends literal text to the string builder in rbx.
    fn sb_put(&mut self, s: &str) {
        self.a.mov(Rdi, Rbx);
        self.lea_lit(Rsi, s);
        self.a.movi(Rdx, s.len() as i64);
        self.call_rt(Rt::SbAppend);
    }

    /// Appends `len` (a register) digits from the buffer at rsp+8+`at`.
    fn sb_digits(&mut self, at: R, len: R) {
        self.a.lea(Rsi, mi(Rsp, at, 1, 8));
        self.a.mov(Rdx, len);
        self.a.mov(Rdi, Rbx);
        self.call_rt(Rt::SbAppend);
    }

    fn rt_sb_double(&mut self) {
        // rdi = string builder, rsi = a double's bits: adds it with up to
        // 15 significant digits (like C's %.15g), so 0.1 + 0.2 shows 0.3.
        // Plain notation from 0.00001 to below 10^15, else like 1.5e+20.
        let (done, special, zero, sci, small) = (self.a.label(), self.a.label(), self.a.label(), self.a.label(), self.a.label());
        for r in [Rbx, R12, R13, R14, R15] {
            self.a.push(r);
        }
        self.a.alui(Alu::Sub, Rsp, 32);
        self.a.mov(Rbx, Rdi);
        self.a.mov(R12, Rsi);
        // NaN and infinities
        self.a.mov(Rax, R12);
        self.a.shr_i(Rax, 52);
        self.a.alui32(Alu::And, Rax, 0x7FF);
        self.a.alui32(Alu::Cmp, Rax, 0x7FF);
        self.a.jcc(Cc::E, special);
        // zero (also -0)
        self.a.mov(Rax, R12);
        self.a.shl_i(Rax, 1);
        self.a.test(Rax, Rax);
        self.a.jcc(Cc::E, zero);
        let pos = self.a.label();
        self.a.test(R12, R12);
        self.a.jcc(Cc::Ns, pos);
        self.sb_put("-");
        self.a.bind(pos);
        self.a.movi(Rax, i64::MAX);
        self.a.alu(Alu::And, R12, Rax);
        // e = the power of ten of the first digit, guessed from the binary
        // exponent (log10(2) ~ 78913 / 2^18) and then corrected
        self.a.mov(Rax, R12);
        self.a.shr_i(Rax, 52);
        self.a.alui(Alu::Sub, Rax, 1023);
        self.a.imul_i(Rax, Rax, 78913);
        self.a.sar_i(Rax, 18);
        self.a.mov(R13, Rax);
        // m = round(x * 10^(14 - e)) has to have exactly 15 digits. The
        // product is made with 64 bits of precision and rounded once:
        // in doubles, e = 2.718281828459045 would round to ...904.5 and
        // then to the even ...904.
        let retry = self.a.here();
        let (not_big, ok) = (self.a.label(), self.a.label());
        self.a.store(m(Rsp, 24), R12);
        self.a.fld_m64(m(Rsp, 24));
        self.a.movi(Rcx, 14);
        self.a.alu(Alu::Sub, Rcx, R13);
        self.call_rt(Rt::Scale10);
        self.a.fistp_m64(m(Rsp, 24));
        self.a.load(Rax, m(Rsp, 24));
        self.a.movi(Rcx, 1_000_000_000_000_000);
        self.a.alu(Alu::Cmp, Rax, Rcx);
        self.a.jcc(Cc::L, not_big);
        self.a.inc(R13);
        self.a.jmp(retry);
        self.a.bind(not_big);
        self.a.movi(Rcx, 100_000_000_000_000);
        self.a.alu(Alu::Cmp, Rax, Rcx);
        self.a.jcc(Cc::Ge, ok);
        self.a.dec(R13);
        self.a.jmp(retry);
        self.a.bind(ok);
        // the 15 digits at rsp+8
        self.a.mov(R15, Rax);
        self.a.movi(Rcx, 14);
        let dl = self.a.here();
        self.a.mov(Rax, R15);
        self.a.movi(Rdx, 0);
        self.a.movi(R8, 10);
        self.a.div(R8);
        self.a.alui32(Alu::Add, Rdx, b'0' as i32);
        self.a.store8(mi(Rsp, Rcx, 1, 8), Rdx);
        self.a.mov(R15, Rax);
        self.a.dec(Rcx);
        self.a.jcc(Cc::Ns, dl);
        // r14 = how many of them count (no zeros at the end)
        self.a.movi(R14, 15);
        let tz = self.a.here();
        let tzd = self.a.label();
        self.a.alui(Alu::Cmp, R14, 1);
        self.a.jcc(Cc::Be, tzd);
        self.a.load_u8(Rax, mi(Rsp, R14, 1, 7));
        self.a.alui32(Alu::Cmp, Rax, b'0' as i32);
        self.a.jcc(Cc::Ne, tzd);
        self.a.dec(R14);
        self.a.jmp(tz);
        self.a.bind(tzd);
        self.a.alui(Alu::Cmp, R13, 15);
        self.a.jcc(Cc::Ge, sci);
        self.a.alui(Alu::Cmp, R13, -5);
        self.a.jcc(Cc::L, sci);
        self.a.test(R13, R13);
        self.a.jcc(Cc::S, small);
        // 1 <= x < 10^15: e + 1 digits before the point
        let (fits, pad, frac) = (self.a.label(), self.a.label(), self.a.label());
        self.a.lea(R15, m(R13, 1));
        self.a.mov(Rcx, R14);
        self.a.alu(Alu::Cmp, Rcx, R15);
        self.a.jcc(Cc::Be, fits);
        self.a.mov(Rcx, R15);
        self.a.bind(fits);
        self.a.movi(Rax, 0);
        self.sb_digits(Rax, Rcx);
        // zeros where the digits ran out
        self.a.bind(pad);
        self.a.alu(Alu::Cmp, R14, R15);
        self.a.jcc(Cc::Ae, frac);
        self.sb_put("0");
        self.a.inc(R14);
        self.a.jmp(pad);
        self.a.bind(frac);
        let no_frac = self.a.label();
        self.a.alu(Alu::Cmp, R14, R15);
        self.a.jcc(Cc::Be, no_frac);
        self.sb_put(".");
        self.a.mov(Rcx, R14);
        self.a.alu(Alu::Sub, Rcx, R15);
        self.sb_digits(R15, Rcx);
        self.a.bind(no_frac);
        self.a.jmp(done);
        // 0.00001 <= x < 1: "0." then zeros, then the digits
        self.a.bind(small);
        self.sb_put("0.");
        self.a.mov(R15, R13);
        self.a.neg(R15);
        let zl = self.a.here();
        let zd = self.a.label();
        self.a.dec(R15);
        self.a.jcc(Cc::E, zd);
        self.sb_put("0");
        self.a.jmp(zl);
        self.a.bind(zd);
        self.a.movi(Rax, 0);
        self.sb_digits(Rax, R14);
        self.a.jmp(done);
        // d.ddde+XX
        self.a.bind(sci);
        self.a.movi(Rax, 0);
        self.a.movi(Rcx, 1);
        self.sb_digits(Rax, Rcx);
        let one_digit = self.a.label();
        self.a.alui(Alu::Cmp, R14, 1);
        self.a.jcc(Cc::Be, one_digit);
        self.sb_put(".");
        self.a.movi(Rax, 1);
        self.a.lea(Rcx, m(R14, -1));
        self.sb_digits(Rax, Rcx);
        self.a.bind(one_digit);
        let (plus, two) = (self.a.label(), self.a.label());
        self.a.test(R13, R13);
        self.a.jcc(Cc::Ns, plus);
        self.sb_put("e-");
        self.a.neg(R13);
        self.a.jmp(two);
        self.a.bind(plus);
        self.sb_put("e+");
        self.a.bind(two);
        let wide = self.a.label();
        self.a.alui(Alu::Cmp, R13, 10);
        self.a.jcc(Cc::Ge, wide);
        self.sb_put("0");
        self.a.bind(wide);
        self.a.mov(Rdi, Rbx);
        self.a.mov(Rsi, R13);
        self.a.movi(Rdx, 1);
        self.call_rt(Rt::SbInt);
        self.a.jmp(done);
        self.a.bind(zero);
        self.sb_put("0");
        self.a.jmp(done);
        self.a.bind(special);
        let nan = self.a.label();
        self.a.mov(Rax, R12);
        self.a.shl_i(Rax, 12);
        self.a.test(Rax, Rax);
        self.a.jcc(Cc::Ne, nan);
        let inf = self.a.label();
        self.a.test(R12, R12);
        self.a.jcc(Cc::Ns, inf);
        self.sb_put("-");
        self.a.bind(inf);
        self.sb_put("inf");
        self.a.jmp(done);
        self.a.bind(nan);
        self.sb_put("nan");
        self.a.bind(done);
        self.a.alui(Alu::Add, Rsp, 32);
        for r in [R15, R14, R13, R12, Rbx] {
            self.a.pop(r);
        }
        self.a.ret();

    }

    fn rt_fmt_fixed(&mut self) {
        // rdi = double, rsi = decimals (0..17) -> rax, rdx = it written with
        // that many digits after the point, rounded (halves to even, like
        // C's printf); nan, inf and numbers too big for that are written
        // the usual way
        let (usual, done, pos) = (self.a.label(), self.a.label(), self.a.label());
        for r in [Rbx, R12, R13] {
            self.a.push(r);
        }
        // [0, 24) a string builder, [24, 32) scratch, [32, 56) digits
        self.a.alui(Alu::Sub, Rsp, 64);
        self.a.movi(Rax, 0);
        for k in 0..3 {
            self.a.store(m(Rsp, 8 * k), Rax);
        }
        self.a.mov(Rbx, Rdi);
        self.a.mov(R12, Rsi);
        // r13 = |x| * 10^decimals, as a whole number
        self.a.mov(Rax, Rbx);
        self.a.shl_i(Rax, 1);
        self.a.shr_i(Rax, 1);
        self.a.store(m(Rsp, 24), Rax);
        self.a.fld_m64(m(Rsp, 24));
        self.a.mov(Rcx, R12);
        self.call_rt(Rt::Scale10);
        self.a.fistp_m64(m(Rsp, 24));
        self.a.load(R13, m(Rsp, 24));
        // the x87's "can't" (also nan and inf)
        self.a.movi(Rax, i64::MIN);
        self.a.alu(Alu::Cmp, R13, Rax);
        self.a.jcc(Cc::E, usual);
        // a minus, unless it rounded to 0
        self.a.test(Rbx, Rbx);
        self.a.jcc(Cc::Ns, pos);
        self.a.test(R13, R13);
        self.a.jcc(Cc::E, pos);
        self.sb_lit(Rsp, "-");
        self.a.bind(pos);
        // rcx = 10^decimals; the whole part is r13 / rcx
        self.a.movi(Rcx, 1);
        self.a.mov(Rax, R12);
        let (pow, pow_done) = (self.a.here(), self.a.label());
        self.a.test(Rax, Rax);
        self.a.jcc(Cc::E, pow_done);
        self.a.imul_i(Rcx, Rcx, 10);
        self.a.dec(Rax);
        self.a.jmp(pow);
        self.a.bind(pow_done);
        self.a.mov(Rax, R13);
        self.a.movi(Rdx, 0);
        self.a.div(Rcx);
        self.a.mov(R13, Rdx);
        self.a.mov(Rsi, Rax);
        self.a.mov(Rdi, Rsp);
        self.a.movi(Rdx, 0);
        self.call_rt(Rt::SbInt);
        self.a.test(R12, R12);
        self.a.jcc(Cc::E, done);
        self.sb_lit(Rsp, ".");
        // the decimals, from the last one back, zeros in front included
        self.a.lea(R9, m(Rsp, 32));
        self.a.mov(Rcx, R12);
        self.a.movi(R8, 10);
        let digit = self.a.here();
        self.a.dec(Rcx);
        self.a.mov(Rax, R13);
        self.a.movi(Rdx, 0);
        self.a.div(R8);
        self.a.mov(R13, Rax);
        self.a.alui(Alu::Add, Rdx, b'0' as i32);
        self.a.store8(mi(R9, Rcx, 1, 0), Rdx);
        self.a.test(Rcx, Rcx);
        self.a.jcc(Cc::Ne, digit);
        self.a.mov(Rsi, R9);
        self.a.mov(Rdx, R12);
        self.a.mov(Rdi, Rsp);
        self.call_rt(Rt::SbAppend);
        self.a.jmp(done);
        self.a.bind(usual);
        self.a.mov(Rsi, Rbx);
        self.a.mov(Rdi, Rsp);
        self.call_rt(Rt::SbDouble);
        self.a.bind(done);
        self.a.mov(Rdi, Rsp);
        self.call_rt(Rt::SbFinish);
        self.a.alui(Alu::Add, Rsp, 64);
        for r in [R13, R12, Rbx] {
            self.a.pop(r);
        }
        self.a.ret();
    }

    fn rt_scale10(&mut self) {
        // st0 *= 10^rcx (rcx may be negative), all in 64-bit precision
        // (the precision control is set for the moment: Windows starts
        // with 53). 10^|rcx| comes from squaring: 10, 100, 10^4, ...
        // Changes rax, rcx, rdx.
        let ten = self.a.data_aligned(&10f64.to_le_bytes(), 8);
        let (pos, skip, done, apply) = (self.a.label(), self.a.label(), self.a.label(), self.a.label());
        self.a.alui(Alu::Sub, Rsp, 8);
        self.a.fnstcw(m(Rsp, 0));
        self.a.load_u16(Rax, m(Rsp, 0));
        self.a.mov(Rdx, Rax);
        self.a.alui32(Alu::Or, Rax, 0x300);
        self.a.alui32(Alu::And, Rax, !0xC00);
        self.a.store16(m(Rsp, 2), Rax);
        self.a.fldcw(m(Rsp, 2));
        self.a.mov(Rax, Rcx);
        self.a.test(Rcx, Rcx);
        self.a.jcc(Cc::Ns, pos);
        self.a.neg(Rcx);
        self.a.bind(pos);
        self.a.x87(0xD9, 0xE8); // fld1: the power
        self.a.fld_m64(rip(ten)); // the square
        let top = self.a.here();
        self.a.test(Rcx, Rcx);
        self.a.jcc(Cc::E, done);
        self.a.test32(Rcx, Rcx);
        let odd = self.a.label();
        self.a.mov(R8, Rcx);
        self.a.alui32(Alu::And, R8, 1);
        self.a.jcc(Cc::Ne, odd);
        self.a.jmp(skip);
        self.a.bind(odd);
        self.a.x87(0xDC, 0xC9); // fmul st1, st0
        self.a.bind(skip);
        self.a.x87(0xD8, 0xC8); // fmul st0, st0
        self.a.shr_i(Rcx, 1);
        self.a.jmp(top);
        self.a.bind(done);
        self.a.x87(0xDD, 0xD8); // drop the square: st0 = 10^|k|, st1 = x
        self.a.test(Rax, Rax);
        let div = self.a.label();
        self.a.jcc(Cc::S, div);
        self.a.x87(0xDE, 0xC9); // fmulp
        self.a.jmp(apply);
        self.a.bind(div);
        self.a.x87(0xDE, 0xF9); // fdivp: x / 10^|k|
        self.a.bind(apply);
        self.a.store16(m(Rsp, 2), Rdx);
        self.a.fldcw(m(Rsp, 2));
        self.a.alui(Alu::Add, Rsp, 8);
        self.a.ret();
    }

    fn rt_parse_double(&mut self) {
        // (rdi, rsi) = text -> rax = the double, rdx = 1 if it was one:
        // spaces around, a sign, digits with maybe a point, maybe e+NN.
        // Up to 18 digits count (more only move the point); the result is
        // m * 10^e, rounded right for 15 digits and exponents up to 22.
        let (fail, ok) = (self.a.label(), self.a.label());
        for r in [Rbx, R12, R13, R14, R15] {
            self.a.push(r);
        }
        self.a.mov(R12, Rdi);
        self.a.lea(R13, mi(Rdi, Rsi, 1, 0));
        let is_space = |g: &mut Self, at: Mem, yes: Label| {
            g.a.load_u8(Rax, at);
            g.a.alui32(Alu::Cmp, Rax, 32);
            g.a.jcc(Cc::E, yes);
            g.a.alui32(Alu::Sub, Rax, 9);
            g.a.alui32(Alu::Cmp, Rax, 4);
            g.a.jcc(Cc::Be, yes);
        };
        // trim
        let (f, fs, b, bs) = (self.a.here(), self.a.label(), self.a.label(), self.a.label());
        self.a.alu(Alu::Cmp, R12, R13);
        self.a.jcc(Cc::Ae, fail);
        is_space(self, m(R12, 0), fs);
        self.a.jmp(b);
        self.a.bind(fs);
        self.a.inc(R12);
        self.a.jmp(f);
        self.a.bind(b);
        is_space(self, m(R13, -1), bs);
        let trimmed = self.a.label();
        self.a.jmp(trimmed);
        self.a.bind(bs);
        self.a.dec(R13);
        self.a.jmp(b);
        self.a.bind(trimmed);
        // sign
        self.a.movi(R14, 0);
        let (digits, minus) = (self.a.label(), self.a.label());
        self.a.load_u8(Rax, m(R12, 0));
        self.a.alui32(Alu::Cmp, Rax, b'-' as i32);
        self.a.jcc(Cc::E, minus);
        self.a.alui32(Alu::Cmp, Rax, b'+' as i32);
        self.a.jcc(Cc::Ne, digits);
        self.a.inc(R12);
        self.a.jmp(digits);
        self.a.bind(minus);
        self.a.movi(R14, 1);
        self.a.inc(R12);
        self.a.bind(digits);
        // r15 = the digits as a whole number, rbx = power of ten to apply,
        // r8 = any digit seen
        self.a.movi(R15, 0);
        self.a.movi(Rbx, 0);
        self.a.movi(R8, 0);
        let digit = |g: &mut Self, frac: bool| {
            // the digits at r12 (stops at the first non-digit)
            let (top, end, room, next) = (g.a.here(), g.a.label(), g.a.label(), g.a.label());
            g.a.alu(Alu::Cmp, R12, R13);
            g.a.jcc(Cc::Ae, end);
            g.a.load_u8(Rax, m(R12, 0));
            g.a.alui32(Alu::Sub, Rax, b'0' as i32);
            g.a.alui32(Alu::Cmp, Rax, 9);
            g.a.jcc(Cc::A, end);
            g.a.movi(R8, 1);
            g.a.movi(Rcx, 100_000_000_000_000_000);
            g.a.alu(Alu::Cmp, R15, Rcx);
            g.a.jcc(Cc::B, room);
            // no room for more digits: before the point they still count
            if !frac {
                g.a.inc(Rbx);
            }
            g.a.jmp(next);
            g.a.bind(room);
            g.a.imul_i(R15, R15, 10);
            g.a.alu(Alu::Add, R15, Rax);
            if frac {
                g.a.dec(Rbx);
            }
            g.a.bind(next);
            g.a.inc(R12);
            g.a.jmp(top);
            g.a.bind(end);
        };
        digit(self, false);
        let no_point = self.a.label();
        self.a.alu(Alu::Cmp, R12, R13);
        self.a.jcc(Cc::Ae, no_point);
        self.a.load_u8(Rax, m(R12, 0));
        self.a.alui32(Alu::Cmp, Rax, b'.' as i32);
        self.a.jcc(Cc::Ne, no_point);
        self.a.inc(R12);
        digit(self, true);
        self.a.bind(no_point);
        self.a.test(R8, R8);
        self.a.jcc(Cc::E, fail);
        // e+NN
        let (no_exp, exp_digits, exp_neg, exp_done) = (self.a.label(), self.a.label(), self.a.label(), self.a.label());
        self.a.alu(Alu::Cmp, R12, R13);
        self.a.jcc(Cc::Ae, no_exp);
        self.a.load_u8(Rax, m(R12, 0));
        self.a.alui32(Alu::Or, Rax, 0x20);
        self.a.alui32(Alu::Cmp, Rax, b'e' as i32);
        self.a.jcc(Cc::Ne, no_exp);
        self.a.inc(R12);
        self.a.movi(R9, 0);
        self.a.movi(R10, 0);
        self.a.alu(Alu::Cmp, R12, R13);
        self.a.jcc(Cc::Ae, fail);
        self.a.load_u8(Rax, m(R12, 0));
        let plus = self.a.label();
        self.a.alui32(Alu::Cmp, Rax, b'+' as i32);
        self.a.jcc(Cc::E, plus);
        self.a.alui32(Alu::Cmp, Rax, b'-' as i32);
        self.a.jcc(Cc::Ne, exp_digits);
        self.a.movi(R10, 1);
        self.a.bind(plus);
        self.a.inc(R12);
        self.a.bind(exp_digits);
        // at least one digit; the exponent stops growing at 100000
        self.a.movi(R8, 0);
        let (et, ee, ecap) = (self.a.here(), self.a.label(), self.a.label());
        self.a.alu(Alu::Cmp, R12, R13);
        self.a.jcc(Cc::Ae, ee);
        self.a.load_u8(Rax, m(R12, 0));
        self.a.alui32(Alu::Sub, Rax, b'0' as i32);
        self.a.alui32(Alu::Cmp, Rax, 9);
        self.a.jcc(Cc::A, ee);
        self.a.movi(R8, 1);
        self.a.alui(Alu::Cmp, R9, 100_000);
        self.a.jcc(Cc::A, ecap);
        self.a.imul_i(R9, R9, 10);
        self.a.alu(Alu::Add, R9, Rax);
        self.a.bind(ecap);
        self.a.inc(R12);
        self.a.jmp(et);
        self.a.bind(ee);
        self.a.test(R8, R8);
        self.a.jcc(Cc::E, fail);
        self.a.test(R10, R10);
        self.a.jcc(Cc::Ne, exp_neg);
        self.a.alu(Alu::Add, Rbx, R9);
        self.a.jmp(exp_done);
        self.a.bind(exp_neg);
        self.a.alu(Alu::Sub, Rbx, R9);
        self.a.bind(exp_done);
        self.a.bind(no_exp);
        // nothing else may follow
        self.a.alu(Alu::Cmp, R12, R13);
        self.a.jcc(Cc::Ne, fail);
        // m * 10^e in 64-bit precision, rounded to a double once
        self.a.push(R15);
        self.a.fild_m64(m(Rsp, 0));
        self.a.mov(Rcx, Rbx);
        self.call_rt(Rt::Scale10);
        self.a.fstp_m64(m(Rsp, 0));
        self.a.pop(Rax);
        self.a.shl_i(R14, 63);
        self.a.alu(Alu::Or, Rax, R14);
        self.a.movi(Rdx, 1);
        self.a.jmp(ok);
        self.a.bind(fail);
        self.a.movi(Rax, 0);
        self.a.movi(Rdx, 0);
        self.a.bind(ok);
        for r in [R15, R14, R13, R12, Rbx] {
            self.a.pop(r);
        }
        self.a.ret();
    }

    // ---------- x87 helpers ----------

    /// Room for two doubles and a result: [rsp] = rdi, [rsp+8] = rsi;
    /// st0 = the first.
    fn x87_in(&mut self) {
        self.x87_in2();
        self.a.fld_m64(m(Rsp, 0));
    }

    /// Also sets the x87 to 64-bit precision until x87_out (Windows starts
    /// it at 53, which cost exp(700) its last digits).
    fn x87_in2(&mut self) {
        self.a.alui(Alu::Sub, Rsp, 32);
        self.a.store(m(Rsp, 0), Rdi);
        self.a.store(m(Rsp, 8), Rsi);
        self.a.fnstcw(m(Rsp, 24));
        self.a.load_u16(Rax, m(Rsp, 24));
        self.a.alui32(Alu::Or, Rax, 0x300);
        self.a.store16(m(Rsp, 26), Rax);
        self.a.fldcw(m(Rsp, 26));
    }

    /// rax = st0 (popped) as a double, and return.
    fn x87_out(&mut self) {
        self.a.fstp_m64(m(Rsp, 16));
        self.a.load(Rax, m(Rsp, 16));
        self.x87_leave();
    }

    /// The precision back as it was, and return (rax kept).
    fn x87_leave(&mut self) {
        self.a.fldcw(m(Rsp, 24));
        self.a.alui(Alu::Add, Rsp, 32);
        self.a.ret();
    }

    /// Jumps to `done` unless the last instruction said its argument was
    /// out of range (C2 set).
    fn x87_ok(&mut self, done: Label) {
        self.a.fnstsw_ax();
        self.a.alui32(Alu::And, Rax, 0x400);
        self.a.jcc(Cc::E, done);
    }

    /// st0 = 2^st0, keeping 80-bit precision: the whole part goes to
    /// fscale, the rest to f2xm1. 2^inf = inf, 2^-inf = 0, NaN stays.
    fn exp2_tail(&mut self) {
        let (finite, done, pos) = (self.a.label(), self.a.label(), self.a.label());
        self.a.x87(0xD9, 0xE5); // fxam
        self.a.fnstsw_ax();
        self.a.mov(Rcx, Rax);
        self.a.alui32(Alu::And, Rcx, 0x4500);
        self.a.alui32(Alu::Cmp, Rcx, 0x0500);
        self.a.jcc(Cc::Ne, finite);
        // infinite: 0 when negative
        self.a.alui32(Alu::And, Rax, 0x200);
        self.a.jcc(Cc::E, pos);
        self.a.x87(0xDD, 0xD8); // pop
        self.a.x87(0xD9, 0xEE); // fldz
        self.a.bind(pos);
        self.a.jmp(done);
        self.a.bind(finite);
        self.a.x87(0xD9, 0xC0); // fld st0
        self.a.x87(0xD9, 0xFC); // frndint: st0 = n
        self.a.x87(0xDC, 0xE9); // fsub st1, st0: st1 = t - n
        self.a.x87(0xD9, 0xC9); // fxch
        self.a.x87(0xD9, 0xF0); // f2xm1
        self.a.x87(0xD9, 0xE8); // fld1
        self.a.x87(0xDE, 0xC1); // faddp: 2^f
        self.a.x87(0xD9, 0xFD); // fscale
        self.a.fstp_st1();
        self.a.bind(done);
    }

    fn rt_pow(&mut self) {
        // rdi = x, rsi = y -> rax = x^y. y = 0 or x = 1 give 1; x = 0 gives
        // 0 (y > 0) or inf; a negative x needs a whole y (the sign follows
        // its oddness), else nan. The rest is 2^(y log2 x).
        let (one, zero_x, neg_x, general, nan, out) = (self.a.label(), self.a.label(), self.a.label(), self.a.label(), self.a.label(), self.a.label());
        self.x87_in2();
        self.a.movi(R9, 0); // flip the sign at the end?
        self.a.mov(Rax, Rsi);
        self.a.shl_i(Rax, 1);
        self.a.test(Rax, Rax);
        self.a.jcc(Cc::E, one);
        self.a.movi(Rax, 1f64.to_bits() as i64);
        self.a.alu(Alu::Cmp, Rdi, Rax);
        self.a.jcc(Cc::E, one);
        self.a.mov(Rax, Rdi);
        self.a.shl_i(Rax, 1);
        self.a.test(Rax, Rax);
        self.a.jcc(Cc::E, zero_x);
        self.a.test(Rdi, Rdi);
        self.a.jcc(Cc::S, neg_x);
        self.a.bind(general);
        self.a.fld_m64(m(Rsp, 8));
        self.a.fld_m64(m(Rsp, 0));
        self.a.x87(0xD9, 0xF1); // fyl2x: y log2 x
        self.exp2_tail();
        let keep = self.a.label();
        self.a.test(R9, R9);
        self.a.jcc(Cc::E, keep);
        self.a.x87(0xD9, 0xE0); // fchs
        self.a.bind(keep);
        self.x87_out();
        // x is negative: y has to be whole
        self.a.bind(neg_x);
        let small = self.a.label();
        let even = self.a.label();
        self.a.movi(Rax, i64::MAX);
        self.a.alu(Alu::And, Rax, Rsi);
        self.a.movi(Rcx, 0x4340_0000_0000_0000); // 2^53: past it, all are whole and even
        self.a.alu(Alu::Cmp, Rax, Rcx);
        self.a.jcc(Cc::B, small);
        // (inf too, or nan: those go the general way)
        self.a.jmp(even);
        self.a.bind(small);
        self.a.movq_xr(X0, Rsi);
        self.a.cvttsd2si(Rcx, X0);
        self.a.cvtsi2sd(X1, Rcx);
        self.a.ucomisd(X0, X1);
        self.a.jcc(Cc::Ne, nan);
        self.a.jcc(Cc::P, nan);
        self.a.alui32(Alu::And, Rcx, 1);
        self.a.mov(R9, Rcx);
        self.a.bind(even);
        self.a.movi(Rax, i64::MAX);
        self.a.alu(Alu::And, Rax, Rdi);
        self.a.store(m(Rsp, 0), Rax);
        self.a.jmp(general);
        self.a.bind(zero_x);
        let pos_y = self.a.label();
        self.a.test(Rsi, Rsi);
        self.a.jcc(Cc::Ns, pos_y);
        self.a.movi(Rax, f64::INFINITY.to_bits() as i64);
        self.a.jmp(out);
        self.a.bind(pos_y);
        self.a.movi(Rax, 0);
        self.a.jmp(out);
        self.a.bind(nan);
        self.a.movi(Rax, f64::NAN.to_bits() as i64);
        self.a.jmp(out);
        self.a.bind(one);
        self.a.movi(Rax, 1f64.to_bits() as i64);
        self.a.bind(out);
        self.x87_leave();
    }
}
