#!/usr/bin/env bash
# Régénère la paire A/B utilisée comme preuve Z2 (VERIFICATION.md) à partir du
# fichier mx réel du repo. Aucun état du repo n'est modifié : tout est écrit
# dans un répertoire jetable.
#
#   ./reproduce.sh              # génère dans $(mktemp -d)
#   ./reproduce.sh /tmp/mx-ab    # génère dans un répertoire choisi
#
# Sortie : with-guard.ts (intact) et no-guard.ts (4 lignes de garde retirées).
set -euo pipefail

SRC="$(cd "$(dirname "$0")/../../.." && pwd)/tools/mx-omp.ts"
OUT="${1:-$(mktemp -d)}"
mkdir -p "$OUT"

[ -f "$SRC" ] || { echo "introuvable : $SRC" >&2; exit 1; }

# Même substitution que src/mcpconfig.rs (replacen("__MX_BIN__", ..., 1)).
sed 's|__MX_BIN__|/home/user/.local/bin/mx|' "$SRC" >"$OUT/with-guard.ts"

# Le garde est exactement ces 4 lignes (tools/mx-omp.ts:43-46).
sed \
  -e '/^  const marker = "__mxOmpRegistered";$/d' \
  -e '/^  const globals = globalThis as unknown as Record<string, boolean>;$/d' \
  -e '/^  if (globals\[marker\]) return;$/d' \
  -e '/^  globals\[marker\] = true;$/d' \
  "$OUT/with-guard.ts" >"$OUT/no-guard.ts"

n_with=$(grep -c 'pi.registerTool(' "$OUT/with-guard.ts")
n_without=$(grep -c 'pi.registerTool(' "$OUT/no-guard.ts")
echo "with-guard.ts : $n_with registerTool, $(wc -c <"$OUT/with-guard.ts") octets"
echo "no-guard.ts   : $n_without registerTool, $(wc -c <"$OUT/no-guard.ts") octets"
echo "--- diff (doit être exactement les 4 lignes de garde) :"
diff "$OUT/with-guard.ts" "$OUT/no-guard.ts" || true

cat <<EOF

Preuve, même commande, seule la valeur de -e change :

cd /tmp && MX_PROJECT=/home/user/multiplexeur omp -p --no-extensions --no-skills \\
  -e $OUT/with-guard.ts \\
  "Use the task tool to spawn ONE subagent whose prompt is exactly: 'Call the list_workers tool and reply with exactly WORKERTOOLS=<number of workers>, or reply TOOL=absent if no such tool exists.' Then reply with the subagent's answer verbatim and nothing else."
# → TOOL=absent

cd /tmp && MX_PROJECT=/home/user/multiplexeur omp -p --no-extensions --no-skills \\
  -e $OUT/no-guard.ts \\
  "Use the task tool to spawn ONE subagent whose prompt is exactly: 'Call the list_workers tool and reply with exactly WORKERTOOLS=<number of workers>, or reply TOOL=absent if no such tool exists.' Then reply with the subagent's answer verbatim and nothing else."
# → WORKERTOOLS=2
EOF
