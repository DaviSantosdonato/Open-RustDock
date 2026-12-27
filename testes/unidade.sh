# Testes de código no Linux.
cd /var/tmp/ow-dock/src && CARGO_TERM_COLOR=never nice -n 19 taskset -c 0-3 cargo test --no-fail-fast -j 3 -p rd-core -p rd-engine -p rd-cli 2>&1 | grep -E "^error|panicked|test result|FAILED|left:|right:" -A6 | grep -v "^$\|Running\|^running\|\.\.\. ok\|^--" | head -80
