# No Windows, o aplicativo traz os outros computadores até o Time e o Hub. Aqui, um Python faz o papel dele.
export RUSTDOCK_KEY_DIR=/var/tmp/ow-dock/cofres RUSTDOCK_HOME=/var/tmp/ow-dock/casa-ponte; R=/var/tmp/ow-dock/src/target/debug/rustdock; cd /var/tmp/ow-dock || exit 1
C=casa-ponte; T=/var/tmp/ow-dock/chaves-ponte; falhas=0; N=5482; M=23791
rm -rf /var/tmp/ow-dock/casa-ponte /var/tmp/ow-dock/chaves-ponte; mkdir -p $T; cp -a semente $C
quero(){ if [ "$2" = "$3" ]; then echo "ok    $1 (${SECONDS}s)"; else falhas=$((falhas+1)); echo "FALHA $1: veio [$2], queria [$3]"; fi; }
tem(){ case "$2" in *"$3"*) echo "ok    $1 (${SECONDS}s)";; *) falhas=$((falhas+1)); echo "FALHA $1: [$2] não tem [$3]";; esac; }
cat > $T/pede.py <<'P'
# segredo, endereço, porta, usuário, senha [, marca]: GET /v2/ pela ponte; ou com a chave de alguém: GET /info
import base64, socket, ssl, sys
secret, place, port, user, password = sys.argv[1:6]; mark = sys.argv[6] if len(sys.argv) > 6 else "RDNET1"
s = socket.create_connection(("127.0.0.1", int(port)), 5); s.settimeout(8)
if secret != "-": s.sendall((mark + secret + place.ljust(45)).encode())
c = ssl.create_default_context(cafile="/var/tmp/ow-dock/chaves-ponte/rustdock-ana/ca.pem")
keyed = user.startswith("/")
if keyed: c.load_cert_chain(user + "/cert.pem", user + "/key.pem")
try:
    t = c.wrap_socket(s, server_hostname="192.168.77.5")
    auth = "" if keyed else "Authorization: Basic " + base64.b64encode(f"{user}:{password}".encode()).decode() + "\r\n"
    t.sendall(f"GET {'/info' if keyed else '/v2/'} HTTP/1.1\r\nHost: x\r\n{auth}Connection: close\r\n\r\n".encode())
    print(t.recv(200).split(b"\r\n")[0].decode().split(" ")[1])
except Exception as e:
    print("caiu", type(e).__name__, getattr(e, "verify_message", ""))
P
pede(){ python3 $T/pede.py "$@"; }

$R hub on --porta 5082 --rede --porta-rede $N >/dev/null
for n in ana beto; do $R team add $n --papel operador --pasta $T >/dev/null; declare "S_$n=$($R team password $n | awk '/^Senha de/{print $NF}')"; done
tem "avisa que falta o aplicativo" "$($R hub on --rede 2>&1)" "só chegam com o aplicativo aberto"
mkfifo $T/diz; $R __bridge < $T/diz > $T/ouve & B=$!; exec 7> $T/diz
echo '["192.168.77.5"]' >&7; sleep 1.5
SEG=$(tail -1 $T/ouve | sed 's/.*"secret":"\([0-9a-f]*\)".*/\1/')
quero "o segredo tem 64 letras" "${#SEG}" 64
tem "só a porta do Hub" "$(tail -1 $T/ouve)" "\"ports\":[$N]"
$R team on --rede --porta $M >/dev/null; sleep 1.2
tem "a do time entra quando abre" "$(tail -1 $T/ouve)" "\"ports\":[$M,$N]"
tem "o endereço é o do Windows" "$($R hub status)" "192.168.77.5:$N"
tem "e pede o aplicativo aberto" "$($R hub on --rede 2>&1)" "deixe o aplicativo aberto"
quero "o arquivo é só do dono" "$(stat -c %a $C/team/bridge.json)" 600
for _ in $(seq 24); do [ "$(pede $SEG 192.168.77.9 $N ana $S_ana)" = 200 ] && break; sleep 0.5; done # o certificado novo sai em até 10 s
quero "entra no Hub pelo endereço do Windows" "$(pede $SEG 192.168.77.9 $N ana $S_ana)" 200
quero "sem passar pelo aplicativo também" "$(pede - 1 $N ana $S_ana)" 200
quero "senha errada" "$(pede $SEG 192.168.77.66 $N ana nada)" 401
tem "o histórico diz de onde veio" "$(tail -3 $C/team/history.jsonl)" "192.168.77.66"
quero "entra no time com a chave" "$(pede $SEG 192.168.77.9 $M $T/rustdock-ana -)" 200

# mentir sobre o endereço
tem "segredo inventado" "$(pede $(printf 'a%.0s' $(seq 64)) 192.168.77.9 $N ana $S_ana)" caiu
tem "segredo inventado no time" "$(pede $(printf 'a%.0s' $(seq 64)) 192.168.77.9 $M $T/rustdock-ana -)" caiu
tem "marca errada" "$(pede $SEG 192.168.77.9 $N ana $S_ana RDNET2)" caiu
tem "endereço que não existe" "$(pede $SEG casa $N ana $S_ana)" caiu
quero "de fora a marca não vale" "$(python3 - $SEG $N <<'P'
import socket, sys
ip = socket.gethostbyname(socket.gethostname()); import subprocess
ip = subprocess.run(["sh", "-c", "ip -4 route get 1.1.1.1 | sed -n 's/.*src \\([0-9.]*\\).*/\\1/p'"], capture_output=True, text=True).stdout.strip()
s = socket.create_connection((ip, int(sys.argv[2])), 5); s.settimeout(5)
s.sendall(("RDNET1" + sys.argv[1] + "192.168.77.9".ljust(45)).encode())
try: r = s.recv(100)
except Exception: r = b""
print("recusada" if not r or r[0] == 0x15 else r)
P
)" recusada

# mudar e acabar
$R team off >/dev/null; sleep 1.2; tem "fechou o time" "$(tail -1 $T/ouve)" "\"ports\":[$N]"
$R hub on --local >/dev/null; sleep 1.2; tem "fechou o Hub" "$(tail -1 $T/ouve)" '"ports":[]'
exec 7>&-; wait $B; quero "fechou o aplicativo" "$?" 0
quero "não sobra segredo" "$(ls $C/team/bridge.json 2>/dev/null)" ""
$R hub off >/dev/null; sleep 1
rm -rf /var/tmp/ow-dock/chaves-ponte /var/tmp/ow-dock/casa-ponte
echo "FALHAS: $falhas"
