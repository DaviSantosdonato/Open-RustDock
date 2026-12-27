# Confere se uma parte compila no Linux, sem montar o programa inteiro.
# Uso: confere.sh PACOTE...
set -u
. "$HOME/.cargo/env" 2>/dev/null
D=/var/tmp/ow-dock/src
S=/mnt/c/Users/User/OpenWorld/Open-RustDock
mkdir -p $D
rm -rf $D/crates; tar c -C $S --exclude=target --exclude=.git . | tar x -C $D
cd $D && nice -n 19 taskset -c 0-3 cargo check --locked -j 3 $(printf -- '-p %s ' "$@") 2>&1 | grep -E -A11 '^(error|warning)' | head -150
echo FIM
