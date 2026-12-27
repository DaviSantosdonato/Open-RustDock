use super::*;

struct Case {
    engine: Engine,
    dir: PathBuf,
}

impl Drop for Case {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

impl Case {
    fn new(files: &[(&str, &str)]) -> Case {
        let dir = std::env::temp_dir().join(format!("rd-build-{}", random_hex(6)));
        let case = Case { engine: Engine::open_at(&dir.join("casa")).unwrap(), dir };
        for (path, text) in files {
            case.write(path, text);
        }
        case
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.dir.join("ctx").join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn try_build(&self, dockerfile: &str, change: impl FnOnce(&mut BuildOptions)) -> Result<BuildReport> {
        self.write("Dockerfile", dockerfile);
        let mut opts = BuildOptions::new(self.dir.join("ctx"));
        opts.tags = vec!["teste".into()];
        change(&mut opts);
        build(&self.engine, &opts, &mut |_| {})
    }

    fn build(&self, dockerfile: &str) -> BuildReport {
        self.try_build(dockerfile, |_| {}).unwrap()
    }

    /// A configuração e os arquivos, reabertos a partir das camadas.
    fn image(&self) -> (ImageConfig, PathBuf) {
        let digest = self.engine.store.resolve(&Reference::parse("teste").unwrap()).unwrap();
        let (manifest, config) = self.engine.store.load_image(&digest).unwrap();
        let _ = fs::remove_dir_all(self.engine.store.rootfs_dir().join(manifest.config.digest.hex()));
        let rootfs = self.engine.store.materialize_rootfs(&manifest, &config).unwrap();
        (config, rootfs)
    }

    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.image().1.join(path)).unwrap()
    }
}

#[test]
fn copies_and_remembers() {
    let case = Case::new(&[("ola.txt", "ola")]);
    let text = "FROM scratch\nCOPY ola.txt /app/\nENV A=oi\nCMD [\"/app\"]\n";
    let first = case.build(text);
    assert_eq!((first.layers, first.cached_steps, &first.tags[..]), (1, 0, &["teste:latest".to_string()][..]));
    assert_eq!(case.read("app/ola.txt"), "ola");
    assert_eq!(case.image().0.env(), ["A=oi"]);

    let again = case.build(text);
    assert_eq!((again.cached_steps, &again.image_id), (1, &first.image_id));
    assert_eq!(case.build(&text.replace("A=oi", "A=outro")).cached_steps, 1, "ENV não influi no COPY");
    assert_eq!(case.try_build(text, |o| o.no_cache = true).unwrap().cached_steps, 0);

    case.write("ola.txt", "mudou");
    let changed = case.build(text);
    assert_eq!(changed.cached_steps, 0);
    assert_ne!(changed.image_id, first.image_id);
    assert_eq!(case.read("app/ola.txt"), "mudou");
}

#[test]
fn stages_and_ignored_files() {
    let case = Case::new(&[("app.txt", "app"), ("chave.key", "x"), (".dockerignore", "*.key\nDockerfile\n")]);
    let text = "FROM scratch AS Base\nCOPY app.txt /app.txt\nFROM base AS final\nCOPY --from=0 /app.txt /copiado.txt\nCOPY . /tudo/\nWORKDIR /tudo/sub\n";
    assert_eq!(case.build(text).layers, 4);
    let (config, root) = case.image();
    assert_eq!(config.working_dir(), "/tudo/sub");
    assert!(root.join("app.txt").exists() && root.join("copiado.txt").exists() && root.join("tudo/sub").is_dir());
    assert!(!root.join("tudo/chave.key").exists() && !root.join("tudo/Dockerfile").exists());
    assert_eq!(case.build(text).cached_steps, 4);
}

#[test]
fn builds_only_what_the_target_needs() {
    let case = Case::new(&[("a", "a")]);
    let text = "ARG V=1\nFROM scratch AS um\nARG V\nENV V=$V\nCOPY a /um\nFROM scratch AS quebrada\nCOPY nada /x\nFROM um\nARG TARGETOS\nENV OS=$TARGETOS\n";
    let report = case.try_build(text, |o| {
        o.target = Some("UM".into());
        o.build_args = [("V", "2"), ("SOBRA", "x")].map(|(k, v)| (k.into(), v.into())).into();
    });
    assert_eq!(report.unwrap().warnings, ["nenhum ARG do Dockerfile usa: SOBRA"]);
    assert_eq!(case.image().0.env(), ["V=2"]);
    case.build(text);
    assert_eq!(case.image().0.env(), ["V=1", "OS=linux"]);
    assert!(case.try_build(text, |o| o.target = Some("nenhuma".into())).is_err());
    assert!(case.try_build(text, |o| o.target = Some("quebrada".into())).is_err());
}

#[test]
fn files_written_in_the_dockerfile() {
    let case = Case::new(&[]);
    case.build("FROM scratch\nENV A=1\nCOPY <<um <<\"dois\" /d/\nA=$A\num\nA=$A\ndois\n");
    assert_eq!((case.read("d/um"), case.read("d/dois")), ("A=1\n".into(), "A=$A\n".into()));
}

#[test]
fn add_opens_archives_and_copy_does_not() {
    let case = Case::new(&[("solto", "não é tar")]);
    let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(Vec::new(), Default::default()));
    let mut header = tar::Header::new_gnu();
    header.set_size(2);
    header.set_mode(0o640);
    tar.append_data(&mut header, "dentro/a", &b"oi"[..]).unwrap();
    fs::write(case.dir.join("ctx/x.tgz"), tar.into_inner().unwrap().finish().unwrap()).unwrap();
    case.build("FROM scratch\nADD x.tgz solto /a/\nCOPY x.tgz /b/\n");
    let root = case.image().1;
    assert_eq!(fs::read_to_string(root.join("a/dentro/a")).unwrap(), "oi");
    assert!(root.join("a/solto").exists() && root.join("b/x.tgz").exists() && !root.join("a/x.tgz").exists());
}

#[test]
fn onbuild_runs_in_the_next_image() {
    let case = Case::new(&[("a", "a")]);
    case.try_build("FROM scratch\nONBUILD COPY a /herdado\n", |o| {
        o.tags = vec!["base-teste".into()];
        o.platform = Some("linux/amd64".into());
    })
    .unwrap();
    case.try_build("FROM base-teste\nENV X=1\n", |o| o.platform = Some("linux/amd64".into())).unwrap();
    assert_eq!(case.read("herdado"), "a");
    assert!(case.image().0.config.on_build.is_none());
}

#[test]
fn mistakes_are_explained() {
    let case = Case::new(&[("a", "a"), ("b", "b")]);
    for (text, want) in [
        ("COPY a /\n", "FROM"),
        ("", "FROM"),
        ("FROM scratch\nCOPY nada /\n", "linha 2"),
        ("FROM scratch\nCOPY a b /x\n", "terminar com /"),
        ("FROM scratch\nCOPY z* /x/\n", "nenhum arquivo"),
        ("FROM scratch\nCOPY --inventada a /\n", "--inventada"),
        ("FROM scratch\nINVENTADA x\n", "INVENTADA"),
        ("FROM scratch AS\n", "FROM imagem"),
    ] {
        let error = case.try_build(text, |_| {}).unwrap_err().to_string();
        assert!(error.contains(want), "{text:?}: {error}");
    }
    assert!(case.try_build("FROM scratch\n", |o| o.tags = vec!["a@b".into()]).is_err());
}
