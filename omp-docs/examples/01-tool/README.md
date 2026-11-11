# Recette 1 — outil LLM via extension (vérifié)

Fichier : `ping.ts` — enregistre l'outil `demo_ping`, `approval: "read"`, `loadMode: "essential"`.

```bash
cd /home/user/multiplexeur/omp-docs
omp -p --no-extensions --no-skills --tools demo_ping \
  -e ./examples/01-tool/ping.ts \
  "Call demo_ping with n=7 and reply with exactly its output."
```

Sortie attendue : `pong 7`.

Notes :

- `--tools demo_ping` verrouille la session à cet outil (pas de bash/réseau) : la preuve ne peut pas venir d'ailleurs.
- `--no-extensions` coupe la découverte ambiante, `-e` charge quand même le fichier (cf. GUIDE §4).
- **Piège de schéma** : omp ne réécrit **pas** un `z` non importé. Un fichier qui
  écrit `parameters: z.object({...})` sans import échoue au chargement avec la
  chaîne exacte `Failed to load extension: z is not defined` — l'outil n'est
  jamais monté (mesuré par l'orchestrateur sur `/tmp/probe-zod/noimport.ts`).
  `pi.zod` est le handle portable ; `import { z } from "@oh-my-pi/omptype/zod"`
  — la forme qu'utilise la source d'omp
  (`src/extensibility/extensions/types.ts:36`) — fonctionne aussi depuis un
  fichier d'extension : **vérifié**, `zod-import-ok 3`.
