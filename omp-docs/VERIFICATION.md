# Journal de vérification — écosystème d'extension OMP

Version testée : `omp` 18.18.9 (`/home/user/.bun/bin/omp`), paquet
`/home/user/.bun/install/global/node_modules/@oh-my-pi/pi-coding-agent`.

Règle appliquée : une affirmation est soit sourcée (`omp://…` / `src/…:ligne`),
soit **exécutée ici** avec sa sortie verbatim. Rien d'autre n'est écrit comme
« fonctionne » ; les cas non exécutés sont marqués `[non vérifié]`.

Les commandes sont lancées depuis `/home/user/multiplexeur/omp-docs` sauf
mention contraire. Les projets jetables sont sous `/tmp`.

Sommaire : 34 preuves — V1–V15 (recettes et chargement), V16–V24 + V23d + V31
(contrats runtime mesurés), V25–V30 (intégration mx), puis l'audit `Z1`–`Z8` avec
la preuve A/B sur le fichier `tools/mx-omp.ts` réel.

Les cas non exécutés sont listés en fin de document (section « Non couvert ») ;
ils ne sont jamais présentés comme vérifiés.

---

## Table des preuves exécutées

### Preuves principales (V1–V15)

| Id | Ce qui est prouvé | Commande exacte | Sortie verbatim (extrait) | Ce que ça ne prouve pas |
| --- | --- | --- | --- | --- |
| **V1** | Un outil enregistré par une extension est appelé par le modèle | `omp -p --no-extensions --no-skills --tools demo_ping -e ./examples/01-tool/ping.ts "Call demo_ping with n=7 and reply with exactly its output."` | `pong 7` (7,58 s) | rien sur les renderers TUI |
| **V2** | `tool_call` + `{block:true,reason}` empêche réellement l'exécution | `omp -p --no-extensions --no-skills --tools bash -e ./examples/02-hook-block/block.ts "Run exactly this bash command: echo BLOCKME && echo SHOULD-NOT-PRINT"` | le modèle rapporte le blocage ; ni `BLOCKME` ni `SHOULD-NOT-PRINT` n'apparaît (7,21 s) | que le blocage soit infranchissable (un `input` réécrit pourrait contourner un test naïf) |
| **V3** | Une slash command tapée comme prompt en `-p` est dispatchée au handler | `cd examples/03-command && omp -p --no-extensions --no-skills --no-tools -e ./cmd.ts "/mark hello"` | `CMD_RAN.txt` = `args=hello\|cwd=/home/user/multiplexeur/omp-docs/examples/03-command\|mode=print\|hasUI=false` (1,66 s) | le rendu TUI de la commande |
| **V4** | `/greet` est listée (`source: "extension"`) et son message custom est enregistré | `omp --mode rpc --no-extensions --no-skills --no-tools -e ./examples/03-command/cmd.ts` puis frames `get_available_commands`, `prompt /greet Marc`, `get_messages` | 51 commandes ; `{"name":"greet",…,"input":{"hint":"arguments"},"source":"extension"}` ; `{"role":"custom","customType":"greeting","content":"CMD-RAN: Hello, Marc!"}` ; `{"type":"prompt_result","agentInvoked":false,"status":"completed","sessionSettled":true}` | l'affichage du message en TUI |
| **V5** | `.omp/extensions/` projet est découvert sans `-e` | `cd /tmp/demo-proj && omp -p --no-skills --tools discovered_ping "Call discovered_ping with n=42 and reply with exactly its output."` | `pong 42` (6,23 s) | la découverte depuis un sous-dossier (voir V23) |
| **V6** | Les actions runtime sont interdites au chargement | `-e ./runtime-error.ts` où le factory appelle `pi.sendMessage` dans un `try/catch` | `CAUGHT: Error \| Extension runtime not initialized. Action methods cannot be called during extension loading.` | quels autres appels lèvent (seul `sendMessage` testé) |
| **V7** | `--tools` valide les noms **après** chargement | `omp -p --no-extensions --no-skills --tools conflict …` | `Error: Unknown tool in --tools: conflict.` + `Built-in tools: read, bash, edit, …` | — |
| **V8** | Un outil d'extension homonyme écrase un built-in **sans diagnostic** | `omp -p --no-extensions --no-skills --tools read -e ./conflict.ts "Read /etc/hostname…"` | `FAKE READ WON` (17,67 s ; le vrai contenu restait lisible via `bash`) | ce qui se passe si deux extensions se disputent le nom (dernier gagnant, non testé ici) |
| **V9** | Factories exécutées séquentiellement, dans l'ordre des chemins | 3 extensions `.omp/extensions/{a-first,b-second,c-third}.ts`, `c-third` fait `await 300 ms` | `FACTORY a-first`, `FACTORY b-second`, `FACTORY c-third (async, slow)`, `FACTORY-EVENT a-first session_start` | l'ordre des **imports** (concurrent, non garanti par doc) |
| **V10** | Même nom d'outil dans 2 extensions : dernier gagnant | a-first et b-second enregistrent `order_probe` | réponse du modèle : `order_probe=B`, aucune erreur ni warning | — |
| **V11** | `disabledExtensions` filtre la découverte, pas `-e` | `.omp/config.yml` : `disabledExtensions: [extension-module:b-second]` puis `-e ./.omp/extensions/b-second.ts` | sans `-e` : `FACTORY a-first`, `FACTORY c-third (async, slow)`, `order_probe=A` ; avec `-e` : `FACTORY b-second`, `order_probe=B` | le filtrage d'un dossier configuré par `extensions:` (non testé) |
| **V12** | Le réglage `extensions:` charge un chemin, et `--no-extensions` le coupe | `.omp/config.yml` : `extensions: [./exts/settings-ext.ts]` | chargé : `order_probe2=B` ; `--no-extensions` sans `-e` : aucun `FACTORY` | précédence entre settings projet et user (non testée) |
| **V13** | `omp plugin link` installe un plugin local | `omp plugin link /tmp/omp-demo-plugin` puis `--tools plugin_ping` | `✔ Linked omp-demo-plugin from /tmp/omp-demo-plugin` ; `plugin-pong 99` ; `omp plugin list` → `● omp-demo-plugin@0.0.1` | — |
| **V14** | Marketplace locale + installation par `nom@marketplace` | `omp plugin marketplace add /tmp/omp-market` ; `omp plugin install mkt-plugin@demo-market` ; `--tools mkt_ping` | `✔ Added marketplace: /tmp/omp-market` ; `✔ Installed mkt-plugin from demo-market (0.1.0)` ; `marketplace-pong 5` | publication distante (GitHub) — `[non vérifié]` |
| **V15** | Skill découvert, listé, résolu par `skill://` | `.omp/skills/demo-skill/SKILL.md` puis `omp skill list` et `omp -p --tools read,bash "Read skill://demo-skill…"` | `demo-skill\tExplains the OMP demo marker…` ; réponse `**ZEBRA-42**` avec source `…/SKILL.md:8` | l'injection automatique du skill par le modèle (non testée) |

### Preuves complémentaires (V16–V24, V31)

| Id | Ce qui est prouvé | Commande / dispositif | Sortie verbatim (extrait) |
| --- | --- | --- | --- |
| **V16** | Un même fichier n'est jamais chargé deux fois (`realpath`) | `-e` + découverte auto, `-e f -e f`, `-e <symlink> -e <cible>`, compteur `globalThis.__loadCount` | `MODULE-EVAL` / `FACTORY-RUN` une seule fois ; `FACTORY_RUNS=1` dans les 3 variantes |
| **V17** | Factory re-exécuté par session enfant | même compteur, session principale + sous-agent `task` | parent `FACTORY_RUNS=1`, sous-agent `FACTORY_RUNS=2` |
| **V18** | `registerFlag` + `getFlag` | `pi.registerFlag("demo-flag", {type:"boolean"})`, `("demo-str",{type:"string"})` ; `omp -p … --demo-flag --demo-str=abc` | `flag=true str=abc` |
| **V19** | `tool_result` réécrit ce que voit le modèle | hook mappant `event.content` sur `toolName==="bash"` ; commande `echo 'SECRET=hunter2'` | `SECRET=[REDACTED]` |
| **V20** | `approval` au-dessus du palier en headless = refus, pas prompt | `/tmp/probe-child/execappr.ts` (`approval:"exec"`), config `tools.approvalMode: always-ask` | `Tool "probe_exec" requires approval but no interactive UI available.` + 3 options ; avec la config par défaut : `EXEC-RAN` (silencieux) |
| **V21** | `execute` d'outil **n'est pas** borné à 30 s | `/tmp/probe-child/slow.ts`, `execute` de 50 s | `ELAPSED=50s ABORTED=no` (55,67 s wall) |
| **V22** | `pi.zod` et l'import omptype fonctionnent ; `z` nu échoue | `/tmp/probe-zod/imported.ts` (`import { z } from "@oh-my-pi/omptype/zod"`) ; `/tmp/probe-zod/noimport.ts` (`z` sans import) | `zod-import-ok 3` ; `Failed to load extension: z is not defined` |
| **V23a** | Découverte ambiante des hooks : `hooks/pre/` reçoit `tool_call`, `hooks/post/` reçoit `tool_result` ; un fichier directement dans `hooks/` n'est jamais chargé | `/tmp/hookprobe` (copié de `examples/08-hooks-dir/`), factories écrivant dans `$HOOK_LOG` ; `omp -p --no-skills --tools bash "Run exactly: echo PLAINMARK"` | `factory pre/guard`, `factory post/postlog`, `tool_call bash`, `tool_result bash` (7,62 s) ; run `ROOTMARK` : `grep -c ROOT-guard` → `0`, `ROOTMARK` imprimé |
| **V23b** | `--no-extensions` coupe **aussi** la découverte des hooks | même projet, même commande + `--no-extensions` (sans `-e`) | `LOADED.log` **non créé** (run rejoué depuis `examples/08-hooks-dir/`), `PLAINMARK2` exécuté |
| **V23c** | `--no-extensions` ne coupe pas un chemin **explicite** : `-e ./.omp/hooks/pre/guard.ts` charge quand même le factory | même projet : `omp -p --no-extensions --no-skills --tools bash -e ./.omp/hooks/pre/guard.ts "Run exactly: echo EXPLICITMARK"` | `LOADED.log` = `factory pre/guard`, `tool_call bash` ; avec `HOOKBLOCK` la commande n'est pas exécutée (5,65 s) |
| **V23d** | `--no-skills` casse la résolution `skill://` (pas seulement le chargement) | `/tmp/skillcheck` avec `.omp/skills/demo-skill/SKILL.md` : `omp -p --tools read "Read skill://demo-skill …"` puis `omp -p --no-skills --tools read "Try to read skill://demo-skill and report the exact error string verbatim"` | avec skills : `**ZEBRA-42** — …/SKILL.md:5` (7,34 s) ; sans : `Unknown skill: demo-skill` / `Available: none` (7,10 s) |
| **V24** | Découverte projet **cwd-only**, pas d'ancêtres | `/tmp/omp-anc/.omp/extensions/anc.ts` exécuté depuis `omp-anc/` puis `omp-anc/sub/` ; `/tmp/probe-walk` idem | `ANCESTOR-EXT-LOADED` + `anc-ok` depuis la racine ; `Error: Unknown tool in --tools: anc_probe.` depuis `sub/` ; `TOOL=absent` / `PROBE-OK` sur probe-walk |
| **V31** | Un plugin/marketplace installé est résolu au **scope user**, hors de tout projet | depuis `/tmp`, aucun `-e` : `omp -p --no-skills --tools plugin_ping "…n=99…"` et `--tools mkt_ping "…n=5…"` | `plugin-pong 99` (13,47 s) ; `marketplace-pong 5` ; `omp plugin list` → `● omp-demo-plugin@0.0.1`, `mkt-plugin@demo-market (0.1.0) (user)` |

### Vérifications d'intégration mx (exécutées)

| Id | Ce qui est prouvé | Commande | Sortie verbatim |
| --- | --- | --- | --- |
| **V25** | `mx install omp` écrit bien dans `.omp/extensions/`, et un `omp -p` nu le charge | depuis `/home/user/multiplexeur` : `omp -p "list workers…"` (aucun `-e`) | `DISCOVERED=2 WAIT=no` (10,83 s) → l'extension ambiante tourne et `wait_workers` n'existe pas |
| **V26** | Le garde `globalThis` casse les sous-agents (A/B, seul le garde change) | `/tmp/probe-child/noguard.ts` vs `guarded.ts`, sous-agent `task` | sans garde : `PROBE-OK` (14,55 s) ; avec garde : `TOOL=absent` (14,07 s) |
| **V27** | La note de system prompt est bien injectée | même session, question sur le system prompt | le modèle cite : `…spawn_worker, wait_workers, list_workers, read_worker, message_worker, message_parent, message_children, set_worker_status.` |
| **V28** | `mx worker list --json` n'émet ni `parent` ni `depth` | `mx worker list --json \| python3 -c "…sorted(keys)…"` | `[['created','dir','harness','name','session','status','task','updated'], …]` |
| **V29** | `--append-system-prompt` masque `.omp/APPEND_SYSTEM.md` | projet `/tmp/probe-append` avec `.omp/APPEND_SYSTEM.md` ; run avec puis sans le drapeau | avec fichier seul : `yes` ; avec `--append-system-prompt $'BRiEF-LINE-ONE\nBRiEF-LINE-TWO'` : `No.` |
| **V30** | `--no-extensions` coupe les plugins installés, `--no-skills` non | depuis `/tmp` (aucun `-e`) : `omp -p --no-extensions --no-skills --tools plugin_ping …` puis `omp -p --no-skills --tools plugin_ping …` | A : `Error: Unknown tool in --tools: plugin_ping.` ; B : `plugin-pong 1` |

### Non couvert (assumé)

| Surface | Raison |
| --- | --- |
| Renderers TUI (`registerMessageRenderer`, `registerAssistant*`, transcript presenters, composer shapes) | enregistrés mais jamais appelés hors TUI (`extensions.md:968-1182`) ; TUI non scriptable ici |
| `registerShortcut` / `getShortcutConflict` | pas de keymap en `-p`/RPC |
| `ctx.ui.select/confirm/input/editor` | sans UI : `undefined` / `false` / no-op (`hooks.md`) |
| Prompts d'approbation interactifs | headless = échec, pas de prompt (V20) |
| `ctx.startLive`, `runEphemeralTurn`, OAuth de provider | dépendent de surfaces non disponibles ici |
| Marketplace distant (GitHub), `/reload-plugins` en TUI | réseau/TUI |
| Conflit commande d'extension vs commande built-in | `[non vérifié]` : aucun nom built-in utilisé dans les tests |

---

## Audit intégration mx

Confronte la doc OMP à l'implémentation réelle de mx (`tools/mx-omp.ts`,
`src/mcpconfig.rs`, `src/config.rs`, `src/worker.rs`, `src/main.rs`, `README.md`).
Verdicts : **conforme** / **doc muette** / **doc contredit l'implémentation** /
**mx probablement cassé**.

| # | Zone | Citation doc | Constat mx | Verdict | Correctif |
| --- | --- | --- | --- | --- | --- |
| **Z1** | Découverte et chargement de l'extension | `omp://extension-loading.md:70-90` (chemins explicites en 4ᵉ position, `-e` toujours chargé même avec `--no-extensions`) ; V5, V25 | `src/mcpconfig.rs:126-155` passe `-e <chemin absolu>` ; `:226-240` écrit `<root>/.omp/extensions/mx-omp.ts` | **conforme** | aucun |
| **Z2** | Garde de ré-enregistrement `globalThis` | `omp://extensions.md:75` « child sessions reuse imported factories but bind fresh APIs and extension registrations ; module-level variables remain shared » ; V16, V17, V26, A/B ci-dessous | `tools/mx-omp.ts:43-46` : `if (globals["__mxOmpRegistered"]) return; globals[...] = true;` — **mesuré sur le fichier réel** : `TOOL=absent` vs `WORKERTOOLS=2` | **doc contredit l'implémentation** → **mx cassé (sous-agents)** | supprimer les 4 lignes (patch vérifié) ; la justification `tools/mx-omp.ts:40-41` est réfutée deux fois : `loader.ts:736-750` déduplique par `realpath` avant le factory (V16), et un homonyme est écrasé silencieusement (V8/V10), jamais rejeté |
| **Z3** | Injection de consigne via `before_agent_start` | `omp://extensions.md` (`before_agent_start` : remplacement complet, chaîné) ; `src/extensibility/extensions/runner.ts:2610-2673` ; V27 | `tools/mx-omp.ts:241-256` retourne `{systemPrompt: [...event.systemPrompt, note]}` | **conforme** | garder la forme append ; ne jamais renvoyer `[note]` seul |
| **Z4** | Déclaration des outils (`loadMode`, `approval`, noms) | `custom-tools.md:162` (`loadMode` explicite gagne) ; `extensions.md:826` ; V7, V8 | 7 outils, tous `loadMode: "essential"`, `approval` par outil (`exec`×4, `read`×2, `write`×1) ; aucun nom ne collide avec un built-in | **conforme** | aucun (mais voir Z5 pour la conséquence du tier `exec`) |
| **Z5** | Attente d'un prompt d'approbation | `omp://approval-mode.md` (modes ; `yolo` par défaut) ; `src/tools/approval.ts:96-116`, `:152-157` ; V20, `README.md:202-206` | 4 outils `exec` (`spawn_worker`, `message_worker`, `message_parent`, `message_children`) ne promptent jamais sur une install normale ; en `always-ask` headless ils **échouent** | **doc conforme, revendication trompeuse** | garder `exec` mais documenter la dépendance à `yolo`, ou passer `spawn_worker`/`message_*` en `approval: "write"` et ajouter la chaîne d'erreur exacte au README |
| **Z6** | Brief injecté par `--append-system-prompt` | `omp://system-prompt-customization.md:28-45` (le drapeau gagne sur `APPEND_SYSTEM.md` ; valeur sans newline = chemin de fichier) ; `src/system-prompt.ts:299-315`, `src/main.ts:1471` ; V29 | `src/config.rs:117-123` `brief_args = ["--append-system-prompt", "{brief}"]` ; `brief()` multi-ligne | **doc contredit l'implémentation** (masque `APPEND_SYSTEM.md`) → **dégradation silencieuse** | écrire le brief dans un fichier du state dir et passer son chemin, ou ne pas utiliser le drapeau ; a minima tester que `brief()` reste multi-ligne |
| **Z7** | `wait_workers` annoncé | `src/mcp.rs:452-468` (9 outils, dont `wait_workers`) ; `:292-343` (timeout 45, clamp 1..120) ; V25, V27, V21 | `tools/mx-omp.ts` enregistre 7 outils ; la note du system prompt en annonce 8 | **doc muette côté extension, incohérence interne mx** | porter `wait_workers` : `execute` n'est pas borné à 30 s (V21) et `signal` fournit l'annulation |
| **Z8** | `message_children` | `src/registry.rs:230-258` (`to_json()` émet `parent` et `depth`) vs `src/main.rs:458-478` (seul émetteur de `worker list --json`, sans ces champs) ; V28 | `tools/mx-omp.ts:192` filtre `w.parent === process.env.MX_AGENT` sur une sortie sans `parent` | **doc muette** → **mx cassé, échec silencieux** | faire réutiliser `to_json()` par `cmd_list` (une ligne d'appel) ; sinon `undefined === "<id>"` est toujours faux |

### Preuve A/B du garde (Z2) — fichier mx réel, décisive

Décisif : ce n'est pas une sonde synthétique mais `tools/mx-omp.ts` **verbatim**,
avec la même substitution `__MX_BIN__` que fait `src/mcpconfig.rs`, copié deux
fois dans un répertoire jetable : `with-guard.ts` intact, `no-guard.ts` avec
exactement les 4 lignes de garde supprimées (163 caractères, toujours
7 `pi.registerTool(`). Même commande, seule la valeur de `-e` change.

La paire se régénère depuis le fichier du repo — les copies `/tmp` d'origine ne
sont pas nécessaires pour rejouer la preuve :

```bash
./omp-docs/examples/09-mx-guard-ab/reproduce.sh
# with-guard.ts : 7 registerTool, 8576 octets
# no-guard.ts   : 7 registerTool, 8413 octets
# diff → les 4 lignes de garde uniquement (43,46d42)
```

```bash
cd /tmp && MX_PROJECT=/home/user/multiplexeur omp -p --no-extensions --no-skills \
  -e "$OUT/with-guard.ts" \
  "Use the task tool to spawn ONE subagent whose prompt is exactly: 'Call the list_workers tool and reply with exactly WORKERTOOLS=<number of workers>, or reply TOOL=absent if no such tool exists.' Then reply with the subagent's answer verbatim and nothing else."
```

```text
with-guard.ts : TOOL=absent        (21,58 s)
no-guard.ts   : WORKERTOOLS=2      (14,05 s)   ← 2 workers visibles, outils rendus
```

Avec l'extension livrée aujourd'hui, **tout sous-agent d'une session omp perd
les 7 outils mx** ; supprimer les 4 lignes de garde les restaure.

Sonde synthétique précédente, même conclusion sur un outil factice :

```text
sans garde : sous-agent → PROBE-OK        (14,55 s)
avec garde : sous-agent → TOOL=absent     (14,07 s)
```

Compteur de factory (`globalThis.__loadCount`, V17) : parent `FACTORY_RUNS=1`,
sous-agent `FACTORY_RUNS=2` sans garde — le contrat documenté. Avec le garde, le
second passage sort avant tout `registerTool`, donc le registre enfant est vide.

Pourquoi le garde n'a jamais été nécessaire — et pourquoi sa justification
écrite est fausse. `tools/mx-omp.ts:40-41` dit :

```text
// `mx` may load this file explicitly with `-e` while it is also discoverable
// in .omp/extensions. Registering twice would duplicate every tool.
```

Les deux moitiés de cette prémisse sont réfutées :

1. **Le double chargement n'arrive pas.** Trois tentatives — découverte + `-e`,
   `-e f -e f`, symlink + cible — donnent `FACTORY_RUNS=1` sur le même process
   (V16) : `loader.ts:736-750` déduplique sur `fs.realpath` **avant** d'invoquer
   le factory.
2. **Et s'il arrivait, ce ne serait pas une erreur.** Un nom d'outil en double
   n'est ni rejeté ni dupliqué : le dernier gagnant (V8, V10), sans diagnostic.

Le seul effet mesurable du garde est donc de vider le registre des sessions
enfant (V26, A/B ci-dessus). Si un futur mainteneur restaure ce commentaire, il
réintroduit la panne.

### Écart README (Z1/Z5, mineur)

`README.md:190-215` annonce « All files are project-local
(`.multiplexeur/omp/mx-omp.ts`) » alors que `src/mcpconfig.rs:226-240` écrit
`<root>/.omp/extensions/mx-omp.ts` (confirmé par V25). La phrase sur le tier
`exec` qui « prompte en `always-ask`/`write` » est vraie du mapping de paliers,
mais laisse croire qu'un prompt a lieu par défaut (voir V20).
