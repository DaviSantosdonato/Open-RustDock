# O construtor com programas de verdade (precisa de testes/imagens-registro.sh antes, que guarda a alpine).
C=casa-build; export RUSTDOCK_KEY_DIR=/var/tmp/ow-dock/cofres RUSTDOCK_HOME=/var/tmp/ow-dock/$C; R=/var/tmp/ow-dock/src/target/debug/rustdock; cd /var/tmp/ow-dock || exit 1
rm -rf $C ctx; cp -a semente $C; mkdir ctx; falhas=0
quero(){ if [ "$2" = "$3" ]; then echo "ok    $1 (${SECONDS}s)"; else falhas=$((falhas+1)); echo "FALHA $1: veio [$2], queria [$3]"; fi; }
tem(){ case "$2" in *"$3"*) echo "ok    $1 (${SECONDS}s)";; *) falhas=$((falhas+1)); echo "FALHA $1: [$2] não tem [$3]";; esac; }
faz(){ $R build -t t "$@" ctx 2>&1; }      # Dockerfile em ctx/Dockerfile
roda(){ $R run --rm t "$@" 2>&1; }
echo oi > ctx/a; mkdir -p ctx/d/lib; echo x > ctx/d/lib/x; printf '#!/bin/sh\necho prog $@\n' > ctx/p.sh; chmod 755 ctx/p.sh; chown 1234 ctx/a

cat > ctx/Dockerfile <<'D'
FROM alpine
ARG QUEM=mundo
ENV N=1
RUN echo "ola $QUEM $N" > /um && ln /um /dois && mkdir /vazia && chmod 1777 /vazia && rm /etc/motd && touch /especial && chmod u+s /especial
RUN adduser -D ana && ln -s usr/lib /atalho
COPY --chown=ana:ana a p.sh /home/ana/
COPY d/ /
COPY d/lib /atalho
COPY a /raiz
USER ana
WORKDIR /home/ana/w
RUN id -un > /tmp/quem; pwd > /tmp/onde
CMD ["fim"]
ENTRYPOINT ["/home/ana/p.sh"]
D
tem "constrói" "$(faz --build-arg QUEM=eu)" "imagem construída"
quero "roda" "$(roda)" "prog fim"
R2="$R run --rm --entrypoint sh t -c"
quero "variáveis" "$($R2 'cat /um')" "ola eu 1"
quero "hardlink" "$($R2 'stat -c %h /um')" 2
quero "apagado" "$($R2 'ls /etc/motd 2>/dev/null; echo $?')" 1
quero "permissões" "$($R2 'stat -c %a /vazia /especial | xargs')" "1777 4644"
quero "donos" "$($R2 'stat -c %U /home/ana/a /raiz | xargs')" "ana root"
quero "usuário e pasta" "$($R2 'cat /tmp/quem /tmp/onde; id -un; pwd' | xargs)" "ana /home/ana/w ana /home/ana/w"
quero "atalho continua" "$($R2 'readlink /atalho; cat /usr/lib/x /lib/x' | xargs)" "usr/lib x x"

# a pasta usada no build e a reaberta das camadas são iguais
lista(){ (cd $1 || exit; find . ! -type d -printf '%p %y %m %U %G %n %l %TY%Tm%Td%TH%TM %s\n' -o -printf '%p %m %U %G %TY%Tm%Td%TH%TM\n' | sort; find . -type f -exec sha256sum {} + | sort); }
id(){ $R inspect t | grep -o '"Id": *"sha256:[0-9a-f]*' | grep -o '[0-9a-f]\{64\}'; }
I=$(id); lista $C/rootfs/$I > l1; rm -rf "$C/rootfs/${I:?}"; roda >/dev/null; lista $C/rootfs/$I > l2
quero "igual às camadas" "$(diff l1 l2 | head -6)" ""

tem "tudo do cache" "$(faz --build-arg QUEM=eu)" "passos do cache: 8"
sed -i 's/fim/outro/; s/^ENV N=1/LABEL z=1\nENV N=1/' ctx/Dockerfile; tem "CMD e LABEL não refazem" "$(faz --build-arg QUEM=eu)" "passos do cache: 8"
sed -i 's/N=1/N=2/' ctx/Dockerfile; tem "ENV refaz" "$(faz --build-arg QUEM=eu)" "passos do cache: 0"

cat > ctx/Dockerfile <<'D'
FROM alpine AS um
RUN <<FIM
set -e
echo linha1 > /x
echo "linha2 $HOME" >> /x
FIM
RUN <<FIM
#!/bin/ash
echo programa > /y
FIM
RUN cat <<A > /z && cat /z | wc -l > /n
um
dois
A
RUN --mount=type=cache,target=/root/.guarda/fundo date +%N >> /root/.guarda/fundo/l
RUN --mount=type=cache,target=/root/.guarda/fundo date +%N >> /root/.guarda/fundo/l; wc -l < /root/.guarda/fundo/l > /linhas
RUN --mount=type=bind,source=d,target=/m --mount=type=tmpfs,target=/t sh -c 'cat /m/lib/x > /bind; echo 1 > /t/1; echo 2 > /m/2 || echo travado >> /bind'
RUN ls -d /m /t /root/.guarda > /sobrou 2>/dev/null; true
FROM scratch
COPY --from=um /x /y /z /n /linhas /bind /sobrou /
COPY --from=um /bin/busybox /bin/sh
COPY --from=um /lib/ /lib/
D
tem "textos e montagens" "$(faz)" "imagem construída"
quero "RUN com texto" "$(roda sh -c 'read a < /x; read b < /y; read c < /n; echo $a $b $c')" "linha1 programa 2"
quero "cache guardado" "$(roda sh -c 'read a < /linhas; echo $a')" 2
quero "bind só leitura" "$(roda sh -c 'while read a; do echo $a; done < /bind' | xargs)" "x travado"
quero "pasta da montagem sumiu" "$(roda sh -c 'while read a; do echo $a; done < /sobrou')" ""
tem "lê da entrada" "$(printf 'FROM alpine\nRUN echo entrada > /e\n' | faz -f -)" "imagem construída"

printf 'FROM alpine\nRUN echo antes; exit 7\n' > ctx/Dockerfile; S=$(faz); quero "erro para o build" "$?" 1; tem "diz o motivo" "$S" "erro 7"
quero "sem sobras" "$(ls $C/tmp | wc -l)" 0; quero "sem montagens" "$(grep -c $C /proc/mounts)" 0
echo fico > sentinela; printf 'FROM alpine\nRUN rm -f /var/tmp/ow-dock/sentinela; true\n' > ctx/Dockerfile; faz >/dev/null; quero "não alcança o computador" "$(cat sentinela)" fico
printf 'FROM alpine\nRUN ln -s /var/tmp/ow-dock/ctx /fora\nCOPY p.sh /fora/invadiu\n' > ctx/Dockerfile; faz >/dev/null; quero "link não escapa" "$(ls ctx/invadiu 2>/dev/null)" ""
printf 'FROM alpine\nRUN --mount=type=cache,target=/c sleep 1; echo $RANDOM > /r\n' > ctx/Dockerfile; faz >p1 & $R build -t t2 --no-cache ctx >p2 2>&1; wait; quero "dois juntos" "$(cat p1 p2 | grep -c 'imagem construída')" 2
printf 'FROM alpine\nADD https://dl-cdn.alpinelinux.org/alpine/MIRRORS.txt /l\nRUN wget -qO- http://example.com | head -c 15 > /w\n' > ctx/Dockerfile; faz >/dev/null; tem "internet" "$(roda cat /l /w)" "doctype"
rm -rf $C ctx l1 l2 p1 p2 sentinela; echo "FALHAS: $falhas"
