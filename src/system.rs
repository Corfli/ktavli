// What `unsafe` allows: talking to the operating system directly, for
// modules like gui that need more than the language gives.
//
//   sys(n, a, b, c, d, e)      Linux system call n (Windows: -38, ENOSYS)
//   win("dll.Name", a, ...)    a Windows function, up to 12 arguments
//                              (Linux: 0); "Name" alone is kernel32's
//   win_function("dll.Name")   its address (to give to Windows)
//   memory(xs)                 where a list's items are, to hand to either
//
// Every value is an int.long; addresses too.

use crate::codegen::{Gen, Os, Rt};
use crate::x86::*;

impl<'a> Gen<'a> {
    pub(crate) fn emit_system_rt(&mut self, r: Rt) {
        match r {
            Rt::Sys => match self.os {
                Os::Linux => {
                    self.a.mov(Rax, Rdi);
                    self.a.mov(Rdi, Rsi);
                    self.a.mov(Rsi, Rdx);
                    self.a.mov(Rdx, Rcx);
                    self.a.mov(R10, R8);
                    self.a.mov(R8, R9);
                    self.a.syscall();
                    self.a.ret();
                }
                Os::Windows => {
                    self.a.movi(Rax, -38);
                    self.a.ret();
                }
            },
            Rt::Win(id, n) => match self.os {
                Os::Linux => {
                    self.a.movi(Rax, 0);
                    self.a.ret();
                }
                Os::Windows => self.rt_win(crate::ir::win_name(id), n as i32),
            },
            Rt::WinFn(id) => {
                match self.os {
                    Os::Linux => self.a.movi(Rax, 0),
                    Os::Windows => {
                        let t = self.a.import(crate::ir::win_name(id));
                        self.a.load(Rax, rip(t));
                    }
                }
                self.a.ret();
            }
            Rt::Memory => {
                // rdi = list -> rax = its first item
                self.a.lea(Rax, m(Rdi, crate::lists::ITEMS));
                self.a.ret();
            }
            _ => unreachable!("not a system routine"),
        }
    }

    /// Calls a Windows function with `n` arguments given like to a Corfli
    /// function (rdi rsi rdx rcx r8 r9, then the stack), the Windows way
    /// (rcx rdx r8 r9, then the stack above 32 bytes of shadow space).
    fn rt_win(&mut self, name: &'static str, n: i32) {
        self.a.push(Rbx);
        self.a.mov(Rbx, Rsp);
        let stack = (32 + 8 * (n - 4).max(0) + 15) & !15;
        self.a.alui(Alu::And, Rsp, -16);
        self.a.alui(Alu::Sub, Rsp, stack);
        // arguments 5 and up: r8, r9, then from the caller's stack
        if n > 4 {
            self.a.store(m(Rsp, 32), R8);
        }
        if n > 5 {
            self.a.store(m(Rsp, 40), R9);
        }
        for i in 6..n {
            self.a.load(Rax, m(Rbx, 16 + 8 * (i - 6)));
            self.a.store(m(Rsp, 32 + 8 * (i - 4)), Rax);
        }
        self.a.mov(Rax, Rcx);
        self.a.mov(Rcx, Rdi);
        self.a.mov(R8, Rdx);
        self.a.mov(R9, Rax);
        self.a.mov(Rdx, Rsi);
        self.a.call_import(name);
        self.a.mov(Rsp, Rbx);
        self.a.pop(Rbx);
        self.a.ret();
    }
}
