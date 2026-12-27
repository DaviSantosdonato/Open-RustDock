//! Definição da linha de comando (clap).

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};

use rd_engine::PullPolicy;

#[derive(Parser, Debug)]
#[command(
    name = "rustdock",
    version,
    about = "Open RustDock: contêineres Linux com motor próprio em Rust",
    long_about = "Open RustDock: contêineres Linux com motor próprio em Rust, sem Docker, containerd ou runc por baixo.\n\nOs dados ficam em ~/.rustdock, ou na pasta indicada em RUSTDOCK_HOME. Contêineres rodam no Linux. No Windows este programa cuida de imagens e registros, e o aplicativo Open RustDock roda os contêineres pelo WSL 2."
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Cmd,
}

#[derive(Subcommand, Debug)]
pub enum Cmd {
    /// Roda um contêiner (cria e inicia)
    #[command(disable_help_flag = true)]
    Run(RunArgs),
    /// Cria um contêiner sem iniciar
    #[command(disable_help_flag = true)]
    Create(CreateArgs),
    /// Inicia um ou mais contêineres já criados
    Start(StartArgs),
    /// Lista contêineres
    #[command(alias = "list")]
    Ps(PsArgs),
    /// Para contêineres em execução (SIGTERM e, depois do tempo, SIGKILL)
    Stop(StopArgs),
    /// Reinicia contêineres
    Restart(StopArgs),
    /// Manda um sinal ao processo principal do contêiner
    Kill(KillArgs),
    /// Remove contêineres
    #[command(alias = "remove")]
    Rm(RmArgs),
    /// Mostra os logs (stdout + stderr) de um contêiner
    Logs(LogsArgs),
    /// Executa um comando dentro de um contêiner em execução
    Exec(ExecArgs),
    /// Espera o contêiner terminar e imprime o código de saída
    Wait(WaitArgs),
    /// Constrói uma imagem a partir de um Dockerfile
    Build(BuildArgs),
    /// Baixa uma imagem de um registro
    Pull(PullArgs),
    /// Envia uma imagem local para o registro
    Push(PushArgs),
    /// Lista as imagens locais
    #[command(alias = "image")]
    Images(ImagesArgs),
    /// Remove imagens (ou tags) locais
    Rmi(RmiArgs),
    /// Dá uma nova tag a uma imagem local
    Tag(TagArgs),
    /// Mostra os detalhes de uma imagem ou contêiner (JSON)
    Inspect(InspectArgs),
    /// Mostra o histórico de camadas de uma imagem
    History(HistoryArgs),
    /// Busca imagens no Docker Hub
    Search(SearchArgs),
    /// Entra em um registro de imagens
    Login(LoginArgs),
    /// Sai de um registro de imagens
    Logout(LogoutArgs),
    /// Vários contêineres juntos, descritos em um compose.yaml
    Compose(ComposeArgs),
    /// Volumes persistentes
    #[command(subcommand)]
    Volume(VolumeCmd),
    /// Redes de contêineres
    #[command(subcommand)]
    Network(NetworkCmd),
    /// Uso de disco e limpeza
    #[command(subcommand)]
    System(SystemCmd),
    /// Mostra informações do motor e do armazenamento
    Info,
    /// Mostra a versão
    Version,
    /// Procura e instala uma versão nova do RustDock
    Update(UpdateArgs),
    /// Confere o armazenamento e o ambiente sem alterar nada
    #[command(name = "self-test")]
    SelfTest,
    /// Protocolo local do aplicativo desktop
    #[command(name = "__desktop-api", hide = true)]
    DesktopApi,
    /// Troca o motor instalado pelo que chegar na entrada padrão
    #[command(name = "__engine-replace", hide = true)]
    EngineReplace,

    // ---- subcomandos internos (chamados pelo próprio motor) ----
    #[command(name = "__supervise", hide = true)]
    Supervise {
        id: String,
    },
    #[command(name = "__init", hide = true)]
    Init,
    #[command(name = "__exec", hide = true)]
    ExecInternal,
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum PullWhen {
    /// Baixa só se a imagem ainda não estiver local
    Missing,
    /// Sempre consulta o registro
    Always,
    /// Nunca baixa; usa só o que já está local
    Never,
}

impl PullWhen {
    pub fn to_policy(self) -> PullPolicy {
        match self {
            PullWhen::Missing => PullPolicy::Missing,
            PullWhen::Always => PullPolicy::Always,
            PullWhen::Never => PullPolicy::Never,
        }
    }
}

/// Flags comuns a `run` e `create`.
#[derive(Args, Debug, Clone)]
pub struct CommonRunArgs {
    /// Nome do contêiner
    #[arg(long, value_name = "NOME")]
    pub name: Option<String>,
    /// Variável de ambiente (CHAVE=VALOR); pode repetir
    #[arg(short = 'e', long = "env", value_name = "CHAVE=VALOR")]
    pub env: Vec<String>,
    /// Arquivo com variáveis de ambiente (uma CHAVE=VALOR por linha)
    #[arg(long = "env-file", value_name = "ARQUIVO")]
    pub env_file: Vec<PathBuf>,
    /// Diretório de trabalho dentro do contêiner
    #[arg(short = 'w', long, value_name = "DIRETÓRIO")]
    pub workdir: Option<String>,
    /// Usuário (nome ou uid[:gid])
    #[arg(short = 'u', long, value_name = "USUÁRIO")]
    pub user: Option<String>,
    /// Hostname do contêiner
    #[arg(short = 'h', long, value_name = "NOME")]
    pub hostname: Option<String>,
    /// Aloca um terminal virtual (-t)
    #[arg(short = 't', long)]
    pub tty: bool,
    /// Mantém a entrada padrão aberta (-i)
    #[arg(short = 'i', long = "interactive")]
    pub interactive: bool,
    /// Publica uma porta: [ip:]porta_do_computador:porta_do_contêiner[/udp]
    #[arg(short = 'p', long = "publish", value_name = "[IP:]PORTA:PORTA")]
    pub publish: Vec<String>,
    /// Monta um volume ou pasta: [origem:]destino[:ro]
    #[arg(short = 'v', long = "volume", value_name = "[ORIGEM:]DESTINO[:ro]")]
    pub volume: Vec<String>,
    /// Montagem declarativa: type=bind|volume|tmpfs,source=...,target=...[,readonly]
    #[arg(long = "mount", value_name = "ESPECIFICAÇÃO")]
    pub mount: Vec<String>,
    /// Rede: bridge (padrão), host, none ou uma rede criada com `network create`
    #[arg(long, value_name = "REDE")]
    pub network: Option<String>,
    /// Quando religar sozinho: no (padrão), on-failure[:N], always ou unless-stopped
    #[arg(long, value_name = "POLÍTICA")]
    pub restart: Option<String>,
    /// Remove o contêiner quando ele parar
    #[arg(long = "rm")]
    pub auto_remove: bool,
    /// Rótulo CHAVE[=VALOR]; pode repetir
    #[arg(short = 'l', long = "label", value_name = "CHAVE=VALOR")]
    pub label: Vec<String>,
    /// Limite de memória (ex.: 512m, 1g)
    #[arg(short = 'm', long, value_name = "TAMANHO")]
    pub memory: Option<String>,
    /// Limite de CPUs (ex.: 1.5)
    #[arg(long, value_name = "NÚMERO")]
    pub cpus: Option<f64>,
    /// Limite de processos (PIDs)
    #[arg(long = "pids-limit", value_name = "N")]
    pub pids_limit: Option<u64>,
    /// Sinal de parada (padrão: o STOPSIGNAL da imagem ou SIGTERM)
    #[arg(long = "stop-signal", value_name = "SINAL")]
    pub stop_signal: Option<String>,
    /// Segundos de espera antes do SIGKILL ao parar (padrão: 10)
    #[arg(long = "stop-timeout", value_name = "SEGUNDOS")]
    pub stop_timeout: Option<u64>,
    /// Sobrescreve o ENTRYPOINT da imagem (ex.: --entrypoint "/bin/sh -c")
    #[arg(long, value_name = "COMANDO")]
    pub entrypoint: Option<String>,
    /// Plataforma da imagem (ex.: linux/amd64)
    #[arg(long, value_name = "PLATAFORMA")]
    pub platform: Option<String>,
    /// Quando baixar a imagem: missing (padrão), always ou never
    #[arg(long, value_enum, default_value_t = PullWhen::Missing, value_name = "POLÍTICA")]
    pub pull: PullWhen,
    /// Mostra esta ajuda
    #[arg(long, action = clap::ArgAction::Help)]
    pub help: Option<bool>,
    /// Imagem (nome:tag ou ID local)
    #[arg(value_name = "IMAGEM")]
    pub image: String,
    /// Comando e argumentos (sobrescrevem o CMD da imagem)
    #[arg(trailing_var_arg = true, allow_hyphen_values = true, value_name = "COMANDO")]
    pub command: Vec<String>,
}

#[derive(Args, Debug)]
pub struct RunArgs {
    /// Roda em segundo plano e imprime o ID do contêiner
    #[arg(short = 'd', long)]
    pub detach: bool,
    #[command(flatten)]
    pub common: CommonRunArgs,
}

#[derive(Args, Debug)]
pub struct CreateArgs {
    #[command(flatten)]
    pub common: CommonRunArgs,
}

#[derive(Args, Debug)]
pub struct StartArgs {
    /// Acompanha a saída e espera terminar (primeiro plano)
    #[arg(short = 'a', long = "attach")]
    pub attach: bool,
    /// Um ou mais contêineres (nome ou ID)
    #[arg(required = true, value_name = "CONTÊINER")]
    pub containers: Vec<String>,
}

#[derive(Args, Debug)]
pub struct PsArgs {
    /// Mostra todos os contêineres, inclusive os parados
    #[arg(short = 'a', long)]
    pub all: bool,
    /// Mostra só os IDs
    #[arg(short = 'q', long)]
    pub quiet: bool,
}

#[derive(Args, Debug)]
pub struct StopArgs {
    /// Segundos de espera antes do SIGKILL
    #[arg(short = 't', long = "time", value_name = "SEGUNDOS")]
    pub time: Option<u64>,
    /// Um ou mais contêineres (nome ou ID)
    #[arg(required = true, value_name = "CONTÊINER")]
    pub containers: Vec<String>,
}

#[derive(Args, Debug)]
pub struct KillArgs {
    /// Sinal: nome (SIGTERM, TERM) ou número; padrão KILL
    #[arg(short = 's', long, value_name = "SINAL")]
    pub signal: Option<String>,
    /// Um ou mais contêineres (nome ou ID)
    #[arg(required = true, value_name = "CONTÊINER")]
    pub containers: Vec<String>,
}

#[derive(Args, Debug)]
pub struct RmArgs {
    /// Força a remoção de um contêiner em execução
    #[arg(short = 'f', long)]
    pub force: bool,
    /// Remove também os volumes anônimos montados nele
    #[arg(short = 'v', long = "volumes")]
    pub volumes: bool,
    /// Um ou mais contêineres (nome ou ID)
    #[arg(required = true, value_name = "CONTÊINER")]
    pub containers: Vec<String>,
}

#[derive(Args, Debug)]
pub struct LogsArgs {
    /// Continua acompanhando o log até o contêiner parar
    #[arg(short = 'f', long)]
    pub follow: bool,
    /// Mostra só as últimas N linhas (padrão: todas; "all" = todas)
    #[arg(long, value_name = "N")]
    pub tail: Option<String>,
    /// Contêiner (nome ou ID)
    #[arg(value_name = "CONTÊINER")]
    pub container: String,
}

#[derive(Args, Debug)]
pub struct ExecArgs {
    /// Mantém a entrada aberta (o exec do RustDock já herda a entrada por padrão)
    #[arg(short = 'i', long = "interactive")]
    pub interactive: bool,
    /// Aloca um terminal virtual (-t)
    #[arg(short = 't', long)]
    pub tty: bool,
    /// Variável de ambiente (CHAVE=VALOR); pode repetir
    #[arg(short = 'e', long = "env", value_name = "CHAVE=VALOR")]
    pub env: Vec<String>,
    /// Diretório de trabalho dentro do contêiner
    #[arg(short = 'w', long, value_name = "DIRETÓRIO")]
    pub workdir: Option<String>,
    /// Usuário (nome ou uid[:gid])
    #[arg(short = 'u', long, value_name = "USUÁRIO")]
    pub user: Option<String>,
    /// Contêiner em execução (nome ou ID)
    #[arg(value_name = "CONTÊINER")]
    pub container: String,
    /// Comando e argumentos
    #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true, value_name = "COMANDO")]
    pub command: Vec<String>,
}

#[derive(Args, Debug)]
pub struct WaitArgs {
    /// Um ou mais contêineres (nome ou ID)
    #[arg(required = true, value_name = "CONTÊINER")]
    pub containers: Vec<String>,
}

#[derive(Args, Debug)]
pub struct BuildArgs {
    /// Nome e tag da imagem (ex.: -t minha/app:1.0); pode repetir
    #[arg(short = 't', long = "tag", value_name = "NOME:TAG")]
    pub tags: Vec<String>,
    /// Caminho do Dockerfile (padrão: <contexto>/Dockerfile; - lê da entrada)
    #[arg(short = 'f', long = "file", value_name = "ARQUIVO")]
    pub file: Option<PathBuf>,
    /// Argumento de build: NOME=VALOR (ou só NOME para herdar do ambiente); pode repetir
    #[arg(long = "build-arg", value_name = "NOME=VALOR")]
    pub build_args: Vec<String>,
    /// Ignora o cache de build
    #[arg(long = "no-cache")]
    pub no_cache: bool,
    /// Constrói só até esta etapa
    #[arg(long, value_name = "ETAPA")]
    pub target: Option<String>,
    /// Sempre consulta o registro para as imagens base
    #[arg(long)]
    pub pull: bool,
    /// Plataforma da imagem (padrão: a deste computador)
    #[arg(long, value_name = "PLATAFORMA")]
    pub platform: Option<String>,
    /// Rótulo aplicado à imagem final (CHAVE=VALOR); pode repetir
    #[arg(long = "label", value_name = "CHAVE=VALOR")]
    pub labels: Vec<String>,
    /// Diretório de contexto do build
    #[arg(default_value = ".", value_name = "CONTEXTO")]
    pub context: PathBuf,
}

#[derive(Args, Debug)]
pub struct PullArgs {
    /// Imagem (ex.: alpine:3.20, ghcr.io/dono/app:1.0)
    #[arg(value_name = "IMAGEM")]
    pub image: String,
    /// Plataforma (padrão: a deste computador)
    #[arg(long, value_name = "PLATAFORMA")]
    pub platform: Option<String>,
}

#[derive(Args, Debug)]
pub struct PushArgs {
    /// Imagem local com tag (ex.: usuario/app:1.0)
    #[arg(value_name = "IMAGEM")]
    pub image: String,
}

#[derive(Args, Debug)]
pub struct ImagesArgs {
    /// Mostra só os IDs
    #[arg(short = 'q', long)]
    pub quiet: bool,
}

#[derive(Args, Debug)]
pub struct RmiArgs {
    /// Remove a imagem mesmo com várias tags ou em uso por contêiner
    #[arg(short = 'f', long)]
    pub force: bool,
    /// Uma ou mais imagens (nome:tag ou ID)
    #[arg(required = true, value_name = "IMAGEM")]
    pub images: Vec<String>,
}

#[derive(Args, Debug)]
pub struct TagArgs {
    /// Imagem local de origem (nome:tag ou ID)
    #[arg(value_name = "ORIGEM")]
    pub source: String,
    /// Novo nome:tag
    #[arg(value_name = "DESTINO")]
    pub target: String,
}

#[derive(Args, Debug)]
pub struct InspectArgs {
    /// Imagem (nome:tag ou ID) ou contêiner (nome ou ID)
    #[arg(value_name = "IMAGEM_OU_CONTÊINER")]
    pub target: String,
}

#[derive(Args, Debug)]
pub struct HistoryArgs {
    /// Imagem local (nome:tag ou ID)
    #[arg(value_name = "IMAGEM")]
    pub image: String,
}

#[derive(Args, Debug)]
pub struct SearchArgs {
    /// Termo de busca (ex.: nginx)
    #[arg(value_name = "TERMO")]
    pub query: String,
}

#[derive(Args, Debug)]
pub struct LoginArgs {
    /// Servidor do registro
    #[arg(value_name = "SERVIDOR", default_value = "docker.io")]
    pub server: String,
    /// Usuário
    #[arg(short = 'u', long, value_name = "USUÁRIO")]
    pub username: Option<String>,
    /// Senha (prefira a pergunta interativa ou --password-stdin)
    #[arg(short = 'p', long, value_name = "SENHA")]
    pub password: Option<String>,
    /// Lê a senha de uma linha da entrada padrão
    #[arg(long = "password-stdin")]
    pub password_stdin: bool,
}

#[derive(Args, Debug)]
pub struct LogoutArgs {
    /// Servidor do registro
    #[arg(value_name = "SERVIDOR", default_value = "docker.io")]
    pub server: String,
}

#[derive(Args, Debug)]
pub struct ComposeArgs {
    /// Arquivo do projeto (padrão: compose.yaml ou docker-compose.yml); pode repetir para juntar
    #[arg(short = 'f', long, value_name = "ARQUIVO")]
    pub file: Vec<PathBuf>,
    /// Nome do projeto (padrão: o da pasta)
    #[arg(short = 'p', long = "project-name", value_name = "NOME")]
    pub project_name: Option<String>,
    /// Liga os serviços deste perfil; pode repetir
    #[arg(long, value_name = "PERFIL")]
    pub profile: Vec<String>,
    /// Arquivo de variáveis no lugar do .env da pasta
    #[arg(long = "env-file", value_name = "ARQUIVO")]
    pub env_file: Vec<PathBuf>,
    /// Pasta de onde partem os caminhos do arquivo
    #[arg(long = "project-directory", value_name = "PASTA")]
    pub project_directory: Option<PathBuf>,
    #[command(subcommand)]
    pub command: ComposeCmd,
}

#[derive(Args, Debug)]
pub struct ComposeUp {
    /// Deixa rodando em segundo plano
    #[arg(short = 'd', long)]
    pub detach: bool,
    /// Constrói as imagens de novo antes de subir
    #[arg(long, conflicts_with = "no_build")]
    pub build: bool,
    /// Não constrói nada, mesmo se faltar
    #[arg(long = "no-build")]
    pub no_build: bool,
    /// Quando baixar as imagens: missing, always ou never
    #[arg(long, value_enum, value_name = "POLÍTICA")]
    pub pull: Option<PullWhen>,
    /// Recria os contêineres mesmo sem mudança
    #[arg(long = "force-recreate", conflicts_with = "no_recreate")]
    pub force_recreate: bool,
    /// Não recria os que já existem, mesmo com mudança
    #[arg(long = "no-recreate")]
    pub no_recreate: bool,
    /// Não sobe os serviços de que estes dependem
    #[arg(long = "no-deps")]
    pub no_deps: bool,
    /// Remove contêineres de serviços que saíram do arquivo
    #[arg(long = "remove-orphans")]
    pub remove_orphans: bool,
    /// Quantos contêineres de um serviço; pode repetir
    #[arg(long, value_name = "SERVIÇO=NÚMERO")]
    pub scale: Vec<String>,
    /// Espera tudo ficar pronto e deixa em segundo plano
    #[arg(long)]
    pub wait: bool,
    /// Desiste de esperar depois deste tempo
    #[arg(long = "wait-timeout", value_name = "SEGUNDOS")]
    pub wait_timeout: Option<u64>,
    /// Segundos de espera antes do SIGKILL ao parar
    #[arg(short = 't', long, value_name = "SEGUNDOS")]
    pub timeout: Option<u64>,
    /// Só estes serviços (e aqueles de que dependem)
    #[arg(value_name = "SERVIÇO")]
    pub services: Vec<String>,
}

#[derive(Subcommand, Debug)]
pub enum ComposeCmd {
    /// Cria e inicia os contêineres do projeto
    Up(ComposeUp),
    /// Para e remove os contêineres e as redes do projeto
    Down {
        /// Apaga também os volumes do projeto, com os dados
        #[arg(short = 'v', long)]
        volumes: bool,
        /// Remove também as imagens: local (as construídas aqui) ou all
        #[arg(long, value_name = "QUAIS", value_parser = ["local", "all"])]
        rmi: Option<String>,
        /// Segundos de espera antes do SIGKILL
        #[arg(short = 't', long, value_name = "SEGUNDOS")]
        timeout: Option<u64>,
        /// Aceito por compatibilidade: aqui sempre sai tudo do projeto
        #[arg(long = "remove-orphans")]
        remove_orphans: bool,
    },
    /// Lista os contêineres do projeto
    Ps {
        /// Mostra também os parados
        #[arg(short = 'a', long)]
        all: bool,
        /// Mostra só os IDs
        #[arg(short = 'q', long)]
        quiet: bool,
        #[arg(value_name = "SERVIÇO")]
        services: Vec<String>,
    },
    /// Mostra o que os contêineres escreveram
    Logs {
        /// Continua acompanhando
        #[arg(short = 'f', long)]
        follow: bool,
        /// Só as últimas N linhas de cada um
        #[arg(short = 'n', long, value_name = "N")]
        tail: Option<String>,
        /// Sem o nome do contêiner em cada linha
        #[arg(long = "no-log-prefix")]
        no_log_prefix: bool,
        #[arg(value_name = "SERVIÇO")]
        services: Vec<String>,
    },
    /// Constrói as imagens dos serviços que têm build:
    Build {
        /// Ignora o cache
        #[arg(long = "no-cache")]
        no_cache: bool,
        /// Confere se a imagem de base tem versão nova
        #[arg(long)]
        pull: bool,
        #[arg(value_name = "SERVIÇO")]
        services: Vec<String>,
    },
    /// Baixa as imagens do projeto
    Pull {
        #[arg(value_name = "SERVIÇO")]
        services: Vec<String>,
    },
    /// Inicia os contêineres que já existem
    Start {
        #[arg(value_name = "SERVIÇO")]
        services: Vec<String>,
    },
    /// Para os contêineres, sem remover
    Stop {
        /// Segundos de espera antes do SIGKILL
        #[arg(short = 't', long, value_name = "SEGUNDOS")]
        timeout: Option<u64>,
        #[arg(value_name = "SERVIÇO")]
        services: Vec<String>,
    },
    /// Reinicia os contêineres
    Restart {
        /// Segundos de espera antes do SIGKILL
        #[arg(short = 't', long, value_name = "SEGUNDOS")]
        timeout: Option<u64>,
        #[arg(value_name = "SERVIÇO")]
        services: Vec<String>,
    },
    /// Executa um comando no contêiner de um serviço
    Exec {
        /// Sem terminal virtual
        #[arg(short = 'T', long = "no-tty")]
        no_tty: bool,
        /// Variável de ambiente (CHAVE=VALOR); pode repetir
        #[arg(short = 'e', long = "env", value_name = "CHAVE=VALOR")]
        env: Vec<String>,
        /// Diretório de trabalho
        #[arg(short = 'w', long, value_name = "DIRETÓRIO")]
        workdir: Option<String>,
        /// Usuário (nome ou uid[:gid])
        #[arg(short = 'u', long, value_name = "USUÁRIO")]
        user: Option<String>,
        /// Qual deles, quando o serviço tem vários
        #[arg(long, default_value_t = 1, value_name = "N")]
        index: u32,
        #[arg(value_name = "SERVIÇO")]
        service: String,
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true, value_name = "COMANDO")]
        command: Vec<String>,
    },
    /// Roda um comando em um contêiner novo de um serviço
    Run {
        /// Remove o contêiner quando terminar
        #[arg(long)]
        rm: bool,
        /// Roda em segundo plano
        #[arg(short = 'd', long)]
        detach: bool,
        /// Não sobe os serviços de que ele depende
        #[arg(long = "no-deps")]
        no_deps: bool,
        /// Sem terminal virtual
        #[arg(short = 'T', long = "no-tty")]
        no_tty: bool,
        /// Variável de ambiente (CHAVE=VALOR); pode repetir
        #[arg(short = 'e', long = "env", value_name = "CHAVE=VALOR")]
        env: Vec<String>,
        /// Nome do contêiner
        #[arg(long, value_name = "NOME")]
        name: Option<String>,
        #[arg(value_name = "SERVIÇO")]
        service: String,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, value_name = "COMANDO")]
        command: Vec<String>,
    },
    /// Confere o arquivo e mostra como ficou
    Config {
        /// Só confere
        #[arg(short = 'q', long)]
        quiet: bool,
        /// Mostra só os nomes dos serviços
        #[arg(long)]
        services: bool,
        /// Mostra só as imagens
        #[arg(long)]
        images: bool,
        /// Mostra só os volumes
        #[arg(long)]
        volumes: bool,
    },
    /// Lista os projetos que têm contêineres
    Ls {
        /// Mostra só os nomes
        #[arg(short = 'q', long)]
        quiet: bool,
    },
}

#[derive(Subcommand, Debug)]
pub enum VolumeCmd {
    /// Cria um volume nomeado (sem nome, gera um nome aleatório)
    Create {
        /// Nome do volume
        #[arg(value_name = "NOME")]
        name: Option<String>,
    },
    /// Lista os volumes
    #[command(alias = "list")]
    Ls {
        /// Mostra só os nomes
        #[arg(short = 'q', long)]
        quiet: bool,
    },
    /// Mostra os detalhes de um volume (JSON)
    Inspect {
        /// Nome do volume
        #[arg(value_name = "VOLUME")]
        name: String,
    },
    /// Remove volumes
    #[command(alias = "remove")]
    Rm {
        /// Remove mesmo se estiver em uso por um contêiner
        #[arg(short = 'f', long)]
        force: bool,
        /// Um ou mais volumes
        #[arg(required = true, value_name = "VOLUME")]
        names: Vec<String>,
    },
    /// Remove volumes sem uso
    Prune {
        /// Remove também volumes nomeados sem uso (por padrão, só os anônimos)
        #[arg(short = 'a', long = "all")]
        all: bool,
        /// Não pergunta confirmação
        #[arg(short = 'f', long)]
        force: bool,
    },
}

#[derive(Subcommand, Debug)]
pub enum NetworkCmd {
    /// Cria uma rede personalizada (com sub-rede própria; sem --subnet, escolhe uma livre)
    Create {
        /// Sub-rede em CIDR (ex.: 172.31.0.0/24); precisa ser /28 ou maior
        #[arg(long, value_name = "CIDR")]
        subnet: Option<String>,
        /// Nome da rede
        #[arg(value_name = "NOME")]
        name: String,
    },
    /// Lista as redes
    #[command(alias = "list")]
    Ls {
        /// Mostra só os nomes
        #[arg(short = 'q', long)]
        quiet: bool,
    },
    /// Mostra os detalhes de uma rede (JSON)
    Inspect {
        /// Nome da rede
        #[arg(value_name = "REDE")]
        name: String,
    },
    /// Remove uma rede personalizada (as embutidas bridge, host e none não saem)
    #[command(alias = "remove")]
    Rm {
        /// Nome da rede
        #[arg(value_name = "REDE")]
        name: String,
    },
}

#[derive(Subcommand, Debug)]
pub enum SystemCmd {
    /// Mostra o uso de disco de imagens, contêineres e volumes
    Df,
    /// Remove contêineres parados, imagens sem uso, volumes e sobras
    Prune {
        /// Remove também imagens que nenhum contêiner usa (mesmo com tag)
        #[arg(short = 'a', long = "all")]
        all: bool,
        /// Remove também volumes sem uso
        #[arg(long = "volumes")]
        volumes: bool,
        /// Não pergunta confirmação
        #[arg(short = 'f', long)]
        force: bool,
    },
}

#[derive(Args, Debug)]
pub struct UpdateArgs {
    /// Só confere se há versão nova; não baixa nem instala
    #[arg(long)]
    pub check: bool,
}
