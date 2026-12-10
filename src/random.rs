// Random numbers: random(), random(a, b), seed(n) and xs.shuffle(),
// linked in only when used.
//
// splitmix64: one 64-bit state, a fixed step added each time and the sum
// mixed. Without seed(n) the state starts from the CPU's time stamp
// counter and the stack's address, so each run differs.

use crate::codegen::{Gen, Rt};
use crate::lists::{ITEMS, LEN};
use crate::x86::*;

impl<'a> Gen<'a> {
    pub(crate) fn emit_random_rt(&mut self, r: Rt) {
        match r {
            Rt::RandNext => self.rt_rand_next(),
            Rt::RandRange => self.rt_rand_range(),
            Rt::RandDouble => self.rt_rand_double(),
            Rt::RandSeed => {
                // rdi = the seed: the same seed gives the same numbers
                let state = self.rand_state();
                self.a.store(state, Rdi);
                self.a.store_imm(Mem { disp: state.disp + 8, ..state }, 1);
                self.a.ret();
            }
            Rt::ListShuffle(size) => self.rt_list_shuffle(size),
            _ => unreachable!(),
        }
    }

    /// Where random()'s state is: the program's, or with threads, the
    /// running thread's (each thread its own numbers; uses r11).
    fn rand_state(&mut self) -> Mem {
        if self.threads {
            self.thread_block(R11);
            m(R11, crate::threads::RAND)
        } else {
            self.bss("rand_state", 16)
        }
    }

    fn rt_rand_next(&mut self) {
        // -> rax = 64 random bits
        let state = self.rand_state();
        let seeded = Mem { disp: state.disp + 8, ..state };
        let go = self.a.label();
        self.a.alui_m(Alu::Cmp, seeded, 0);
        self.a.jcc(Cc::Ne, go);
        self.a.rdtsc();
        self.a.shl_i(Rdx, 32);
        self.a.alu(Alu::Or, Rax, Rdx);
        self.a.alu(Alu::Xor, Rax, Rsp);
        self.a.store(state, Rax);
        self.a.store_imm(seeded, 1);
        self.a.bind(go);
        self.a.movi(Rax, 0x9E37_79B9_7F4A_7C15u64 as i64);
        self.a.alu_mr(Alu::Add, state, Rax);
        self.a.load(Rax, state);
        for (shift, k) in [(30, 0xBF58_476D_1CE4_E5B9u64), (27, 0x94D0_49BB_1331_11EBu64)] {
            self.a.mov(Rcx, Rax);
            self.a.shr_i(Rcx, shift);
            self.a.alu(Alu::Xor, Rax, Rcx);
            self.a.movi(Rcx, k as i64);
            self.a.imul(Rax, Rcx);
        }
        self.a.mov(Rcx, Rax);
        self.a.shr_i(Rcx, 31);
        self.a.alu(Alu::Xor, Rax, Rcx);
        self.a.ret();
    }

    fn rt_rand_range(&mut self) {
        // rdi = a, rsi = b (a <= b) -> rax = a whole number from a to b,
        // each as likely (the high half of random * count)
        let all = self.a.label();
        self.a.push(Rdi);
        self.a.push(Rsi);
        self.call_rt(Rt::RandNext);
        self.a.pop(Rsi);
        self.a.pop(Rdi);
        self.a.mov(Rcx, Rsi);
        self.a.alu(Alu::Sub, Rcx, Rdi);
        self.a.inc(Rcx);
        // count 0: every 64-bit number is in range
        self.a.jcc(Cc::E, all);
        self.a.mul(Rcx);
        self.a.mov(Rax, Rdx);
        self.a.bind(all);
        self.a.alu(Alu::Add, Rax, Rdi);
        self.a.ret();
    }

    fn rt_rand_double(&mut self) {
        // -> rax = a double from 0 up to (not with) 1: 53 random bits / 2^53
        self.call_rt(Rt::RandNext);
        self.a.shr_i(Rax, 11);
        self.a.cvtsi2sd(X0, Rax);
        self.a.movi(Rax, (1.0f64 / 9007199254740992.0).to_bits() as i64);
        self.a.movq_xr(X1, Rax);
        self.a.mulsd(X0, X1);
        self.a.movq_rx(Rax, X0);
        self.a.ret();
    }

    fn rt_list_shuffle(&mut self, size: u8) {
        // rdi = list: its items in a random order, each order as likely
        // (from the last item down, each swaps with one at or before it)
        let shift = size.trailing_zeros() as u8;
        let (top, done) = (self.a.label(), self.a.label());
        self.a.push(Rbx);
        self.a.push(R12);
        self.a.mov(Rbx, Rdi);
        self.a.load(R12, m(Rbx, LEN));
        self.a.bind(top);
        self.a.alui(Alu::Cmp, R12, 1);
        self.a.jcc(Cc::Le, done);
        self.a.dec(R12);
        self.a.movi(Rdi, 0);
        self.a.mov(Rsi, R12);
        self.call_rt(Rt::RandRange);
        // swap items r12 and rax
        self.a.shl_i(Rax, shift);
        self.a.lea(Rsi, mi(Rbx, Rax, 1, ITEMS));
        self.a.mov(Rdx, R12);
        self.a.shl_i(Rdx, shift);
        self.a.lea(Rdx, mi(Rbx, Rdx, 1, ITEMS));
        for o in (0..size as i32).step_by(8) {
            let w = size.min(8);
            self.load_sized(R8, m(Rsi, o), w, false);
            self.load_sized(R9, m(Rdx, o), w, false);
            self.store_sized(m(Rsi, o), R9, w);
            self.store_sized(m(Rdx, o), R8, w);
        }
        self.a.jmp(top);
        self.a.bind(done);
        self.a.pop(R12);
        self.a.pop(Rbx);
        self.a.ret();
    }
}
