//! LDAP, também o do Active Directory: o pouco que o login usa. Procura a
//! pessoa com a conta de consulta e confere a senha entrando como ela.

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};

use super::{authorities, Company, Person};

const WAIT: Duration = Duration::from_secs(10);
const BIGGEST: usize = 4 * 1024 * 1024;
const WRONG_PASSWORD: u8 = 49;

fn tlv(tag: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    if body.len() < 128 {
        out.push(body.len() as u8);
    } else {
        let size = body.len().to_be_bytes();
        let size = &size[size.iter().position(|b| *b != 0).unwrap_or(0)..];
        out.push(0x80 | size.len() as u8);
        out.extend(size);
    }
    out.extend(body);
    out
}

fn text(t: &str) -> Vec<u8> {
    tlv(0x04, t.as_bytes())
}

/// Só para números que não são negativos. O padrão pede o menor tamanho.
fn number(n: i32) -> Vec<u8> {
    let all = n.to_be_bytes();
    let skip = (0..3).take_while(|i| all[*i] == 0 && all[i + 1] < 128).count();
    tlv(0x02, &all[skip..])
}

/// O campo é igual ao valor. Vai como bytes, então nada do que a pessoa digita
/// vira parte do filtro.
fn equal(field: &str, value: &str) -> Vec<u8> {
    tlv(0xa3, &[text(field), text(value)].concat())
}

/// Tira um pedaço da frente: o tipo e o conteúdo.
fn take<'a>(from: &mut &'a [u8]) -> Result<(u8, &'a [u8])> {
    let all = *from;
    let (tag, first) = (*all.first().context("resposta cortada")?, *all.get(1).context("resposta cortada")?);
    let (size, start) = if first < 128 {
        (usize::from(first), 2)
    } else {
        let n = usize::from(first & 0x7f);
        ensure!((1..=4).contains(&n), "resposta inválida");
        (all.get(2..2 + n).context("resposta cortada")?.iter().fold(0, |s, b| s << 8 | usize::from(*b)), 2 + n)
    };
    let end = start.checked_add(size).context("resposta inválida")?;
    let body = all.get(start..end).context("resposta cortada")?;
    *from = &all[end..];
    Ok((tag, body))
}

fn words(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// O número do resultado e o que o servidor explicou.
fn result(mut op: &[u8]) -> Result<(u8, String)> {
    let code = take(&mut op)?.1.last().copied().context("resposta sem resultado")?;
    take(&mut op)?;
    Ok((code, words(take(&mut op)?.1)))
}

enum Line {
    Plain(TcpStream),
    Safe(Box<StreamOwned<ClientConnection, TcpStream>>),
}

pub struct Ldap {
    line: Line,
    next: i32,
}

struct Found {
    dn: String,
    fields: Vec<(String, Vec<String>)>,
}

impl Found {
    fn get(&self, name: &str) -> &[String] {
        self.fields.iter().find(|f| f.0.eq_ignore_ascii_case(name)).map_or(&[], |f| &f.1)
    }
}

impl Ldap {
    /// A senha nunca vai sem criptografia: em `ldap://`, liga o StartTLS antes.
    pub fn open(company: &Company) -> Result<Ldap> {
        let safe = company.address.starts_with("ldaps://");
        let place = company.address.split_once("://").map_or("", |p| p.1).trim_end_matches('/');
        let (host, port) = match place.rsplit_once(':') {
            Some((host, port)) if !host.ends_with(':') && port.bytes().all(|b| b.is_ascii_digit()) => (host, port.parse().context("porta inválida")?),
            _ => (place, if safe { 636u16 } else { 389 }),
        };
        let host = host.trim_matches(['[', ']']);
        let mut last = None;
        let stream = (host, port).to_socket_addrs().with_context(|| format!("achar o servidor {host}"))?.find_map(|a| TcpStream::connect_timeout(&a, WAIT).map_err(|e| last = Some(e)).ok());
        let stream = stream.with_context(|| format!("falar com {}: {}", company.address, last.map_or(String::new(), |e| e.to_string())))?;
        stream.set_read_timeout(Some(WAIT))?;
        stream.set_write_timeout(Some(WAIT))?;
        let mut ldap = Ldap { line: Line::Plain(stream), next: 1 };
        if !safe {
            let (_, op) = ldap.ask(&tlv(0x77, &tlv(0x80, b"1.3.6.1.4.1.1466.20037")))?;
            let (code, why) = result(&op)?;
            ensure!(code == 0, "o servidor não aceita criptografia (StartTLS): {why}; use ldaps://");
        }
        let Line::Plain(stream) = ldap.line else { bail!("conexão inválida") };
        let mut roots = RootCertStore::empty();
        roots.add_parsable_certificates(authorities(company)?);
        ensure!(!roots.is_empty(), "este computador não tem autoridades de certificados; indique uma com --ca");
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = ClientConfig::builder_with_provider(provider).with_safe_default_protocol_versions()?.with_root_certificates(roots).with_no_client_auth();
        let name = ServerName::try_from(host.to_string()).with_context(|| format!("nome inválido: {host}"))?;
        let connection = ClientConnection::new(Arc::new(config), name)?;
        Ok(Ldap { line: Line::Safe(Box::new(StreamOwned::new(connection, stream))), ..ldap })
    }

    fn write(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        match &mut self.line {
            Line::Plain(s) => s.write_all(bytes),
            Line::Safe(s) => s.write_all(bytes).and_then(|()| s.flush()),
        }
    }

    /// Lê só o que pediu: antes da criptografia, o resto não é de confiança.
    fn read(&mut self, size: usize) -> std::io::Result<Vec<u8>> {
        let mut out = vec![0; size];
        match &mut self.line {
            Line::Plain(s) => s.read_exact(&mut out)?,
            Line::Safe(s) => s.read_exact(&mut out)?,
        }
        Ok(out)
    }

    fn send(&mut self, op: &[u8]) -> Result<i32> {
        let id = self.next;
        self.next += 1;
        self.write(&tlv(0x30, &[number(id), op.to_vec()].concat())).context("falar com o servidor LDAP")?;
        Ok(id)
    }

    /// A próxima resposta a este pedido: o tipo e o conteúdo.
    fn receive(&mut self, id: i32) -> Result<(u8, Vec<u8>)> {
        let mut read = |n| self.read(n).context("o servidor LDAP não respondeu");
        let head = read(2)?;
        ensure!(head[0] == 0x30, "a resposta não é de um servidor LDAP");
        let size = if head[1] < 128 {
            usize::from(head[1])
        } else {
            let n = usize::from(head[1] & 0x7f);
            ensure!((1..=4).contains(&n), "resposta inválida");
            read(n)?.iter().fold(0, |s, b| s << 8 | usize::from(*b))
        };
        ensure!(size <= BIGGEST, "resposta grande demais");
        let body = read(size)?;
        let mut rest = body.as_slice();
        let given = take(&mut rest)?.1.iter().fold(0i32, |s, b| s << 8 | i32::from(*b));
        let (tag, op) = take(&mut rest)?;
        ensure!(given == id, "o servidor LDAP encerrou a conversa");
        Ok((tag, op.to_vec()))
    }

    fn ask(&mut self, op: &[u8]) -> Result<(u8, Vec<u8>)> {
        let id = self.send(op)?;
        self.receive(id)
    }

    /// Entra com uma conta. `false` é senha errada.
    fn bind(&mut self, dn: &str, password: &str) -> Result<bool> {
        let (tag, op) = self.ask(&tlv(0x60, &[number(3), text(dn), tlv(0x80, password.as_bytes())].concat()))?;
        ensure!(tag == 0x61, "o servidor LDAP respondeu outra coisa");
        match result(&op)? {
            (0, _) => Ok(true),
            (WRONG_PASSWORD, _) => Ok(false),
            (code, why) => bail!("o servidor LDAP recusou a entrada (erro {code}): {why}"),
        }
    }

    fn search(&mut self, base: &str, filter: &[u8], most: i32, fields: &[&str]) -> Result<Vec<Found>> {
        let wanted = tlv(0x30, &fields.iter().flat_map(|f| text(f)).collect::<Vec<_>>());
        // Toda a árvore, sem seguir apelidos, com limite de quantos e de tempo.
        let head = [text(base), tlv(0x0a, &[2]), tlv(0x0a, &[0]), number(most), number(10), tlv(0x01, &[0])].concat();
        let id = self.send(&tlv(0x63, &[head, filter.to_vec(), wanted].concat()))?;
        let mut all = Vec::new();
        loop {
            let (tag, op) = self.receive(id)?;
            match tag {
                0x64 => {
                    let mut op = op.as_slice();
                    let dn = words(take(&mut op)?.1);
                    let (mut list, mut fields) = (take(&mut op)?.1, Vec::new());
                    while !list.is_empty() {
                        let mut one = take(&mut list)?.1;
                        let name = words(take(&mut one)?.1);
                        let (mut set, mut values) = (take(&mut one)?.1, Vec::new());
                        while !set.is_empty() {
                            values.push(words(take(&mut set)?.1));
                        }
                        fields.push((name, values));
                    }
                    all.push(Found { dn, fields });
                    ensure!(all.len() <= 10_000, "resposta grande demais");
                }
                0x65 => {
                    return match result(&op)? {
                        // 4: há mais que o limite. Quem pediu decide.
                        (0 | 4, _) => Ok(all),
                        (code, why) => bail!("a busca no LDAP falhou (erro {code}): {why}"),
                    }
                }
                // Outros servidores para onde ir: ficam de fora.
                0x73 => {}
                _ => bail!("o servidor LDAP respondeu outra coisa"),
            }
        }
    }
}

fn consult(company: &Company) -> Result<Ldap> {
    let mut ldap = Ldap::open(company)?;
    if !company.account.is_empty() {
        ensure!(ldap.bind(&company.account, &company.secret)?, "a senha da conta de consulta está errada");
    }
    Ok(ldap)
}

/// Confere a configuração, sem ninguém entrar.
pub fn test(company: &Company) -> Result<()> {
    consult(company)?.search(&company.base, &equal(&company.attribute, "ninguem"), 1, &["cn"]).map(drop)
}

/// A pessoa, se o nome e a senha forem dela.
pub fn enter(company: &Company, name: &str, password: &str) -> Result<Option<Person>> {
    // Com a senha vazia, o LDAP diria que sim para qualquer pessoa.
    if name.is_empty() || password.is_empty() || password.contains('\0') {
        return Ok(None);
    }
    let mut ldap = consult(company)?;
    let field = company.attribute.as_str();
    let found = ldap.search(&company.base, &equal(field, name), 2, &[field, "memberOf"])?;
    // Dois com o mesmo nome: não dá para saber quem é.
    let [found] = found.as_slice() else { return Ok(None) };
    if found.dn.is_empty() || !Ldap::open(company)?.bind(&found.dn, password)? {
        return Ok(None);
    }
    // O nome como está lá: maiúsculas e espaços a mais também são aceitos na busca.
    let name = found.get(field).first().context("a conta veio sem nome")?.clone();
    let mut groups = found.get("memberOf").to_vec();
    let filter = tlv(0xa1, &[equal("member", &found.dn), equal("uniqueMember", &found.dn), equal("memberUid", &name)].concat());
    groups.extend(ldap.search(&company.base, &filter, 1000, &["cn"])?.into_iter().map(|g| g.dn));
    Ok(Some(Person { id: name.to_lowercase(), name, groups }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_and_reads_pieces() {
        // O exemplo de entrada anônima do padrão.
        assert_eq!(tlv(0x60, &[tlv(2, &[3]), text(""), tlv(0x80, b"")].concat()), [0x60, 7, 2, 1, 3, 4, 0, 0x80, 0]);
        let big = tlv(4, &[7; 300]);
        assert_eq!(&big[..4], [4, 0x82, 1, 44]);
        let mut rest = big.as_slice();
        assert_eq!((take(&mut rest).unwrap(), rest.len()), ((4, &[7u8; 300][..]), 0));
        for bad in [&[][..], &[4], &[4, 5, 1], &[4, 0x80], &[4, 0x85, 1, 1, 1, 1, 1], &[4, 0x84, 255, 255, 255, 255]] {
            assert!(take(&mut &*bad).is_err(), "{bad:?}");
        }
        assert_eq!((number(3), number(128), number(1000)), (vec![2, 1, 3], vec![2, 2, 0, 128], vec![2, 2, 3, 232]));
        // O que a pessoa digita não muda a busca.
        assert_eq!(equal("uid", "*)(x=*"), [&[0xa3, 13, 4, 3][..], b"uid", &[4, 6], b"*)(x=*"].concat());
        assert_eq!(result(&[10, 1, 49, 4, 0, 4, 3, b'n', b'a', b'o']).unwrap(), (49, "nao".into()));
    }
}
