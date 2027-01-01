# Falhas conhecidas nas imagens, com uma lista de mentira feita aqui. Não usa a internet.
export RUSTDOCK_KEY_DIR=/var/tmp/ow-dock/cofres RUSTDOCK_HOME=/var/tmp/ow-dock/casa-falhas; R=/var/tmp/ow-dock/src/target/debug/rustdock; cd /var/tmp/ow-dock || exit 1
T=/var/tmp/ow-dock/lista-falhas; falhas=0
rm -rf /var/tmp/ow-dock/casa-falhas /var/tmp/ow-dock/lista-falhas; mkdir -p $T; cp -a semente casa-falhas
quero(){ if [ "$2" = "$3" ]; then echo "ok    $1 (${SECONDS}s)"; else falhas=$((falhas+1)); echo "FALHA $1: veio [$2], queria [$3]"; fi; }
tem(){ case "$2" in *"$3"*) echo "ok    $1 (${SECONDS}s)";; *) falhas=$((falhas+1)); echo "FALHA $1: [$2] não tem [$3]";; esac; }
nao(){ case "$2" in *"$3"*) falhas=$((falhas+1)); echo "FALHA $1: [$2] tem [$3]";; *) echo "ok    $1 (${SECONDS}s)";; esac; }
python3 - $T <<'P'
import json, sys, os, zipfile, datetime
t = sys.argv[1]
now = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
V = {"CRIT": "CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H", "ALTA": "CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:N/A:N"}
def rec(id, eco, name, events, score=None, **more):
    a = {"package": {"ecosystem": eco, "name": name}, "ranges": [{"type": "ECOSYSTEM", "events": events}]}
    a.update(more.pop("a", {}))
    r = {"id": id, "modified": more.pop("modified", now), "details": "Texto\x1b[31m de " + id, "affected": [a]}
    if score: r["severity"] = [{"type": "CVSS_V3", "score": V[score]}]
    r.update(more); return r
def pack(file, records, method=zipfile.ZIP_DEFLATED):
    with zipfile.ZipFile(t + "/" + file, "w", method) as z:
        for r in records: z.writestr(r["id"] + ".json", json.dumps(r))
zero = {"introduced": "0"}
pack("debian.zip", [
    rec("DEBIAN-CVE-2026-1", "Debian:12", "openssl", [zero, {"fixed": "3.0.15-1~deb12u2"}], "CRIT"),
    rec("DEBIAN-CVE-2026-2", "Debian:12", "openssl", [zero, {"fixed": "3.0.15-1~deb12u1"}], "CRIT"),
    rec("DEBIAN-CVE-2026-3", "Debian:12", "openssl", [zero], "ALTA"),
    rec("DEBIAN-CVE-2026-4", "Debian:12", "openssl", [zero], a={"ecosystem_specific": {"urgency": "unimportant"}}),
    rec("DEBIAN-CVE-2026-5", "Debian:11", "openssl", [zero], "CRIT"),
    rec("DEBIAN-CVE-2026-6", "Debian:12", "openssl", [zero], "CRIT", withdrawn=now),
    rec("DEBIAN-CVE-2026-7", "Debian:12", "glibc", [zero, {"fixed": "2.36-9+deb12u10"}]),
    rec("DEBIAN-CVE-2026-8", "Debian:12", "removido", [zero], "CRIT"),
    rec("DEBIAN-CVE-2026-9", "Debian:12", "linux", [zero], "CRIT"),
    rec("DEBIAN-CVE-2026-10", "Debian:12", "libssl3", [zero], "CRIT"),
    rec("DSA-1-1", "Debian:12", "openssl", [zero], "CRIT", upstream=["CVE-2026-1"]),
    rec("DSA-2-1", "Debian:12", "zlib", [zero, {"last_affected": "1:1.2.13"}], "ALTA"),
    rec("DEBIAN-CVE-2026-11", "Debian:12", "zlib", [{"introduced": "1:2.0"}, {"fixed": "1:2.1"}], "CRIT"),
])
pack("alpine.zip", [
    rec("ALPINE-CVE-2026-20", "Alpine:v3.20", "busybox", [zero, {"fixed": "1.36.1-r29"}], "ALTA", modified="2020-01-01T00:00:00Z"),
    rec("ALPINE-CVE-2026-21", "Alpine:v3.20", "busybox", [zero, {"fixed": "1.36.1-r9"}], "CRIT", modified="2020-01-01T00:00:00Z"),
    rec("ALPINE-CVE-2026-22", "Alpine:v3.20", "musl", [], a={"ranges": [], "versions": ["1.2.5-r0"]}, modified="2020-01-01T00:00:00Z"),
], zipfile.ZIP_STORED)
# mais de 65535 arquivos usa o índice grande do zip
with zipfile.ZipFile(t + "/grande.zip", "w", zipfile.ZIP_STORED) as z:
    for i in range(66000): z.writestr(f"{i}.txt", "")
    r = rec("DEBIAN-CVE-2026-30", "Debian:12", "openssl", [zero], "ALTA"); z.writestr("x.json", json.dumps(r))
pack("nada.zip", [rec("PYSEC-1", "PyPI", "x", [zero])])
pack("fuga.zip", [rec("DEBIAN-CVE-2026-40", "Debian:../../../fora", "openssl", [zero]), rec("DEBIAN-CVE-2026-41", "Debian:12", "openssl", [zero], "ALTA")])
b = open(t + "/debian.zip", "rb").read()
open(t + "/cortado.zip", "wb").write(b[:len(b) // 2])
c = bytearray(open(t + "/alpine.zip", "rb").read()); c[120] ^= 1
open(t + "/trocado.zip", "wb").write(c)
def put(name, files):
    for p, text in files.items():
        p = f"{t}/{name}/{p}"; os.makedirs(os.path.dirname(p), exist_ok=True); open(p, "w").write(text)
dpkg = """Package: libssl3
Status: install ok installed
Source: openssl
Version: 3.0.15-1~deb12u1

Package: openssl
Status: install ok installed
Version: 3.0.15-1~deb12u1

Package: libc-bin
Status: install ok installed
Source: glibc (2.36-9+deb12u9)
Version: 2.36-9+deb12u9+b1

Package: removido
Status: deinstall ok config-files
Version: 1

Package: linux-libc-dev
Status: install ok installed
Source: linux
Version: 6.1.1

Package: zlib1g
Status: install ok installed
Source: zlib (1:1.2.13)
Version: 1:1.2.13+b1
"""
deb = 'ID=debian\nVERSION_ID="12"\n'
put("deb", {"etc/os-release": deb, "var/lib/dpkg/status": dpkg})
put("semshell", {"etc/os-release": deb, "var/lib/dpkg/status.d/libssl3": "Package: libssl3\nSource: openssl\nVersion: 3.0.15-1~deb12u1\n", "var/lib/dpkg/status.d/libssl3.md5sums": "00 x\n"})
put("alp", {"etc/os-release": "ID=alpine\nVERSION_ID=3.20.3\n", "lib/apk/db/installed": "P:busybox-binsh\nV:1.36.1-r28\no:busybox\n\nP:busybox\nV:1.36.1-r28\no:busybox\n\nP:musl\nV:1.2.5-r0\n\n"})
put("edge", {"etc/os-release": "ID=alpine\nVERSION_ID=3.99.0\n", "lib/apk/db/installed": "P:musl\nV:1\n\n"})
put("sid", {"etc/os-release": "ID=debian\n", "var/lib/dpkg/status": dpkg})
put("ubu", {"etc/os-release": "ID=ubuntu\nVERSION_ID=24.04\n", "var/lib/dpkg/status": dpkg})
put("semlista", {"etc/os-release": deb})
put("vazia", {"oi": "x"})
# tenta fazer a busca ler um arquivo do computador
put("fuga", {"etc/os-release": deb}); os.makedirs(t + "/fuga/var/lib/dpkg"); os.symlink("/../../../../../../../../var/tmp/ow-dock/lista-falhas/deb/var/lib/dpkg/status", t + "/fuga/var/lib/dpkg/status")
P
for n in deb semshell alp edge sid ubu semlista vazia fuga; do tar -C $T/$n -cf - . | $R import - f/$n >/dev/null 2>&1; done

ve(){ $R flaws check "$@" 2>&1; }
tem "sem a lista, diz o que fazer" "$(ve f/deb)" "flaws update debian"
tem "guarda a lista" "$($R flaws update debian --de $T/debian.zip 2>&1)" "Debian: 11 falhas"
S=$(ve f/deb)
tem "acha a que tem conserto" "$(echo "$S" | grep "CVE-2026-1 ")" "3.0.15-1~deb12u2"
tem "com a nota" "$(echo "$S" | grep "CVE-2026-1 ")" "9,8"
tem "e a que não tem" "$(echo "$S" | grep "CVE-2026-3 ")" "ainda sem conserto"
tem "pela versão do código" "$(echo "$S" | grep "CVE-2026-7 ")" "sem nota"
tem "até a última com falha" "$S" "DSA-2-1"
quero "a consertada fica fora" "$(echo "$S" | grep -c "CVE-2026-2 ")" 0
quero "a de outra versão também" "$(echo "$S" | grep -c "CVE-2026-5 ")" 0
quero "a cancelada também" "$(echo "$S" | grep -c "CVE-2026-6 ")" 0
quero "a de pacote removido também" "$(echo "$S" | grep -c "CVE-2026-8 ")" 0
quero "a do kernel também" "$(echo "$S" | grep -c "CVE-2026-9 ")" 0
quero "procura pelo código, não pelo nome" "$(echo "$S" | grep -c "CVE-2026-10 ")" 0
quero "a que começa depois também" "$(echo "$S" | grep -c "CVE-2026-11 ")" 0
quero "o aviso que só junta outras também" "$(echo "$S" | grep -c "DSA-1-1")" 0
quero "a mínima fica escondida" "$(echo "$S" | grep -c "CVE-2026-4 ")" 0
tem "mas avisa" "$S" "1 ficaram de fora"
tem "e aparece se pedir" "$(ve f/deb --nivel minima)" "CVE-2026-4 "
tem "o resumo" "$S" "1 crítica, 2 altas e 1 sem nota"
nao "lista nova não dá aviso" "$S" "aviso:"
quero "só as graves" "$(ve f/deb --nivel critica | grep -c CVE-)" 1
quero "só as que têm conserto" "$(ve f/deb --corrigidas | grep -c CVE-)" 2
ve f/deb >/dev/null; quero "olhar não é erro" $? 0
ve f/deb --reprovar >/dev/null; quero "reprovar termina com erro" $? 1
ve f/deb --nivel critica --corrigidas --reprovar --json > $T/j; quero "também em JSON" "$? $(python3 -c 'import json,sys; d=json.load(open(sys.argv[1])); print(d["flaws"][0]["id"], *d["flaws"][0]["names"])' $T/j)" "1 CVE-2026-1 libssl3 openssl"
nao "sem sinais que mexem no terminal" "$(ve f/deb --json)" "u001b"
tem "imagem sem shell" "$(ve f/semshell)" "CVE-2026-1 "

# o que não dá para saber, ele diz
tem "sem lista de pacotes" "$(ve f/semlista)" "não achei a lista de pacotes"
ve f/semlista --reprovar >/dev/null; quero "e termina com erro" $? 1
tem "sem saber de qual Linux" "$(ve f/vazia)" "não diz de qual Linux"
tem "Ubuntu ainda não" "$(ve f/ubu)" "ainda não procuro"
tem "Debian em teste" "$(ve f/sid)" "ainda em teste"
tem "o link não sai da imagem" "$(ve f/fuga)" "não achei a lista de pacotes"
tem "falta a do Alpine" "$(ve f/alp)" "flaws update alpine"
tem "pelo aplicativo também" "$(echo '{"action":"flaws","image":"f/alp"}' | $R __desktop-api 2>/dev/null)" '"missing":"Alpine"'
tem "guarda a do Alpine" "$($R flaws update alpine --de $T/alpine.zip 2>&1)" "Alpine: 3 falhas"
S=$(ve f/alp)
tem "acha no Alpine" "$(echo "$S" | grep CVE-2026-20)" "1.36.1-r29"
quero "r9 vem antes de r28" "$(echo "$S" | grep -c CVE-2026-21)" 0
tem "versões uma a uma" "$S" "CVE-2026-22"
tem "lista velha dá aviso" "$S" "aviso: a lista é de"
tem "versão que a lista não cobre" "$(ve f/edge)" "não cobre o Alpine 3.99"
tem "o aplicativo mostra" "$(echo '{"action":"flaws","image":"f/alp"}' | $R __desktop-api 2>/dev/null)" '"summary":"1 alta e 1 sem nota"'

# listas estragadas não tiram a boa do lugar
tem "cortada" "$($R flaws update debian --de $T/cortado.zip 2>&1)" "estragado"
tem "com um byte trocado" "$($R flaws update alpine --de $T/trocado.zip 2>&1)" "estragad"
tem "de outra coisa" "$($R flaws update debian --de $T/nada.zip 2>&1)" "não traz falhas do Debian"
tem "a boa continua" "$(ve f/deb)" "CVE-2026-1 "
$R flaws update debian --de $T/fuga.zip >/dev/null 2>&1; quero "um nome com .. não escapa" "$(find casa-falhas/flaws -name '*.json' | sort | tr '\n' ' ')$(ls casa-falhas/fora* /var/tmp/ow-dock/fora* 2>/dev/null)" "casa-falhas/flaws/alpine/info.json casa-falhas/flaws/alpine/v3.20.json casa-falhas/flaws/debian/12.json casa-falhas/flaws/debian/info.json "
tem "arquivo com muitos registros" "$($R flaws update debian --de $T/grande.zip 2>&1)" "Debian: 1 falhas"
tem "lista o que há" "$($R flaws ls)" "v3.20"
quero "nada sobrou" "$(ls casa-falhas/flaws | tr '\n' ' ')" "alpine debian lock "
rm -rf /var/tmp/ow-dock/casa-falhas /var/tmp/ow-dock/lista-falhas
echo "FALHAS: $falhas"
