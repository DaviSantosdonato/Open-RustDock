# O motor como serviço do systemd. Instala e tira o rustdock.service deste Linux; não roda se já houver um (precisa de testes/imagens-registro.sh antes)
C=casa-svc; export RUSTDOCK_KEY_DIR=/var/tmp/ow-dock/cofres RUSTDOCK_HOME=/var/tmp/ow-dock/$C; R=/var/tmp/ow-dock/src/target/debug/rustdock; cd /var/tmp/ow-dock || exit 1
[ ! -e /etc/systemd/system/rustdock.service ] && ! curl -s --unix-socket /run/rustdock.sock http://x/_ping >/dev/null || { echo "já há um rustdock.service aqui"; exit 1; }
rm -rf $C; cp -a semente $C; falhas=0; M=/run/rustdock-$(printf %s "$RUSTDOCK_HOME" | sha256sum | cut -c1-12).boot; rm -f $M
quero(){ if [ "$2" = "$3" ]; then echo "ok    $1 (${SECONDS}s)"; else falhas=$((falhas+1)); echo "FALHA $1: veio [$2], queria [$3]"; fi; }
quero "antes" "$($R service status)" "não instalado"
$R service install >/dev/null; quero "instalado e ligado" "$($R service status) $(systemctl is-enabled rustdock)" "ligado enabled"; sleep 0.5
quero "atende" "$(curl -s --unix-socket /run/rustdock.sock http://x/_ping)" OK
curl -s --unix-socket /run/rustdock.sock -H 'Content-Type: application/json' -d '{"Image":"alpine","Cmd":["sleep","300"],"HostConfig":{"NetworkMode":"none","RestartPolicy":{"Name":"always"}}}' 'http://x/containers/create?name=s' >/dev/null
quero "liga pela API" "$(curl -s -o /dev/null -w '%{http_code}' --unix-socket /run/rustdock.sock -X POST http://x/v1.47/containers/s/start)" 204
systemctl restart rustdock; sleep 0.5; quero "reiniciar o serviço não derruba" "$($R ps --format '{{.Names}} {{.State}}')" "s running"
systemctl stop rustdock; $R kill s >/dev/null; $R wait s >/dev/null 2>&1; pkill -9 -f "__supervise $($R ps -aq --no-trunc)"; rm -f $M; systemctl start rustdock; sleep 1.5; quero "religa na partida" "$($R ps --format '{{.Names}} {{.State}}')" "s running"
$R service remove >/dev/null; quero "tirado, sem parar o contêiner" "$($R service status) $($R ps -q | wc -l) $(ls /etc/systemd/system/rustdock.service /run/rustdock.sock 2>/dev/null)" "não instalado 1 "
$R rm -f s >/dev/null; rm -rf $C $M; echo "FALHAS: $falhas"
