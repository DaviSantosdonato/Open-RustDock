//! O filtro de chamadas ao kernel. O padrão recusa o que só serve para mexer
//! no computador inteiro; um perfil no formato do Docker também funciona.
//!
//! O filtro é um programinha (BPF) que o kernel roda a cada chamada: confere o
//! tipo de processador, procura a chamada na lista e devolve o que fazer.

use std::io;

use serde_json::Value;

use super::sys::{check, invalid, Doing};
use crate::container::powers;

const TABLE: &str = include_str!("syscalls.txt");

const ALLOW: u32 = 0x7fff_0000;
const ERRNO: u32 = 0x0005_0000;
const EPERM: u32 = ERRNO | 1;
/// "Este kernel não tem essa chamada": os programas usam o jeito antigo.
const ENOSYS: u32 = ERRNO | 38;

/// As recusadas e os poderes que as liberam. Sem poder, nada libera.
const DENIED: &[(&str, &str)] = &[
    ("", "add_key keyctl request_key get_kernel_syms query_module create_module nfsservctl uselib ustat sysfs _sysctl vm86 vm86old userfaultfd io_uring_setup io_uring_enter io_uring_register migrate_pages move_pages"),
    ("SYS_ADMIN", "mount umount umount2 mount_setattr move_mount open_tree open_tree_attr fsopen fsconfig fsmount fspick pivot_root unshare setns quotactl quotactl_fd swapon swapoff lookup_dcookie listns"),
    ("SYS_MODULE", "init_module finit_module delete_module"),
    ("SYS_BOOT", "reboot kexec_load kexec_file_load"),
    ("SYS_TIME", "settimeofday stime clock_settime clock_settime64"),
    ("SYS_PACCT", "acct"),
    ("SYS_RAWIO", "iopl ioperm"),
    ("SYS_NICE", "get_mempolicy mbind set_mempolicy set_mempolicy_home_node"),
    ("SYS_PTRACE", "kcmp pidfd_getfd process_madvise"),
    ("SYSLOG", "syslog"),
    ("DAC_READ_SEARCH", "open_by_handle_at"),
    ("SYS_ADMIN BPF", "bpf"),
    ("SYS_ADMIN PERFMON", "perf_event_open"),
];

/// As opções do `clone` que criam namespaces.
const NEW_SPACES: u64 = 0x7e02_0000;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Is {
    Equal,
    Different,
    Less,
    LessOrEqual,
    Greater,
    GreaterOrEqual,
    /// Só os bits desta máscara.
    Masked(u64),
}

#[derive(Clone, Debug)]
struct Test {
    arg: u32,
    is: Is,
    value: u64,
}

#[derive(Clone, Debug)]
struct Rule {
    name: String,
    /// Todos precisam valer.
    tests: Vec<Test>,
    action: u32,
}

struct Arch {
    audit: u32,
    /// A coluna em `syscalls.txt`.
    column: usize,
}

#[cfg(target_arch = "x86_64")]
const ARCHES: [Arch; 2] = [Arch { audit: 0xc000_003e, column: 1 }, Arch { audit: 0x4000_0003, column: 2 }];
#[cfg(target_arch = "aarch64")]
const ARCHES: [Arch; 1] = [Arch { audit: 0xc000_00b7, column: 3 }];
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
const ARCHES: [Arch; 0] = [];

fn numbers(column: usize) -> impl Iterator<Item = (&'static str, u32)> {
    TABLE.lines().filter_map(move |line| {
        let mut parts = line.split(' ');
        let name = parts.next()?;
        Some((name, parts.nth(column - 1)?.parse().ok()?))
    })
}

type Op = libc::sock_filter;

const LOAD: u16 = 0x20;
const AND: u16 = 0x54;
const JUMP: u16 = 0x05;
const IF_EQUAL: u16 = 0x15;
const IF_GREATER: u16 = 0x25;
const IF_GREATER_EQUAL: u16 = 0x35;
const RETURN: u16 = 0x06;
const NUMBER: u32 = 0;
const ARCH: u32 = 4;

fn op(code: u16, k: u32, jt: u8, jf: u8) -> Op {
    Op { code, jt, jf, k }
}

/// Um teste. Cai na próxima instrução se passar e pula para o fim se não.
/// `after` é quantas instruções da regra vêm depois deste teste.
fn test(t: &Test, after: usize) -> Vec<Op> {
    let (low, high) = (16 + 8 * t.arg, 20 + 8 * t.arg);
    let (vl, vh) = (t.value as u32, (t.value >> 32) as u32);
    let after = after as u8;
    match t.is {
        Is::Equal => vec![op(LOAD, high, 0, 0), op(IF_EQUAL, vh, 0, after + 2), op(LOAD, low, 0, 0), op(IF_EQUAL, vl, 0, after)],
        Is::Different => vec![op(LOAD, high, 0, 0), op(IF_EQUAL, vh, 0, 2), op(LOAD, low, 0, 0), op(IF_EQUAL, vl, after, 0)],
        Is::Greater | Is::GreaterOrEqual => {
            let last = if t.is == Is::Greater { IF_GREATER } else { IF_GREATER_EQUAL };
            vec![op(LOAD, high, 0, 0), op(IF_GREATER, vh, 3, 0), op(IF_EQUAL, vh, 0, after + 2), op(LOAD, low, 0, 0), op(last, vl, 0, after)]
        }
        // O contrário dos dois de cima.
        Is::Less | Is::LessOrEqual => {
            let last = if t.is == Is::Less { IF_GREATER_EQUAL } else { IF_GREATER };
            vec![op(LOAD, high, 0, 0), op(IF_GREATER, vh, after + 3, 0), op(IF_EQUAL, vh, 0, 2), op(LOAD, low, 0, 0), op(last, vl, after, 0)]
        }
        Is::Masked(mask) => vec![
            op(LOAD, high, 0, 0),
            op(AND, (mask >> 32) as u32, 0, 0),
            op(IF_EQUAL, vh, 0, after + 3),
            op(LOAD, low, 0, 0),
            op(AND, mask as u32, 0, 0),
            op(IF_EQUAL, vl, 0, after),
        ],
    }
}

fn compile(rules: &[Rule], default: u32) -> Vec<Op> {
    let mut out = vec![op(LOAD, ARCH, 0, 0)];
    for arch in &ARCHES {
        let known: std::collections::HashMap<&str, u32> = numbers(arch.column).collect();
        let mut body = vec![op(LOAD, NUMBER, 0, 0)];
        let newest = known.values().max().copied().unwrap_or(0);
        // Chamadas mais novas que esta lista, e as do modo x32: como se não existissem.
        body.extend([op(IF_GREATER, newest, 0, 1), op(RETURN, ENOSYS, 0, 0)]);
        for rule in rules {
            let Some(&number) = known.get(rule.name.as_str()) else { continue };
            // De trás para a frente, para cada teste saber quanto falta.
            let mut tail = vec![op(RETURN, rule.action, 0, 0)];
            for t in rule.tests.iter().rev() {
                let mut ops = test(t, tail.len());
                ops.append(&mut tail);
                tail = ops;
            }
            body.push(op(IF_EQUAL, number, 0, tail.len() as u8));
            let reload = !rule.tests.is_empty();
            body.append(&mut tail);
            if reload {
                body.push(op(LOAD, NUMBER, 0, 0));
            }
        }
        body.push(op(RETURN, default, 0, 0));
        out.extend([op(IF_EQUAL, arch.audit, 1, 0), op(JUMP, body.len() as u32, 0, 0)]);
        out.append(&mut body);
    }
    out.push(op(RETURN, ENOSYS, 0, 0));
    out
}

fn standard(caps: &[u32]) -> Vec<Rule> {
    let has = |names: &str| names.split_whitespace().any(|n| powers::number(n).is_some_and(|c| caps.contains(&c)));
    let rule = |name: &str, tests: Vec<Test>, action: u32| Rule { name: name.into(), tests, action };
    let is = |value: u64| vec![Test { arg: 0, is: Is::Equal, value }];
    let mut out: Vec<Rule> = DENIED.iter().filter(|(caps, _)| !has(caps)).flat_map(|(_, names)| names.split_whitespace()).map(|n| rule(n, vec![], EPERM)).collect();
    if !has("SYS_ADMIN") {
        out.push(rule("clone", vec![Test { arg: 0, is: Is::Masked(NEW_SPACES), value: 0 }], ALLOW));
        out.push(rule("clone", vec![], EPERM));
        // As opções dela vão na memória, onde o filtro não enxerga.
        out.push(rule("clone3", vec![], ENOSYS));
    }
    for normal in [0, 8, 0x20000, 0x20008, 0xffff_ffff] {
        out.push(rule("personality", is(normal), ALLOW));
    }
    out.push(rule("personality", vec![], EPERM));
    // Conversa direta com a máquina virtual, por fora da rede.
    out.push(rule("socket", is(40), EPERM));
    out
}

fn action(name: &str, errno: Option<u64>) -> io::Result<u32> {
    Ok(match name {
        "SCMP_ACT_ALLOW" => ALLOW,
        "SCMP_ACT_ERRNO" => ERRNO | errno.unwrap_or(1) as u32 & 0xffff,
        "SCMP_ACT_KILL" | "SCMP_ACT_KILL_THREAD" => 0,
        "SCMP_ACT_KILL_PROCESS" => 0x8000_0000,
        "SCMP_ACT_TRAP" => 0x0003_0000,
        "SCMP_ACT_LOG" => 0x7ffc_0000,
        "SCMP_ACT_TRACE" => 0x7ff0_0000 | errno.unwrap_or(1) as u32 & 0xffff,
        other => return Err(invalid(format!("o perfil de seccomp usa {other}, que não funciona aqui"))),
    })
}

/// Um perfil como os do Docker.
fn profile(text: &str, caps: &[u32]) -> io::Result<(Vec<Rule>, u32)> {
    let p: Value = serde_json::from_str(text)?;
    let strings = |v: &Value| v.as_array().into_iter().flatten().filter_map(|s| s.as_str().map(String::from)).collect::<Vec<_>>();
    let default = action(p["defaultAction"].as_str().unwrap_or(""), p["defaultErrnoRet"].as_u64())?;
    let arch = if cfg!(target_arch = "x86_64") { "amd64" } else { "arm64" };
    let has = |c: &String| powers::number(c.trim_start_matches("CAP_")).is_some_and(|n| caps.contains(&n));
    let mut out = Vec::new();
    for group in p["syscalls"].as_array().into_iter().flatten() {
        let (with, without) = (&group["includes"], &group["excludes"]);
        let fits = strings(&with["caps"]).iter().all(has)
            && !strings(&without["caps"]).iter().any(has)
            && (with["arches"].as_array().is_none_or(|a| a.is_empty()) || strings(&with["arches"]).iter().any(|a| a == arch))
            && !strings(&without["arches"]).iter().any(|a| a == arch);
        if !fits {
            continue;
        }
        let mut tests = Vec::new();
        for t in group["args"].as_array().into_iter().flatten() {
            let value = t["value"].as_u64().unwrap_or(0);
            let two = t["valueTwo"].as_u64().unwrap_or(0);
            let (is, value) = match t["op"].as_str().unwrap_or("") {
                "SCMP_CMP_EQ" => (Is::Equal, value),
                "SCMP_CMP_NE" => (Is::Different, value),
                "SCMP_CMP_LT" => (Is::Less, value),
                "SCMP_CMP_LE" => (Is::LessOrEqual, value),
                "SCMP_CMP_GT" => (Is::Greater, value),
                "SCMP_CMP_GE" => (Is::GreaterOrEqual, value),
                "SCMP_CMP_MASKED_EQ" => (Is::Masked(value), two),
                other => return Err(invalid(format!("o perfil de seccomp compara com {other}, que não existe"))),
            };
            let arg = t["index"].as_u64().filter(|i| *i < 6).ok_or_else(|| invalid("o perfil de seccomp tem um argumento inválido"))? as u32;
            tests.push(Test { arg, is, value });
        }
        let action = action(group["action"].as_str().unwrap_or(""), group["errnoRet"].as_u64())?;
        let names = strings(&group["names"]).into_iter().chain(group["name"].as_str().map(String::from));
        out.extend(names.map(|name| Rule { name, tests: tests.clone(), action }));
    }
    Ok((out, default))
}

/// Liga o filtro neste processo e em todos os que ele abrir. Não tem volta.
/// `which` é o perfil escolhido: nenhum é o padrão.
pub fn apply(which: Option<&str>, caps: &[u32]) -> io::Result<()> {
    if ARCHES.is_empty() {
        return Ok(());
    }
    let program = match which {
        Some("unconfined") => return Ok(()),
        None | Some("default") => compile(&standard(caps), ALLOW),
        Some(text) => {
            let (rules, default) = profile(text, caps)?;
            compile(&rules, default)
        }
    };
    if program.len() > 4096 {
        return Err(invalid("o perfil de seccomp é grande demais"));
    }
    let whole = libc::sock_fprog { len: program.len() as u16, filter: program.as_ptr().cast_mut() };
    const FILTER: libc::c_ulong = 2;
    check(unsafe { libc::prctl(libc::PR_SET_SECCOMP, FILTER, &whole) }).map(drop).doing("ligar o filtro de chamadas ao kernel")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Roda o filtro como o kernel rodaria.
    fn run(program: &[Op], audit: u32, number: u32, args: [u64; 6]) -> u32 {
        let load = |at: u32| match at {
            0 => number,
            4 => audit,
            n => {
                let value = args[(n as usize - 16) / 8];
                if n % 8 == 0 { value as u32 } else { (value >> 32) as u32 }
            }
        };
        let (mut a, mut pc) = (0u32, 0usize);
        loop {
            let o = &program[pc];
            pc += 1;
            let mut jump = |yes: bool| pc += usize::from(if yes { o.jt } else { o.jf });
            match o.code {
                LOAD => a = load(o.k),
                AND => a &= o.k,
                IF_EQUAL => jump(a == o.k),
                IF_GREATER => jump(a > o.k),
                IF_GREATER_EQUAL => jump(a >= o.k),
                JUMP => pc += o.k as usize,
                RETURN => return o.k,
                other => panic!("{other}"),
            }
        }
    }

    fn call(program: &[Op], name: &str, args: &[u64]) -> u32 {
        let mut all = [0; 6];
        all[..args.len()].copy_from_slice(args);
        let number = numbers(ARCHES[0].column).find(|(n, _)| *n == name).unwrap().1;
        run(program, ARCHES[0].audit, number, all)
    }

    #[test]
    fn the_standard_filter() {
        let normal = compile(&standard(&[]), ALLOW);
        assert!(normal.len() < 1024, "{}", normal.len());
        for name in ["read", "execve", "ptrace", "openat"] {
            assert_eq!(call(&normal, name, &[]), ALLOW, "{name}");
        }
        for name in ["mount", "bpf", "keyctl", "reboot", "setns", "unshare"] {
            assert_eq!(call(&normal, name, &[]), EPERM, "{name}");
        }
        assert_eq!(call(&normal, "clone", &[0x11]), ALLOW);
        assert_eq!(call(&normal, "clone", &[0x1000_0011]), EPERM);
        assert_eq!(call(&normal, "clone3", &[]), ENOSYS);
        assert_eq!((call(&normal, "personality", &[0x20008]), call(&normal, "personality", &[1])), (ALLOW, EPERM));
        assert_eq!((call(&normal, "socket", &[2]), call(&normal, "socket", &[40])), (ALLOW, EPERM));
        assert_eq!(run(&normal, ARCHES[0].audit, 0x4000_0000, [0; 6]), ENOSYS);
        assert_eq!(run(&normal, 123, 0, [0; 6]), ENOSYS);
        #[cfg(target_arch = "x86_64")]
        assert_eq!((run(&normal, ARCHES[1].audit, 21, [0; 6]), run(&normal, ARCHES[1].audit, 3, [0; 6])), (EPERM, ALLOW));
        let admin = compile(&standard(&[21]), ALLOW);
        assert_eq!((call(&admin, "mount", &[]), call(&admin, "clone", &[u64::MAX]), call(&admin, "reboot", &[])), (ALLOW, ALLOW, EPERM));
    }

    #[test]
    fn every_comparison() {
        let big = 5u64 << 32 | 7;
        for (is, value, yes, no) in [
            (Is::Equal, big, vec![big], vec![7, 5 << 32, big + 1]),
            (Is::Different, big, vec![7, 5 << 32], vec![big]),
            (Is::Greater, big, vec![big + 1, 6 << 32], vec![big, 7, 4 << 32 | 9]),
            (Is::GreaterOrEqual, big, vec![big, 6 << 32], vec![big - 1, 9]),
            (Is::Less, big, vec![big - 1, 9, 4 << 32 | 9], vec![big, 6 << 32]),
            (Is::LessOrEqual, big, vec![big, 9], vec![big + 1, 6 << 32]),
            (Is::Masked(0xf0), 0x20, vec![0x20, 0x2f, 1 << 40 | 0x20], vec![0x30, 0]),
        ] {
            let t = Test { arg: 1, is, value };
            // Dois testes seguidos: os pulos precisam alcançar o fim da regra.
            let rules = [Rule { name: "read".into(), tests: vec![t.clone(), t], action: EPERM }, Rule { name: "write".into(), tests: vec![], action: 0 }];
            let p = compile(&rules, ALLOW);
            yes.iter().for_each(|v| assert_eq!(call(&p, "read", &[0, *v]), EPERM, "{is:?} {v}"));
            no.iter().for_each(|v| assert_eq!(call(&p, "read", &[0, *v]), ALLOW, "{is:?} {v}"));
            assert_eq!(call(&p, "write", &[]), 0);
        }
    }

    #[test]
    fn docker_profiles() {
        let text = r#"{"defaultAction":"SCMP_ACT_ERRNO","defaultErrnoRet":13,"syscalls":[
            {"names":["read","naoexiste"],"action":"SCMP_ACT_ALLOW"},
            {"names":["mount"],"action":"SCMP_ACT_ALLOW","includes":{"caps":["CAP_SYS_ADMIN"]}}]}"#;
        let (rules, default) = profile(text, &[]).unwrap();
        let p = compile(&rules, default);
        assert_eq!((call(&p, "read", &[]), call(&p, "mount", &[]), call(&p, "write", &[])), (ALLOW, ERRNO | 13, ERRNO | 13));
        assert_eq!(profile(text, &[21]).unwrap().0.len(), 3);
        assert!(profile(r#"{"defaultAction":"X"}"#, &[]).is_err());
    }
}
