# Recette 9 — preuve A/B du garde `globalThis` de `tools/mx-omp.ts` (vérifié)

Pas d'extension ici : ce dossier reproduit la paire utilisée comme preuve **Z2**
de [`../../VERIFICATION.md`](../../VERIFICATION.md). Le sujet est le fichier
`tools/mx-omp.ts` du repo, copié deux fois dans un répertoire jetable :

| Fichier | Contenu |
| --- | --- |
| `with-guard.ts` | fichier réel, `__MX_BIN__` substitué comme le fait `src/mcpconfig.rs:148` |
| `no-guard.ts` | identique, moins les 4 lignes `const marker = "__mxOmpRegistered"` … `globals[marker] = true;` |

```bash
cd /home/user/multiplexeur
./omp-docs/examples/09-mx-guard-ab/reproduce.sh
# with-guard.ts : 7 registerTool, 8576 octets
# no-guard.ts   : 7 registerTool, 8413 octets
# diff → 43,46d42, uniquement les 4 lignes de garde
```

Puis, même commande, seule la valeur de `-e` change (sous-agent lancé par l'outil
`task` ; `MX_PROJECT` doit pointer sur le repo pour que `mx` liste les workers) :

```bash
cd /tmp && MX_PROJECT=/home/user/multiplexeur \
  omp -p --no-extensions --no-skills -e "$OUT/with-guard.ts" \
  "Use the task tool to spawn ONE subagent whose prompt is exactly: 'Call the list_workers tool and reply with exactly WORKERTOOLS=<number of workers>, or reply TOOL=absent if no such tool exists.' Then reply with the subagent's answer verbatim and nothing else."
# → TOOL=absent        (21,58 s)

cd /tmp && MX_PROJECT=/home/user/multiplexeur \
  omp -p --no-extensions --no-skills -e "$OUT/no-guard.ts" \
  "Use the task tool to spawn ONE subagent whose prompt is exactly: 'Call the list_workers tool and reply with exactly WORKERTOOLS=<number of workers>, or reply TOOL=absent if no such tool exists.' Then reply with the subagent's answer verbatim and nothing else."
# → WORKERTOOLS=2      (14,05 s)
```

## Ce que ça prouve

Le garde `globalThis` est process-global ; les sessions enfant réutilisent les
factories importés mais **re-lient** de nouveaux registres
(`omp://extensions.md:75`). Le second passage sort donc avant tout
`pi.registerTool(...)` : le registre de la session enfant est vide, et les 7
outils mx disparaissent dans **tous** les sous-agents d'une session omp.

Supprimer les 4 lignes suffit : aucun autre changement, toujours 7
`pi.registerTool(`. Le garde ne protège de rien — `loader.ts:736-750` déduplique
le même fichier par `fs.realpath` avant d'appeler le factory, et un nom d'outil
en double est écrasé silencieusement (dernier gagnant), jamais rejeté.
