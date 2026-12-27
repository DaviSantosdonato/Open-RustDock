//! Quais dispositivos o contêiner alcança. Um filtro no grupo de limites
//! recusa os outros, mesmo que ele consiga criar um arquivo que aponte para o
//! disco do computador.

use std::fs;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};

use super::sys::check;
use crate::container::Device;

const MKNOD: u32 = 1;
const READ: u32 = 2;
const WRITE: u32 = 4;
const ALL: u32 = MKNOD | READ | WRITE;
const BLOCK: u32 = 1;
const CHAR: u32 = 2;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Allowed {
    kind: u32,
    major: Option<u32>,
    minor: Option<u32>,
    access: u32,
}

const fn chars(major: u32, minor: Option<u32>) -> Allowed {
    Allowed { kind: CHAR, major: Some(major), minor, access: ALL }
}

/// null, zero, full, random, urandom, tty, os terminais e o túnel de rede.
const COMMON: [Allowed; 9] = [
    chars(1, Some(3)), chars(1, Some(5)), chars(1, Some(7)), chars(1, Some(8)), chars(1, Some(9)), chars(5, Some(0)), chars(5, Some(2)), chars(136, None), chars(10, Some(200)),
];

/// Os dispositivos em `path`, que pode ser uma pasta como `/dev/snd`.
pub fn nodes(path: &Path) -> io::Result<Vec<PathBuf>> {
    let meta = fs::metadata(path)?;
    if meta.is_dir() {
        let mut out = Vec::new();
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_dir() || kind.is_block_device() || kind.is_char_device() {
                out.extend(nodes(&entry.path())?);
            }
        }
        return Ok(out);
    }
    let is_device = meta.file_type().is_block_device() || meta.file_type().is_char_device();
    is_device.then(|| vec![path.to_path_buf()]).ok_or_else(|| super::sys::invalid(format!("{} não é um dispositivo", path.display())))
}

fn allowed(devices: &[Device]) -> io::Result<Vec<Allowed>> {
    let mut out = COMMON.to_vec();
    // Criar o arquivo pode; usar, só os da lista.
    out.extend([BLOCK, CHAR].map(|kind| Allowed { kind, major: None, minor: None, access: MKNOD }));
    for d in devices {
        let bits = [('m', MKNOD), ('r', READ), ('w', WRITE)].iter().filter(|(c, _)| d.access.contains(*c)).map(|(_, b)| b).sum();
        for node in nodes(Path::new(&d.host))? {
            let meta = fs::metadata(&node)?;
            let kind = if meta.file_type().is_block_device() { BLOCK } else { CHAR };
            out.push(Allowed { kind, major: Some(libc::major(meta.rdev()) as u32), minor: Some(libc::minor(meta.rdev()) as u32), access: bits });
        }
    }
    Ok(out)
}

/// Uma instrução do eBPF: operação, registradores, pulo e número.
fn ins(code: u8, dst: u8, src: u8, off: i16, imm: u32) -> [u8; 8] {
    let (o, i) = (off.to_ne_bytes(), imm.to_ne_bytes());
    [code, src << 4 | dst, o[0], o[1], i[0], i[1], i[2], i[3]]
}

fn program(rules: &[Allowed]) -> Vec<[u8; 8]> {
    const LOAD32: u8 = 0x61;
    const MOVE_REG: u8 = 0xbf;
    const MOVE: u8 = 0xb7;
    const AND: u8 = 0x57;
    const SHIFT_RIGHT: u8 = 0x77;
    const IF_NOT: u8 = 0x55;
    const EXIT: u8 = 0x95;
    // r2 é o tipo, r3 o que querem fazer, r4 e r5 os números do dispositivo.
    let mut out = vec![ins(LOAD32, 2, 1, 0, 0), ins(MOVE_REG, 3, 2, 0, 0), ins(AND, 2, 0, 0, 0xffff), ins(SHIFT_RIGHT, 3, 0, 0, 16), ins(LOAD32, 4, 1, 4, 0), ins(LOAD32, 5, 1, 8, 0)];
    for r in rules {
        let mut tests = vec![(2, r.kind)];
        tests.extend(r.major.map(|n| (4, n)));
        tests.extend(r.minor.map(|n| (5, n)));
        // Cada teste que falha pula para a próxima regra.
        let mut left = tests.len() as i16 + 5;
        for (reg, value) in tests {
            left -= 1;
            out.push(ins(IF_NOT, reg, 0, left, value));
        }
        out.extend([ins(MOVE_REG, 0, 3, 0, 0), ins(AND, 0, 0, 0, ALL & !r.access), ins(IF_NOT, 0, 0, 2, 0), ins(MOVE, 0, 0, 0, 1), ins(EXIT, 0, 0, 0, 0)]);
    }
    out.extend([ins(MOVE, 0, 0, 0, 0), ins(EXIT, 0, 0, 0, 0)]);
    out
}

/// Liga o filtro no grupo de limites.
pub fn restrict(group: &Path, devices: &[Device]) -> io::Result<()> {
    #[repr(C)]
    #[derive(Default)]
    struct Load {
        kind: u32,
        count: u32,
        program: u64,
        license: u64,
        rest: [u64; 12],
    }
    #[repr(C)]
    struct Attach {
        target: u32,
        program: u32,
        place: u32,
        flags: u32,
        rest: [u64; 12],
    }
    const PROG_LOAD: libc::c_int = 5;
    const PROG_ATTACH: libc::c_int = 8;
    const CGROUP_DEVICE_PROGRAM: u32 = 15;
    const CGROUP_DEVICE: u32 = 6;
    const ALLOW_MULTI: u32 = 2;
    let code = program(&allowed(devices)?);
    let load = Load { kind: CGROUP_DEVICE_PROGRAM, count: code.len() as u32, program: code.as_ptr() as u64, license: c"Apache-2.0".as_ptr() as u64, rest: [0; 12] };
    let call = |what: libc::c_int, data: *const libc::c_void, size: usize| check(unsafe { libc::syscall(libc::SYS_bpf, what, data, size) } as libc::c_int);
    let fd = call(PROG_LOAD, (&raw const load).cast(), size_of::<Load>())?;
    let fd = unsafe { <std::os::fd::OwnedFd as std::os::fd::FromRawFd>::from_raw_fd(fd) };
    let dir = fs::File::open(group)?;
    let attach = Attach { target: dir.as_raw_fd() as u32, program: fd.as_raw_fd() as u32, place: CGROUP_DEVICE, flags: ALLOW_MULTI, rest: [0; 12] };
    call(PROG_ATTACH, (&raw const attach).cast(), size_of::<Attach>()).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// O kernel confere o programa inteiro de novo; aqui basta o resultado.
    fn run(code: &[[u8; 8]], kind: u32, access: u32, major: u32, minor: u32) -> u64 {
        let context = [access << 16 | kind, major, minor];
        let (mut r, mut pc) = ([0u64; 11], 0usize);
        loop {
            let i = code[pc];
            let (dst, src) = ((i[1] & 15) as usize, (i[1] >> 4) as usize);
            let (off, imm) = (i16::from_ne_bytes([i[2], i[3]]), u32::from_ne_bytes([i[4], i[5], i[6], i[7]]) as u64);
            pc += 1;
            match i[0] {
                0x61 => r[dst] = context[off as usize / 4] as u64,
                0xbf => r[dst] = r[src],
                0xb7 => r[dst] = imm,
                0x57 => r[dst] &= imm,
                0x77 => r[dst] >>= imm,
                0x55 => pc += if r[dst] != imm { off as usize } else { 0 },
                0x95 => return r[0],
                other => panic!("{other:x}"),
            }
        }
    }

    #[test]
    fn only_the_listed_devices() {
        let mut rules = allowed(&[]).unwrap();
        rules.push(Allowed { kind: BLOCK, major: Some(7), minor: Some(1), access: READ });
        let code = program(&rules);
        assert_eq!(run(&code, CHAR, READ | WRITE, 1, 3), 1, "null");
        assert_eq!(run(&code, CHAR, READ, 136, 9), 1, "terminal");
        assert_eq!(run(&code, BLOCK, MKNOD, 8, 0), 1, "criar o arquivo do disco");
        assert_eq!(run(&code, BLOCK, READ, 8, 0), 0, "ler o disco");
        assert_eq!((run(&code, BLOCK, READ, 7, 1), run(&code, BLOCK, READ | WRITE, 7, 1)), (1, 0));
        assert_eq!(run(&code, CHAR, READ, 1, 1), 0, "memória do computador");
    }
}
