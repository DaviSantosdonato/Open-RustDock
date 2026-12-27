#![allow(deprecated)]

use super::*;
use std::io::Write;
use tar::{Builder, EntryType, Header};

struct Tmp(PathBuf);

impl Tmp {
    fn new() -> Tmp {
        let dir = std::env::temp_dir().join(format!("rd-layer-{}", crate::store::random_hex(6)));
        fs::create_dir_all(&dir).unwrap();
        Tmp(dir)
    }
    fn text(&self, path: &str) -> Option<String> {
        fs::read_to_string(self.0.join(path)).ok()
    }
}

impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// `a/` é pasta, `a -> b` é link, `a => b` é outro nome para o mesmo arquivo.
fn layer(items: &[(&str, &str)]) -> Vec<u8> {
    let mut tar = Builder::new(Vec::new());
    for (name, data) in items {
        let mut h = Header::new_gnu();
        h.set_mtime(1_600_000_000);
        h.set_mode(0o644);
        h.set_size(0);
        if let Some((name, target)) = name.split_once(" -> ") {
            h.set_entry_type(EntryType::Symlink);
            tar.append_link(&mut h, name, target).unwrap();
        } else if let Some((name, target)) = name.split_once(" => ") {
            h.set_entry_type(EntryType::Link);
            tar.append_link(&mut h, name, target).unwrap();
        } else if name.ends_with('/') {
            h.set_entry_type(EntryType::Directory);
            h.set_mode(0o755);
            tar.append_data(&mut h, name, io::empty()).unwrap();
        } else {
            h.set_size(data.len() as u64);
            tar.append_data(&mut h, name, data.as_bytes()).unwrap();
        }
    }
    tar.into_inner().unwrap()
}

/// Um tar com o nome cru, sem as conferências de quem o cria.
fn raw(name: &str) -> Vec<u8> {
    let mut h = Header::new_gnu();
    h.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
    h.set_mode(0o644);
    h.set_size(1);
    h.set_cksum();
    let mut out = h.as_bytes().to_vec();
    out.push(b'x');
    out.resize(2048, 0);
    out
}

#[test]
fn applies_and_removes() {
    let t = Tmp::new();
    let base = [("etc/", ""), ("etc/a", "a"), ("etc/b", "b"), ("dir/", ""), ("dir/velho", "v"), ("dir/sub/x", "x"), ("troca/", ""), ("troca/y", "y")];
    extract_layer(&layer(&base)[..], &t.0, None).unwrap();
    let when = fs::metadata(t.0.join("etc")).unwrap();
    assert_eq!(filetime::FileTime::from_last_modification_time(&when).unix_seconds(), 1_600_000_000);
    // O que a própria camada pôs antes do aviso de esvaziar fica.
    let next = [("dir/novo", "n"), ("dir/.wh..wh..opq", ""), ("etc/.wh.a", ""), ("etc/.wh..wh.plnk", ""), ("troca", "arquivo")];
    extract_layer(&layer(&next)[..], &t.0, None).unwrap();
    assert_eq!((t.text("etc/a"), t.text("etc/b")), (None, Some("b".into())));
    assert_eq!((t.text("dir/velho"), t.text("dir/sub/x"), t.text("dir/novo")), (None, None, Some("n".into())));
    assert_eq!(t.text("troca").as_deref(), Some("arquivo"));
}

#[test]
fn never_leaves_the_root() {
    let t = Tmp::new();
    let root = t.0.join("raiz");
    assert!(extract_layer(&raw("../fora")[..], &root, None).is_err());
    extract_layer(&raw("/abs")[..], &root, None).unwrap();
    assert_eq!(t.text("raiz/abs").as_deref(), Some("x"));
    assert!(extract_layer(&layer(&[("a => ../../fora", "")])[..], &root, None).is_err());
    extract_layer(&layer(&[("x/.wh...", ""), ("x/.wh.", "")])[..], &root, None).unwrap();
    assert!(t.0.exists() && t.text("fora").is_none());
}

#[test]
fn checks_the_digest() {
    let t = Tmp::new();
    let data = layer(&[("a", "1")]);
    let right = Digest::sha256_bytes(&data);
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    gz.write_all(&data).unwrap();
    let gz = gz.finish().unwrap();
    assert_eq!(extract_layer(&gz[..], &t.0, Some(&right)).unwrap(), right);
    assert!(extract_layer(&gz[..], &t.0, Some(&Digest::sha256_bytes(b"outra"))).is_err());
    assert!(extract_layer(&gz[..gz.len() / 2], &t.0, None).is_err());
}

#[test]
fn a_layer_repeats_the_changes() {
    let t = Tmp::new();
    let (work, copy, out) = (t.0.join("a"), t.0.join("b"), t.0.join("l.tar.gz"));
    let base = [("igual", "1"), ("some", "2"), ("sub/", ""), ("sub/muda", "3"), ("longe/", ""), ("longe/x", ""), ("vira/", ""), ("vira/x", "")];
    extract_layer(&layer(&base)[..], &work, None).unwrap();
    copy_tree(&work, &copy).unwrap();
    let before = Snapshot::take(&work).unwrap();
    fs::remove_file(work.join("some")).unwrap();
    fs::remove_dir_all(work.join("longe")).unwrap();
    fs::remove_dir_all(work.join("vira")).unwrap();
    fs::write(work.join("vira"), "arquivo").unwrap();
    fs::write(work.join("sub/muda"), "mudou").unwrap();
    fs::create_dir(work.join("nova")).unwrap();

    let after = Snapshot::take(&work).unwrap();
    let made = write_layer(&before, &after, &work, &out).unwrap();
    let bytes = fs::read(&out).unwrap();
    assert_eq!((made.digest, made.size), (Digest::sha256_bytes(&bytes), bytes.len() as u64));
    let mut names: Vec<String> = Vec::new();
    for e in tar::Archive::new(decode::decoded(&bytes[..]).unwrap()).entries().unwrap() {
        names.push(e.unwrap().path().unwrap().to_string_lossy().trim_end_matches('/').to_string());
    }
    names.sort();
    names.retain(|n| n != "sub");
    assert_eq!(names, [".wh.longe", ".wh.some", "nova", "sub/muda", "vira"]);
    extract_layer(&bytes[..], &copy, Some(&made.diff_id)).unwrap();
    assert_eq!(t.text("b/sub/muda").as_deref(), Some("mudou"));
    assert_eq!((t.text("b/some"), t.text("b/igual"), t.text("b/vira")), (None, Some("1".into()), Some("arquivo".into())));
    assert!(copy.join("nova").is_dir() && !copy.join("longe").exists());
}

#[cfg(unix)]
#[test]
fn links() {
    use std::os::unix::fs::MetadataExt;
    let t = Tmp::new();
    let root = t.0.join("raiz");
    fs::create_dir_all(t.0.join("fora")).unwrap();
    let base = [("usr/bin/", ""), ("bin -> usr/bin", ""), ("sai -> ../../../fora", ""), ("abs -> /usr", ""), ("volta -> volta", "")];
    extract_layer(&layer(&base)[..], &root, None).unwrap();
    let next = [("bin/ola", "oi"), ("bin/ola2 => bin/ola", ""), ("sai/x", "preso"), ("solto -> /etc/shadow", ""), ("solto2 => solto", "")];
    extract_layer(&layer(&next)[..], &root, None).unwrap();
    assert_eq!(t.text("raiz/usr/bin/ola").as_deref(), Some("oi"));
    assert_eq!((t.text("raiz/fora/x").as_deref(), t.text("fora/x")), (Some("preso"), None));
    assert!(fs::symlink_metadata(root.join("solto2")).unwrap().is_symlink());
    assert_eq!(resolve_in_root(&root, Path::new("/abs/bin/x"), true).unwrap(), root.join("usr/bin/x"));
    assert_eq!(resolve_in_root(&root, Path::new("bin"), false).unwrap(), root.join("bin"));
    assert_eq!(resolve_in_root(&root, Path::new("../../.."), true).unwrap(), root);
    assert!(resolve_in_root(&root, Path::new("volta/x"), true).is_err());

    // Dois nomes, um arquivo: continua assim na cópia e na camada.
    let same = |root: &Path| {
        let ino = |n: &str| fs::metadata(root.join("usr/bin").join(n)).unwrap().ino();
        ino("ola") == ino("ola2")
    };
    let (copy, made, out) = (t.0.join("copia"), t.0.join("feita"), t.0.join("l"));
    copy_tree(&root, &copy).unwrap();
    write_layer(&Snapshot::default(), &Snapshot::take(&root).unwrap(), &root, &out).unwrap();
    extract_layer(File::open(&out).unwrap(), &made, None).unwrap();
    assert!(same(&root) && same(&copy) && same(&made));
    // Uma pasta no lugar do link toma o lugar dele.
    extract_layer(&layer(&[("bin/", "")])[..], &made, None).unwrap();
    assert!(is_real_dir(&made.join("bin")) && made.join("usr/bin/ola").exists());
}

#[cfg(unix)]
use std::fs::File;
