# Copia o código e só confere se compila, sem montar o programa.
cd /mnt/c/Users/User/OpenWorld/Open-RustDock && mkdir -p /var/tmp/ow-dock/src && tar c --exclude=target --exclude=.git . | tar x -C /var/tmp/ow-dock/src && cd /var/tmp/ow-dock/src && CARGO_TERM_COLOR=never nice -n 19 taskset -c 0-3 cargo check -j 3 -p rd-cli --tests 2>&1 | grep -E -A16 "^(error|warning)|Finished" | head -${LINHAS:-160}
cp Cargo.lock /mnt/c/Users/User/OpenWorld/Open-RustDock/Cargo.lock
