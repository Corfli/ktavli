// Writes a Windows x86-64 executable. Its imports come from kernel32.dll,
// or from the DLL an import's name starts with (user32.CreateWindowExW).
// The layout is kept standard (512-byte file alignment, a normal import
// table, ASLR + NX on) so antivirus heuristics have nothing odd to flag.
// .text holds code, read-only data and the import table; .bss is writable
// memory with no bytes in the file.

use crate::codegen::Image;

const FILE_ALIGN: u32 = 0x200;
const SECT_ALIGN: u32 = 0x1000;
const TEXT_RVA: u32 = 0x1000;

fn align(v: u32, a: u32) -> u32 {
    v.div_ceil(a) * a
}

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
    fn pad_to(&mut self, n: usize) {
        if self.0.len() < n {
            self.0.resize(n, 0);
        }
    }
    #[allow(clippy::too_many_arguments)]
    fn section(&mut self, name: &[u8], vsize: u32, rva: u32, raw_size: u32, raw_ptr: u32, flags: u32) {
        let mut n = [0u8; 8];
        n[..name.len()].copy_from_slice(name);
        self.0.extend_from_slice(&n);
        self.u32(vsize);
        self.u32(rva);
        self.u32(raw_size);
        self.u32(raw_ptr);
        self.u32(0);
        self.u32(0);
        self.u16(0);
        self.u16(0);
        self.u32(flags);
    }
}

pub fn write(img: &mut Image) -> Vec<u8> {
    let imports: Vec<&'static str> = img.asm.imports.clone();
    let n = imports.len() as u32;
    let code_len = img.asm.code.len() as u32;

    // .text = code | data | import table
    let mut text = img.asm.code.clone();
    text.extend_from_slice(&img.asm.data);
    while text.len() % 8 != 0 {
        text.push(0);
    }
    // the import table: one descriptor per DLL (kernel32 first; an import
    // named "user32.CreateWindowExW" comes from user32.dll), each with its
    // lookup table and its address table, which the loader fills in
    let mut dlls: Vec<String> = vec!["KERNEL32.dll".to_string()];
    let split = |name: &'static str| -> (String, &'static str) {
        match name.split_once('.') {
            Some((dll, f)) => (format!("{}.dll", dll.to_ascii_uppercase()), f),
            None => ("KERNEL32.dll".to_string(), name),
        }
    };
    let mut by_dll: Vec<Vec<usize>> = vec![vec![]];
    for (i, &name) in imports.iter().enumerate() {
        let (dll, _) = split(name);
        let d = match dlls.iter().position(|x| *x == dll) {
            Some(d) => d,
            None => {
                dlls.push(dll);
                by_dll.push(vec![]);
                dlls.len() - 1
            }
        };
        by_dll[d].push(i);
    }
    let nd = dlls.len() as u32;
    let idt = text.len() as u32;
    let ilt = idt + 20 * (nd + 1);
    let slots = n + nd;
    let iat = ilt + 8 * slots;
    let mut names_at = iat + 8 * slots;
    let mut hint_names = vec![0u32; imports.len()];
    let mut blob = vec![];
    for (i, &name) in imports.iter().enumerate() {
        hint_names[i] = names_at;
        let mut e = vec![0u8, 0u8];
        e.extend_from_slice(split(name).1.as_bytes());
        e.push(0);
        if e.len() % 2 != 0 {
            e.push(0);
        }
        names_at += e.len() as u32;
        blob.extend_from_slice(&e);
    }
    let mut dll_names = vec![];
    for d in &dlls {
        dll_names.push(names_at);
        blob.extend_from_slice(d.as_bytes());
        blob.push(0);
        names_at += d.len() as u32 + 1;
    }
    let rva = |off: u32| TEXT_RVA + off;
    // where each DLL's entries start (in both tables), and each import's slot
    let mut first = vec![];
    let mut at = 0u32;
    let mut slot = vec![0u32; imports.len()];
    for list in &by_dll {
        first.push(at);
        for &i in list {
            slot[i] = iat + 8 * at;
            at += 1;
        }
        at += 1;
    }
    let mut it = Out(vec![]);
    for d in 0..dlls.len() {
        it.u32(rva(ilt + 8 * first[d]));
        it.u32(0);
        it.u32(0);
        it.u32(rva(dll_names[d]));
        it.u32(rva(iat + 8 * first[d]));
    }
    it.0.extend_from_slice(&[0u8; 20]);
    for _ in 0..2 {
        for list in &by_dll {
            for &i in list {
                it.u64(rva(hint_names[i]) as u64);
            }
            it.u64(0);
        }
    }
    it.0.extend_from_slice(&blob);
    text.extend_from_slice(&it.0);

    let text_len = text.len() as u32;
    let bss_rva = align(TEXT_RVA + text_len, SECT_ALIGN);
    img.asm.finish(code_len, &slot, bss_rva - TEXT_RVA);
    // an obfuscated build encrypts code and data in place (the import table,
    // which the loader reads, is left alone); the stub decrypts at startup.
    if let Some(obf) = &img.obf {
        let params_off = crate::obf::params_offset(&img.asm, obf);
        let stub_off = crate::obf::stub_offset(&img.asm, obf);
        let data_len = img.asm.data.len();
        crate::obf::pack(obf, &mut img.asm.code, &mut img.asm.data, code_len, params_off, stub_off);
        text[code_len as usize..code_len as usize + data_len].copy_from_slice(&img.asm.data);
    }
    text[..code_len as usize].copy_from_slice(&img.asm.code);
    let entry = rva(img.asm.label_pos(img.entry));

    let has_bss = img.bss > 0;
    let nsec: u16 = if has_bss { 2 } else { 1 };
    let raw_text = align(text_len, FILE_ALIGN);
    let image_end = if has_bss { bss_rva + img.bss } else { TEXT_RVA + text_len };
    let size_of_image = align(image_end, SECT_ALIGN);

    let mut o = Out(Vec::with_capacity((FILE_ALIGN + raw_text) as usize));
    o.0.extend_from_slice(b"MZ");
    o.pad_to(0x3C);
    o.u32(0x40);
    o.0.extend_from_slice(b"PE\0\0");
    o.u16(0x8664);
    o.u16(nsec);
    o.u32(0);
    o.u32(0);
    o.u32(0);
    o.u16(240);
    o.u16(0x0022); // executable, large-address aware
    o.u16(0x20B); // PE32+
    o.0.push(0);
    o.0.push(0);
    o.u32(raw_text);
    o.u32(0);
    o.u32(if has_bss { align(img.bss, FILE_ALIGN) } else { 0 });
    o.u32(entry);
    o.u32(TEXT_RVA);
    o.u64(0x1_4000_0000);
    o.u32(SECT_ALIGN);
    o.u32(FILE_ALIGN);
    o.u16(6);
    o.u16(0);
    o.u16(0);
    o.u16(0);
    o.u16(6);
    o.u16(0);
    o.u32(0);
    o.u32(size_of_image);
    o.u32(FILE_ALIGN);
    o.u32(0);
    // a program that makes windows is a GUI program (no console of its own
    // when started from Explorer); the rest are console programs
    o.u16(if imports.contains(&"user32.CreateWindowExW") { 2 } else { 3 });
    o.u16(0x8160); // high-entropy ASLR, ASLR, NX, terminal-server aware
    o.u64(0x10_0000);
    o.u64(0x1000);
    o.u64(0x10_0000);
    o.u64(0x1000);
    o.u32(0);
    o.u32(16);
    for i in 0..16 {
        match i {
            1 => {
                o.u32(rva(idt));
                o.u32(20 * (nd + 1));
            }
            12 => {
                o.u32(rva(iat));
                o.u32(8 * slots);
            }
            _ => {
                o.u32(0);
                o.u32(0);
            }
        }
    }
    // a packed build needs .text writable so the stub can decrypt into it
    let text_flags = if img.obf.is_some() { 0xE000_0020 } else { 0x6000_0020 };
    o.section(b".text", text_len, TEXT_RVA, raw_text, FILE_ALIGN, text_flags);
    if has_bss {
        o.section(b".bss", img.bss, bss_rva, 0, 0, 0xC000_0080);
    }
    o.pad_to(FILE_ALIGN as usize);
    o.0.extend_from_slice(&text);
    o.pad_to((FILE_ALIGN + raw_text) as usize);
    o.0
}
