//! O bastante de markdown para ler a página de uma imagem do Docker Hub.

use super::*;

enum Block {
    Title(String, f32),
    Text(String),
    Item(String),
    Code(String),
}

/// Sem os enfeites: links viram o texto deles e as imagens somem.
pub fn plain(line: &str) -> String {
    let (mut out, mut rest) = (String::new(), line);
    while let Some(c) = rest.chars().next() {
        // Um selo dentro de um link: `[![x](y)](z)`.
        if let Some(after) = rest.strip_prefix("[![").and_then(|r| r.split_once(")](")).and_then(|r| r.1.split_once(')')) {
            rest = after.1;
            continue;
        }
        let image = rest.starts_with("![");
        let link = rest.strip_prefix("![").or(rest.strip_prefix('[')).and_then(|r| r.split_once("](")).and_then(|(label, r)| Some((label, r.split_once(')')?.1)));
        if let Some((label, after)) = link.filter(|(label, _)| !label.contains('[')) {
            if !image {
                out.push_str(&plain(label));
            }
            rest = after;
            continue;
        }
        let tag = rest.strip_prefix('<').and_then(|r| r.split_once('>'));
        if let Some((tag, after)) = tag.filter(|(t, _)| t.starts_with(|c: char| c.is_ascii_alphabetic() || c == '/' || c == '!')) {
            if tag.starts_with("http") {
                out.push_str(tag);
            }
            rest = after;
            continue;
        }
        if let Some(after) = rest.strip_prefix("**") {
            rest = after;
            continue;
        }
        rest = &rest[c.len_utf8()..];
        let escape = c == '\\' && rest.starts_with(|c: char| c.is_ascii_punctuation());
        if c != '`' && !escape {
            out.push(c);
        }
    }
    out.trim().to_string()
}

fn blocks(markdown: &str) -> Vec<Block> {
    let mut out = Vec::new();
    let mut code: Option<String> = None;
    let mut text = String::new();
    // A linha de baixo de um item ainda é dele.
    let mut in_item = false;
    let flush = |text: &mut String, out: &mut Vec<Block>| out.push(Block::Text(plain(&std::mem::take(text))));
    for line in markdown.lines() {
        let bare = line.trim();
        let after_item = std::mem::take(&mut in_item);
        if bare.starts_with("```") {
            match code.take() {
                Some(done) => out.push(Block::Code(done.trim_end().into())),
                None => {
                    flush(&mut text, &mut out);
                    code = Some(String::new());
                }
            }
        } else if let Some(code) = &mut code {
            code.push_str(line);
            code.push('\n');
        } else if bare.is_empty() {
            flush(&mut text, &mut out);
        } else if bare.starts_with('#') {
            flush(&mut text, &mut out);
            out.push(Block::Title(plain(bare.trim_matches('#')), if bare.starts_with("##") { 15.0 } else { 18.0 }));
        } else if let Some(item) = ["- ", "* ", "+ ", "-\t", "*\t"].iter().find_map(|m| bare.strip_prefix(m)) {
            flush(&mut text, &mut out);
            out.push(Block::Item(plain(item)));
            in_item = true;
        } else if let (true, Some(Block::Item(item))) = (after_item, out.last_mut()) {
            *item = format!("{item} {}", plain(bare));
            in_item = true;
        } else if let Some(inside) = line.strip_prefix("    ").filter(|_| text.is_empty()) {
            // O espaço no começo também marca código.
            match out.last_mut() {
                Some(Block::Code(code)) => *code = format!("{code}\n{inside}"),
                _ => out.push(Block::Code(inside.into())),
            }
        } else {
            text.push_str(bare);
            text.push(' ');
        }
    }
    flush(&mut text, &mut out);
    out.extend(code.map(|c| Block::Code(c.trim_end().into())));
    out.retain(|b| !matches!(b, Block::Title(t, _) | Block::Item(t) | Block::Text(t) if t.is_empty()));
    out
}

pub fn show(ui: &mut egui::Ui, p: &Palette, source: &str) {
    ui.set_max_width(820.0);
    let body = |t: String| egui::Label::new(RichText::new(t).color(p.text2)).wrap();
    for block in blocks(source) {
        match block {
            Block::Title(t, size) => {
                ui.add_space(6.0);
                ui.add(egui::Label::new(theme::strong(t, size)).wrap());
            }
            Block::Text(t) => drop(ui.add(body(t))),
            Block::Item(t) => drop(ui.horizontal_top(|ui| {
                ui.add_space(6.0);
                ui.label(RichText::new("•").color(p.text3));
                ui.add(body(t));
            })),
            Block::Code(t) => drop(theme::well(p).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.add(egui::Label::new(RichText::new(t).monospace()).wrap().selectable(true));
            })),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_page_of_an_image() {
        let source = "# Título **forte**\n\nVeja [o site](https://x.y) e `isto`.\ncontinua\n\n![selo](a)[![x](y)](z)\n\n- um\n  só\n* dois <br>\n\n```console\n$ docker run x\n```\n\nfim\n\n    outro\n    bloco\n";
        let got: Vec<String> = blocks(source).into_iter().map(|b| match b {
            Block::Title(t, _) => format!("T {t}"),
            Block::Text(t) => format!("P {t}"),
            Block::Item(t) => format!("I {t}"),
            Block::Code(t) => format!("C {t}"),
        }).collect();
        assert_eq!(got, ["T Título forte", "P Veja o site e isto. continua", "I um só", "I dois", "C $ docker run x", "P fim", "C outro\nbloco"]);
        assert_eq!((plain("a < b e c > d"), plain("2 * 3"), plain("<https://a.b>")), ("a < b e c > d".into(), "2 * 3".into(), "https://a.b".into()));
    }
}
