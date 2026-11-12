# Problèmes de mx — rapport consolidé

Tous les défauts trouvés pendant l'audit de l'intégration mx ↔ OMP, plus ceux relevés
en chemin dans le code mx et sa documentation. Chaque entrée porte une preuve rejouable
(commande + sortie littérale) et l'emplacement exact dans le dépôt.

Environnement des mesures : `mx 0.1.0`, `omp 18.18.9` (`/home/user/.bun/bin/omp`),
Linux x86_64, dépôt `/home/user/multiplexeur`. Les tests d'extension ont tourné dans
`/tmp` avec `omp -p --no-extensions --no-skills -e <fichier>`.

**Convention de chemins.** Un chemin `src/*.rs`, `tools/*.ts` ou `README.md` est relatif à
`/home/user/multiplexeur`. Un chemin `src/*.ts` est interne à omp et relatif à
`/home/user/.bun/install/global/node_modules/@oh-my-pi/pi-coding-agent/dist/`.

## Vue d'ensemble

| ID | Sévérité | Résumé | Zone |
|---|---|---|---|
| D1 | P0 | `message_children` renvoie toujours « no children » (mauvais conteneur JSON **et** champ `parent` absent) | `tools/mx-omp.ts:197-207` |
| D2 | P0 | Le garde `globalThis` supprime tous les outils mx dans chaque sous-agent | `tools/mx-omp.ts:45-46` |
| D3 | P0 | `wait_workers` annoncé partout, absent de l'extension OMP | `tools/mx-omp.ts` / `src/config.rs:807` |
| D10 | P0 | `mx worker list --json` ne réutilise pas `registry::to_json()` : `parent`/`depth` perdus pour tous les consommateurs | `src/main.rs:465-478` |
| D4 | P1 | Description de `list_workers` promet `parent` (« with status, harness and parent ») | `tools/mx-omp.ts:102` |
| D5 | P1 | `message_parent` sans parent : `mx: unknown agent `` (available: …)`, exit 1 | `tools/mx-omp.ts:173` |
| D6 | P1 | `--append-system-prompt` masque `.omp/APPEND_SYSTEM.md`, et un brief d'une ligne est traité comme un chemin de fichier | `src/config.rs:122` |
| D7 | P1 | 4 outils `exec` dépendent implicitement de `approvalMode: yolo` | `tools/mx-omp.ts:68,147,169,189` |
| D8 | P2 | README faux sur 3 points (chemin extension, liste d'outils, sémantique d'approbation) | `README.md:189-208` |
| D9 | P2 | Chaînes de doc incohérentes (`mx status done`, `wait_workers` absent du bloc AGENTS.md) | `src/config.rs:786`, `src/mcpconfig.rs:36-43` |
| D11 | — | écarté : `mx worker capture` est déjà correct (voir plus bas) | — |
| D12 | P2 | `killed` accepté par le CLI, absent de l'enum de l'extension et de la description MCP | `src/worker.rs:391` vs `tools/mx-omp.ts:227` |
| D13 | P2 | Binaire mx introuvable : exception ENOENT non rattrapée, tous les outils cassés | `tools/mx-omp.ts:19-36` |
| D14 | — | (non-défaut) accumulation du system prompt : vérifiée saine | `tools/mx-omp.ts:246-254` |

Ordre de correction recommandé : D2, D1, D10, D3 (même fichier + même cause racine),
puis D4-D7 (surface modèle), puis D8-D12 (doc et cohérence).

---

## D1 — `message_children` ne trouve jamais d'enfant

**Sévérité P0.** Deux bugs indépendants dans la même fonction ; corriger l'un sans
l'autre ne change rien au symptôme.

**Symptôme.** Un orchestrateur qui appelle `message_children` reçoit toujours
`no children`, même avec des enfants bien enregistrés.

**Cause 1 — mauvais conteneur.** `mx worker list --json` imprime un tableau nu,
l'extension attend un objet `{workers: [...]}`.

```ts
// tools/mx-omp.ts:197
let parsed: { workers?: { name: string; parent: string }[] } = {};
try {
  parsed = JSON.parse(children.output);
} catch { /* … */ }
const me = process.env.MX_AGENT || "";
const kids = (parsed.workers || []).filter(w => w.parent === me).map(w => w.name);  // tools/mx-omp.ts:204
```

Preuve, en exécutant la logique de l'extension sur la sortie réelle du CLI :

```
$ node /tmp/accum/parse.mjs
typeof parsed: array
parsed.workers: undefined
kids computed by extension code: []
```

**Cause 2 — champ absent.** Même avec `JSON.parse(...)` traité comme un tableau,
`w.parent` n'existe pas : `cmd_list` formate à la main un sous-ensemble de champs.

```
$ mx worker list --json | head -1
[{"name":"omp-expert","harness":"omp",…,"status":"done","created":…,"updated":…}]
```

Clés réellement émises : `name, harness, task, dir, session, status, created, updated`.
Clés prévues par le registre : `name, harness, task, dir, session, created, updated,
orchestrator, parent, depth, socket` (`src/registry.rs:230-258`, `to_json()`).

**Pourquoi le chemin MCP marche.** `src/mcp.rs:253-262` filtre `registry::list()`
directement, sans passer par le JSON texte — d'où l'asymétrie entre les deux surfaces.

**Correctif.** (1) Faire émettre à `cmd_list` le tableau de `registry::to_json()`
(cf. D10). (2) Côté extension, accepter les deux formes :

```ts
const raw = JSON.parse(children.output);
const list: { name: string; parent?: string }[] = Array.isArray(raw) ? raw : (raw.workers ?? []);
const kids = list.filter(w => w.parent === me).map(w => w.name);
```

**Vérification.** `MX_AGENT=<orchestrateur> mx worker list --json` doit contenir
`"parent":"<orchestrateur>"` pour chaque enfant, et un appel `message_children` doit
renvoyer `<nom>:ok` au lieu de `no children`.

---

## D2 — le garde `globalThis` casse les sous-agents

**Sévérité P0.** Le défaut le plus coûteux : dans le harnais OMP, **tout sous-agent
perd les outils mx**, donc ne peut plus ni lister, ni lire, ni répondre à son parent.

**Code.**

```ts
// tools/mx-omp.ts:43-46 (commentaire :41-42)
// `mx` may load this file explicitly with -e while it is also discoverable
// in .omp/extensions. Registering twice would duplicate every tool.
const marker = "__mxOmpRegistered";
const globals = globalThis as unknown as Record<string, boolean>;
if (globals[marker]) return;
globals[marker] = true;
```

**Le commentaire est faux sur les deux points.**

1. La déduplication est déjà faite par omp, sur `fs.realpath` : `discoverExtensionPaths`
   (`src/extensibility/extensions/loader.ts:725-800`) clé chaque module par son chemin
   réel, donc un fichier chargé à la fois par découverte et par `-e` n'est instancié
   qu'une fois. Mesure, compteur instrumenté dans `/tmp/probe-disc/.omp/extensions/counter.ts` :
   découverte seule `FACTORY_RUNS=1` ; découverte + `-e` du même fichier `FACTORY_RUNS=1` ;
   `-e f -e f` `FACTORY_RUNS=1` ; symlink + cible `FACTORY_RUNS=1`.
2. Les fabriques sont **ré-exécutées par session** — c'est le contrat. `src/sdk.ts:3075-3090` :
   « Caller-provided factories are safe to rebind, so preserve them with file-backed
   prepared extensions for `/tan` and other child sessions. » Mesure : parent `FACTORY_RUNS=1`,
   sous-agent `FACTORY_RUNS=2`.

Le garde transforme donc la ré-exécution attendue en sortie silencieuse : la 2ᵉ session
voit `globals[marker] === true` et retourne avant tout `registerTool`.

**Preuve A/B sur le vrai fichier** (copie de `tools/mx-omp.ts` avec la même substitution
`__MX_BIN__` que `src/mcpconfig.rs:231-236`), prompt au sous-agent : « Call the
list_workers tool and reply WORKERTOOLS=<n> or TOOL=absent ».

| Variante | Sortie | Durée |
|---|---|---|
| avec garde (4 lignes, `tools/mx-omp.ts:43-46`) | `TOOL=absent` | 21,58 s |
| garde retiré (163 octets de moins, toujours 7 `pi.registerTool(`) | `WORKERTOOLS=2` | 14,05 s |

Reproductible : `omp-docs/examples/09-mx-guard-ab/reproduce.sh` régénère les deux
variantes depuis `tools/mx-omp.ts` et affiche le diff (uniquement les 4 lignes du garde).

**Correctif.** Supprimer les 4 lignes. Rien à mettre à la place : omp déduplique déjà.

**Vérification.** Dans un sous-agent OMP : `list_workers` doit renvoyer du JSON, pas
`TOOL=absent`.

---

## D3 — `wait_workers` est annoncé mais n'existe pas

**Sévérité P0.** Trois surfaces sur quatre promettent un outil que l'extension n'enregistre
pas ; un modèle qui suit sa notice perd un tour à appeler un outil inexistant.

**Où c'est annoncé.**

| Surface | Emplacement |
|---|---|
| Brief de chaque worker | `src/config.rs:807` : « Wait for them with the `wait_workers` tool instead of polling `list_workers` in a loop. » |
| Note injectée au démarrage | `tools/mx-omp.ts:249` |
| MCP `tools/list` | `src/mcp.rs:460` |
| Extension OMP | **absent** — 7 outils seulement : `spawn_worker`, `list_workers`, `read_worker`, `message_worker`, `message_parent`, `message_children`, `set_worker_status` (`tools/mx-omp.ts:53,100,120,140,163,185,222`) |

**Preuve que le serveur MCP, lui, l'a bien.** `mx mcp` répond 9 outils :

```
['spawn_worker', 'list_workers', 'read_worker', 'message_worker', 'message_parent',
 'message_children', 'wait_workers', 'set_worker_status', 'back_to_orchestrator']
```

L'implémentation existe donc déjà, en long-poll serveur : `src/mcp.rs:292-343`,
`timeout_seconds` par défaut 45, borné à 1..120, et un hachage
`util::fnv1a(sanitize_terminal_text(tmux.capture(session, 40)))` pour considérer une
sortie stable comme terminée — un harnais qui a répondu garde son pane vivant, donc
« running » ne retombe jamais à zéro tout seul.

**Correctif.** Ajouter l'outil côté extension, en réutilisant `runMx` :

```ts
pi.registerTool({
  name: "wait_workers",
  description: "Wait for workers to finish, server-side, up to timeout_seconds.",
  parameters: z.object({ names: z.array(z.string()).optional(), timeout_seconds: z.number().optional() }),
  approval: "read",
  loadMode: "essential",
  async execute(_id, params, signal, _onUpdate, ctx) {
    const args = [...rootArgs(), "worker", "wait"];
    if (params.names?.length) args.push(...params.names);
    if (params.timeout_seconds) args.push("--timeout", String(params.timeout_seconds));
    const r = await runMx(args, ctx.cwd || base, signal);
    return { content: [{ type: "text", text: r.output }], isError: r.code !== 0 };
  },
});
```

**Préalable mesuré : la sous-commande CLI n'existe pas.** Le dispatch de
`src/main.rs:162-169` énumère `list`, `spawn`, `open`, `send`, `capture`, `status`,
`restart`, `kill` — pas de `wait`. La logique de long-poll n'existe qu'à l'intérieur du
serveur MCP (`src/mcp.rs:292-343`) ; elle est donc inatteignable depuis un `Bun.spawn`.
Le correctif réel est donc en deux temps :

1. extraire la boucle de `src/mcp.rs:292-343` dans une fonction partagée
   (par ex. `pub fn wait_workers(root, tmux, names, timeout) -> Result<String, String>`),
   appelée par le handler MCP **et** par une nouvelle branche `"wait"` de `cmd_worker` ;
2. exposer l'outil dans l'extension (code ci-dessus).

Tant que (1) n'est pas fait, la seule correction honnête est de retirer `wait_workers`
des trois textes qui l'annoncent (`src/config.rs:807`, `tools/mx-omp.ts:249`,
`src/mcp.rs:460` ne concerne que MCP, qui l'a réellement).

---

## D10 — `mx worker list --json` n'utilise pas `registry::to_json()`

**Sévérité P0** (cause racine de D1 et D4). Deux sérialiseurs pour la même structure,
dont un seul est complet.

```rust
// src/main.rs:457-482 — cmd_list ; le format! est en :465-476
"{\"name\":{},\"harness\":{},\"task\":{},\"dir\":{},\"session\":{},\"status\":{},\"created\":{},\"updated\":{}}"
```

vs `src/registry.rs:230-258` `to_json()` qui ajoute `orchestrator`, `parent`, `depth`,
`socket` (utilisé à `src/registry.rs:146` et couvert par le test `src/registry.rs:588`).

**Ce qui n'est PAS cassé** (vérifié, pour ne pas sur-corriger) : l'échappement est bon,
`registry::json_string` est appliqué à `name`, `harness`, `task`, `dir`, `session`,
`status`. Test avec une tâche hostile (`he said "hi"\nsecond {braces} & <tag>`) dans
`/tmp/mxprobe` : `python3 -c 'json.load(...)'` → `OK items 2`. Le seul manque est le jeu
de champs ; le format mono-ligne `println!("[{}]", items.join(","))` (`src/main.rs:477-478`)
est, lui, correct pour un consommateur ligne-à-ligne.

**Correctif.** Extraire de `registry.rs` une forme compacte à partir de la même structure
que `to_json()`, et l'utiliser dans `cmd_list` :

```rust
// src/registry.rs — même source de vérité, deux mises en forme
pub fn to_json_compact(worker: &Worker) -> String { /* name…socket, une ligne */ }
```

appelé en `src/main.rs:465-476` à la place du `format!` local. Garder `to_json()` pour la
sortie lisible (fichiers d'état, `:146`). Les deux fonctions doivent énumérer les mêmes
champs — c'est l'écart actuel qui est le bug, pas la mise en forme.

Pourquoi pas simplement `registry::to_json` partout : il émet des retours à la ligne
(`{{\n  "name": …`), ce qui casse un consommateur qui lit une ligne par objet.

**Vérification.** `mx worker list --json | python3 -m json.tool` doit passer, et un worker
enfant doit afficher `"parent": "<nom>"` et `"depth": 1`.

---

## D4 — description `list_workers` mensongère

**Sévérité P1.**

```ts
// tools/mx-omp.ts:102
description: "List mx workers with status, harness and parent, as JSON.",
```

`parent` n'est jamais présent (D10). Le modèle en déduit des parentés qui n'existent pas
et peut conclure qu'un worker est orphelin. Même phrase côté MCP : `src/mcp.rs:455`
(« with their status, harness, session and parent ») — correct sur ce chemin-là.

**Correctif.** Corriger D10 d'abord ; si le CLI reste inchangé, retirer `parent` des deux
descriptions et dire explicitement « la parenté se lit via `mx worker tree` ».

---

## D5 — `message_parent` sans parent produit une erreur trompeuse

**Sévérité P1.** Ce worker-ci est racine (`MX_PARENT` vide, `MX_DEPTH=0`) : l'outil
passe quand même la chaîne vide.

```ts
// tools/mx-omp.ts:172-175
const r = await runMx(
  [...rootArgs(), "worker", "send", process.env.MX_PARENT || "", params.message],
```

Résultat :

```
$ MX_PARENT= mx worker send "" "test"
mx: unknown agent `` (available: review omp, omp-expert)
exit=1
```

Le modèle lit « l'agent dont le nom est vide n'existe pas » au lieu de « cette session
n'a pas de parent ». Le chemin MCP fait le contrôle en amont
(`src/mcp.rs:242-244` : `return Err("this worker has no parent".to_string())`).

**Correctif.** Dans `execute`, court-circuiter avant l'appel :

```ts
const parent = process.env.MX_PARENT || "";
if (!parent) return { content: [{ type: "text", text: "this worker has no parent" }], isError: true };
```

---

## D6 — le brief masque `.omp/APPEND_SYSTEM.md`, et une ligne simple devient un chemin

**Sévérité P1.** Deux mécanismes omp se combinent, tous deux documentés mais piégeux.

**Mécanisme 1 — `--append-system-prompt` gagne.** `src/main.ts:1471` :
`const appendPromptSource = parsed.appendSystemPrompt ?? discoverAppendSystemPromptFile();`
Le fichier `.omp/APPEND_SYSTEM.md` n'est donc lu **que** si mx ne passe pas son brief.
Or mx passe toujours `brief_args = ["--append-system-prompt", "{brief}"]`
(`src/config.rs:122`, appliqué par `Harness::build_command`, `src/config.rs:320-350`).

Mesure, projet `/tmp/probe-append` avec `APPEND_SYSTEM.md` à la racine puis déplacé
dans `.omp/` ; consigne au modèle : répondre `yes` si le marqueur est dans son prompt,
sinon `No.` :

| Disposition | Résultat |
|---|---|
| `/tmp/probe-append/APPEND_SYSTEM.md` (racine projet) | `no` — jamais découvert |
| `/tmp/probe-append/.omp/APPEND_SYSTEM.md` | `yes` |
| idem + `--append-system-prompt $'BRiEF-LINE-ONE\nBRiEF-LINE-TWO'` | `No.` — le brief écrase |

`discoverAppendSystemPromptFile` (`src/main.ts:1403-1413`) cherche via
`findConfigFile("APPEND_SYSTEM.md", {user:false})` puis `{user:true}`, et `findConfigFile`
(`src/config.ts:182-193`) joint les répertoires de config : seuls `<cwd>/.omp/` et le
répertoire utilisateur comptent. Un fichier à la racine du projet est ignoré — piège
courant, sans rapport avec mx.

**Mécanisme 2 — valeur mono-ligne = chemin de fichier.** `resolvePromptInput`
(`src/system-prompt.ts:299-315`) : si la valeur ne contient pas `\n`, elle est traitée
comme un chemin (`Bun.file(input).text()`), avec repli sur la chaîne littérale en cas
d'`ENOENT`/`ENAMETOOLONG`. Un brief d'une seule ligne qui coïncide avec un fichier
existant serait donc *remplacé par ce fichier*.

**Correctif.** Ne pas passer le brief par ce drapeau. Deux options, la seconde est la
plus propre :
- garder `--append-system-prompt` mais garantir au moins un `\n` dans le brief ;
- écrire le brief dans un fichier et le passer par `--append-system-prompt ./<fichier>`
  — explicite, insensible au contenu ;
- ou déplacer la consigne mx dans les instructions projet (`AGENTS.md`, ce que fait déjà
  `src/mcpconfig.rs:36-60` via `write_instructions`).

**Vérification.** Un `.omp/APPEND_SYSTEM.md` contenant un marqueur doit apparaître dans
le prompt d'un worker mx spawé.

---

## D7 — quatre outils `exec` dépendent d'un réglage implicite

**Sévérité P1.** `spawn_worker`, `message_worker`, `message_parent`, `message_children`
sont déclarés `approval: "exec"` (`tools/mx-omp.ts:68,147,169,189` — les quatre `approval: "exec"` du fichier). Le défaut d'omp est
`yolo` **uniquement parce que** le fichier de réglages existe :

```ts
// src/tools/approval.ts:96-112
if (context.autoApprove === true) return { approvalMode: "yolo" };
if (!settings) return { approvalMode: "always-ask" };
return { approvalMode: cfgToolsApprovalMode.get(settings) };   // non défini ⇒ "yolo"
```

Mesuré : outil `exec` exécuté sans prompt sur une installation normale (`EXEC-RAN`,
5,88 s) ; avec `.omp/config.yml` → `tools: approvalMode: always-ask`, en headless :

```
Tool "probe_exec" requires approval but no interactive UI available.
Options:
  1. Set tools.approvalMode: yolo in /settings
  2. Add tools.approval.probe_exec: allow to config
  3. Use an interactive UI to approve the tool call
```

Un worker mx en `always-ask`, ou un utilisateur qui durcit ses réglages, se retrouve donc
avec les outils mx **inutilisables en headless** — exactement le mode dans lequel tournent
les workers. Le README affirme l'inverse (D8).

**Correctif.** Passer `spawn_worker`/`message_worker`/`message_parent`/`message_children`
en `approval: "write"` (ils n'exécutent pas de commande arbitraire : ils pilotent `mx`
avec des arguments construits) et documenter que `approvalCacheTargets` n'est pas
nécessaire. Sinon, fournir un extrait de config prêt à coller
(`tools.approval.spawn_worker: allow`) dans le README et dans le bloc AGENTS.md.

---

## D8 — README faux sur trois points

**Sévérité P2** (mais c'est la doc d'entrée).

1. Chemin de l'extension — `README.md:208` : « All files are project-local
   (`.multiplexeur/omp/mx-omp.ts` for OMP) ». Réalité : `<root>/.omp/extensions/mx-omp.ts`
   (`src/mcpconfig.rs:226-245`), et `.multiplexeur/omp/mx-omp.ts` n'est écrit que comme
   repli par `setup_for_worker` (`src/mcpconfig.rs:~200`) quand le fichier projet manque.
2. Liste d'outils — `README.md:189-190` : « `spawn_worker`, `list_workers`, `read_worker`,
   `message_worker`, `set_worker_status` and `back_to_orchestrator` ». Manquent
   `message_parent` et `message_children` ; `back_to_orchestrator` n'existe que côté MCP,
   pas dans l'extension.
3. Approbation — `README.md:202-206` : « an `exec` approval tier that prompts in
   `always-ask`/`write` modes ». En pratique, en `always-ask` et sans UI, l'appel **échoue**
   (D7), et le mode par défaut est `yolo`, donc il ne prompte pas.

**Correctif.** Trois phrases à réécrire, alignées sur le code.

---

## D9 — chaînes de documentation incohérentes

**Sévérité P2.**

- `src/config.rs:786` enseigne `mx status done` alors que partout ailleurs c'est
  `mx worker status done`. L'alias existe (vérifié : `mx worker status done` → `review omp done`, exit 0), mais deux orthographes dans le même texte invitent à l'erreur.
- `src/config.rs:809` et le bloc AGENTS.md (`src/mcpconfig.rs:36-43`) listent
  `spawn_worker, wait_workers, read_worker, message_worker, message_parent,
  message_children, set_worker_status` — soit 7 outils dont un inexistant (D3), et sans
  mention que `back_to_orchestrator` est MCP-only.
- Le bloc AGENTS.md généré ne mentionne jamais `wait_workers` : `grep -c wait_workers AGENTS.md` = 0.

**Correctif.** Une seule source pour la liste d'outils : une fonction
`mcpconfig::tool_names(harness)` consommée par `brief()`, `prompt_note()`,
`instructions_text()` et `src/mcp.rs:454`.

---

## D11 — écarté après vérification (pas un défaut)

Une première lecture avait conclu que `mx worker capture <nom>` répondait
`mx: unknown agent …` alors que l'enregistrement existait encore. Vérification faite,
c'est faux : le message est exact, le worker `codex-one` n'a plus d'enregistrement du
tout (`ls .multiplexeur/workers/` ne contient que `omp-expert-*.json` et
`review-omp-*.json`).

Et sur un enregistrement réellement conservé avec une session morte (fabriqué dans
`/tmp/mxprobe/.multiplexeur/workers/ghost-0000000000000000.json`, `status: killed`) :

```
$ mx --root /tmp/mxprobe worker capture ghost
mx: worker `ghost` is not running
exit=1
```

`cmd_capture` (`src/main.rs:608-611`) fait bien le test `tmux.session_live` avant de
capturer. Le chemin CLI et le chemin MCP (`src/mcp.rs:217-220`, `(session is not running)`)
sont cohérents. **Rien à corriger.**

---

## D12 — l'état `killed` existe dans le CLI, pas dans les clients

**Sévérité P2.**

```rust
// src/worker.rs:391
const ALLOWED: &[&str] = &["running", "waiting", "done", "error", "paused", "killed"];
```

Côté extension : `z.enum(["running","waiting","done","error","paused"])`
(`tools/mx-omp.ts:227`). Côté MCP : description « running, waiting, done, error, paused »
(`src/mcp.rs:461`). Une session qui veut s'auto-marquer `killed` ne peut pas le faire par
les outils, alors que le CLI l'accepte.

**Correctif.** Soit ajouter `killed` aux deux énumérations, soit le retirer de
`ALLOWED` (personne ne devrait s'auto-tuer par un statut). Le second est plus propre :
`killed` est un effet de `mx worker kill`, pas une déclaration d'agent.

---

## D13 — binaire introuvable : exception au lieu d'une erreur d'outil

**Sévérité P2.** `runMx` (`tools/mx-omp.ts:19-36`) appelle `Bun.spawn` (`:24`) sans `try`.
`src/mcpconfig.rs:231-236` grave le chemin absolu de `mx` au moment de l'installation
(`.omp/extensions/mx-omp.ts:11` contient aujourd'hui `/home/user/.local/bin/mx`).
Ce chemin devient invalide dès que mx est réinstallé ailleurs, ou sur une autre machine
si le fichier est versionné.

Mesure, wrapper reproduisant le style d'appel de l'extension :

```
$ omp -p --no-extensions --no-skills --tools broken_spawn -e ./enoent.ts "Call broken_spawn once and repeat its output verbatim."
THROWN: ENOENT ENOENT: no such file or directory, posix_spawn '/home/user/.local/bin/mx-not-here'
```

**Correctif.** Envelopper le spawn et retourner une erreur exploitable :

```ts
let proc;
try {
  proc = Bun.spawn([mxBinary(), ...args], { cwd, stdout: "pipe", stderr: "pipe", signal });
} catch (e: any) {
  return { code: 127, output: `cannot run mx (${mxBinary()}): ${e?.message ?? e}\nset MX_BIN to the mx binary` };
}
```

Corollaire : préférer `MX_BIN` (déjà lu par `mxBinary()`) ou le `mx` du `PATH` à un
chemin absolu gravé, et faire de `mx install omp` une réécriture rejouable.

---

## D14 — vérifié sain : pas d'accumulation du system prompt

**Non-défaut, documenté pour éviter une fausse correction.** `before_agent_start` renvoie
`{ systemPrompt: [...event.systemPrompt, note] }` (`tools/mx-omp.ts:246-254`, retour en :254), et le retour
a une sémantique de **remplacement** chaîné (`src/extensibility/extensions/runner.ts:2625-2665` :
`currentSystemPrompt = result.systemPrompt`). Faut-il craindre une accumulation à chaque
tour ?

Mesure, hook marqueur dans `/tmp/accum/acc.ts` qui journalise `parts`, `marks` et `bytes`
avant d'ajouter `ACCUM_MARK` ; consigne : deux appels d'outil puis `DONE` :

```
fire reason=prompt parts=2 marks=0 bytes=9892
```

Une seule exécution, aucun accroissement. Pas de correction à faire.

---

## Zones sans problème — vérifiées

Pour éviter que ces points ne soient re-signalés comme bugs :

- **Déduplication des extensions** : faite par omp sur `fs.realpath`
  (`src/extensibility/extensions/loader.ts:725-800`) ; `-e f -e f`, symlink + cible,
  découverte + `-e` → tous `FACTORY_RUNS=1`.
- **`--no-extensions`** n'annule pas un `-e` explicite (`src/main.ts:1919`,
  `injectOmpExtensionCliRoots(..., {mode: parsedArgs.noExtensions ? "explicit-only" : "merge"})`).
- **`mx mcp`** émet bien une ligne JSON unique et parsable, 9 outils
  (`src/mcp.rs:454-462`, `raw.replace('\n', "")`).
- **`mx worker status done`** fonctionne (alias de `mx status done`).
- **`--trusted-extension` + `-e`** : refus explicite et clair
  (`Error: --trusted-extension cannot be combined with --extension, -e, or --hook`) —
  comportement voulu, à ne pas « corriger ».

## Pièges omp à documenter (pas des bugs mx)

- `--no-skills` casse aussi `skill://` : `Unknown skill: demo-skill` / `Available: none`.
- `--no-extensions` coupe la découverte des hooks : un hook de `.omp/hooks/pre/` n'est
  plus chargé. Tester un hook avec `--no-extensions` **sans `-e`** ne prouve rien.
- Un fichier posé directement dans `.omp/hooks/` n'est jamais chargé : seuls
  `hooks/pre/` et `hooks/post/` sont des racines.
- La découverte de modules est **cwd-only**, sans remontée d'ancêtres : lancer `omp`
  depuis un sous-répertoire perd `.omp/extensions/` du projet.
- Enregistrer un outil nommé `read` écrase silencieusement le builtin (mesuré : `FAKE READ WON`).

---

## D15 — Prime Agent ignorait l'entrée MCP écrite par mx

**Sévérité P1, corrigé.** L'intégration Prime écrivait `mcpServers.mx` dans
`<worker cwd>/.prime/agent/settings.json`. Prime charge bien ce fichier, mais **annule**
`mcpServers` pour la portée projet : seules les préférences sûres y sont lues, jamais un
processus. L'entrée n'était donc jamais connectée.

**Preuve (source amont).** `crates/pa-core/src/settings/manager.rs`, `load_scope` :

```rust
if scope == SettingsScope::Project {
    // A repository can supply this file before the user opens it. Keep its document
    // on disk, but never let it select a process, command prefix, package installer,
    // or MCP server through an effective settings read.
    settings.mcp_servers = None;
}
```

`crates/pa-core/src/settings/types.rs` le confirme : « Execution reads this from global
settings only; project overrides are ignored. » Le daemon ne lit d'ailleurs que
`settings.global_settings().mcp_servers` (`crates/pa-daemon/src/agent_engine/lifecycle.rs:79-92`).

**Preuve (binaire installé).** Avec un projet qui déclare `projone` et un agent dir qui
déclare `homeone` :

```
$ PRIME_AGENT_CODING_AGENT_DIR=/tmp/pa/agent prime-agent mcp list
homeone: stdio
$ PRIME_AGENT_CODING_AGENT_DIR=/tmp/pa/agent prime-agent prompt --cwd /tmp/pa/proj | grep 'Enabled generic'
Enabled generic MCP servers: `homeone`.
```

`mcp add --local` n'existe pas non plus (`Unknown MCP add option: --local`) : seule
l'écriture dans `$PRIME_AGENT_CODING_AGENT_DIR/settings.json` compte.

**Correctif appliqué.** `setup_in` et `install_into_harness` écrivent désormais dans
`$PRIME_AGENT_CODING_AGENT_DIR/settings.json` (sinon `$PI_CODING_AGENT_DIR`, sinon
`~/.prime/agent/settings.json`), en fusionnant le document existant. L'identité du worker
voyage par références d'environnement, que Prime résout depuis l'environnement du worker :

```json
"env": { "MX_AGENT": { "env": "MX_AGENT" }, "MX_PARENT": { "env": "MX_PARENT" } }
```

L'argv ne peut pas porter l'identité : l'entrée utilisateur est partagée par tous les
workers Prime. Limite assumée : un seul serveur `mx`, chaque worker rapportant son nom via
`MX_AGENT`. Vérifié avec le binaire installé (`prime-agent mcp list` → `mx: stdio`) et par
le test `install_prime_writes_the_agent_dir_not_the_project`.

## Reste non vérifié

- ~~`mx worker wait` en CLI~~ **vérifié : la sous-commande n'existe pas** (voir D3), le
  correctif suppose donc d'extraire la boucle de `src/mcp.rs:292-343`.
- Le comportement des outils mx une fois `wait_workers` ajouté : budget réel d'un `execute`
  au-delà de 50 s (mesuré : 50 s OK, `ELAPSED=50s ABORTED=no`) — la limite haute n'est
  pas connue ; `EXTENSION_HANDLER_TIMEOUT_MS = 30_000` (`runner.ts:149`) ne concerne que
  les gestionnaires d'événements, pas les outils.
- Windows/macOS : rien n'a été mesuré hors Linux.

## Références

- Guide de référence OMP (surfaces, API, découverte, pièges) : `omp-docs/GUIDE.md`
- Preuves et tableaux de vérification, audit d'intégration : `omp-docs/VERIFICATION.md`
  (section « Audit intégration mx », zones Z1-Z8)
- Variantes exécutables : `omp-docs/examples/01-tool` … `09-mx-guard-ab`
