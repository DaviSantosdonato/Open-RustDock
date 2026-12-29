//! A saída para a internet e a separação entre as redes, falando direto com o `nf_tables` do kernel (netlink),
//! sem precisar dos programas `iptables` ou `nft` instalados.
//!
//! Cada bridge tem a própria tabela, trocada inteira em um lote atômico.

use std::io;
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
const HOOK_POSTROUTING: u32 = 4;
const PRIORITY_FILTER: u32 = 0;
const PRIORITY_SRCNAT: u32 = 100;
const REG_VERDICT: u32 = 0;
const DROP: u32 = 0;
const REG_1: u32 = 1;
const CMP_EQ: u32 = 0;
const CMP_NEQ: u32 = 1;
const META_IIFNAME: u32 = 6;
const META_OIFNAME: u32 = 7;
const BASE_NETWORK_HEADER: u32 = 1;
const IPV4_SADDR_OFFSET: u32 = 12;
const IPV6_SADDR_OFFSET: u32 = 8;
const OUT: &str = "postrouting";
const THROUGH: &str = "forward";
const IN: &str = "input";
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
        let base = octets(range.base);
        let size = base.len() as u32;
        let mask: Vec<u8> = (0..size).map(|i| u8::MAX.checked_shl((8 * (i + 1)).saturating_sub(range.prefix.into())).unwrap_or(0)).collect();
        self.rule(seq, OUT, |m| {
            expr(m, "payload", |m| {
                be32(m, 1, REG_1);
                be32(m, 2, BASE_NETWORK_HEADER);
                be32(m, 3, if size == 4 { IPV4_SADDR_OFFSET } else { IPV6_SADDR_OFFSET });
                be32(m, 4, size);
            });
            expr(m, "bitwise", |m| {
                be32(m, 1, REG_1);
                be32(m, 2, REG_1);
                be32(m, 3, size);
                value(m, 4, &mask);
                value(m, 5, &vec![0; size as usize]);
            });
            compare(m, CMP_EQ, &base);
            interface(m, META_OIFNAME, CMP_NEQ, bridge);
            expr(m, "masq", |_| {});
        })
    }

    /// O que entra e sai pelas interfaces que `fill` diz não passa.
    fn drop(&self, seq: u32, chain: &str, fill: impl FnOnce(&mut Msg)) -> Vec<u8> {
        self.rule(seq, chain, |m| {
            fill(m);
            expr(m, "immediate", |m| {
                be32(m, 1, REG_VERDICT);
                let data = m.nest(2 | NESTED);
                let verdict = m.nest(2 | NESTED);
                be32(m, 1, DROP);
                m.end_nest(verdict);
                m.end_nest(data);
            });
        })
    }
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
/// `sealed`, também com o próprio computador.
pub fn ensure_rules(bridge: &str, range: Range, internal: bool, sealed: bool) -> io::Result<()> {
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
        messages.push(table.masquerade(7, &name, range));
    }
    // Tirar o endereço não basta: o Linux atende em qualquer placa por todos os que tem.
    if sealed {
        messages.push(table.chain(8, IN, "filter", HOOK_INPUT, PRIORITY_FILTER));
        messages.push(table.drop(9, IN, |m| interface(m, META_IIFNAME, CMP_EQ, &name)));
    }
    // Só a última confirma, e um erro em qualquer uma chega antes.
    messages.push(table.whole(NEWTABLE, F_CREATE | F_ACK, 10));
    send_batch(messages, 10)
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
