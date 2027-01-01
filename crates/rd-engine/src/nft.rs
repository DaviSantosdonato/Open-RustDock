//! A saída para a internet e a separação entre as redes, falando direto com o `nf_tables` do kernel (netlink),
//! sem precisar dos programas `iptables` ou `nft` instalados.
//!
//! Cada bridge tem a própria tabela, trocada inteira em um lote atômico.

use std::io;
use std::net::Ipv4Addr;
use crate::netlink::{octets, Msg, Socket};
use crate::network::Range;

const SUBSYS_NFTABLES: u16 = 10;
const BATCH_BEGIN: u16 = 0x10;
const BATCH_END: u16 = 0x11;
const NEWTABLE: u16 = SUBSYS_NFTABLES << 8;
const DELTABLE: u16 = (SUBSYS_NFTABLES << 8) | 2;
const NEWCHAIN: u16 = (SUBSYS_NFTABLES << 8) | 3;
const NEWRULE: u16 = (SUBSYS_NFTABLES << 8) | 6;

const F_REQUEST: u16 = 0x01;
const F_ACK: u16 = 0x04;
const F_CREATE: u16 = 0x400;
const F_APPEND: u16 = 0x800;
const NESTED: u16 = 0x8000;

const FAMILY_IPV4: u8 = 2;
const FAMILY_IPV6: u8 = 10;
const HOOK_INPUT: u32 = 1;
const HOOK_FORWARD: u32 = 2;
const HOOK_OUTPUT: u32 = 3;
const HOOK_POSTROUTING: u32 = 4;
const PRIORITY_FILTER: u32 = 0;
const PRIORITY_SRCNAT: u32 = 100;
const REG_VERDICT: u32 = 0;
const DROP: u32 = 0;
const ACCEPT: u32 = 1;
const REG_1: u32 = 1;
const CMP_EQ: u32 = 0;
const CMP_NEQ: u32 = 1;
const CMP_LTE: u32 = 3;
const CMP_GTE: u32 = 5;
const META_IIFNAME: u32 = 6;
const META_OIFNAME: u32 = 7;
const META_PROTOCOL: u32 = 16;
const CT_STATE: u32 = 0;
/// Conversa que já começou, ou que nasceu de uma dessas.
const KNOWN: u32 = 0b110;
const BASE_NETWORK_HEADER: u32 = 1;
const BASE_TRANSPORT_HEADER: u32 = 2;
const IPV4_SADDR_OFFSET: u32 = 12;
const IPV4_DADDR_OFFSET: u32 = 16;
const TARGET_PORT_OFFSET: u32 = 2;
const IPV6_SADDR_OFFSET: u32 = 8;
const OUT: &str = "postrouting";
const THROUGH: &str = "forward";
const IN: &str = "input";
const LEAVING: &str = "output";
/// O começo do nome de todas as nossas bridges.
const OURS: &[u8] = b"rdbr";

fn message(ty: u16, flags: u16, seq: u32, family: u8, res_id: u16) -> Msg {
    let mut m = Msg::new(ty, F_REQUEST | flags, seq);
    let res = res_id.to_be_bytes();
    m.push_bytes(&[family, 0, res[0], res[1]]);
    m
}

fn be32(m: &mut Msg, ty: u16, v: u32) {
    m.attr(ty, &v.to_be_bytes());
}

fn expr(m: &mut Msg, name: &str, fill: impl FnOnce(&mut Msg)) {
    let elem = m.nest(1 | NESTED);
    m.attr_str(1, name);
    let data = m.nest(2 | NESTED);
    fill(m);
    m.end_nest(data);
    m.end_nest(elem);
}

fn value(m: &mut Msg, ty: u16, bytes: &[u8]) {
    let n = m.nest(ty | NESTED);
    m.attr(1, bytes);
    m.end_nest(n);
}

fn compare(m: &mut Msg, op: u32, bytes: &[u8]) {
    expr(m, "cmp", |m| {
        be32(m, 1, REG_1);
        be32(m, 2, op);
        value(m, 3, bytes);
    });
}

/// Uma parte do cabeçalho do pacote.
fn header(m: &mut Msg, base: u32, offset: u32, size: u32) {
    expr(m, "payload", |m| {
        be32(m, 1, REG_1);
        be32(m, 2, base);
        be32(m, 3, offset);
        be32(m, 4, size);
    });
}

fn keep_bits(m: &mut Msg, mask: &[u8]) {
    expr(m, "bitwise", |m| {
        be32(m, 1, REG_1);
        be32(m, 2, REG_1);
        be32(m, 3, mask.len() as u32);
        value(m, 4, mask);
        value(m, 5, &vec![0; mask.len()]);
    });
}

fn verdict(m: &mut Msg, what: u32) {
    expr(m, "immediate", |m| {
        be32(m, 1, REG_VERDICT);
        let data = m.nest(2 | NESTED);
        let verdict = m.nest(2 | NESTED);
        be32(m, 1, what);
        m.end_nest(verdict);
        m.end_nest(data);
    });
}

/// Uma tabela, em IPv4 ou em IPv6.
struct Table<'a> {
    name: &'a str,
    family: u8,
}

/// `iifname` ou `oifname` igual, ou diferente, do nome.
fn interface(m: &mut Msg, which: u32, op: u32, name: &[u8]) {
    expr(m, "meta", |m| {
        be32(m, 1, REG_1);
        be32(m, 2, which);
    });
    compare(m, op, name);
}

impl Table<'_> {
    fn whole(&self, ty: u16, flags: u16, seq: u32) -> Vec<u8> {
        let mut m = message(ty, flags, seq, self.family, 0);
        m.attr_str(1, self.name);
        m.finish()
    }

    fn chain(&self, seq: u32, name: &str, kind: &str, hook: u32, priority: u32) -> Vec<u8> {
        let mut m = message(NEWCHAIN, F_CREATE, seq, self.family, 0);
        m.attr_str(1, self.name);
        m.attr_str(3, name);
        let place = m.nest(4 | NESTED);
        be32(&mut m, 1, hook);
        be32(&mut m, 2, priority);
        m.end_nest(place);
        m.attr_str(7, kind);
        m.finish()
    }

    fn rule(&self, seq: u32, chain: &str, fill: impl FnOnce(&mut Msg)) -> Vec<u8> {
        let mut m = message(NEWRULE, F_CREATE | F_APPEND, seq, self.family, 0);
        m.attr_str(1, self.name);
        m.attr_str(2, chain);
        let list = m.nest(4 | NESTED);
        fill(&mut m);
        m.end_nest(list);
        m.finish()
    }

    /// `ip saddr <sub-rede> oifname != <bridge> masquerade`
    fn masquerade(&self, seq: u32, bridge: &[u8], range: Range) -> Vec<u8> {
        self.rule(seq, OUT, |m| {
            within(m, if range.base.is_ipv4() { IPV4_SADDR_OFFSET } else { IPV6_SADDR_OFFSET }, range);
            interface(m, META_OIFNAME, CMP_NEQ, bridge);
            expr(m, "masq", |_| {});
        })
    }

    /// O que entra e sai pelas interfaces que `fill` diz não passa.
    fn drop(&self, seq: u32, chain: &str, fill: impl FnOnce(&mut Msg)) -> Vec<u8> {
        self.rule(seq, chain, |m| {
            fill(m);
            verdict(m, DROP);
        })
    }

    fn accept(&self, seq: u32, chain: &str, fill: impl FnOnce(&mut Msg)) -> Vec<u8> {
        self.rule(seq, chain, |m| {
            fill(m);
            verdict(m, ACCEPT);
        })
    }
}

/// O endereço que está em `offset` é desta faixa.
fn within(m: &mut Msg, offset: u32, range: Range) {
    let base = octets(range.base);
    let size = base.len() as u32;
    let mask: Vec<u8> = (0..size).map(|i| u8::MAX.checked_shl((8 * (i + 1)).saturating_sub(range.prefix.into())).unwrap_or(0)).collect();
    header(m, BASE_NETWORK_HEADER, offset, size);
    keep_bits(m, &mask);
    compare(m, CMP_EQ, &base);
}

/// O nome como o kernel guarda, com zeros até o fim.
fn full_name(bridge: &str) -> [u8; libc::IFNAMSIZ] {
    let mut name = [0; libc::IFNAMSIZ];
    let n = bridge.len().min(libc::IFNAMSIZ - 1);
    name[..n].copy_from_slice(&bridge.as_bytes()[..n]);
    name
}

/// Um lote vale inteiro ou não vale nada.
fn send_batch(messages: Vec<Vec<u8>>, last_seq: u32) -> io::Result<()> {
    let mut batch = message(BATCH_BEGIN, 0, 0, 0, SUBSYS_NFTABLES).finish();
    batch.extend(messages.into_iter().flatten());
    batch.extend(message(BATCH_END, 0, last_seq + 1, 0, SUBSYS_NFTABLES).finish());
    Socket::open(libc::NETLINK_NETFILTER)?.send(&batch, last_seq)
}

/// As regras de uma bridge nesta faixa: a saída para a internet e a parede
/// entre ela e as nossas outras redes. Na interna, a parede é com tudo; na
/// `sealed`, também com o próprio computador. Quem vai para `span` chega lá
/// com o endereço que tem.
pub fn ensure_rules(bridge: &str, range: Range, internal: bool, sealed: bool, span: Option<Range>) -> io::Result<()> {
    let table = Table { name: bridge, family: if range.base.is_ipv4() { FAMILY_IPV4 } else { FAMILY_IPV6 } };
    let name = full_name(bridge);
    // Criar antes de apagar deixa o lote válido mesmo sem a tabela existir.
    let mut messages = vec![
        table.whole(NEWTABLE, F_CREATE, 1),
        table.whole(DELTABLE, 0, 2),
        table.whole(NEWTABLE, F_CREATE, 3),
        table.chain(4, THROUGH, "filter", HOOK_FORWARD, PRIORITY_FILTER),
        table.drop(5, THROUGH, |m| {
            interface(m, META_IIFNAME, CMP_EQ, &name);
            interface(m, META_OIFNAME, CMP_NEQ, &name);
            if !internal {
                interface(m, META_OIFNAME, CMP_EQ, OURS);
            }
        }),
    ];
    if internal {
        messages.push(table.drop(6, THROUGH, |m| {
            interface(m, META_OIFNAME, CMP_EQ, &name);
            interface(m, META_IIFNAME, CMP_NEQ, &name);
        }));
    } else {
        messages.push(table.chain(6, OUT, "nat", HOOK_POSTROUTING, PRIORITY_SRCNAT));
        if let Some(span) = span.filter(|s| s.base.is_ipv4() && range.base.is_ipv4()) {
            messages.push(table.accept(7, OUT, |m| within(m, IPV4_DADDR_OFFSET, span)));
        }
        messages.push(table.masquerade(8, &name, range));
    }
    // Tirar o endereço não basta: o Linux atende em qualquer placa por todos os que tem.
    if sealed {
        messages.push(table.chain(9, IN, "filter", HOOK_INPUT, PRIORITY_FILTER));
        messages.push(table.drop(10, IN, |m| interface(m, META_IIFNAME, CMP_EQ, &name)));
    }
    // Só a última confirma, e um erro em qualquer uma chega antes.
    messages.push(table.whole(NEWTABLE, F_CREATE | F_ACK, 11));
    send_batch(messages, 11)
}

/// Uma faixa de endereços: `10.0.0.0/8`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Zone {
    base: u32,
    mask: u32,
}

impl Zone {
    pub fn new(ip: Ipv4Addr, prefix: u8) -> Zone {
        let mask = u32::MAX.checked_shl(32 - u32::from(prefix.min(32))).unwrap_or(0);
        Zone { base: u32::from(ip) & mask, mask }
    }

    pub fn has(self, ip: Ipv4Addr) -> bool {
        u32::from(ip) & self.mask == self.base
    }
}

/// Um caminho permitido. O que não é dito vale para qualquer um.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Pass {
    pub peer: Option<Zone>,
    pub except: Vec<Zone>,
    /// O número do protocolo: 6 é TCP, 17 é UDP.
    pub protocol: Option<u8>,
    /// Da primeira à última porta, sempre a de quem recebe.
    pub ports: Option<(u16, u16)>,
}

impl Pass {
    pub fn to(peer: Zone) -> Pass {
        Pass { peer: Some(peer), ..Pass::default() }
    }

    pub fn lets(&self, peer: Ipv4Addr, protocol: u8, port: u16) -> bool {
        self.peer.is_none_or(|z| z.has(peer)) && !self.except.iter().any(|z| z.has(peer)) && self.protocol.is_none_or(|p| p == protocol) && self.ports.is_none_or(|(a, b)| (a..=b).contains(&port))
    }

    fn fill(&self, m: &mut Msg, address: u32) {
        for (zone, op) in self.peer.iter().map(|z| (z, CMP_EQ)).chain(self.except.iter().map(|z| (z, CMP_NEQ))) {
            header(m, BASE_NETWORK_HEADER, address, 4);
            keep_bits(m, &zone.mask.to_be_bytes());
            compare(m, op, &zone.base.to_be_bytes());
        }
        if let Some(protocol) = self.protocol {
            expr(m, "meta", |m| {
                be32(m, 1, REG_1);
                be32(m, 2, META_PROTOCOL);
            });
            compare(m, CMP_EQ, &[protocol]);
        }
        if let Some((first, last)) = self.ports {
            header(m, BASE_TRANSPORT_HEADER, TARGET_PORT_OFFSET, 2);
            if first == last {
                compare(m, CMP_EQ, &first.to_be_bytes());
            } else {
                compare(m, CMP_GTE, &first.to_be_bytes());
                compare(m, CMP_LTE, &last.to_be_bytes());
            }
        }
    }
}

/// O que um contêiner pode receber e mandar. `None` é tudo.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Wall {
    pub input: Option<Vec<Pass>>,
    pub output: Option<Vec<Pass>>,
}

const GUARD: &str = "rustdock-guard";

/// As regras da rede em que esta linha de execução está. Vale tudo ou nada.
pub(crate) fn guard(rules: &Wall) -> io::Result<()> {
    let lo = full_name("lo");
    for family in [FAMILY_IPV4, FAMILY_IPV6] {
        let table = Table { name: GUARD, family };
        let mut messages = vec![table.whole(NEWTABLE, F_CREATE, 1), table.whole(DELTABLE, 0, 2)];
        let mut seq = 2;
        let mut next = || {
            seq += 1;
            seq
        };
        if rules.input.is_some() || rules.output.is_some() {
            messages.push(table.whole(NEWTABLE, F_CREATE, next()));
        }
        for (passes, chain, hook, card, address) in [(&rules.input, IN, HOOK_INPUT, META_IIFNAME, IPV4_SADDR_OFFSET), (&rules.output, LEAVING, HOOK_OUTPUT, META_OIFNAME, IPV4_DADDR_OFFSET)] {
            let Some(passes) = passes else { continue };
            messages.push(table.chain(next(), chain, "filter", hook, PRIORITY_FILTER));
            messages.push(table.accept(next(), chain, |m| interface(m, card, CMP_EQ, &lo)));
            // Os contêineres não têm IPv6 aqui, só o automático, que daria a volta nas regras.
            if family == FAMILY_IPV4 {
                messages.push(table.accept(next(), chain, |m| {
                    expr(m, "ct", |m| {
                        be32(m, 1, REG_1);
                        be32(m, 2, CT_STATE);
                    });
                    keep_bits(m, &KNOWN.to_ne_bytes());
                    compare(m, CMP_NEQ, &[0; 4]);
                }));
                for pass in passes {
                    messages.push(table.accept(next(), chain, |m| pass.fill(m, address)));
                }
            }
            messages.push(table.drop(next(), chain, |_| {}));
        }
        // A última confirma: cria e apaga uma tabela vazia, que não muda nada.
        let (probe, one, two) = (Table { name: "rustdock-ok", family }, next(), next());
        messages.push(probe.whole(NEWTABLE, F_CREATE, one));
        messages.push(probe.whole(DELTABLE, F_ACK, two));
        send_batch(messages, two)?;
    }
    Ok(())
}

/// Apaga as regras de uma bridge que deixou de existir.
pub fn remove_rules(bridge: &str) {
    for family in [FAMILY_IPV4, FAMILY_IPV6] {
        let table = Table { name: bridge, family };
        let _ = send_batch(vec![table.whole(NEWTABLE, F_CREATE, 1), table.whole(DELTABLE, F_ACK, 2)], 2);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passes_say_who_and_where() {
        let all = Zone::new(Ipv4Addr::UNSPECIFIED, 0);
        let pass = Pass { peer: Some(Zone::new([10, 1, 2, 3].into(), 8)), except: vec![Zone::new([10, 9, 0, 0].into(), 16)], protocol: Some(6), ports: Some((80, 90)) };
        assert!(all.has([8, 8, 8, 8].into()) && pass.lets([10, 200, 0, 1].into(), 6, 85));
        assert!(!pass.lets([10, 9, 3, 1].into(), 6, 85) && !pass.lets([11, 0, 0, 1].into(), 6, 85));
        assert!(!pass.lets([10, 1, 0, 1].into(), 17, 85) && !pass.lets([10, 1, 0, 1].into(), 6, 91));
        assert!(Pass::default().lets([1, 1, 1, 1].into(), 17, 1));
    }

    #[test]
    fn masquerade_rule_carries_subnet_mask_and_bridge() {
        let made = |family, range: &str| Table { name: "rdbr0", family }.masquerade(5, &full_name("rdbr0"), range.parse().unwrap());
        let has = |m: &[u8], needle: &[u8]| m.windows(needle.len()).any(|w| w == needle);
        let m = made(FAMILY_IPV4, "172.16.0.0/12");
        assert_eq!(u32::from_ne_bytes(m[0..4].try_into().unwrap()) as usize, m.len());
        assert_eq!(m.len() % 4, 0);
        assert!(has(&m, &[172, 16, 0, 0]) && has(&m, &[255, 240, 0, 0]));
        assert!(has(&m, b"masq\0") && has(&m, b"rdbr0\0\0\0\0\0\0\0\0\0\0\0"));
        let m = made(FAMILY_IPV6, "fd00:1::/64");
        assert!(has(&m, &[&[255u8; 8][..], &[0; 8]].concat()) && has(&m, &[0xfd, 0, 0, 1]));
    }
}
