//! No Windows, o buildx se apresenta com o endereço de um cano:
//! `npipe:%2F%2F%2F%2F.%2Fpipe%2Fbuildkitd`. Não é um nome de servidor válido,
//! e a biblioteca de HTTP/2 derruba o pedido. Trocamos por um nome válido do
//! mesmo tamanho, para a tabela que os dois lados guardam continuar igual.

use tokio::io::{copy, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const HELLO: usize = 24;
const HEADERS: u8 = 1;
/// O nome como vem, com o tamanho na frente (Huffman do HPACK).
const NAME: [u8; 29] = [
    0x9c, 0xaa, 0xb3, 0x56, 0x5b, 0x8a, 0x8b, 0x0a, 0xa2, 0xc2, 0xa8, 0xb0, 0xaa, 0x2c, 0x2b, 0xaa, 0x2c, 0x35, 0x9a, 0xb2, 0xaa, 0x2c, 0x31, 0xda, 0x6a, 0x24, 0xea, 0x64, 0xc9,
];
/// `npipejd2Fd2Fd2Fd2F.d2Fpiped2Fbuildkitd`
const VALID: [u8; 29] = [
    0x9c, 0xaa, 0xb3, 0x56, 0x5e, 0x92, 0x0b, 0x0c, 0x82, 0xc3, 0x20, 0xb0, 0xc8, 0x2c, 0x2b, 0xc8, 0x2c, 0x35, 0x9a, 0xb2, 0xc8, 0x2c, 0x31, 0xda, 0x6a, 0x24, 0xea, 0x64, 0xc9,
];

/// Leva o que o cliente manda para o servidor, trocando o nome no caminho.
pub async fn fix(mut from: impl AsyncRead + Unpin, mut to: impl AsyncWrite + Unpin) -> std::io::Result<()> {
    let mut hello = [0; HELLO];
    from.read_exact(&mut hello).await?;
    to.write_all(&hello).await?;
    loop {
        // Tamanho em 3 bytes, tipo, sinais e número da conversa.
        let mut head = [0; 9];
        if from.read_exact(&mut head).await.is_err() {
            return to.shutdown().await;
        }
        let size = u32::from_be_bytes([0, head[0], head[1], head[2]]);
        to.write_all(&head).await?;
        if head[3] != HEADERS {
            copy(&mut (&mut from).take(size.into()), &mut to).await?;
            continue;
        }
        let mut block = vec![0; size as usize];
        from.read_exact(&mut block).await?;
        if let Some(at) = block.windows(NAME.len()).position(|w| w == NAME) {
            block[at..at + NAME.len()].copy_from_slice(&VALID);
        }
        to.write_all(&block).await?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn changes_only_the_name() {
        let frame = |kind: u8, body: &[u8]| [&[0, 0, body.len() as u8, kind, 4, 0, 0, 0, 1], body].concat();
        let sent = |name: &[u8]| [vec![7; HELLO], frame(4, &[]), frame(HEADERS, &[&[0x83, 0x41], name, &[0x86]].concat()), frame(0, &NAME)].concat();
        let mut out = Vec::new();
        fix(&sent(&NAME)[..], &mut out).await.unwrap();
        assert_eq!(out, sent(&VALID));
    }
}
