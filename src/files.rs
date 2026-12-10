// Files: reading and writing whole files, linked in only when used.
//
// Errors come back as a negative kind that the caller turns into a runtime
// error at the line of the call:
//   -1 no such file (or folder on the way), -2 no permission,
//   -3 it's a folder, -4 anything else.

use crate::codegen::{Gen, Os, Rt};
use crate::ir::FileOp;
use crate::x86::*;

/// Bytes read from a file at a time.
const CHUNK: i64 = 65536;

/// The message for error kind `k` (1..=3, 0 for any other).
pub(crate) fn file_error(op: FileOp, k: i64) -> String {
    let why = match k {
        0 => return format!("can't {} the file", op.verb()),
        1 if matches!(op, FileOp::Write | FileOp::Append) => "the folder it goes in doesn't exist",
        1 => "there's no such file",
        2 => "no permission",
        _ => "it's a folder",
    };
    format!("can't {} the file: {}", op.verb(), why)
}

impl<'a> Gen<'a> {
    pub(crate) fn emit_file_rt(&mut self, r: Rt) {
        match r {
            Rt::FilePath => self.rt_file_path(),
            Rt::FileOpen => self.rt_file_open(),
            Rt::FileErr => self.rt_file_err(),
            Rt::FileRead => self.rt_file_read(),
            Rt::FileWrite => self.rt_file_write(),
            Rt::FileExists => self.rt_file_exists(),
            Rt::FileDelete => self.rt_file_delete(),
            _ => unreachable!(),
        }
    }

    fn rt_file_path(&mut self) {
        // rdi, rsi = path -> rax = a heap copy the system can take: ends in
        // 0, and on Windows in UTF-16
        for r in [Rbx, R12, R13] {
            self.a.push(r);
        }
        self.a.mov(Rbx, Rdi);
        self.a.mov(R12, Rsi);
        match self.os {
            Os::Linux => {
                self.a.lea(Rdi, m(Rsi, 1));
                self.call_rt(Rt::Alloc);
                self.a.mov(R13, Rax);
                self.a.mov(Rdi, Rax);
                self.a.mov(Rsi, Rbx);
                self.a.mov(Rcx, R12);
                self.a.rep_movsb();
                self.a.movi(Rax, 0);
                self.a.store8(m(Rdi, 0), Rax);
            }
            Os::Windows => {
                self.a.lea(Rdi, mi(Rsi, Rsi, 1, 2));
                self.call_rt(Rt::Alloc);
                self.a.mov(R13, Rax);
                self.a.movi(Rcx, 65001);
                self.a.movi(Rdx, 0);
                self.a.mov(R8, Rbx);
                self.a.mov(R9, R12);
                self.a.lea(R10, m(R12, 1));
                self.win_call("MultiByteToWideChar", &[R13, R10]);
                self.a.mov32(Rax, Rax);
                self.a.movi(Rcx, 0);
                self.a.store16(mi(R13, Rax, 2, 0), Rcx);
            }
        }
        self.a.mov(Rax, R13);
        for r in [R13, R12, Rbx] {
            self.a.pop(r);
        }
        self.a.ret();
    }

    fn rt_file_err(&mut self) {
        // rax = the system's error (Linux: -errno, Windows: GetLastError) ->
        // rax = -kind
        let (mut ret_with, out) = (vec![], self.a.label());
        let codes: &[(i64, i64)] = match self.os {
            Os::Linux => &[(-2, -1), (-20, -1), (-13, -2), (-1, -2), (-30, -2), (-21, -3)],
            Os::Windows => &[(2, -1), (3, -1), (5, -2)],
        };
        for &(code, kind) in codes {
            let l = self.a.label();
            self.a.alui(Alu::Cmp, Rax, code as i32);
            self.a.jcc(Cc::E, l);
            ret_with.push((l, kind));
        }
        self.a.movi(Rax, -4);
        self.a.ret();
        for (l, kind) in ret_with {
            self.a.bind(l);
            self.a.movi(Rax, kind);
            self.a.jmp(out);
        }
        self.a.bind(out);
        self.a.ret();
    }

    fn rt_file_open(&mut self) {
        // rdi, rsi = path, edx = 0 read, 1 write (new or emptied), 2 append
        // -> rax = file descriptor / handle, or -kind
        let done = self.a.label();
        self.a.push(Rbx);
        self.a.push(R12);
        self.a.mov(R12, Rdx);
        self.call_rt(Rt::FilePath);
        self.a.mov(Rbx, Rax);
        // the flags for each mode, picked without a table
        let (m1, m2, go) = (self.a.label(), self.a.label(), self.a.label());
        self.a.alui(Alu::Cmp, R12, 1);
        self.a.jcc(Cc::E, m1);
        self.a.jcc(Cc::A, m2);
        match self.os {
            Os::Linux => {
                self.a.movi(Rsi, 0);
                self.a.jmp(go);
                self.a.bind(m1);
                self.a.movi(Rsi, 0x241); // O_WRONLY | O_CREAT | O_TRUNC
                self.a.jmp(go);
                self.a.bind(m2);
                self.a.movi(Rsi, 0x441); // O_WRONLY | O_CREAT | O_APPEND
                self.a.bind(go);
                self.a.mov(Rdi, Rbx);
                self.a.movi(Rdx, 0o644);
                let again = self.a.here();
                self.sys(2);
                self.a.alui(Alu::Cmp, Rax, -4);
                self.a.jcc(Cc::E, again);
                self.a.push(Rax);
                self.a.mov(Rdi, Rbx);
                self.call_rt(Rt::Free);
                self.a.pop(Rax);
                self.a.test(Rax, Rax);
                self.a.jcc(Cc::Ns, done);
            }
            Os::Windows => {
                // GENERIC_READ + OPEN_EXISTING, GENERIC_WRITE + CREATE_ALWAYS,
                // FILE_APPEND_DATA + OPEN_ALWAYS
                self.a.movi(Rdx, 0x8000_0000);
                self.a.movi(R10, 3);
                self.a.jmp(go);
                self.a.bind(m1);
                self.a.movi(Rdx, 0x4000_0000);
                self.a.movi(R10, 2);
                self.a.jmp(go);
                self.a.bind(m2);
                self.a.movi(Rdx, 4);
                self.a.movi(R10, 4);
                self.a.bind(go);
                self.a.mov(Rcx, Rbx);
                self.a.movi(R8, 3);
                self.a.movi(R9, 0);
                self.a.movi(R11, 0x80);
                self.a.movi(Rax, 0);
                self.win_call("CreateFileW", &[R10, R11, Rax]);
                self.a.push(Rax);
                self.a.mov(Rdi, Rbx);
                self.call_rt(Rt::Free);
                self.a.pop(Rax);
                self.a.alui(Alu::Cmp, Rax, -1);
                self.a.jcc(Cc::Ne, done);
                self.win_call("GetLastError", &[]);
                self.a.mov32(Rax, Rax);
            }
        }
        self.call_rt(Rt::FileErr);
        self.a.bind(done);
        self.a.pop(R12);
        self.a.pop(Rbx);
        self.a.ret();
    }

    /// Closes the file whose descriptor / handle is in rbx.
    fn close_rbx(&mut self) {
        match self.os {
            Os::Linux => {
                self.a.mov(Rdi, Rbx);
                self.sys(3);
            }
            Os::Windows => {
                self.a.mov(Rcx, Rbx);
                self.win_call("CloseHandle", &[]);
            }
        }
    }

    fn rt_file_read(&mut self) {
        // rdi, rsi = path -> rax, rdx = what the file holds (a heap string),
        // or rax = 0, rdx = -kind. Frame: [0] the string so far (a builder),
        // [24] the chunk being read (on the heap: threads read files at
        // once), [32] how much ReadFile read
        let buf = m(Rsp, 24);
        let (top, eof, fail, out) = (self.a.label(), self.a.label(), self.a.label(), self.a.label());
        self.a.push(Rbx);
        self.a.push(R12);
        self.a.alui(Alu::Sub, Rsp, 40);
        self.a.movi(Rax, 0);
        for k in 0..3 {
            self.a.store(m(Rsp, 8 * k), Rax);
        }
        self.a.movi(Rdx, 0);
        self.call_rt(Rt::FileOpen);
        self.a.mov(Rdx, Rax);
        self.a.movi(Rax, 0);
        self.a.test(Rdx, Rdx);
        self.a.jcc(Cc::S, out);
        self.a.mov(Rbx, Rdx);
        self.a.movi(Rdi, CHUNK);
        self.call_rt(Rt::Alloc);
        self.a.store(buf, Rax);
        self.a.bind(top);
        match self.os {
            Os::Linux => {
                self.a.mov(Rdi, Rbx);
                self.a.load(Rsi, buf);
                self.a.movi(Rdx, CHUNK);
                self.sys(0);
                self.a.alui(Alu::Cmp, Rax, -4);
                self.a.jcc(Cc::E, top);
                self.a.test(Rax, Rax);
                self.a.jcc(Cc::S, fail);
            }
            Os::Windows => {
                let nread = m(Rsp, 32);
                let ok = self.a.label();
                self.a.mov(Rcx, Rbx);
                self.a.load(Rdx, buf);
                self.a.movi(R8, CHUNK);
                self.a.lea(R9, nread);
                self.a.movi(R10, 0);
                self.win_call("ReadFile", &[R10]);
                self.a.test32(Rax, Rax);
                self.a.jcc(Cc::Ne, ok);
                self.win_call("GetLastError", &[]);
                self.a.mov32(Rax, Rax);
                self.a.jmp(fail);
                self.a.bind(ok);
                self.a.load32(Rax, nread);
            }
        }
        self.a.test(Rax, Rax);
        self.a.jcc(Cc::E, eof);
        self.a.lea(Rdi, m(Rsp, 0));
        self.a.load(Rsi, buf);
        self.a.mov(Rdx, Rax);
        self.call_rt(Rt::SbAppend);
        self.a.jmp(top);
        // a read failed: Linux says EISDIR here for a folder
        self.a.bind(fail);
        self.call_rt(Rt::FileErr);
        self.a.mov(R12, Rax);
        self.close_rbx();
        self.a.load(Rdi, buf);
        self.call_rt(Rt::Free);
        self.a.load(Rdi, m(Rsp, 0));
        self.call_rt(Rt::Free);
        self.a.movi(Rax, 0);
        self.a.mov(Rdx, R12);
        self.a.jmp(out);
        self.a.bind(eof);
        self.close_rbx();
        self.a.load(Rdi, buf);
        self.call_rt(Rt::Free);
        self.a.lea(Rdi, m(Rsp, 0));
        self.call_rt(Rt::SbFinish);
        self.a.bind(out);
        self.a.alui(Alu::Add, Rsp, 40);
        self.a.pop(R12);
        self.a.pop(Rbx);
        self.a.ret();
    }

    fn rt_file_write(&mut self) {
        // rdi, rsi = path, rdx, rcx = text, r8 = 1 write (new or emptied), 2
        // append -> rax = 0, or -kind
        let (top, done, fail, out) = (self.a.label(), self.a.label(), self.a.label(), self.a.label());
        // (frame: [0] how much WriteFile wrote)
        for r in [Rbx, R12, R13] {
            self.a.push(r);
        }
        self.a.alui(Alu::Sub, Rsp, 16);
        self.a.mov(R12, Rdx);
        self.a.mov(R13, Rcx);
        self.a.mov(Rdx, R8);
        self.call_rt(Rt::FileOpen);
        self.a.test(Rax, Rax);
        self.a.jcc(Cc::S, out);
        self.a.mov(Rbx, Rax);
        self.a.bind(top);
        self.a.test(R13, R13);
        self.a.jcc(Cc::E, done);
        match self.os {
            Os::Linux => {
                self.a.mov(Rdi, Rbx);
                self.a.mov(Rsi, R12);
                self.a.mov(Rdx, R13);
                self.sys(1);
                self.a.alui(Alu::Cmp, Rax, -4);
                self.a.jcc(Cc::E, top);
                self.a.test(Rax, Rax);
                self.a.jcc(Cc::S, fail);
            }
            Os::Windows => {
                let written = m(Rsp, 0);
                let ok = self.a.label();
                self.a.mov(Rcx, Rbx);
                self.a.mov(Rdx, R12);
                self.a.mov(R8, R13);
                self.a.lea(R9, written);
                self.a.movi(R10, 0);
                self.win_call("WriteFile", &[R10]);
                self.a.test32(Rax, Rax);
                self.a.jcc(Cc::Ne, ok);
                self.win_call("GetLastError", &[]);
                self.a.mov32(Rax, Rax);
                self.a.jmp(fail);
                self.a.bind(ok);
                self.a.load32(Rax, written);
            }
        }
        self.a.alu(Alu::Add, R12, Rax);
        self.a.alu(Alu::Sub, R13, Rax);
        self.a.jmp(top);
        self.a.bind(fail);
        self.call_rt(Rt::FileErr);
        self.a.mov(R12, Rax);
        self.close_rbx();
        self.a.mov(Rax, R12);
        self.a.jmp(out);
        self.a.bind(done);
        self.close_rbx();
        self.a.movi(Rax, 0);
        self.a.bind(out);
        self.a.alui(Alu::Add, Rsp, 16);
        for r in [R13, R12, Rbx] {
            self.a.pop(r);
        }
        self.a.ret();
    }

    fn rt_file_exists(&mut self) {
        // rdi, rsi = path -> rax = 1 if there's a file or folder there
        self.a.push(Rbx);
        self.call_rt(Rt::FilePath);
        self.a.mov(Rbx, Rax);
        match self.os {
            Os::Linux => {
                self.a.mov(Rdi, Rax);
                self.a.movi(Rsi, 0);
                self.sys(21);
            }
            Os::Windows => {
                self.a.mov(Rcx, Rax);
                self.win_call("GetFileAttributesW", &[]);
                self.a.movsxd(Rax, Rax);
            }
        }
        self.a.push(Rax);
        self.a.mov(Rdi, Rbx);
        self.call_rt(Rt::Free);
        self.a.pop(Rcx);
        // Linux: 0 means it's there; Windows: -1 means it isn't
        let done = self.a.label();
        self.a.movi(Rax, 1);
        match self.os {
            Os::Linux => {
                self.a.test(Rcx, Rcx);
                self.a.jcc(Cc::E, done);
            }
            Os::Windows => {
                self.a.alui(Alu::Cmp, Rcx, -1);
                self.a.jcc(Cc::Ne, done);
            }
        }
        self.a.movi(Rax, 0);
        self.a.bind(done);
        self.a.pop(Rbx);
        self.a.ret();
    }

    fn rt_file_delete(&mut self) {
        // rdi, rsi = path -> rax = 0, or -kind
        let done = self.a.label();
        self.a.push(Rbx);
        self.call_rt(Rt::FilePath);
        self.a.mov(Rbx, Rax);
        match self.os {
            Os::Linux => {
                self.a.mov(Rdi, Rax);
                self.sys(87);
            }
            Os::Windows => {
                let ok = self.a.label();
                self.a.mov(Rcx, Rax);
                self.win_call("DeleteFileW", &[]);
                self.a.test32(Rax, Rax);
                self.a.movi(Rax, 0);
                self.a.jcc(Cc::Ne, ok);
                self.win_call("GetLastError", &[]);
                self.a.mov32(Rax, Rax);
                self.a.bind(ok);
            }
        }
        self.a.push(Rax);
        self.a.mov(Rdi, Rbx);
        self.call_rt(Rt::Free);
        self.a.pop(Rax);
        self.a.test(Rax, Rax);
        self.a.jcc(Cc::E, done);
        self.call_rt(Rt::FileErr);
        self.a.bind(done);
        self.a.pop(Rbx);
        self.a.ret();
    }
}
