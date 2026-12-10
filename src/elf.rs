// Writes a static Linux x86-64 executable: no libc, no dynamic loader.
// One read+execute segment holds the headers, code and read-only data;
// writable memory is a second segment with no bytes in the file.

use crate::codegen::Image;

const BASE: u64 = 0x40_0000;
const PAGE: u64 = 0x1000;

struct Out(Vec<u8>);

impl Out {
    fn u16(&mut self, v: u16) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    #[allow(clippy::too_many_arguments)]
    fn phdr(&mut self, kind: u32, flags: u32, offset: u64, vaddr: u64, filesz: u64, memsz: u64, align: u64) {
        self.u32(kind);
        self.u32(flags);
        self.u64(offset);
        self.u64(vaddr);
        self.u64(vaddr);
        self.u64(filesz);
        self.u64(memsz);
        self.u64(align);
    }
}

pub fn write(img: &mut Image) -> Vec<u8> {
    let has_bss = img.bss > 0;
    let nph: u64 = if has_bss { 3 } else { 2 };
    // code starts on a 16-byte line (loops are aligned from there)
    let hdr = (64 + 56 * nph + 15) & !15;
    // emit.rs counts on this (code 16 bytes into a 32-byte line)
    debug_assert_eq!(hdr % 32, 16);
    let code_len = img.asm.code.len() as u64;
    let file_end = hdr + code_len + img.asm.data.len() as u64;
    let code_vaddr = BASE + hdr;
    let bss_vaddr = (BASE + file_end + PAGE - 1) & !(PAGE - 1);
    img.asm.finish(code_len as u32, &[], (bss_vaddr - code_vaddr) as u32);
    // an obfuscated build encrypts the image now (the stub decrypts it at
    // startup, which is why the load segment below is writable too)
    if let Some(obf) = &img.obf {
        let params_off = crate::obf::params_offset(&img.asm, obf);
        let stub_off = crate::obf::stub_offset(&img.asm, obf);
        let off2 = img.asm.code.len() as u32;
        crate::obf::pack(obf, &mut img.asm.code, &mut img.asm.data, off2, params_off, stub_off);
    }
    let load_flags = if img.obf.is_some() { 7 } else { 5 }; // read+write+execute when packed
    let entry = code_vaddr + img.asm.label_pos(img.entry) as u64;

    let mut o = Out(Vec::with_capacity(file_end as usize));
    o.0.extend_from_slice(&[0x7F, b'E', b'L', b'F', 2, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    o.u16(2); // executable
    o.u16(0x3E); // x86-64
    o.u32(1);
    o.u64(entry);
    o.u64(64); // program headers right after this header
    o.u64(0); // no section headers
    o.u32(0);
    o.u16(64);
    o.u16(56);
    o.u16(nph as u16);
    o.u16(64);
    o.u16(0);
    o.u16(0);
    o.phdr(1, load_flags, 0, BASE, file_end, file_end, PAGE); // load: read + execute (+ write when packed)
    if has_bss {
        o.phdr(1, 6, 0, bss_vaddr, 0, img.bss as u64, PAGE); // load: read + write, zeroed
    }
    o.phdr(0x6474_E551, 6, 0, 0, 0, 0, 16); // the stack is not executable
    o.0.resize(hdr as usize, 0);
    o.0.extend_from_slice(&img.asm.code);
    o.0.extend_from_slice(&img.asm.data);
    o.0
}
