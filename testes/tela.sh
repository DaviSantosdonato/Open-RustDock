# O que o aplicativo pede ao motor: uso, registros ao vivo, terminal e arquivos (precisa de testes/imagens-registro.sh antes).
C=casa-tela; export RUSTDOCK_KEY_DIR=/var/tmp/ow-dock/cofres RUSTDOCK_HOME=/var/tmp/ow-dock/$C; R=/var/tmp/ow-dock/src/target/debug/rustdock; cd /var/tmp/ow-dock || exit 1
rm -rf $C fora; cp -a semente $C; mkdir fora; falhas=0
quero(){ if [ "$2" = "$3" ]; then echo "ok    $1 (${SECONDS}s)"; else falhas=$((falhas+1)); echo "FALHA $1: veio [$2], queria [$3]"; fi; }
tem(){ case "$2" in *"$3"*) echo "ok    $1 (${SECONDS}s)";; *) falhas=$((falhas+1)); echo "FALHA $1: [$2] não tem [$3]";; esac; }
pede(){ echo "$1" | $R __desktop-api 2>&1; }

A=$($R run -d --name a alpine sh -c 'echo primeira; while :; do sleep 0.5; echo mais; done')
S=$( (echo '{"action":"watch"}'; sleep 7) | $R __desktop-api)
tem "avisa o estado" "$S" '"containers":[{'; tem "e o uso" "$(echo "$S" | grep '"usage"')" "\"$A\":{\"cpu\":"
quero "uso com memória" "$(echo "$S" | grep '"usage"' | tail -1 | grep -c '"memory":[1-9]')" 1
S=$( (echo "{\"action\":\"follow\",\"id\":\"$A\"}"; sleep 3) | $R __desktop-api)
quero "registros do começo" "$(echo "$S" | head -1)" '{"line":"primeira"}'; quero "e ao vivo" "$([ $(echo "$S" | grep -c mais) -ge 4 ] && echo sim)" sim

term(){ echo "{\"action\":\"terminal\",\"id\":\"$A\",\"rows\":30,\"cols\":100}"; }
S=$( (term; sleep 1; echo '{"keys":"stty size; tty; echo $TERM\r"}'; sleep 1; echo '{"rows":40,"cols":120}'; echo '{"keys":"stty size; exit 3\r"}'; sleep 1) | $R __desktop-api; echo "saiu $?")
tem "terminal do tamanho pedido" "$S" "30 100"; tem "terminal de verdade" "$S" "/dev/pts/"; tem "com cores" "$S" "xterm-256color"; tem "muda de tamanho" "$S" "40 120"
S=$( (term; sleep 1; echo '{"keys":"sleep 100\r"}'; sleep 1; echo '{"keys":"\u0003"}'; sleep 1; echo '{"keys":"echo vol$((1+1))tei\r"}'; sleep 1) | $R __desktop-api)
tem "Ctrl+C para o programa" "$S" "vol2tei"
sleep 1; quero "fechar a tela não deixa programa sobrando" "$($R top a | grep -c 'sh$')" 0

tem "lista a raiz" "$(pede "{\"action\":\"list_files\",\"id\":\"$A\",\"path\":\"/\"}")" '"folder":true'
tem "lê um arquivo" "$(pede "{\"action\":\"read_file\",\"id\":\"$A\",\"path\":\"/etc/hostname\"}")" '"text":"'
$R exec a sh -c 'echo um > /tmp/t; chmod 640 /tmp/t; chown 7:8 /tmp/t; ln -s /nada /tmp/l; mkfifo /tmp/cano; mkdir /tmp/pasta; echo x > /tmp/pasta/x'
tem "salva" "$(pede "{\"action\":\"write_file\",\"id\":\"$A\",\"path\":\"/tmp/t\",\"text\":\"dois\\n\"}")" '"ok":true'
quero "o texto mudou, o dono e a permissão não" "$($R exec a sh -c 'cat /tmp/t; stat -c "%a %u %g" /tmp/t')" "$(printf 'dois\n640 7 8')"
tem "não salva no que não existe" "$(pede "{\"action\":\"write_file\",\"id\":\"$A\",\"path\":\"/tmp/z\",\"text\":\"x\"}")" '"ok":false'
tem "não trava lendo um cano" "$(timeout 5 bash -c "echo '{\"action\":\"read_file\",\"id\":\"$A\",\"path\":\"/tmp/cano\"}' | $R __desktop-api")" "não é um arquivo comum"
tem "programa não é texto" "$(pede "{\"action\":\"read_file\",\"id\":\"$A\",\"path\":\"/bin/busybox\"}")" '"ok":false'
tem "apaga pasta" "$(pede "{\"action\":\"remove_file\",\"id\":\"$A\",\"path\":\"/tmp/pasta\"}")" '"ok":true'
quero "e só ela" "$($R exec a ls /tmp | xargs)" "cano l t"
tem "nunca a raiz" "$(pede "{\"action\":\"remove_file\",\"id\":\"$A\",\"path\":\"/..\"}")" "não pode ser apagada"
tem "copia para fora" "$(pede "{\"action\":\"copy_out\",\"id\":\"$A\",\"path\":\"/tmp/t\",\"to\":\"/var/tmp/ow-dock/fora\"}")" '"ok":true'; quero "chegou" "$(cat fora/t)" dois
echo tres > "fora/com espaço"; tem "copia para dentro" "$(pede "{\"action\":\"copy_in\",\"id\":\"$A\",\"from\":\"/var/tmp/ow-dock/fora/com espaço\",\"to\":\"/tmp/\"}")" '"ok":true'; quero "chegou lá" "$($R exec a cat '/tmp/com espaço')" tres
tem "pausa" "$(pede "{\"action\":\"pause\",\"id\":\"$A\"}")" '"ok":true'; tem "continua" "$(pede "{\"action\":\"unpause\",\"id\":\"$A\"}")" '"ok":true'
$R stop -t 0 a >/dev/null; tem "arquivos de um parado" "$(pede "{\"action\":\"read_file\",\"id\":\"$A\",\"path\":\"/tmp/t\"}")" 'dois'
quero "registros de um parado terminam" "$( (echo "{\"action\":\"follow\",\"id\":\"$A\"}"; sleep 2) | timeout 10 $R __desktop-api | tail -1 | grep -c '"ok":true')" 1
$R rm a >/dev/null; tem "limpa imagens sem uso" "$(pede '{"action":"prune_images"}')" "liberados"; quero "não sobrou" "$($R images -q | wc -l)" 0
rm -rf $C fora; echo "FALHAS: $falhas"
