#!/bin/bash
# No Git Bash do Windows: roda ao mesmo tempo provas que usam pastas diferentes.
#   bash testes/varios.sh docker-comandos docker-rede
pasta=$(mktemp -d); export MSYS_NO_PATHCONV=1; cd "$(dirname "$0")/.." || exit 1
for t in "$@"; do (tr -d '\r' < testes/$t.sh | timeout ${LIMITE:-110} wsl.exe -d Ubuntu -u root -- bash -s > "$pasta/$t" 2>&1; echo "saiu $?" >> "$pasta/$t") & done; wait
for t in "$@"; do echo "== $t: $(grep -c '^ok' "$pasta/$t") ok"; grep -v '^ok' "$pasta/$t" | cut -c1-400 | head -${LINHAS:-40}; done; rm -r "$pasta"
