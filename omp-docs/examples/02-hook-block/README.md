# Recette 2 — hook bloquant (vérifié)

Fichier : `block.ts` — `pi.on("tool_call")` retourne `{ block: true, reason }`
quand la commande bash contient le marqueur `BLOCKME`.

```bash
cd /home/user/multiplexeur/omp-docs
omp -p --no-extensions --no-skills --tools bash \
  -e ./examples/02-hook-block/block.ts \
  "Run exactly this bash command: echo BLOCKME && echo SHOULD-NOT-PRINT"
```

Résultat observé : le modèle rapporte le blocage et **ni** `BLOCKME` **ni**
`SHOULD-NOT-PRINT` n'apparaît — la commande n'a jamais été exécutée.

Notes :

- `tool_call` est le seul point qui empêche l'exécution ; `tool_result` ne peut que
  réécrire la sortie (cf. GUIDE §3.1).
- Le `reason` est renvoyé au modèle comme erreur d'outil : il peut donc expliquer
  la politique au lieu de boucler.
- `--tools bash` réduit la surface : la preuve ne peut pas venir d'un autre outil.
- Ce hook est un *middleware*, pas un `hooks/pre/` : un fichier placé dans
  `.omp/hooks/pre/*.ts` aurait le même effet mais devrait être découvert
  automatiquement (cf. GUIDE §4.2).
