//! `trust`: assinar imagens, conferir quem assinou e exigir assinatura.

use std::io::Read;
use std::path::Path;

use anyhow::{bail, ensure, Context, Result};
use rd_core::sign::{self, PrivateKey, PublicKey, Rule};
use rd_engine::Engine;

use crate::args::TrustCmd;
use crate::output::Table;

fn text(file: &Path) -> Result<String> {
    let mut text = String::new();
    if file == Path::new("-") {
        std::io::stdin().take(64 * 1024).read_to_string(&mut text)?;
    } else {
        text = std::fs::read_to_string(file).with_context(|| format!("ler {}", file.display()))?;
    }
    Ok(text)
}

/// As chaves públicas destes arquivos; sem nenhum, a deste computador.
fn keys(engine: &Engine, files: &[impl AsRef<Path>]) -> Result<Vec<PublicKey>> {
    if files.is_empty() {
        return Ok(vec![PrivateKey::own(engine.store.root())?.public()]);
    }
    files.iter().map(|f| PublicKey::parse(&text(f.as_ref())?).with_context(|| f.as_ref().display().to_string())).collect()
}

pub fn run(engine: &Engine, command: TrustCmd) -> Result<i32> {
    let root = engine.store.root();
    match command {
        TrustCmd::Key => {
            let key = PrivateKey::own(root)?.public();
            print!("{}", key.pem());
            eprintln!("Esta é a chave pública deste computador ({}). Ela não é segredo: quem for conferir as suas imagens precisa dela.", key.id());
        }
        TrustCmd::Sign { images, chave, local } => {
            let key = match chave {
                Some(file) => PrivateKey::parse(&text(&file)?)?,
                None => PrivateKey::own(root)?,
            };
            for image in &images {
                let digest = engine.sign_image(image, &key, !local)?;
                println!("imagem assinada: {image}\n  digest: {}\n  chave:  {}", digest.encoded(), key.public().id());
            }
            if local {
                println!("A assinatura ficou neste computador e vai junto quando a imagem for enviada.");
            }
        }
        TrustCmd::Verify { image, chaves } => {
            // Sem chave, valem as da regra dessa imagem e a deste computador.
            let mut wanted = keys(engine, &chaves)?;
            if chaves.is_empty() {
                let rule = sign::rule(root, &rd_core::Reference::parse(&image)?)?;
                wanted.extend(rule.map(|r| r.public_keys()).transpose()?.unwrap_or_default());
            }
            let (digest, signer) = engine.signed_by(&image, &wanted)?;
            let Some(key) = signer else { bail!("{image} não tem assinatura destas chaves ({})", wanted.iter().map(PublicKey::id).collect::<Vec<_>>().join(", ")) };
            println!("assinatura certa: {image}\n  digest: {}\n  chave:  {}", digest.encoded(), key.id());
        }
        TrustCmd::Require { images, chaves } => {
            let (images, new) = (sign::canonical(&images)?, keys(engine, &chaves)?);
            let rule = Rule { images: images.clone(), keys: new.iter().map(PublicKey::pem).collect() };
            set(engine, rule)?;
            println!("De agora em diante, {} só com a assinatura de {}.", described(&images), new.iter().map(PublicKey::id).collect::<Vec<_>>().join(" ou "));
            println!("Vale para baixar e para criar contêineres. Os que já existem continuam.");
        }
        TrustCmd::Allow { images } => {
            let images = sign::canonical(&images)?;
            set(engine, Rule { images: images.clone(), keys: Vec::new() })?;
            println!("De agora em diante, {} sem assinatura também.", described(&images));
        }
        TrustCmd::Rm { images } => {
            let images = sign::canonical(&images)?;
            sign::change_rules(root, |all| {
                let before = all.len();
                all.retain(|r| r.images != images);
                if all.len() == before { Err(rd_core::Error::other(format!("não há regra para {images}"))) } else { Ok(()) }
            })?;
            println!("regra removida: {images}");
        }
        TrustCmd::Ls => {
            let rules = sign::rules(root)?;
            if rules.is_empty() {
                println!("nenhuma regra: qualquer imagem pode ser usada, com ou sem assinatura");
                return Ok(0);
            }
            let mut table = Table::new(["IMAGENS", "ASSINADAS POR"], &[]);
            for rule in rules {
                let ids: Vec<String> = rule.public_keys()?.iter().map(PublicKey::id).collect();
                table.row([rule.images, if ids.is_empty() { "não precisa".into() } else { ids.join(" ou ") }]);
            }
            table.print();
        }
    }
    Ok(0)
}

fn set(engine: &Engine, rule: Rule) -> Result<()> {
    ensure!(rule.keys.len() <= 20, "são chaves demais para uma regra (até 20)");
    Ok(sign::change_rules(engine.store.root(), |all| {
        all.retain(|r| r.images != rule.images);
        all.push(rule);
        Ok(())
    })?)
}

fn described(images: &str) -> String {
    if images == "*" { "qualquer imagem".into() } else { images.to_string() }
}
