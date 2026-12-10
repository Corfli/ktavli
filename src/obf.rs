// Obfuscation for release builds (`corfli build -b1` .. `-b6`), mainly for
// crackmes -- the reverse-engineering puzzles people post on sites like
// crackmes.one for others to solve. It protects a binary the user compiled
// themselves, so the answer isn't one `strings` away. Packing, a self-checksum
// and an anti-debug check are techniques a protector shares with malware,
// because hiding a program and guarding one are the same job; none of it is
// tuned to slip past antivirus (a -b build is meant to look like the packer it
// is) or to reach anything outside the program the compiler just built.
//
// The program ships encrypted. A decryptor stub, tacked on after everything
// and made the entry point, unpacks the code and data in place and jumps to
// the real _start; x86 keeps the caches coherent, so the rewritten bytes run
// at once. On disk there's nothing to read: the strings and the instructions
// are both gone.
//
// Each level adds to the one before it:
//   1  the read-only data (a crackme's strings) is encrypted; the code is not
//   2  the code too
//   3  the full XTEA rounds, and junk bytes so nothing sits in plain padding
//   4  anti-debug: under ptrace, or with the Windows debug flag set, it quits
//   5  a second cipher layer, and a checksum of itself: a changed byte quits
//   6  the key is no longer in the file. The stub rebuilds it from a checksum
//      of the image, a reading that's zero only when no debugger is watching,
//      and a slow key-stretch tying the two together. A changed byte or an
//      attached debugger gives the wrong key, the code comes out as garbage,
//      and it crashes before running. There's no check to patch and no key to
//      read: the whole derivation has to be understood and reproduced.
//
// The cipher is XTEA in counter mode, written twice: once below, to pack, and
// once as machine code in the stub, to unpack. They have to agree to the bit,
// which is what the build-and-run tests check.

use crate::codegen::Os;
use crate::x86::*;

// XTEA round constant.
const DELTA: u32 = 0x9E37_79B9;
// FNV-1a 64-bit.
const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

// Param block: values the stub reads, patched in once the final layout and
// ciphertext are known. It is the last thing in the code (so it is never
// encrypted) and is the one region the self-checksum skips.
const P_LEN1: i32 = 0; // bytes of code to decrypt (everything before the stub)
const P_OFF2: i32 = 8; // code length = code_base -> data_base
const P_LEN2: i32 = 16; // bytes of data to decrypt
const P_STRETCH: i32 = 24; // key-stretch rounds (level 6)
const P_EXPECT: i32 = 32; // expected checksum (level 5)
const P_KEYA: i32 = 40; // 16 bytes
const P_KEYB: i32 = 56; // 16 bytes
const P_DK: i32 = 72; // 16 bytes, the key-stretch key (level 6)
const P_SALT: i32 = 88; // 32 bytes (level 6)
const P_LEN: usize = 120;

// Single-step tripwire: a gap this large between two adjacent rdtsc reads over
// the (quick) decryption means someone is stepping through it. ~1.2 s at
// 3.6 GHz: far above any scheduler hiccup, far below a human at a debugger.
const STEP_THRESHOLD: i64 = 1 << 32;

#[derive(Clone, Copy)]
struct Cfg {
    enc_code: bool,
    rounds: u32,
    layers: u8,
    anti_debug: bool,
    checksum: bool,
    derive: bool,
    stretch: u32,
    junk: bool,
    timing: bool,
}

impl Cfg {
    fn for_level(level: u8) -> Cfg {
        // base (level 1): encrypt only the data, with a light XTEA.
        let mut c = Cfg { enc_code: false, rounds: 16, layers: 1, anti_debug: false, checksum: false, derive: false, stretch: 0, junk: false, timing: false };
        if level >= 2 {
            c.enc_code = true;
        }
        if level >= 3 {
            c.rounds = 32;
            c.junk = true;
        }
        if level >= 4 {
            c.anti_debug = true;
        }
        if level >= 5 {
            c.layers = 2;
            c.checksum = true;
        }
        if level >= 6 {
            c.derive = true;
            c.stretch = 1 << 14;
            c.timing = true;
        }
        c
    }
}

pub struct Obf {
    pub level: u8,
    cfg: Cfg,
    pub stub: Label,
    params: Label,
}

/// Emits the decryptor stub at the end of the code and returns the plan.
/// `real` is the real program entry (already bound). The returned `stub` label
/// becomes the image's entry point.
pub fn emit_stub(a: &mut Asm, os: Os, level: u8, real: Label) -> Obf {
    let cfg = Cfg::for_level(level);
    let params = a.label();
    let xtea = a.label();
    let decrypt = a.label();
    // start the stub on a fresh 16-byte line.
    while a.pos() % 16 != 0 {
        a.code.push(0x90);
    }
    let stub = a.here();

    // Nothing is live at entry but rsp (kept balanced throughout), so the stub
    // uses every other register freely. Through the run it keeps:
    //   rbx = anti-debug nonce (0 when clean), r13 = image checksum,
    //   r14 = key pointer, r12 = tripwire timestamp.

    // 1. anti-debug reading -> rbx (0 = clean).
    a.movi(Rbx, 0);
    if cfg.anti_debug {
        emit_anti_debug(a, os);
        if !cfg.derive {
            // levels 4 and 5: a debugger just quits.
            let ok = a.label();
            a.test(Rbx, Rbx);
            a.jcc(Cc::E, ok);
            emit_die(a, os);
            a.bind(ok);
        }
    }

    // 2. checksum of the final (encrypted) image -> r13.
    if cfg.checksum || cfg.derive {
        emit_checksum(a, params);
        if cfg.checksum && !cfg.derive {
            // level 5: compare against the baked-in value; mismatch quits.
            let ok = a.label();
            a.load(Rax, ripd(Target::Label(params), P_EXPECT));
            a.alu(Alu::Cmp, R13, Rax);
            a.jcc(Cc::E, ok);
            emit_die(a, os);
            a.bind(ok);
        }
    }

    // 3. the real keys: r14 points at keyA (keyB at r14+16).
    if cfg.derive {
        emit_derive(a, params, xtea); // builds keys on the stack, r14 = them
    } else {
        a.lea(R14, ripd(Target::Label(params), P_KEYA));
    }

    // 4. tripwire start (level 6): remember the time, in a register decrypt
    // preserves (r12).
    if cfg.timing {
        a.rdtsc();
        a.shl_i(Rdx, 32);
        a.alu(Alu::Or, Rax, Rdx);
        a.mov(R12, Rax);
    }

    // 5. decrypt the code (everything before the stub), then the data. Each
    // gets its own counter nonce (r13) so the two never share a keystream.
    if cfg.enc_code {
        code_base(a, stub, params); // -> rsi
        a.load(Rcx, ripd(Target::Label(params), P_LEN1));
        a.movi(R13, 0);
        a.call(decrypt);
    }
    code_base(a, stub, params); // -> rsi
    a.load(Rax, ripd(Target::Label(params), P_OFF2));
    a.alu(Alu::Add, Rsi, Rax); // + code length = data base
    a.load(Rcx, ripd(Target::Label(params), P_LEN2));
    a.movi(R13, 1);
    a.call(decrypt);

    // 6. tripwire close (level 6).
    if cfg.timing {
        a.rdtsc();
        a.shl_i(Rdx, 32);
        a.alu(Alu::Or, Rax, Rdx);
        a.alu(Alu::Sub, Rax, R12);
        a.movi(Rcx, STEP_THRESHOLD);
        a.alu(Alu::Cmp, Rax, Rcx);
        let ok = a.label();
        a.jcc(Cc::Be, ok);
        emit_die(a, os);
        a.bind(ok);
    }

    // 7. hand control to the real program.
    if cfg.derive {
        a.alui(Alu::Add, Rsp, 32); // free the stack key buffer
    }
    a.jmp(real);

    // ---------- subroutines (reached only by call) ----------
    emit_decrypt_routine(a, decrypt, xtea, cfg);
    emit_xtea_routine(a, xtea, cfg.rounds);

    // ---------- junk filler (unreachable) ----------
    if cfg.junk {
        const JUNK: [u8; 24] = [0xEB, 0xFF, 0xC0, 0x0F, 0x31, 0x48, 0xB8, 0x90, 0xE8, 0x00, 0xF4, 0xC3, 0x66, 0x0F, 0xEF, 0xFF, 0x69, 0x90, 0x48, 0x31, 0xDB, 0xCC, 0xEB, 0xF0];
        a.code.extend_from_slice(&JUNK);
    }

    // ---------- param block (last thing in the code) ----------
    while a.pos() % 8 != 0 {
        a.code.push(0x90);
    }
    a.bind(params);
    a.code.extend_from_slice(&[0u8; P_LEN]);

    Obf { level, cfg, stub, params }
}

/// rsi = the code base address = &stub - len1.
fn code_base(a: &mut Asm, stub: Label, params: Label) {
    a.lea(Rsi, rip(Target::Label(stub)));
    a.load(Rcx, ripd(Target::Label(params), P_LEN1));
    a.alu(Alu::Sub, Rsi, Rcx);
}

/// Reads a debugger indicator into rbx (0 = clean). Clobbers rax, rcx, rdx,
/// rsi, rdi, r8..r11.
fn emit_anti_debug(a: &mut Asm, os: Os) {
    match os {
        Os::Windows => {
            // PEB->BeingDebugged (gs:[0x60]+2) and NtGlobalFlag (+0xBC & 0x70).
            a.load_gs(Rax, 0x60);
            a.load_u8(Rbx, m(Rax, 2));
            a.load32(Rcx, m(Rax, 0xBC));
            a.alui32(Alu::And, Rcx, 0x70);
            a.alu32(Alu::Or, Rbx, Rcx);
        }
        Os::Linux => {
            // Read /proc/self/status and look at TracerPid. No side effects, so
            // a program that catches signals is undisturbed.
            let path = a.label();
            let needle = a.label();
            let after = a.label();
            let nodbg = a.label();
            let found = a.label();
            let traced = a.label();

            a.lea(Rdi, rip(Target::Label(path)));
            a.movi(Rsi, 0); // O_RDONLY
            a.movi(Rdx, 0);
            a.movi(Rax, 2); // open
            a.syscall();
            a.mov(R8, Rax); // fd
            a.test(Rax, Rax);
            a.jcc(Cc::S, nodbg); // open failed: assume clean
            a.alui(Alu::Sub, Rsp, 512);
            a.mov(Rdi, R8);
            a.mov(Rsi, Rsp);
            a.movi(Rdx, 512);
            a.movi(Rax, 0); // read
            a.syscall();
            // the scan window, worked out while rax still holds nbytes (close
            // clobbers rax/rcx/r11, so r9 and r10 have to be set first).
            a.mov(R9, Rsp); // scan from the start of the buffer
            a.lea(R10, mi(Rsp, Rax, 1, -11)); // ... to nbytes - needle
            a.mov(Rdi, R8);
            a.movi(Rax, 3); // close
            a.syscall();
            let scan = a.here();
            a.alu(Alu::Cmp, R9, R10);
            a.jcc(Cc::A, nodbg);
            a.mov(Rsi, R9);
            a.lea(Rdi, rip(Target::Label(needle)));
            a.movi(Rcx, 11);
            a.repe_cmpsb();
            a.jcc(Cc::E, found);
            a.inc(R9);
            a.jmp(scan);
            a.bind(found);
            a.load_u8(Rax, m(R9, 11)); // the TracerPid digit
            a.alui32(Alu::Cmp, Rax, 0x30); // '0'
            a.jcc(Cc::Ne, traced);
            a.alui(Alu::Add, Rsp, 512);
            a.movi(Rbx, 0);
            a.jmp(after);
            a.bind(traced);
            a.alui(Alu::Add, Rsp, 512);
            a.movi(Rbx, 1);
            a.jmp(after);
            a.bind(nodbg);
            a.movi(Rbx, 0);
            a.jmp(after);
            // inline strings (never executed).
            a.bind(path);
            a.code.extend_from_slice(b"/proc/self/status\0");
            a.bind(needle);
            a.code.extend_from_slice(b"TracerPid:\t");
            a.bind(after);
        }
    }
}

/// FNV-1a over the image except the trailing param block -> r13. Runs before
/// decryption, so it hashes the ciphertext. The param block is the last thing
/// in the code, so the region is just [code_base, &params) + all of the data.
/// Preserves rbx; clobbers rax, rcx, rsi, r8..r12.
fn emit_checksum(a: &mut Asm, params: Label) {
    // data_base = code_end = &params + P_LEN
    a.lea(R8, ripd(Target::Label(params), P_LEN as i32));
    // code_base = data_base - code length
    a.load(Rcx, ripd(Target::Label(params), P_OFF2));
    a.mov(R9, R8);
    a.alu(Alu::Sub, R9, Rcx); // r9 = code base
    a.lea(R10, rip(Target::Label(params))); // &params (end of segment 1)
    a.load(Rcx, ripd(Target::Label(params), P_LEN2));
    a.mov(R11, R8);
    a.alu(Alu::Add, R11, Rcx); // r11 = data end
    a.movi(R12, FNV_PRIME as i64);
    a.movi(R13, FNV_OFFSET as i64);
    // segment 1: [code_base, &params)
    a.mov(Rsi, R9);
    fnv_loop(a, R10);
    // segment 2: [data_base, data_end)
    a.mov(Rsi, R8);
    fnv_loop(a, R11);
}

/// Folds bytes [rsi, end) into r13 (FNV-1a, prime in r12). Advances rsi to end.
fn fnv_loop(a: &mut Asm, end: R) {
    let loop_ = a.here();
    let done = a.label();
    a.alu(Alu::Cmp, Rsi, end);
    a.jcc(Cc::Ae, done);
    a.load_u8(Rax, m(Rsi, 0));
    a.alu(Alu::Xor, R13, Rax);
    a.imul(R13, R12);
    a.inc(Rsi);
    a.jmp(loop_);
    a.bind(done);
}

/// Level 6: rebuild the keys on the stack from the checksum (r13) and the
/// anti-debug nonce (rbx), through the key-stretch, leaving r14 pointing at
/// them (keyA, then keyB). Reserves 32 bytes of stack (freed before the jump).
fn emit_derive(a: &mut Asm, params: Label, xtea: Label) {
    // seed = checksum ^ nonce
    a.mov(Rax, R13);
    a.alu(Alu::Xor, Rax, Rbx);
    a.mov(Rdx, Rax);
    a.shr_i(Rdx, 32); // v1 = seed high
    a.mov32(Rax, Rax); // v0 = seed low
    a.lea(Rbp, ripd(Target::Label(params), P_DK));
    a.load(Rbx, ripd(Target::Label(params), P_STRETCH));
    let st = a.here();
    a.call(xtea);
    a.alui(Alu::Sub, Rbx, 1);
    a.jcc(Cc::Ne, st);
    a.mov32(R12, Rax); // stretched state low
    a.mov32(R13, Rdx); // stretched state high
    a.alui(Alu::Sub, Rsp, 32);
    a.mov(R14, Rsp);
    a.movi(Rbx, 0);
    let gen = a.here();
    a.mov32(Rax, R12);
    a.alu32(Alu::Add, Rax, Rbx); // state_lo + i
    a.mov32(Rdx, R13);
    a.lea(Rbp, ripd(Target::Label(params), P_DK));
    a.call(xtea);
    a.store32(mi(R14, Rbx, 8, 0), Rax);
    a.store32(mi(R14, Rbx, 8, 4), Rdx);
    a.inc(Rbx);
    a.alui32(Alu::Cmp, Rbx, 4);
    a.jcc(Cc::B, gen);
    // keys ^= salt
    a.lea(Rsi, ripd(Target::Label(params), P_SALT));
    a.movi(Rcx, 0);
    let xs = a.here();
    a.load32(Rax, mi(Rsi, Rcx, 4, 0));
    a.alu_mr(Alu::Xor, mi(R14, Rcx, 4, 0), Rax);
    a.inc(Rcx);
    a.alui32(Alu::Cmp, Rcx, 8);
    a.jcc(Cc::B, xs);
}

/// decrypt(rsi = ptr, rcx = len, r13 = counter nonce): XTEA-CTR, optionally a
/// second add layer. r14 points at keyA (keyB at r14+16). Clobbers rax, rdx,
/// rbx, rbp, rsi, rcx, r8..r11, r15. Preserves r12, r13, r14.
fn emit_decrypt_routine(a: &mut Asm, decrypt: Label, xtea: Label, cfg: Cfg) {
    a.bind(decrypt);
    a.movi(Rbx, 0); // block counter
    let block = a.here();
    let ret = a.label();
    a.test(Rcx, Rcx);
    a.jcc(Cc::E, ret);
    // ksA = XTEA(keyA, (block, nonce)) -> r8
    a.mov32(Rax, Rbx);
    a.mov32(Rdx, R13);
    a.mov(Rbp, R14);
    a.call(xtea);
    a.mov32(R8, Rax);
    a.mov32(R9, Rdx);
    a.shl_i(R9, 32);
    a.alu(Alu::Or, R8, R9);
    if cfg.layers >= 2 {
        // ksB = XTEA(keyB, (block, nonce)) -> r11
        a.mov32(Rax, Rbx);
        a.mov32(Rdx, R13);
        a.lea(Rbp, m(R14, 16));
        a.call(xtea);
        a.mov32(R11, Rax);
        a.mov32(R9, Rdx);
        a.shl_i(R9, 32);
        a.alu(Alu::Or, R11, R9);
    }
    a.movi(R15, 8); // up to 8 bytes this block
    let byte = a.here();
    a.test(Rcx, Rcx);
    a.jcc(Cc::E, ret);
    a.load_u8(R10, m(Rsi, 0));
    if cfg.layers >= 2 {
        a.alu32(Alu::Sub, R10, R11); // undo the add layer (low byte)
    }
    a.alu32(Alu::Xor, R10, R8); // undo the xor layer (low byte)
    a.store8(m(Rsi, 0), R10);
    a.inc(Rsi);
    a.shr_i(R8, 8);
    if cfg.layers >= 2 {
        a.shr_i(R11, 8);
    }
    a.alui(Alu::Sub, Rcx, 1);
    a.alui32(Alu::Sub, R15, 1);
    a.jcc(Cc::Ne, byte);
    a.inc(Rbx);
    a.jmp(block);
    a.bind(ret);
    a.ret();
}

/// xtea(eax = v0, edx = v1, rbp = key ptr) -> (eax, edx).
/// Clobbers edi, r9, r10, r15. Preserves everything else.
fn emit_xtea_routine(a: &mut Asm, xtea: Label, rounds: u32) {
    a.bind(xtea);
    a.movi(Rdi, 0); // sum
    a.movi(R15, rounds as i64); // round counter
    let round = a.here();
    // v0 += (((v1<<4) ^ (v1>>5)) + v1) ^ (sum + key[sum & 3])
    a.mov32(R9, Rdx);
    a.shl32_i(R9, 4);
    a.mov32(R10, Rdx);
    a.shr32_i(R10, 5);
    a.alu32(Alu::Xor, R9, R10);
    a.alu32(Alu::Add, R9, Rdx);
    a.mov32(R10, Rdi);
    a.alui32(Alu::And, R10, 3);
    a.load32(R10, mi(Rbp, R10, 4, 0));
    a.alu32(Alu::Add, R10, Rdi);
    a.alu32(Alu::Xor, R9, R10);
    a.alu32(Alu::Add, Rax, R9);
    // sum += delta
    a.alui32(Alu::Add, Rdi, DELTA as i32);
    // v1 += (((v0<<4) ^ (v0>>5)) + v0) ^ (sum + key[(sum>>11) & 3])
    a.mov32(R9, Rax);
    a.shl32_i(R9, 4);
    a.mov32(R10, Rax);
    a.shr32_i(R10, 5);
    a.alu32(Alu::Xor, R9, R10);
    a.alu32(Alu::Add, R9, Rax);
    a.mov32(R10, Rdi);
    a.shr32_i(R10, 11);
    a.alui32(Alu::And, R10, 3);
    a.load32(R10, mi(Rbp, R10, 4, 0));
    a.alu32(Alu::Add, R10, Rdi);
    a.alu32(Alu::Xor, R9, R10);
    a.alu32(Alu::Add, Rdx, R9);
    a.alui32(Alu::Sub, R15, 1);
    a.jcc(Cc::Ne, round);
    a.ret();
}

fn emit_die(a: &mut Asm, os: Os) {
    match os {
        Os::Linux => {
            a.movi(Rax, 231); // exit_group
            a.movi(Rdi, 42);
            a.syscall();
        }
        Os::Windows => {
            a.code.extend_from_slice(&[0x0F, 0x0B]); // ud2 -> the program dies
        }
    }
}

// ======================= packing (post-finish) =======================

fn xtea(key: &[u32; 4], mut v0: u32, mut v1: u32, rounds: u32) -> (u32, u32) {
    let mut sum: u32 = 0;
    for _ in 0..rounds {
        v0 = v0.wrapping_add((((v1 << 4) ^ (v1 >> 5)).wrapping_add(v1)) ^ (sum.wrapping_add(key[(sum & 3) as usize])));
        sum = sum.wrapping_add(DELTA);
        v1 = v1.wrapping_add((((v0 << 4) ^ (v0 >> 5)).wrapping_add(v0)) ^ (sum.wrapping_add(key[((sum >> 11) & 3) as usize])));
    }
    (v0, v1)
}

/// XTEA-CTR over a buffer, counter from 0, with `nonce` as the high word (code
/// and data pass different ones so they never share a keystream). Symmetric
/// apart from the optional add layer, so `encrypt` picks the direction.
fn crypt(buf: &mut [u8], keya: &[u32; 4], keyb: &[u32; 4], rounds: u32, layers: u8, nonce: u32, encrypt: bool) {
    for (bi, chunk) in buf.chunks_mut(8).enumerate() {
        let (a0, a1) = xtea(keya, bi as u32, nonce, rounds);
        let ksa = ((a1 as u64) << 32) | (a0 as u64);
        let ksb = if layers >= 2 {
            let (b0, b1) = xtea(keyb, bi as u32, nonce, rounds);
            ((b1 as u64) << 32) | (b0 as u64)
        } else {
            0
        };
        for (j, byte) in chunk.iter_mut().enumerate() {
            let ka = (ksa >> (8 * j)) as u8;
            let kb = (ksb >> (8 * j)) as u8;
            if encrypt {
                let mut x = *byte ^ ka;
                if layers >= 2 {
                    x = x.wrapping_add(kb);
                }
                *byte = x;
            } else {
                let mut x = *byte;
                if layers >= 2 {
                    x = x.wrapping_sub(kb);
                }
                *byte = x ^ ka;
            }
        }
    }
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h = FNV_OFFSET;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(FNV_PRIME);
    }
    h
}

fn splitmix(x: &mut u64) -> u64 {
    *x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *x;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

fn key4(x: &mut u64) -> [u32; 4] {
    let a = splitmix(x);
    let b = splitmix(x);
    [a as u32, (a >> 32) as u32, b as u32, (b >> 32) as u32]
}

/// Encrypts the image in place and patches the stub's param block. Call after
/// `Asm::finish` has resolved every fixup (so the plaintext is final) and
/// before writing the bytes out. `off2` is the code length (code_base ->
/// data_base in the loaded image). `data` holds only the read-only data (not,
/// on Windows, the import table), so all of it is encrypted.
pub fn pack(obf: &Obf, code: &mut [u8], data: &mut [u8], off2: u32, params_off: u32, stub_off: u32) {
    let cfg = obf.cfg;
    let code_len = code.len();
    let data_len = data.len();
    let len1 = stub_off; // everything before the stub

    // deterministic key material from the plaintext (reproducible builds).
    let mut seed = fnv1a(code) ^ fnv1a(data).rotate_left(32) ^ (obf.level as u64);
    let keya = key4(&mut seed);
    let keyb = key4(&mut seed);
    let dk = key4(&mut seed);

    let pbase = params_off as usize;
    put_u64(code, pbase + P_LEN1 as usize, len1 as u64);
    put_u64(code, pbase + P_OFF2 as usize, off2 as u64);
    put_u64(code, pbase + P_LEN2 as usize, data_len as u64);
    put_u64(code, pbase + P_STRETCH as usize, cfg.stretch as u64);
    put_key(code, pbase + P_KEYA as usize, &keya);
    put_key(code, pbase + P_KEYB as usize, &keyb);
    put_key(code, pbase + P_DK as usize, &dk);

    if cfg.enc_code {
        crypt(&mut code[..len1 as usize], &keya, &keyb, cfg.rounds, cfg.layers, 0, true);
    }
    crypt(&mut data[..data_len], &keya, &keyb, cfg.rounds, cfg.layers, 1, true);

    if cfg.checksum || cfg.derive {
        let h = image_hash(code, data, pbase, code_len, data_len);
        if cfg.derive {
            let salt = derive_salt(h, &dk, cfg.stretch, cfg.rounds, &keya, &keyb);
            for (w, &s) in salt.iter().enumerate() {
                put_u32(code, pbase + P_SALT as usize + 4 * w, s);
            }
        } else {
            put_u64(code, pbase + P_EXPECT as usize, h);
        }
    }
}

/// FNV-1a over [code_base, params) + data (params is the last thing in code).
fn image_hash(code: &[u8], data: &[u8], params_off: usize, _code_len: usize, data_len: usize) -> u64 {
    let mut h = FNV_OFFSET;
    for &b in &code[..params_off] {
        h ^= b as u64;
        h = h.wrapping_mul(FNV_PRIME);
    }
    for &b in &data[..data_len] {
        h ^= b as u64;
        h = h.wrapping_mul(FNV_PRIME);
    }
    h
}

/// The salt that makes the stub's key-stretch (with nonce 0) land on the real
/// keys.
fn derive_salt(h: u64, dk: &[u32; 4], stretch: u32, rounds: u32, keya: &[u32; 4], keyb: &[u32; 4]) -> [u32; 8] {
    let (mut s0, mut s1) = (h as u32, (h >> 32) as u32);
    for _ in 0..stretch {
        let (n0, n1) = xtea(dk, s0, s1, rounds);
        s0 = n0;
        s1 = n1;
    }
    let mut kw = [0u32; 8];
    for i in 0..4u32 {
        let (w0, w1) = xtea(dk, s0.wrapping_add(i), s1, rounds);
        kw[2 * i as usize] = w0;
        kw[2 * i as usize + 1] = w1;
    }
    let chosen = [keya[0], keya[1], keya[2], keya[3], keyb[0], keyb[1], keyb[2], keyb[3]];
    let mut salt = [0u32; 8];
    for w in 0..8 {
        salt[w] = kw[w] ^ chosen[w];
    }
    salt
}

fn put_u64(buf: &mut [u8], at: usize, v: u64) {
    buf[at..at + 8].copy_from_slice(&v.to_le_bytes());
}
fn put_u32(buf: &mut [u8], at: usize, v: u32) {
    buf[at..at + 4].copy_from_slice(&v.to_le_bytes());
}
fn put_key(buf: &mut [u8], at: usize, k: &[u32; 4]) {
    for (i, &w) in k.iter().enumerate() {
        put_u32(buf, at + 4 * i, w);
    }
}

/// The param block / stub offsets inside the code (both are near the end).
pub fn params_offset(a: &Asm, obf: &Obf) -> u32 {
    a.label_pos(obf.params)
}
pub fn stub_offset(a: &Asm, obf: &Obf) -> u32 {
    a.label_pos(obf.stub)
}
