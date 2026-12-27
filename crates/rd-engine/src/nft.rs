//! NAT da rede bridge falando direto com o `nf_tables` do kernel (netlink),
//! sem precisar dos programas `iptables` ou `nft` instalados.
//!
//! Cada bridge tem a própria tabela, trocada inteira em um lote atômico.

use std::io;
use std::net::Ipv4Addr;

use crate::netlink::{Msg, Socket};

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
const HOOK_POSTROUTING: u32 = 4;
const PRIORITY_SRCNAT: u32 = 100;
const REG_1: u32 = 1;
const CMP_EQ: u32 = 0;
const CMP_NEQ: u32 = 1;
const META_OIFNAME: u32 = 7;
const BASE_NETWORK_HEADER: u32 = 1;
const IPV4_SADDR_OFFSET: u32 = 12;
const CHAIN: &str = "postrouting";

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

fn table_message(ty: u16, flags: u16, seq: u32, table: &str) -> Vec<u8> {
    let mut m = message(ty, flags, seq, FAMILY_IPV4, 0);
    m.attr_str(1, table);
    m.finish()
}

fn chain_message(seq: u32, table: &str) -> Vec<u8> {
    let mut m = message(NEWCHAIN, F_CREATE, seq, FAMILY_IPV4, 0);
    m.attr_str(1, table);
    m.attr_str(3, CHAIN);
    let hook = m.nest(4 | NESTED);
    be32(&mut m, 1, HOOK_POSTROUTING);
    be32(&mut m, 2, PRIORITY_SRCNAT);
    m.end_nest(hook);
    m.attr_str(7, "nat");
    m.finish()
}

/// `ip saddr <sub-rede> oifname != <bridge> masquerade`
fn masquerade_message(seq: u32, table: &str, bridge: &str, base: Ipv4Addr, prefix: u8) -> Vec<u8> {
    let mask = u32::MAX.checked_shl(32 - prefix as u32).unwrap_or(0).to_be_bytes();
    let mut ifname = [0u8; libc::IFNAMSIZ];
    let n = bridge.len().min(libc::IFNAMSIZ - 1);
    ifname[..n].copy_from_slice(&bridge.as_bytes()[..n]);

    let mut m = message(NEWRULE, F_CREATE | F_APPEND | F_ACK, seq, FAMILY_IPV4, 0);
    m.attr_str(1, table);
    m.attr_str(2, CHAIN);
    let list = m.nest(4 | NESTED);
    expr(&mut m, "payload", |m| {
        be32(m, 1, REG_1);
        be32(m, 2, BASE_NETWORK_HEADER);
        be32(m, 3, IPV4_SADDR_OFFSET);
        be32(m, 4, 4);
    });
    expr(&mut m, "bitwise", |m| {
        be32(m, 1, REG_1);
        be32(m, 2, REG_1);
        be32(m, 3, 4);
        value(m, 4, &mask);
        value(m, 5, &[0; 4]);
    });
    compare(&mut m, CMP_EQ, &base.octets());
    expr(&mut m, "meta", |m| {
        be32(m, 1, REG_1);
        be32(m, 2, META_OIFNAME);
    });
    compare(&mut m, CMP_NEQ, &ifname);
    expr(&mut m, "masq", |_| {});
    m.end_nest(list);
    m.finish()
}

/// Um lote vale inteiro ou não vale nada.
fn send_batch(messages: Vec<Vec<u8>>, last_seq: u32) -> io::Result<()> {
    let mut batch = message(BATCH_BEGIN, 0, 0, 0, SUBSYS_NFTABLES).finish();
    batch.extend(messages.into_iter().flatten());
    batch.extend(message(BATCH_END, 0, last_seq + 1, 0, SUBSYS_NFTABLES).finish());
    Socket::open(libc::NETLINK_NETFILTER)?.send(&batch, last_seq)
}

/// Garante a saída para a internet dos contêineres de uma bridge.
pub fn ensure_masquerade(bridge: &str, base: Ipv4Addr, prefix: u8) -> io::Result<()> {
    // Criar antes de apagar deixa o lote válido mesmo sem a tabela existir.
    let messages = vec![
        table_message(NEWTABLE, F_CREATE, 1, bridge),
        table_message(DELTABLE, 0, 2, bridge),
        table_message(NEWTABLE, F_CREATE, 3, bridge),
        chain_message(4, bridge),
        masquerade_message(5, bridge, bridge, base, prefix),
    ];
    send_batch(messages, 5)
}

/// Apaga a tabela de uma bridge que deixou de existir.
pub fn remove_table(bridge: &str) -> io::Result<()> {
    let messages = vec![table_message(NEWTABLE, F_CREATE, 1, bridge), table_message(DELTABLE, F_ACK, 2, bridge)];
    send_batch(messages, 2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masquerade_rule_carries_subnet_mask_and_bridge() {
        let m = masquerade_message(5, "rdbr0", "rdbr0", Ipv4Addr::new(172, 30, 0, 0), 16);
        let has = |needle: &[u8]| m.windows(needle.len()).any(|w| w == needle);
        assert_eq!(u32::from_ne_bytes(m[0..4].try_into().unwrap()) as usize, m.len());
        assert_eq!(m.len() % 4, 0);
        assert!(has(&[172, 30, 0, 0]) && has(&[255, 255, 0, 0]));
        assert!(has(b"masq\0") && has(b"rdbr0\0\0\0\0\0\0\0\0\0\0\0"));
    }
}
