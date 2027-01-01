//! Definição da linha de comando (clap).

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};

use rd_engine::PullPolicy;

use crate::team::Role;

#[derive(Parser, Debug)]
#[command(
    name = "rustdock",
    version,
    about = "Open RustDock: contêineres Linux com motor próprio em Rust",
    long_about = "Open RustDock: contêineres Linux com motor próprio em Rust, sem Docker, containerd ou runc por baixo.\n\nOs dados ficam em ~/.rustdock, ou na pasta indicada em RUSTDOCK_HOME. Contêineres rodam no Linux. No Windows este programa cuida de imagens e registros, e o aplicativo Open RustDock roda os contêineres pelo WSL 2."
)]
pub struct Cli {
    /// Usa outro computador, só neste comando (ssh://usuário@computador)
    #[arg(short = 'H', long, value_name = "ENDEREÇO")]
    pub host: Option<String>,
    /// Usa este contexto, só neste comando (veja rustdock context)
    #[arg(short = 'c', long, value_name = "NOME", conflicts_with = "host")]
    pub context: Option<String>,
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
    /// Liga este terminal a um contêiner em execução (Ctrl+P Ctrl+Q solta)
    Attach(AttachArgs),
    /// Copia arquivos entre o computador e um contêiner
    Cp(CpArgs),
    /// Mostra o que mudou nos arquivos de um contêiner
    Diff(OneContainer),
    /// Guarda um contêiner como uma imagem nova
    Commit(CommitArgs),
    /// Grava todos os arquivos de um contêiner em um tar
    Export(ExportArgs),
    /// Congela contêineres, sem tirar da memória
    Pause(WaitArgs),
    /// Solta contêineres congelados
    Unpause(WaitArgs),
    /// Troca o nome de um contêiner
    Rename(RenameArgs),
    /// Mostra as portas publicadas de um contêiner
    Port(PortArgs),
    /// Mostra o uso de CPU, memória, rede e disco dos contêineres
    Stats(StatsArgs),
    /// Mostra os processos de um contêiner
    Top(TopArgs),
    /// Acompanha o que acontece no motor
    Events(EventsArgs),
    /// Tudo sobre contêineres
    #[command(subcommand)]
    Container(ContainerCmd),
    /// Constrói uma imagem a partir de um Dockerfile
    Build(BuildArgs),
    /// Grava imagens em um arquivo tar
    Save(SaveArgs),
    /// Lê imagens de um arquivo tar
    Load(LoadArgs),
    /// Faz uma imagem com os arquivos de um tar
    Import(ImportArgs),
    /// Tudo sobre imagens
    #[command(subcommand)]
    Image(ImageCmd),
    /// Baixa uma imagem de um registro
    Pull(PullArgs),
    /// Envia uma imagem local para o registro
    Push(PushArgs),
    /// Lista as imagens locais
    Images(ImagesArgs),
    /// Remove imagens (ou tags) locais
    Rmi(RmiArgs),
    /// Cache guardado pelos builds: ver e limpar
    #[command(subcommand)]
    Builder(BuilderCmd),
    /// Dá uma nova tag a uma imagem local
    Tag(TagArgs),
    /// Mostra os detalhes de contêineres, imagens, redes e volumes (JSON)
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
    /// Senhas e chaves guardadas com criptografia
    #[command(subcommand)]
    Secret(SecretCmd),
    /// Assina imagens, confere quem assinou e exige assinatura
    #[command(subcommand)]
    Trust(TrustCmd),
    /// Procura falhas conhecidas nos pacotes das imagens
    #[command(subcommand)]
    Flaws(FlawsCmd),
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
    /// Muda os limites de contêineres; sem nenhum, procura uma versão nova do RustDock
    Update(UpdateArgs),
    /// Confere o armazenamento e o ambiente sem alterar nada
    #[command(name = "self-test")]
    SelfTest,
    /// Atende programas do Docker e religa os contêineres com --restart quando o computador liga
    Serve {
        /// Onde atender (padrão: /run/rustdock.sock)
        #[arg(long, value_name = "ARQUIVO")]
        socket: Option<PathBuf>,
        /// Não religa nada
        #[arg(long = "no-restart")]
        no_restart: bool,
        /// Mostra as medidas para o Prometheus neste endereço (ex.: 127.0.0.1:9323); vale também RUSTDOCK_METRICS
        #[arg(long, value_name = "IP:PORTA")]
        metrics: Option<std::net::SocketAddr>,
        /// Sai quando a entrada fechar e nenhum contêiner montar o socket
        #[arg(long = "while-stdin", hide = true)]
        while_stdin: bool,
        /// Sai quando nenhum contêiner montar o socket
        #[arg(long = "while-needed", hide = true, conflicts_with = "while_stdin")]
        while_needed: bool,
    },
    /// Kubernetes neste computador: liga, desliga e mexe no cluster
    #[command(subcommand)]
    Kube(KubeCmd),
    /// O seu Hub: guarda e entrega imagens neste computador, sem conta nem limite
    #[command(subcommand)]
    Hub(HubCmd),
    /// Outras pessoas usando este motor: usuários, papéis e histórico
    #[command(subcommand)]
    Team(TeamCmd),
    /// Outros computadores: guarda o endereço e escolhe onde os comandos valem
    #[command(subcommand)]
    Context(ContextCmd),
    /// O outro lado de um comando feito por SSH
    #[command(name = "__remote", hide = true, subcommand)]
    Remote(RemoteCmd),
    /// Deixa o motor ligado junto com o Linux
    Service {
        #[command(subcommand)]
        command: ServiceCmd,
    },
    #[command(name = "__dial", hide = true)]
    Dial {
        #[arg(long)]
        socket: Option<PathBuf>,
    },
    /// O aplicativo do Windows trazendo os outros computadores
    #[command(name = "__bridge", hide = true)]
    Bridge,
    /// Protocolo local do aplicativo desktop
    #[command(name = "__desktop-api", hide = true)]
    DesktopApi,
    /// Troca o motor instalado pelo que chegar na entrada padrão
    #[command(name = "__engine-replace", hide = true)]
    EngineReplace,

    #[command(name = "__container-prune", hide = true)]
    ContainerPrune(PruneArgs),
    #[command(name = "__image-prune", hide = true)]
    ImagePrune {
        #[arg(short = 'a', long)]
        all: bool,
        #[arg(short = 'f', long)]
        force: bool,
    },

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

#[derive(Subcommand, Debug)]
pub enum ContextCmd {
    /// Guarda outro computador, que precisa ter SSH e o Open RustDock
    Create {
        #[arg(value_name = "NOME")]
        name: String,
        /// ssh://usuário@computador[:porta]
        #[arg(value_name = "ENDEREÇO")]
        host: Option<String>,
        /// O endereço como no Docker: host=ssh://usuário@computador
        #[arg(long, value_name = "OPÇÕES", conflicts_with = "host")]
        docker: Option<String>,
        /// Um lembrete, que aparece na lista
        #[arg(long, value_name = "TEXTO")]
        description: Option<String>,
        /// Onde está o rustdock no outro computador, se não estiver no PATH
        #[arg(long, value_name = "CAMINHO")]
        program: Option<String>,
    },
    /// Muda o endereço, o lembrete ou o caminho do programa
    Update {
        #[arg(value_name = "NOME")]
        name: String,
        /// ssh://usuário@computador[:porta]
        #[arg(value_name = "ENDEREÇO")]
        host: Option<String>,
        /// O endereço como no Docker: host=ssh://usuário@computador
        #[arg(long, value_name = "OPÇÕES", conflicts_with = "host")]
        docker: Option<String>,
        /// Um lembrete, que aparece na lista
        #[arg(long, value_name = "TEXTO")]
        description: Option<String>,
        /// Onde está o rustdock no outro computador, se não estiver no PATH
        #[arg(long, value_name = "CAMINHO")]
        program: Option<String>,
    },
    /// Lista os contextos
    #[command(alias = "list")]
    Ls {
        /// Mostra só os nomes
        #[arg(short = 'q', long)]
        quiet: bool,
    },
    /// Passa a usar este contexto (default é este computador)
    Use {
        #[arg(value_name = "NOME")]
        name: String,
    },
    /// Mostra o nome do contexto de agora
    Show,
    /// Mostra os detalhes de contextos (JSON)
    Inspect {
        #[arg(value_name = "NOME")]
        names: Vec<String>,
    },
    /// Esquece contextos; nada muda no outro computador
    #[command(alias = "remove")]
    Rm {
        /// Mesmo que esteja em uso
        #[arg(short = 'f', long)]
        force: bool,
        #[arg(required = true, value_name = "NOME")]
        names: Vec<String>,
    },
}

#[derive(Subcommand, Debug)]
pub enum RemoteCmd {
    Version,
    Mark {
        folder: String,
    },
    Receive {
        folder: String,
    },
    Run {
        folder: String,
        #[arg(long)]
        inside: Option<String>,
        #[arg(long)]
        keep: bool,
        #[arg(last = true)]
        words: Vec<String>,
    },
    Send {
        folder: String,
        name: String,
    },
    Forget {
        folder: String,
    },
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
    /// Publica uma porta: [[ip:]porta_do_computador:]porta_do_contêiner[/udp]
    #[arg(short = 'p', long = "publish", value_name = "[[IP:]PORTA:]PORTA")]
    pub publish: Vec<String>,
    /// Publica todas as portas que a imagem declara, em portas livres
    #[arg(short = 'P', long = "publish-all")]
    pub publish_all: bool,
    /// Monta um volume ou pasta: [origem:]destino[:ro]
    #[arg(short = 'v', long = "volume", value_name = "[ORIGEM:]DESTINO[:ro]")]
    pub volume: Vec<String>,
    /// Montagem declarativa: type=bind|volume|tmpfs,source=...,target=...[,readonly]
    #[arg(long = "mount", value_name = "ESPECIFICAÇÃO")]
    pub mount: Vec<String>,
    /// Rede: bridge (padrão), host, none ou uma criada com `network create` (também name=REDE,ip=IP,alias=NOME); pode repetir
    #[arg(long, alias = "net", value_name = "REDE")]
    pub network: Vec<String>,
    /// Endereço IPv4 fixo, em uma rede criada por você
    #[arg(long, value_name = "IP")]
    pub ip: Option<String>,
    /// Endereço IPv6 fixo, em uma rede criada por você
    #[arg(long, value_name = "IP")]
    pub ip6: Option<String>,
    /// Endereço físico da placa de rede
    #[arg(long = "mac-address", value_name = "MAC")]
    pub mac_address: Option<String>,
    /// Outro nome para os vizinhos de rede; pode repetir
    #[arg(long = "network-alias", alias = "net-alias", value_name = "NOME")]
    pub network_alias: Vec<String>,
    /// Nome fixo dentro do contêiner (NOME:IP); host-gateway é este computador
    #[arg(long = "add-host", value_name = "NOME:IP")]
    pub add_host: Vec<String>,
    /// Entrega um segredo em /run/secrets/NOME (também source=NOME,target=ARQUIVO,uid=,gid=,mode=); pode repetir
    #[arg(long = "secret", value_name = "NOME")]
    pub secrets: Vec<String>,
    /// Pasta na memória: destino[:opções]
    #[arg(long, value_name = "DESTINO[:OPÇÕES]")]
    pub tmpfs: Vec<String>,
    /// Como guardar os registros: json-file ou local
    #[arg(long = "log-driver", value_name = "TIPO")]
    pub log_driver: Option<String>,
    /// Tamanho e quantidade dos arquivos de registro (max-size=10m, max-file=3); pode repetir
    #[arg(long = "log-opt", value_name = "NOME=VALOR")]
    pub log_opt: Vec<String>,
    /// Usa os volumes de outro contêiner
    #[arg(long = "volumes-from", value_name = "CONTÊINER[:ro]")]
    pub volumes_from: Vec<String>,
    /// Quando religar sozinho: no (padrão), on-failure[:N], always ou unless-stopped
    #[arg(long, value_name = "POLÍTICA")]
    pub restart: Option<String>,
    /// Remove o contêiner quando ele parar
    #[arg(long = "rm")]
    pub auto_remove: bool,
    /// Rótulo CHAVE[=VALOR]; pode repetir
    #[arg(short = 'l', long = "label", value_name = "CHAVE=VALOR")]
    pub label: Vec<String>,
    /// Arquivo com rótulos, um por linha
    #[arg(long = "label-file", value_name = "ARQUIVO")]
    pub label_file: Vec<PathBuf>,
    /// Grava o ID do contêiner neste arquivo
    #[arg(long, value_name = "ARQUIVO")]
    pub cidfile: Option<PathBuf>,
    /// Comando que confere se o programa está bem
    #[arg(long = "health-cmd", value_name = "COMANDO")]
    pub health_cmd: Option<String>,
    /// Tempo entre uma conferência e outra (ex.: 30s)
    #[arg(long = "health-interval", value_name = "TEMPO")]
    pub health_interval: Option<String>,
    /// Tempo máximo de uma conferência
    #[arg(long = "health-timeout", value_name = "TEMPO")]
    pub health_timeout: Option<String>,
    /// Tempo para o programa abrir antes de a falha contar
    #[arg(long = "health-start-period", value_name = "TEMPO")]
    pub health_start_period: Option<String>,
    /// Falhas seguidas até dar por doente
    #[arg(long = "health-retries", value_name = "N")]
    pub health_retries: Option<u32>,
    /// Desliga a verificação de saúde da imagem
    #[arg(long = "no-healthcheck")]
    pub no_healthcheck: bool,
    /// Limite de memória (ex.: 512m, 1g)
    #[arg(short = 'm', long, value_name = "TAMANHO")]
    pub memory: Option<String>,
    /// Limite de CPUs (ex.: 1.5)
    #[arg(long, value_name = "NÚMERO")]
    pub cpus: Option<f64>,
    /// Limite de processos (PIDs)
    #[arg(long = "pids-limit", value_name = "N")]
    pub pids_limit: Option<u64>,
    /// Memória mais swap (ex.: 1g); -1 é sem limite de swap
    #[arg(long = "memory-swap", value_name = "TAMANHO", allow_hyphen_values = true)]
    pub memory_swap: Option<String>,
    /// Memória que o contêiner conserva quando falta no computador
    #[arg(long = "memory-reservation", value_name = "TAMANHO")]
    pub memory_reservation: Option<String>,
    /// Em quais CPUs pode rodar (ex.: 0-3 ou 0,2)
    #[arg(long = "cpuset-cpus", value_name = "CPUS")]
    pub cpuset_cpus: Option<String>,
    /// Peso na disputa por CPU (padrão: 1024)
    #[arg(short = 'c', long = "cpu-shares", value_name = "N")]
    pub cpu_shares: Option<u64>,
    /// Nota na hora em que falta memória, de -1000 a 1000
    #[arg(long = "oom-score-adj", value_name = "N", allow_hyphen_values = true)]
    pub oom_score_adj: Option<i32>,
    /// Dá ao contêiner todos os poderes e dispositivos do computador
    #[arg(long)]
    pub privileged: bool,
    /// Dá mais um poder do root (ex.: NET_ADMIN ou ALL); pode repetir
    #[arg(long = "cap-add", value_name = "PODER")]
    pub cap_add: Vec<String>,
    /// Tira um poder do root (ex.: CHOWN ou ALL); pode repetir
    #[arg(long = "cap-drop", value_name = "PODER")]
    pub cap_drop: Vec<String>,
    /// no-new-privileges, seccomp=unconfined ou seccomp=perfil.json
    #[arg(long = "security-opt", value_name = "OPÇÃO")]
    pub security_opt: Vec<String>,
    /// Deixa os arquivos da imagem só para leitura
    #[arg(long = "read-only")]
    pub read_only: bool,
    /// Entrega um dispositivo: /dev/x[:/dev/y[:rwm]]
    #[arg(long, value_name = "DISPOSITIVO")]
    pub device: Vec<String>,
    /// Servidor de nomes; pode repetir
    #[arg(long, value_name = "IP")]
    pub dns: Vec<String>,
    /// Domínio que completa nomes curtos; pode repetir
    #[arg(long = "dns-search", value_name = "DOMÍNIO")]
    pub dns_search: Vec<String>,
    /// Opção do resolv.conf; pode repetir
    #[arg(long = "dns-option", alias = "dns-opt", value_name = "OPÇÃO")]
    pub dns_option: Vec<String>,
    /// Limite por processo: nome=mole[:duro] (ex.: nofile=1024:2048)
    #[arg(long, value_name = "NOME=N[:N]")]
    pub ulimit: Vec<String>,
    /// Ajuste do kernel só deste contêiner (ex.: net.core.somaxconn=1024)
    #[arg(long, value_name = "NOME=VALOR")]
    pub sysctl: Vec<String>,
    /// Tamanho de /dev/shm (padrão: 64m)
    #[arg(long = "shm-size", value_name = "TAMANHO")]
    pub shm_size: Option<String>,
    /// Põe um processo 1 pequeno que recolhe os órfãos
    #[arg(long)]
    pub init: bool,
    /// Mais um grupo para o usuário; pode repetir
    #[arg(long = "group-add", value_name = "GRUPO")]
    pub group_add: Vec<String>,
    /// Vê os processos de: host ou container:<nome>
    #[arg(long, value_name = "MODO")]
    pub pid: Option<String>,
    /// Divide a memória compartilhada com: host ou container:<nome>
    #[arg(long, value_name = "MODO")]
    pub ipc: Option<String>,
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
    /// Imagem (nome:tag ou ID local) e, se quiser, o comando com os argumentos no lugar do CMD dela
    // Juntos: assim tudo depois da imagem é do comando, até o que parece opção.
    #[arg(required = true, trailing_var_arg = true, value_name = "IMAGEM [COMANDO]")]
    pub words: Vec<String>,
}

impl CommonRunArgs {
    pub fn image(&self) -> &str {
        &self.words[0]
    }

    pub fn command(&self) -> &[String] {
        &self.words[1..]
    }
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
    /// Manda também o que for digitado
    #[arg(short = 'i', long)]
    pub interactive: bool,
    /// Um ou mais contêineres (nome ou ID)
    #[arg(required = true, value_name = "CONTÊINER")]
    pub containers: Vec<String>,
}

/// `--filter` e `--format`, iguais em todas as listas.
#[derive(Args, Debug, Default)]
pub struct ListArgs {
    /// Só os que combinam (ex.: status=running, label=x, name=site); pode repetir
    #[arg(short = 'f', long, value_name = "NOME=VALOR")]
    pub filter: Vec<String>,
    /// Modelo do que mostrar (ex.: '{{.Names}}', 'table {{.ID}}\\t{{.Image}}' ou json)
    #[arg(long, value_name = "MODELO")]
    pub format: Option<String>,
}

#[derive(Args, Debug)]
pub struct PsArgs {
    #[command(flatten)]
    pub list: ListArgs,
    /// Mostra só os N criados por último, rodando ou não
    #[arg(short = 'n', long, value_name = "N")]
    pub last: Option<usize>,
    /// Mostra só o criado por último
    #[arg(short = 'l', long)]
    pub latest: bool,
    /// Mostra IDs e comandos inteiros
    #[arg(long = "no-trunc")]
    pub no_trunc: bool,
    /// Mostra o espaço em disco de cada um
    #[arg(short = 's', long)]
    pub size: bool,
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
    #[arg(short = 'n', long, value_name = "N")]
    pub tail: Option<String>,
    /// Põe a hora em cada linha
    #[arg(short = 't', long)]
    pub timestamps: bool,
    /// Só o que veio depois (ex.: 10m ou 2026-01-31T10:00:00Z)
    #[arg(long, value_name = "QUANDO")]
    pub since: Option<String>,
    /// Só o que veio antes
    #[arg(long, value_name = "QUANDO")]
    pub until: Option<String>,
    /// Contêiner (nome ou ID)
    #[arg(value_name = "CONTÊINER")]
    pub container: String,
}

#[derive(Args, Debug)]
pub struct ExecArgs {
    /// Roda em segundo plano
    #[arg(short = 'd', long)]
    pub detach: bool,
    /// Arquivo com variáveis de ambiente (uma CHAVE=VALOR por linha)
    #[arg(long = "env-file", value_name = "ARQUIVO")]
    pub env_file: Vec<PathBuf>,
    /// Dá ao comando todos os poderes do root
    #[arg(long)]
    pub privileged: bool,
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
    /// Contêiner em execução (nome ou ID), o comando e os argumentos
    #[arg(required = true, num_args = 2.., trailing_var_arg = true, value_name = "CONTÊINER COMANDO")]
    pub words: Vec<String>,
}

#[derive(Args, Debug)]
pub struct WaitArgs {
    /// Um ou mais contêineres (nome ou ID)
    #[arg(required = true, value_name = "CONTÊINER")]
    pub containers: Vec<String>,
}

#[derive(Subcommand, Debug)]
pub enum ServiceCmd {
    /// Instala e liga (precisa de root)
    Install,
    /// Desliga e tira; os contêineres continuam rodando
    Remove,
    /// Diz se está ligado
    Status,
}

#[derive(Args, Debug)]
pub struct BuildArgs {
    /// Mostra só o ID da imagem, ou o que deu errado
    #[arg(short = 'q', long)]
    pub quiet: bool,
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
    /// Uma ou várias plataformas, como linux/amd64,linux/arm64 (padrão: a deste computador)
    #[arg(long, value_name = "PLATAFORMA")]
    pub platform: Option<String>,
    /// Rótulo aplicado à imagem final (CHAVE=VALOR); pode repetir
    #[arg(long = "label", value_name = "CHAVE=VALOR")]
    pub labels: Vec<String>,
    /// Grava o ID da imagem neste arquivo
    #[arg(long, value_name = "ARQUIVO")]
    pub iidfile: Option<PathBuf>,
    /// Segredo para RUN --mount=type=secret (id=nome,src=arquivo ou id=nome,env=VARIÁVEL); pode repetir
    #[arg(long = "secret", value_name = "SEGREDO")]
    pub secrets: Vec<String>,
    /// Agente SSH para RUN --mount=type=ssh (default ou nome=socket); pode repetir
    #[arg(long = "ssh", value_name = "AGENTE")]
    pub ssh: Vec<String>,
    /// Entrega os arquivos em vez de criar uma imagem (pasta ou type=tar,dest=arquivo)
    #[arg(short = 'o', long = "output", value_name = "DESTINO")]
    pub output: Option<String>,
    /// Outra origem com nome, para FROM e --from (nome=pasta, endereço ou docker-image://imagem); pode repetir
    #[arg(long = "build-context", value_name = "NOME=ORIGEM")]
    pub build_contexts: Vec<String>,
    /// Nome fixo para os comandos RUN (nome:ip); pode repetir
    #[arg(long = "add-host", value_name = "NOME:IP")]
    pub add_hosts: Vec<String>,
    /// Rede dos comandos RUN: none, host ou default
    #[arg(long, value_name = "REDE")]
    pub network: Option<String>,
    /// Etapas que não usam o cache; pode repetir
    #[arg(long = "no-cache-filter", value_name = "ETAPA", value_delimiter = ',')]
    pub no_cache_filter: Vec<String>,
    /// Pasta do build, repositório git (https://...git#versão:pasta) ou endereço de um .tar
    #[arg(default_value = ".", value_name = "CONTEXTO")]
    pub context: String,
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
    #[command(flatten)]
    pub list: ListArgs,
    /// Aceito por compatibilidade: aqui já aparecem todas
    #[arg(short = 'a', long)]
    pub all: bool,
    /// Mostra os IDs inteiros
    #[arg(long = "no-trunc")]
    pub no_trunc: bool,
    /// Mostra o digest de cada uma
    #[arg(long)]
    pub digests: bool,
    /// Só as deste nome
    #[arg(value_name = "NOME[:TAG]")]
    pub name: Option<String>,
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
    /// Modelo do que mostrar (ex.: '{{.State.Status}}')
    #[arg(short = 'f', long, value_name = "MODELO")]
    pub format: Option<String>,
    /// Procura só entre: container, image, network ou volume
    #[arg(long = "type", value_name = "TIPO", value_parser = ["container", "image", "network", "volume"])]
    pub kind: Option<String>,
    /// Nomes ou IDs
    #[arg(required = true, value_name = "NOME")]
    pub targets: Vec<String>,
}

#[derive(Args, Debug)]
pub struct OneContainer {
    /// Contêiner (nome ou ID)
    #[arg(value_name = "CONTÊINER")]
    pub container: String,
}

#[derive(Args, Debug)]
pub struct AttachArgs {
    /// Só mostra, sem mandar o que for digitado
    #[arg(long = "no-stdin")]
    pub no_stdin: bool,
    /// Contêiner em execução (nome ou ID)
    #[arg(value_name = "CONTÊINER")]
    pub container: String,
}

#[derive(Args, Debug)]
pub struct CpArgs {
    /// Mantém o dono dos arquivos
    #[arg(short = 'a', long)]
    pub archive: bool,
    /// Copia o arquivo para onde o link aponta, e não o link
    #[arg(short = 'L', long = "follow-link")]
    pub follow_link: bool,
    /// Não mostra nada no fim
    #[arg(short = 'q', long)]
    pub quiet: bool,
    /// De onde: caminho, contêiner:caminho ou - para ler um tar da entrada
    #[arg(value_name = "ORIGEM", allow_hyphen_values = true)]
    pub source: String,
    /// Para onde: caminho, contêiner:caminho ou - para escrever um tar na saída
    #[arg(value_name = "DESTINO", allow_hyphen_values = true)]
    pub target: String,
}

#[derive(Args, Debug)]
pub struct CommitArgs {
    /// Quem fez
    #[arg(short = 'a', long, value_name = "AUTOR")]
    pub author: Option<String>,
    /// Um comentário para o histórico
    #[arg(short = 'm', long, value_name = "TEXTO")]
    pub message: Option<String>,
    /// Muda a configuração com uma linha de Dockerfile (ex.: 'CMD ["sh"]'); pode repetir
    #[arg(short = 'c', long, value_name = "LINHA")]
    pub change: Vec<String>,
    /// Congela o contêiner enquanto copia
    #[arg(short = 'p', long, default_value_t = true, num_args = 0..=1, default_missing_value = "true", require_equals = true, action = clap::ArgAction::Set)]
    pub pause: bool,
    /// Contêiner (nome ou ID)
    #[arg(value_name = "CONTÊINER")]
    pub container: String,
    /// Nome da imagem nova
    #[arg(value_name = "NOME[:TAG]")]
    pub name: Option<String>,
}

#[derive(Args, Debug)]
pub struct ExportArgs {
    /// Arquivo de saída (padrão: a saída do programa)
    #[arg(short = 'o', long, value_name = "ARQUIVO")]
    pub output: Option<PathBuf>,
    /// Contêiner (nome ou ID)
    #[arg(value_name = "CONTÊINER")]
    pub container: String,
}

#[derive(Args, Debug)]
pub struct RenameArgs {
    /// Contêiner (nome ou ID)
    #[arg(value_name = "CONTÊINER")]
    pub container: String,
    /// O nome novo
    #[arg(value_name = "NOME")]
    pub name: String,
}

#[derive(Args, Debug)]
pub struct PortArgs {
    /// Contêiner (nome ou ID)
    #[arg(value_name = "CONTÊINER")]
    pub container: String,
    /// Só esta porta do contêiner
    #[arg(value_name = "PORTA[/PROTOCOLO]")]
    pub port: Option<String>,
}

#[derive(Args, Debug)]
pub struct StatsArgs {
    /// Mostra uma vez e termina
    #[arg(long = "no-stream")]
    pub no_stream: bool,
    /// Mostra também os parados
    #[arg(short = 'a', long)]
    pub all: bool,
    /// Mostra os IDs inteiros
    #[arg(long = "no-trunc")]
    pub no_trunc: bool,
    /// Modelo do que mostrar
    #[arg(long, value_name = "MODELO")]
    pub format: Option<String>,
    /// Só estes contêineres
    #[arg(value_name = "CONTÊINER")]
    pub containers: Vec<String>,
}

#[derive(Args, Debug)]
pub struct TopArgs {
    /// Contêiner em execução (nome ou ID). As opções do ps são aceitas depois dele, mas as colunas são sempre as mesmas
    #[arg(required = true, trailing_var_arg = true, value_name = "CONTÊINER")]
    pub words: Vec<String>,
}

#[derive(Args, Debug)]
pub struct EventsArgs {
    #[command(flatten)]
    pub list: ListArgs,
    /// Começa neste momento (ex.: 10m ou 2026-01-31T10:00:00Z)
    #[arg(long, value_name = "QUANDO")]
    pub since: Option<String>,
    /// Termina neste momento
    #[arg(long, value_name = "QUANDO")]
    pub until: Option<String>,
}

#[derive(Args, Debug)]
pub struct SaveArgs {
    /// Arquivo de saída (padrão: a saída do programa)
    #[arg(short = 'o', long, value_name = "ARQUIVO")]
    pub output: Option<PathBuf>,
    /// Uma ou mais imagens
    #[arg(required = true, value_name = "IMAGEM")]
    pub images: Vec<String>,
}

#[derive(Args, Debug)]
pub struct LoadArgs {
    /// Arquivo de entrada (padrão: a entrada do programa)
    #[arg(short = 'i', long, value_name = "ARQUIVO")]
    pub input: Option<PathBuf>,
    /// Não mostra nada
    #[arg(short = 'q', long)]
    pub quiet: bool,
}

#[derive(Args, Debug)]
pub struct ImportArgs {
    /// Muda a configuração com uma linha de Dockerfile; pode repetir
    #[arg(short = 'c', long, value_name = "LINHA")]
    pub change: Vec<String>,
    /// Um comentário para o histórico
    #[arg(short = 'm', long, value_name = "TEXTO")]
    pub message: Option<String>,
    /// Arquivo tar, endereço http ou - para ler da entrada
    #[arg(value_name = "ORIGEM", allow_hyphen_values = true)]
    pub source: String,
    /// Nome da imagem nova
    #[arg(value_name = "NOME[:TAG]")]
    pub name: Option<String>,
}

#[derive(Args, Debug)]
pub struct PruneArgs {
    /// Não pergunta confirmação
    #[arg(short = 'f', long)]
    pub force: bool,
}

#[derive(Subcommand, Debug)]
pub enum ContainerCmd {
    /// Roda um contêiner (cria e inicia)
    #[command(disable_help_flag = true)]
    Run(RunArgs),
    /// Cria um contêiner sem iniciar
    #[command(disable_help_flag = true)]
    Create(CreateArgs),
    /// Lista contêineres
    #[command(aliases = ["list", "ps"])]
    Ls(PsArgs),
    /// Inicia contêineres
    Start(StartArgs),
    /// Para contêineres
    Stop(StopArgs),
    /// Reinicia contêineres
    Restart(StopArgs),
    /// Manda um sinal
    Kill(KillArgs),
    /// Congela contêineres
    Pause(WaitArgs),
    /// Solta contêineres congelados
    Unpause(WaitArgs),
    /// Remove contêineres
    #[command(alias = "remove")]
    Rm(RmArgs),
    /// Remove todos os contêineres parados
    Prune(PruneArgs),
    /// Mostra os logs
    Logs(LogsArgs),
    /// Executa um comando em um contêiner em execução
    Exec(ExecArgs),
    /// Liga este terminal a um contêiner
    Attach(AttachArgs),
    /// Espera terminar e mostra o código de saída
    Wait(WaitArgs),
    /// Copia arquivos
    Cp(CpArgs),
    /// Mostra o que mudou nos arquivos
    Diff(OneContainer),
    /// Guarda como uma imagem nova
    Commit(CommitArgs),
    /// Grava todos os arquivos em um tar
    Export(ExportArgs),
    /// Mostra os detalhes (JSON)
    Inspect(InspectArgs),
    /// Troca o nome
    Rename(RenameArgs),
    /// Mostra as portas publicadas
    Port(PortArgs),
    /// Mostra o uso de CPU, memória, rede e disco
    Stats(StatsArgs),
    /// Mostra os processos
    Top(TopArgs),
    /// Muda os limites
    Update(UpdateArgs),
}

#[derive(Subcommand, Debug)]
pub enum ImageCmd {
    /// Lista as imagens locais
    #[command(alias = "list")]
    Ls(ImagesArgs),
    /// Constrói uma imagem
    Build(BuildArgs),
    /// Baixa uma imagem
    Pull(PullArgs),
    /// Envia uma imagem
    Push(PushArgs),
    /// Remove imagens
    #[command(alias = "remove")]
    Rm(RmiArgs),
    /// Remove imagens sem uso
    Prune {
        /// Remove também as que têm nome e nenhum contêiner usa
        #[arg(short = 'a', long)]
        all: bool,
        /// Não pergunta confirmação
        #[arg(short = 'f', long)]
        force: bool,
    },
    /// Dá uma nova tag
    Tag(TagArgs),
    /// Mostra os detalhes (JSON)
    Inspect(InspectArgs),
    /// Mostra o histórico de camadas
    History(HistoryArgs),
    /// Grava imagens em um tar
    Save(SaveArgs),
    /// Lê imagens de um tar
    Load(LoadArgs),
    /// Faz uma imagem com os arquivos de um tar
    Import(ImportArgs),
}

impl From<ContainerCmd> for Cmd {
    fn from(c: ContainerCmd) -> Cmd {
        let only = |mut a: InspectArgs| {
            a.kind = Some("container".into());
            Cmd::Inspect(a)
        };
        match c {
            ContainerCmd::Run(a) => Cmd::Run(a),
            ContainerCmd::Create(a) => Cmd::Create(a),
            ContainerCmd::Ls(a) => Cmd::Ps(a),
            ContainerCmd::Start(a) => Cmd::Start(a),
            ContainerCmd::Stop(a) => Cmd::Stop(a),
            ContainerCmd::Restart(a) => Cmd::Restart(a),
            ContainerCmd::Kill(a) => Cmd::Kill(a),
            ContainerCmd::Pause(a) => Cmd::Pause(a),
            ContainerCmd::Unpause(a) => Cmd::Unpause(a),
            ContainerCmd::Rm(a) => Cmd::Rm(a),
            ContainerCmd::Prune(a) => Cmd::ContainerPrune(a),
            ContainerCmd::Logs(a) => Cmd::Logs(a),
            ContainerCmd::Exec(a) => Cmd::Exec(a),
            ContainerCmd::Attach(a) => Cmd::Attach(a),
            ContainerCmd::Wait(a) => Cmd::Wait(a),
            ContainerCmd::Cp(a) => Cmd::Cp(a),
            ContainerCmd::Diff(a) => Cmd::Diff(a),
            ContainerCmd::Commit(a) => Cmd::Commit(a),
            ContainerCmd::Export(a) => Cmd::Export(a),
            ContainerCmd::Inspect(a) => only(a),
            ContainerCmd::Rename(a) => Cmd::Rename(a),
            ContainerCmd::Port(a) => Cmd::Port(a),
            ContainerCmd::Stats(a) => Cmd::Stats(a),
            ContainerCmd::Top(a) => Cmd::Top(a),
            ContainerCmd::Update(a) => Cmd::Update(a),
        }
    }
}

impl From<ImageCmd> for Cmd {
    fn from(c: ImageCmd) -> Cmd {
        match c {
            ImageCmd::Ls(a) => Cmd::Images(a),
            ImageCmd::Build(a) => Cmd::Build(a),
            ImageCmd::Pull(a) => Cmd::Pull(a),
            ImageCmd::Push(a) => Cmd::Push(a),
            ImageCmd::Rm(a) => Cmd::Rmi(a),
            ImageCmd::Prune { all, force } => Cmd::ImagePrune { all, force },
            ImageCmd::Tag(a) => Cmd::Tag(a),
            ImageCmd::Inspect(mut a) => {
                a.kind = Some("image".into());
                Cmd::Inspect(a)
            }
            ImageCmd::History(a) => Cmd::History(a),
            ImageCmd::Save(a) => Cmd::Save(a),
            ImageCmd::Load(a) => Cmd::Load(a),
            ImageCmd::Import(a) => Cmd::Import(a),
        }
    }
}

#[derive(Args, Debug)]
pub struct HistoryArgs {
    /// Imagem local (nome:tag ou ID)
    #[arg(value_name = "IMAGEM")]
    pub image: String,
}

#[derive(Args, Debug)]
pub struct SearchArgs {
    /// Termo de busca (ex.: nginx), ou a imagem, com --list-tags
    #[arg(value_name = "TERMO")]
    pub query: String,
    /// Quantos resultados
    #[arg(long, value_name = "N", default_value_t = 25, value_parser = clap::value_parser!(u8).range(1..=100))]
    pub limit: u8,
    /// Mostra as versões da imagem, com o tamanho e onde ela roda
    #[arg(long = "list-tags")]
    pub list_tags: bool,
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
    /// O código do servidor, para entrar no Hub de um time
    #[arg(long, value_name = "CÓDIGO")]
    pub confere: Option<String>,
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
    /// Cria tudo sem iniciar
    #[arg(long = "no-start")]
    pub no_start: bool,
    /// Leva para os contêineres o que mudar nos arquivos (develop: watch:)
    #[arg(short = 'w', long, conflicts_with = "detach")]
    pub watch: bool,
    /// Para tudo quando um dos contêineres parar
    #[arg(long = "abort-on-container-exit", conflicts_with = "detach")]
    pub abort_on_container_exit: bool,
    /// Sai com o código deste serviço, e para tudo quando ele parar
    #[arg(long = "exit-code-from", value_name = "SERVIÇO", conflicts_with = "detach")]
    pub exit_code_from: Option<String>,
    /// Só estes serviços (e aqueles de que dependem)
    #[arg(value_name = "SERVIÇO")]
    pub services: Vec<String>,
}

#[derive(Subcommand, Debug)]
pub enum ComposeCmd {
    /// Cria e inicia os contêineres do projeto
    Up(ComposeUp),
    /// Cria os contêineres sem iniciar
    Create(ComposeUp),
    /// Leva para os contêineres o que mudar nos arquivos (develop: watch:)
    Watch {
        /// Não sobe o projeto antes
        #[arg(long = "no-up")]
        no_up: bool,
        #[arg(value_name = "SERVIÇO")]
        services: Vec<String>,
    },
    /// Remove os contêineres parados do projeto
    Rm {
        /// Remove sem perguntar
        #[arg(short = 'f', long)]
        force: bool,
        /// Para antes os que estiverem rodando
        #[arg(short = 's', long)]
        stop: bool,
        /// Remove também os volumes sem nome deles
        #[arg(short = 'v', long)]
        volumes: bool,
        #[arg(value_name = "SERVIÇO")]
        services: Vec<String>,
    },
    /// Para os contêineres na hora
    Kill {
        /// Sinal a enviar
        #[arg(short = 's', long, value_name = "SINAL")]
        signal: Option<String>,
        #[arg(value_name = "SERVIÇO")]
        services: Vec<String>,
    },
    /// Congela os contêineres
    Pause {
        #[arg(value_name = "SERVIÇO")]
        services: Vec<String>,
    },
    /// Solta os contêineres congelados
    Unpause {
        #[arg(value_name = "SERVIÇO")]
        services: Vec<String>,
    },
    /// Espera os contêineres pararem e mostra o código de cada um
    Wait {
        #[arg(required = true, value_name = "SERVIÇO")]
        services: Vec<String>,
    },
    /// Muda quantos contêineres cada serviço tem
    Scale {
        /// Não sobe os serviços de que estes dependem
        #[arg(long = "no-deps")]
        no_deps: bool,
        #[arg(required = true, value_name = "SERVIÇO=NÚMERO")]
        items: Vec<String>,
    },
    /// Mostra os processos dos contêineres
    Top {
        #[arg(value_name = "SERVIÇO")]
        services: Vec<String>,
    },
    /// Mostra quanto os contêineres gastam
    Stats {
        /// Mostra uma vez e sai
        #[arg(long = "no-stream")]
        no_stream: bool,
        #[arg(value_name = "SERVIÇO")]
        services: Vec<String>,
    },
    /// Mostra em que porta do computador está uma porta do serviço
    Port {
        /// tcp ou udp
        #[arg(long, default_value = "tcp", value_name = "PROTOCOLO")]
        protocol: String,
        /// Qual deles, quando o serviço tem vários
        #[arg(long, default_value_t = 1, value_name = "N")]
        index: u32,
        #[arg(value_name = "SERVIÇO")]
        service: String,
        #[arg(value_name = "PORTA")]
        port: u16,
    },
    /// Lista as imagens usadas pelos contêineres do projeto
    Images {
        /// Mostra só os IDs
        #[arg(short = 'q', long)]
        quiet: bool,
        #[arg(value_name = "SERVIÇO")]
        services: Vec<String>,
    },
    /// Copia arquivos entre um serviço e o computador
    Cp {
        /// Qual deles, quando o serviço tem vários
        #[arg(long, default_value_t = 1, value_name = "N")]
        index: u32,
        #[command(flatten)]
        copy: CpArgs,
    },
    /// Liga este terminal a um contêiner do serviço
    Attach {
        /// Sem mandar o que for digitado
        #[arg(long = "no-stdin")]
        no_stdin: bool,
        /// Qual deles, quando o serviço tem vários
        #[arg(long, default_value_t = 1, value_name = "N")]
        index: u32,
        #[arg(value_name = "SERVIÇO")]
        service: String,
    },
    /// Envia as imagens dos serviços que têm build:
    Push {
        #[arg(value_name = "SERVIÇO")]
        services: Vec<String>,
    },
    /// Lista os volumes do projeto
    Volumes {
        /// Mostra só os nomes
        #[arg(short = 'q', long)]
        quiet: bool,
    },
    /// Mostra a versão
    Version {
        /// Só o número
        #[arg(long)]
        short: bool,
    },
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
        /// Mostra só os nomes dos serviços
        #[arg(long = "services")]
        only_services: bool,
        /// table, json ou um modelo, como no ps
        #[arg(long, value_name = "MODELO")]
        format: Option<String>,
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
        #[arg(required = true, num_args = 2.., trailing_var_arg = true, value_name = "SERVIÇO COMANDO")]
        words: Vec<String>,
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
        /// Diretório de trabalho
        #[arg(short = 'w', long, value_name = "DIRETÓRIO")]
        workdir: Option<String>,
        /// Usuário (nome ou uid[:gid])
        #[arg(short = 'u', long, value_name = "USUÁRIO")]
        user: Option<String>,
        /// Troca o programa inicial da imagem
        #[arg(long, value_name = "PROGRAMA")]
        entrypoint: Option<String>,
        /// Publica uma porta; pode repetir
        #[arg(short = 'p', long, value_name = "PORTA")]
        publish: Vec<String>,
        /// Publica as portas que o serviço tem no arquivo
        #[arg(short = 'P', long = "service-ports", conflicts_with = "publish")]
        service_ports: bool,
        /// Monta uma pasta ou um volume; pode repetir
        #[arg(short = 'v', long = "volume", value_name = "ORIGEM:DESTINO")]
        volumes: Vec<String>,
        #[arg(required = true, trailing_var_arg = true, value_name = "SERVIÇO [COMANDO]")]
        words: Vec<String>,
    },
    /// Confere o arquivo e mostra como ficou
    #[command(alias = "convert")]
    Config {
        /// yaml ou json
        #[arg(long, default_value = "yaml", value_parser = ["yaml", "json"])]
        format: String,
        /// Mostra só os perfis
        #[arg(long)]
        profiles: bool,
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
        /// Rótulo CHAVE[=VALOR]; pode repetir
        #[arg(short = 'l', long = "label", value_name = "CHAVE=VALOR")]
        labels: Vec<String>,
        /// Nome do volume
        #[arg(value_name = "NOME")]
        name: Option<String>,
    },
    /// Lista os volumes
    #[command(alias = "list")]
    Ls {
        #[command(flatten)]
        list: ListArgs,
        /// Mostra só os nomes
        #[arg(short = 'q', long)]
        quiet: bool,
    },
    /// Mostra os detalhes de volumes (JSON)
    Inspect(InspectArgs),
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
pub enum FlawsCmd {
    /// Procura as falhas de uma imagem, sem rodar nada dela
    Check {
        #[arg(value_name = "IMAGEM")]
        image: String,
        /// Mostra a partir desta gravidade: minima, baixa, media, alta ou critica
        #[arg(long, value_name = "GRAVIDADE")]
        nivel: Option<String>,
        /// Só as que já têm uma versão com o conserto
        #[arg(long)]
        corrigidas: bool,
        /// Termina com erro se sobrar alguma falha na lista
        #[arg(long)]
        reprovar: bool,
        /// Sai em JSON
        #[arg(long)]
        json: bool,
    },
    /// Baixa as listas de falhas (alpine, debian; sem dizer, todas)
    Update {
        #[arg(value_name = "DISTRIBUIÇÃO")]
        distros: Vec<String>,
        /// Usa um all.zip do OSV que já está neste computador
        #[arg(long, value_name = "ARQUIVO")]
        de: Option<PathBuf>,
    },
    /// Mostra as listas guardadas
    #[command(alias = "list")]
    Ls,
}

#[derive(Subcommand, Debug)]
pub enum TrustCmd {
    /// Mostra a chave pública deste computador (cria na primeira vez)
    Key,
    /// Assina uma imagem que já está no registro
    Sign {
        #[arg(required = true, value_name = "IMAGEM")]
        images: Vec<String>,
        /// Outra chave particular, em PEM (ECDSA P-256)
        #[arg(long, value_name = "ARQUIVO")]
        chave: Option<PathBuf>,
        /// Assina a imagem daqui, sem falar com o registro
        #[arg(long)]
        local: bool,
    },
    /// Diz se a imagem tem uma assinatura que vale
    Verify {
        #[arg(value_name = "IMAGEM")]
        image: String,
        /// Chave pública de quem deveria ter assinado; pode repetir
        #[arg(long = "chave", value_name = "ARQUIVO")]
        chaves: Vec<PathBuf>,
    },
    /// Passa a exigir assinatura destas imagens (*, loja/*, ghcr.io/loja/web)
    Require {
        #[arg(value_name = "IMAGENS")]
        images: String,
        /// Chave pública de quem pode assinar; pode repetir (padrão: a deste computador)
        #[arg(long = "chave", value_name = "ARQUIVO")]
        chaves: Vec<PathBuf>,
    },
    /// Abre uma exceção: estas não precisam de assinatura
    Allow {
        #[arg(value_name = "IMAGENS")]
        images: String,
    },
    /// Apaga uma regra
    #[command(alias = "remove")]
    Rm {
        #[arg(value_name = "IMAGENS")]
        images: String,
    },
    /// Lista as regras
    #[command(alias = "list")]
    Ls,
}

#[derive(Subcommand, Debug)]
pub enum SecretCmd {
    /// Guarda um segredo; sem arquivo, lê da entrada ou pergunta
    Create {
        /// Nome do segredo
        #[arg(value_name = "NOME")]
        name: String,
        /// De onde ler o valor
        #[arg(value_name = "ARQUIVO", default_value = "-", hide_default_value = true)]
        file: PathBuf,
        /// Rótulo CHAVE[=VALOR]; pode repetir
        #[arg(short = 'l', long = "label", value_name = "CHAVE=VALOR")]
        labels: Vec<String>,
        /// Troca o valor de um segredo que já existe
        #[arg(long)]
        trocar: bool,
    },
    /// Lista os segredos, sem os valores
    #[command(alias = "list")]
    Ls {
        /// Mostra só os nomes
        #[arg(short = 'q', long)]
        quiet: bool,
    },
    /// Mostra os detalhes, sem os valores (JSON)
    Inspect {
        #[arg(required = true, value_name = "SEGREDO")]
        names: Vec<String>,
    },
    /// Remove segredos
    #[command(alias = "remove")]
    Rm {
        #[arg(required = true, value_name = "SEGREDO")]
        names: Vec<String>,
    },
    /// Mostra onde está a chave que abre tudo, ou a leva para outra pasta
    Key {
        /// Por exemplo, um disco com criptografia
        #[arg(value_name = "PASTA")]
        pasta: Option<PathBuf>,
    },
}

#[derive(Subcommand, Debug)]
pub enum NetworkCmd {
    /// Cria uma rede personalizada (com sub-rede própria; sem --subnet, escolhe uma livre)
    Create {
        /// Aceito por compatibilidade: aqui é sempre bridge
        #[arg(short = 'd', long, value_name = "TIPO", value_parser = ["bridge"])]
        driver: Option<String>,
        /// Rótulo CHAVE[=VALOR]; pode repetir
        #[arg(long = "label", value_name = "CHAVE=VALOR")]
        labels: Vec<String>,
        /// Faixa de endereços (ex.: 172.31.0.0/24); repita com uma de IPv6 para ter as duas
        #[arg(long, value_name = "CIDR")]
        subnet: Vec<String>,
        /// Endereço do computador nessa rede; o padrão é o primeiro da faixa
        #[arg(long, value_name = "IP")]
        gateway: Vec<String>,
        /// Sorteia endereços só desta parte da faixa
        #[arg(long = "ip-range", value_name = "CIDR")]
        ip_range: Vec<String>,
        /// Endereço que já é de outro aparelho; pode repetir
        #[arg(long = "aux-address", value_name = "NOME=IP")]
        aux_address: Vec<String>,
        /// Liga o IPv6 também; sem --subnet, a faixa é sorteada
        #[arg(long)]
        ipv6: bool,
        /// Sem saída para a internet nem para as outras redes
        #[arg(long)]
        internal: bool,
        /// Opção da rede; gateway_mode_ipv4=isolated esconde até o próprio computador
        #[arg(short = 'o', long = "opt", value_name = "NOME=VALOR")]
        options: Vec<String>,
        /// Nome da rede
        #[arg(value_name = "NOME")]
        name: String,
    },
    /// Lista as redes
    #[command(alias = "list")]
    Ls {
        #[command(flatten)]
        list: ListArgs,
        /// Mostra só os nomes
        #[arg(short = 'q', long)]
        quiet: bool,
    },
    /// Mostra os detalhes de redes (JSON)
    Inspect(InspectArgs),
    /// Põe um contêiner em mais uma rede, mesmo ligado
    Connect {
        /// Outro nome para os vizinhos dessa rede; pode repetir
        #[arg(long, value_name = "NOME")]
        alias: Vec<String>,
        /// Endereço IPv4 fixo
        #[arg(long, value_name = "IP")]
        ip: Option<String>,
        /// Endereço IPv6 fixo
        #[arg(long, value_name = "IP")]
        ip6: Option<String>,
        #[arg(value_name = "REDE")]
        network: String,
        #[arg(value_name = "CONTÊINER")]
        container: String,
    },
    /// Tira um contêiner de uma rede
    Disconnect {
        /// Aceito por compatibilidade
        #[arg(short = 'f', long)]
        force: bool,
        #[arg(value_name = "REDE")]
        network: String,
        #[arg(value_name = "CONTÊINER")]
        container: String,
    },
    /// Remove redes personalizadas (as embutidas bridge, host e none não saem)
    #[command(alias = "remove")]
    Rm {
        /// Uma ou mais redes
        #[arg(required = true, value_name = "REDE")]
        names: Vec<String>,
    },
    /// Remove as redes que nenhum contêiner usa
    Prune(PruneArgs),
}

#[derive(Subcommand, Debug)]
pub enum BuilderCmd {
    /// Mostra o que o cache de build guarda
    Du,
    /// Apaga o cache de build; as imagens prontas ficam
    Prune {
        /// Só o que não foi usado nesse tempo (ex.: 24h)
        #[arg(long = "older-than", value_name = "TEMPO")]
        older_than: Option<String>,
        /// Aceito por compatibilidade: aqui já sai tudo
        #[arg(short = 'a', long)]
        all: bool,
        /// Não pergunta confirmação
        #[arg(short = 'f', long)]
        force: bool,
    },
}

#[derive(Subcommand, Debug)]
pub enum SystemCmd {
    /// Mostra o uso de disco de imagens, contêineres e volumes
    Df,
    /// Mostra informações do motor
    Info,
    /// Acompanha o que acontece no motor
    Events(EventsArgs),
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
    #[arg(long, conflicts_with = "containers")]
    pub check: bool,
    /// Limite de memória (ex.: 512m); 0 tira o limite
    #[arg(short = 'm', long, value_name = "TAMANHO", requires = "containers")]
    pub memory: Option<String>,
    /// Limite de CPUs (ex.: 1.5); 0 tira o limite
    #[arg(long, value_name = "NÚMERO", requires = "containers")]
    pub cpus: Option<f64>,
    /// Limite de processos; 0 tira o limite
    #[arg(long = "pids-limit", value_name = "N", requires = "containers")]
    pub pids_limit: Option<u64>,
    /// Quando religar sozinho
    #[arg(long, value_name = "POLÍTICA", requires = "containers")]
    pub restart: Option<String>,
    /// Contêineres para mudar (nome ou ID)
    #[arg(value_name = "CONTÊINER")]
    pub containers: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_comes_after_the_image_is_not_ours() {
        let run = |line: &str| match Cli::try_parse_from(line.split(' ')).unwrap().command {
            Cmd::Run(r) => (r.common.image().to_string(), r.common.command().join(" ")),
            _ => unreachable!(),
        };
        assert_eq!(run("rustdock run --rm t -c x --rm -- y"), ("t".into(), "-c x --rm -- y".into()));
        assert_eq!(run("rustdock run t"), ("t".into(), String::new()));
        for wrong in ["rustdock run", "rustdock run --nada t", "rustdock exec a", "rustdock compose exec a"] {
            assert!(Cli::try_parse_from(wrong.split(' ')).is_err(), "{wrong}");
        }
    }

    #[test]
    fn no_option_is_repeated() {
        <Cli as clap::CommandFactory>::command().debug_assert();
    }
}

#[derive(Debug, Subcommand)]
pub enum TeamCmd {
    /// Abre a porta do time, no começo só para este computador
    On {
        /// Porta (padrão: 2376)
        #[arg(long, value_name = "PORTA")]
        porta: Option<u16>,
        /// Atende também quem está em outros computadores
        #[arg(long, conflicts_with = "local")]
        rede: bool,
        /// Volta a atender só neste computador
        #[arg(long)]
        local: bool,
        /// Outro nome ou IP por onde chegam aqui; pode repetir
        #[arg(long = "nome", value_name = "NOME")]
        nomes: Vec<String>,
    },
    /// Fecha a porta; os usuários continuam guardados
    Off,
    /// Diz se está aberta e quantos usuários há
    Status,
    /// Lista os usuários
    Ls,
    /// Cria um usuário e uma pasta com a chave dele
    Add {
        #[arg(value_name = "NOME")]
        name: String,
        /// O que ele pode fazer
        #[arg(long, value_enum, default_value = "leitor")]
        papel: Role,
        /// A equipe dele; só vê o que é dela
        #[arg(long, value_name = "EQUIPE", default_value = "", hide_default_value = true)]
        equipe: String,
        /// Por quantos dias a chave vale
        #[arg(long, default_value_t = crate::team::DAYS)]
        dias: u32,
        /// Onde deixar a pasta da chave (padrão: a pasta de agora)
        #[arg(long, value_name = "PASTA")]
        pasta: Option<PathBuf>,
    },
    /// Muda o papel de um usuário
    Role {
        #[arg(value_name = "NOME")]
        name: String,
        #[arg(value_enum, value_name = "PAPEL")]
        papel: Role,
    },
    /// Muda a equipe de um usuário; sem dizer qual, tira da que ele está
    Group {
        #[arg(value_name = "NOME")]
        name: String,
        #[arg(value_name = "EQUIPE", default_value = "", hide_default_value = true)]
        equipe: String,
    },
    /// Dá uma chave nova; a antiga para de valer
    Renew {
        #[arg(value_name = "NOME")]
        name: String,
        /// Por quantos dias a chave vale
        #[arg(long, default_value_t = crate::team::DAYS)]
        dias: u32,
        /// Onde deixar a pasta da chave (padrão: a pasta de agora)
        #[arg(long, value_name = "PASTA")]
        pasta: Option<PathBuf>,
    },
    /// Dá uma senha para o Hub na rede; a anterior para de valer
    Password {
        #[arg(value_name = "NOME")]
        name: String,
        /// Só tira a que ele tem
        #[arg(long)]
        tirar: bool,
    },
    /// Não deixa entrar, sem apagar
    Block {
        #[arg(value_name = "NOME")]
        name: String,
    },
    /// Deixa entrar de novo
    Unblock {
        #[arg(value_name = "NOME")]
        name: String,
    },
    /// Apaga usuários
    Rm {
        #[arg(value_name = "NOME", required = true)]
        names: Vec<String>,
    },
    /// Entrada com a conta da empresa, por OIDC ou LDAP
    #[command(subcommand)]
    Sso(SsoCmd),
    /// Entra em um servidor com a conta da empresa
    Login {
        /// Como servidor.empresa.com ou 10.0.0.5:2376
        #[arg(value_name = "SERVIDOR")]
        servidor: String,
        /// O código do servidor, que quem cuida dele informa
        #[arg(long, value_name = "CÓDIGO")]
        confere: Option<String>,
        /// O seu usuário na empresa (LDAP)
        #[arg(short, long, value_name = "NOME")]
        usuario: Option<String>,
        /// Lê a senha da entrada, em vez de perguntar (LDAP)
        #[arg(long)]
        senha_stdin: bool,
        /// Onde deixar a chave (padrão: uma pasta só deste servidor)
        #[arg(long, value_name = "PASTA")]
        pasta: Option<PathBuf>,
    },
    /// Mostra quem fez o quê
    History {
        /// Quantos mostrar
        #[arg(short = 'n', long = "numero", default_value_t = 50, value_name = "NÚMERO")]
        count: usize,
        /// Só os deste usuário
        #[arg(long, value_name = "NOME")]
        usuario: Option<String>,
        /// Só o que foi negado
        #[arg(long)]
        negados: bool,
        /// Uma linha JSON para cada um
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Args)]
pub struct SsoArgs {
    /// Quem entra e como: GRUPO=papel ou GRUPO=papel:equipe. Pode repetir; vale o primeiro que servir. O grupo * é qualquer pessoa
    #[arg(long = "grupo", value_name = "GRUPO=PAPEL", required = true)]
    pub grupos: Vec<String>,
    /// Por quantas horas vale cada entrada
    #[arg(long, default_value_t = 12)]
    pub horas: u32,
    /// Certificado da autoridade da empresa, se o sistema não a conhece
    #[arg(long, value_name = "ARQUIVO")]
    pub ca: Option<PathBuf>,
    /// Lê o segredo da entrada, em vez de perguntar
    #[arg(long)]
    pub senha_stdin: bool,
}

#[derive(Debug, Subcommand)]
pub enum SsoCmd {
    /// Liga com OpenID Connect: Keycloak, Entra ID, Okta e outros
    Oidc {
        /// O endereço do login, como https://login.empresa.com/realms/x
        #[arg(long, value_name = "ENDEREÇO")]
        endereco: String,
        /// O ID do aplicativo criado lá
        #[arg(long, value_name = "ID")]
        cliente: String,
        /// O aplicativo também tem um segredo
        #[arg(long)]
        com_segredo: bool,
        /// O que pedir, separado por espaços
        #[arg(long, default_value = "openid profile email")]
        escopos: String,
        /// O campo que traz os grupos da pessoa
        #[arg(long, default_value = "groups")]
        campo: String,
        #[command(flatten)]
        mais: SsoArgs,
    },
    /// Liga com LDAP: Active Directory, OpenLDAP e outros
    Ldap {
        /// ldaps://servidor, ou ldap://servidor com StartTLS
        #[arg(long, value_name = "ENDEREÇO")]
        endereco: String,
        /// Onde procurar, como dc=empresa,dc=com
        #[arg(long, value_name = "NOME")]
        base: String,
        /// A conta que faz a procura; a senha dela é pedida
        #[arg(long, value_name = "NOME", default_value = "", hide_default_value = true)]
        conta: String,
        /// O campo com o nome de usuário (no Active Directory, sAMAccountName)
        #[arg(long, default_value = "uid")]
        campo: String,
        #[command(flatten)]
        mais: SsoArgs,
    },
    /// Diz como está e o código que as pessoas conferem
    Status,
    /// Desliga; quem entrou por ele sai na hora
    Off,
}

#[derive(Debug, Subcommand)]
pub enum HubCmd {
    /// Liga o Hub
    On {
        /// Porta neste computador (padrão: 5000)
        #[arg(long, value_name = "PORTA")]
        porta: Option<u16>,
        /// Atende também o time, pela rede, com criptografia e senha
        #[arg(long, conflicts_with = "local")]
        rede: bool,
        /// Volta a atender só neste computador
        #[arg(long)]
        local: bool,
        /// Porta do time (padrão: 5443)
        #[arg(long, value_name = "PORTA")]
        porta_rede: Option<u16>,
    },
    /// Desliga; as imagens continuam guardadas
    Off,
    /// Diz se está ligado, o endereço e quanto ocupa
    Status,
    /// Lista o que está guardado
    Ls,
    /// Guarda uma imagem daqui no Hub
    Push {
        #[arg(value_name = "IMAGEM")]
        image: String,
        /// O nome dela no Hub (padrão: o mesmo)
        #[arg(value_name = "NOME")]
        name: Option<String>,
    },
    /// Apaga do Hub uma versão (loja:1.0) ou a imagem inteira (loja)
    Rm {
        #[arg(value_name = "IMAGEM", required = true)]
        images: Vec<String>,
    },
    /// Apaga as versões que perderam o nome para outra mais nova
    Prune,
}

#[derive(Debug, Subcommand)]
pub enum KubeCmd {
    /// Liga o cluster
    On {
        /// Porta da API neste computador (padrão: 6443)
        #[arg(long, value_name = "PORTA")]
        porta: Option<u16>,
        /// Faixa de endereços dos pods (padrão: 10.244.0.0/16)
        #[arg(long, value_name = "FAIXA")]
        rede: Option<String>,
        /// Faixa de endereços dos Services (padrão: 10.96.0.0/16)
        #[arg(long, value_name = "FAIXA")]
        servicos: Option<String>,
        /// Porta dos sites (Ingress) em HTTP (padrão: 80)
        #[arg(long, value_name = "PORTA")]
        porta_http: Option<u16>,
        /// Porta dos sites (Ingress) em HTTPS (padrão: 443)
        #[arg(long, value_name = "PORTA")]
        porta_https: Option<u16>,
    },
    /// Desliga o cluster e guarda o que você criou
    Off,
    /// Diz como o cluster está
    Status,
    /// Mostra o comando para outro servidor entrar neste cluster
    Invite {
        /// O endereço por onde o outro servidor chega neste
        #[arg(long, value_name = "ENDEREÇO")]
        endereco: Option<String>,
        /// O convidado também manda: com 3 gerentes, o cluster continua se 1 cair
        #[arg(long)]
        gerente: bool,
    },
    /// Entra no cluster de outro servidor, com o código que ele deu
    Join {
        /// O gerente: `10.0.0.5:6444`
        #[arg(value_name = "SERVIDOR")]
        server: String,
        #[arg(value_name = "CÓDIGO")]
        code: String,
        /// O nome deste servidor no cluster (padrão: o nome do computador)
        #[arg(long, value_name = "NOME")]
        nome: Option<String>,
        /// O IP por onde os outros chegam neste, se não for o de saída
        #[arg(long, value_name = "IP")]
        endereco: Option<String>,
        /// Porta UDP da rede entre os servidores
        #[arg(long, value_name = "PORTA", default_value_t = 6445)]
        porta_rede: u16,
    },
    /// Sai do cluster de outro servidor
    Leave,
    /// Apaga tudo do cluster e começa de novo
    Reset {
        /// Confirma que é para apagar
        #[arg(long)]
        sim: bool,
    },
    /// Mostra o arquivo que o kubectl usa para chegar no cluster
    Config,
    /// Cria ou muda o que está em um arquivo YAML
    Apply {
        #[arg(short, long, value_name = "ARQUIVO")]
        file: String,
        #[arg(short, long, default_value = "default")]
        namespace: String,
    },
    /// Apaga objetos do cluster
    Delete {
        #[arg(short, long, value_name = "ARQUIVO")]
        file: Option<String>,
        /// O tipo e os nomes: `pod web banco`
        #[arg(value_name = "TIPO NOME")]
        what: Vec<String>,
        #[arg(short, long, default_value = "default")]
        namespace: String,
    },
    /// Lista objetos: pods, services, deployments, all...
    Get {
        kind: String,
        name: Option<String>,
        #[arg(short, long, default_value = "default")]
        namespace: String,
        /// De todos os namespaces
        #[arg(short = 'A', long = "all-namespaces")]
        all: bool,
    },
    /// Mostra o que um pod escreveu
    Logs {
        pod: String,
        #[arg(short, long)]
        container: Option<String>,
        #[arg(short, long)]
        follow: bool,
        #[arg(long)]
        tail: Option<usize>,
        #[arg(short, long, default_value = "default")]
        namespace: String,
    },
}
