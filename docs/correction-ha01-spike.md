# HA-01a — Spike : quel canal livre un brief par-worker à OpenCode au spawn ?

> Spike timeboxé (CORRECTION-PLAN Phase 7, HA-01a). Base : `main @ 84e9b23`.
> Aucun code HA-01b n'est implémenté ici : ce document décide la forme, un
> worker suivant l'implémente. La branche contient en plus HA-05a
> (`.gitignore`, voir le commit) — hors périmètre de ce spike.
> Preuves : lecture du repo uniquement, sauf la section « Probe hors-repo »,
> étiquetée comme telle.

## TL;DR

- **Il n'existe pas de canal system-prompt propre pour OpenCode dans mx
  aujourd'hui** : ni flag argv (`brief_args = []`), ni consommateur de
  `MX_BRIEF`, ni écriture par-worker d'un fichier d'instructions au spawn.
  Le commentaire qui prétend le contraire (`opencode.rs:34-35`) est faux :
  seul `mx install` écrit le `AGENTS.md` projet.
- **Recommandation primaire pour HA-01b : le brief voyage dans `--prompt`,
  devant la tâche** (`args = ["--prompt", "{brief}\n\nYour first task:\n{task}", …]`).
  C'est le seul canal à la fois prouvé en repo (la tâche y passe déjà),
  strictement par-worker (argv de la session, pas un fichier partagé par
  répertoire) et sans plomberie nouvelle. C'est aussi le précédent maison
  pour un harness sans flag système : free-pi reçoit brief + tâche en
  texte utilisateur (`src/worker/session.rs:111-115`).
- **Fallback (celui du plan, si l'exigence est un rôle système/contexte) :
  écrire le brief dans le fichier d'instructions du worker au spawn.**
  Fichiers exacts à toucher en §5. Limite structurelle à connaître avant de
  le choisir : `AGENTS.md` et `.opencode/opencode.json` sont par
  *répertoire*, pas par worker — des workers partageant le répertoire par
  défaut (la racine) se marchent dessus (§4, risque R2).

## 1. Où va le brief aujourd'hui (et où il se perd pour OpenCode)

Le brief est construit une fois, policy-narrowed, avant le wiring :

- `src/worker/spawn.rs:99-111` : `build_brief(...)` → `brief_text`.
- `src/worker/spawn_support.rs:176-210` : vide si `general.brief = false`,
  sinon `config::brief` + `brief_extra` ; le commentaire `:197-198` pose la
  règle : un worker restreint ne lit pas un inventaire d'outils refusés.
- `src/config/brief.rs:183-246` : contenu par-worker — nom et `dir`
  (`:207-210`), inventaire filtré par la policy du worker
  (`capability_lines_for(policy)`, `:215`), canal de fin
  `submit-result` seulement si `message_parent` (`:221-231`), objectif
  (`:232`, `objective_block` `:150-174`), parent/orchestrateur (`:240-243`).
- Le contrat énoncé `src/config/brief.rs:176-178` : « most harnesses
  receive it through `brief_args`; OMP receives it through `MX_BRIEF` ».
  OpenCode n'est dans **aucune** des deux branches.

Distribution ensuite, par harness :

| Canal | Mécanisme (preuve) | OpenCode |
|---|---|---|
| `brief_args` argv | claude/pi/unharnessed `--append-system-prompt {brief}` (`claude.rs:27`, `pi.rs:27`, `unharnessed.rs:30`), codex `-c developer_instructions={brief}` (`codex.rs:31`) ; expansion `src/config/build.rs:97-108` (rien si la liste est vide) | `brief_args = []` (`opencode.rs:36`) |
| `MX_BRIEF` env | exporté à **tous** les workers (`spawn_support.rs:236-238`), consommé par l'extension OMP en process (`tools/mx-omp.ts:611`, `before_agent_start` : `docs/agent-tools.md:305-307`) | aucun consommateur : pas d'extension chargée, et l'entrée MCP n'exporte même pas la variable au sous-processus (`opencode.rs:132-138`) |
| Texte tapé (`Keys`) | free-pi : brief + tâche tapés dans le pane (`session.rs:107-115`) | `TaskDelivery::Argv` (`src/harness/tests.rs:110`), `submit_presses = 0` (`opencode.rs:87-90`) ; la tâche passe par `--prompt` (`opencode.rs:32`, épinglé par `tests/install.rs:339-347`) |
| Fichier d'instructions projet | `mx install` écrit le bloc générique `<!-- mx:begin -->` dans `AGENTS.md` (`install.rs:20-26` → `capabilities/mod.rs:281-312`) | l'`install` opencode le fait (`opencode.rs:84`), mais le **spawn ne l'écrit jamais** : l'unique appelant de production de `write_instructions` est `install_result` ; le setup de spawn n'écrit que `.opencode/opencode.json` (`opencode.rs:65-75`, `files` de longueur 1 épinglé `opencode.rs:235`) |

Conséquence mesurable : un worker OpenCode lancé par `mx worker spawn`
sans `mx install opencode` préalable ne reçoit **ni** son identité mx,
**ni** l'inventaire filtré par sa policy, **ni** l'objectif, **ni** le
canal `submit-result`. Avec un install préalable, il reçoit le bloc
générique projet — tous outils, non filtré
(`capabilities/mod.rs:260` : `capability_tool_lines()` sans policy), et
seulement si OpenCode charge le `AGENTS.md` de la racine alors que le
worker peut démarrer dans un autre `-d DIR`.

Le commentaire fautif à corriger en HA-01b : `opencode.rs:34-35`
(« the brief reaches the model through the project AGENTS.md that the
spawn writes »). La doc le contredit déjà proprement :
`docs/agent-tools.md:326-331` — « freepi and opencode expose no
system-prompt flag … so for those two the `mx` block in the project
instructions file is the only channel - which is why `mx install` writes
it » (install, pas spawn), et `docs/agent-tools.md:357` : `MX_BRIEF` est
« consumed by the OMP extension ».

## 2. Les options examinées

### A. Flag argv system-prompt (`brief_args`)

Rejeté : inexistant. `opencode.rs:34` (« The TUI has no system-prompt
flag »), `docs/agent-tools.md:329-331`, et le modèle à ne pas suivre est
codex (`developer_instructions`, `codex.rs:31`) : un flag inventé ferait
échouer le lancement, pas dégrader proprement — OpenCode prend le premier
argument libre pour le répertoire (`opencode.rs:26-27`,
`docs/agent-tools.md:286` : « there is no per-launch flag »).

### B. `MX_BRIEF` consommé côté OpenCode (modèle OMP)

Rejeté en l'état : OMP marche parce que mx charge une extension TypeScript
en process qui lit `process.env.MX_BRIEF` (`tools/mx-omp.ts:611`). Pour
OpenCode, mx ne charge aucun plugin : le seul wiring est un fichier de
config MCP (`opencode.rs:65-75`). Inventer un plugin OpenCode serait une
nouvelle surface non prouvée dans ce repo (aucun hook plugin n'existe dans
`src/harness/`), hors de portée d'un correctif ciblé.

### C. `TaskDelivery::Keys` (modèle free-pi)

Rejeté : même sémantique « texte utilisateur » que l'option P ci-dessous,
mais par le chemin fragile — attente bornée 15 s, course avec le paint du
TUI, risques documentés pour free-pi (`docs/sharp-edges.md:179-182`) — et
en contradiction frontale avec le design épinglé : tâche en `--prompt`,
session stable, rien de tapé (`opencode.rs:26-32`, `tests/install.rs:344-347`,
`src/harness/tests.rs:107-113`). L'option P obtient le même contenu sans
rien taper.

### D. Clé `instructions` dans `.opencode/opencode.json` (config par-worker)

Séduisant sur le papier : le setup écrit déjà ce fichier par répertoire
de travail (`opencode.rs:69-74`, constante `:188`), et
`merge_opencode_config` (`:148-185`) préserve les autres clés — seul
`mcp.servers.mx` est remplacé. Mais :

1. **Aucune preuve en repo** : aucune occurrence d'une clé `instructions`
   OpenCode dans `src/`, `docs/`, `src/help/` (grep `instructions` hors
   codex/`developer_instructions` : vide pour opencode). Le canal serait
   adopté sur une hypothèse externe.
2. **Partage par répertoire** : le pointeur vivrait dans un fichier
   partagé par tous les workers du même `dir` (défaut : la racine) —
   dernier spawn gagnant, briefs croisés entre workers d'une même team.
3. Reste à prouver que le contenu du fichier entre dans le prompt (voir
   probe hors-repo : la résolution de config préserve la clé, l'injection
   au modèle n'est pas démontrée).

### E. Bloc brief dans `<dir>/AGENTS.md` au spawn (fallback du plan)

C'est le fallback pré-décidé du plan (« brief écrit dans le fichier
d'instructions du worker au spawn »). Mécaniquement faisable avec la
machinerie existante (`write_instructions`, `capabilities/mod.rs:281-312` :
lock par fichier, merge entre marqueurs `mx:begin/end` `:12-13`,
`atomic_write`), à condition de lui passer un corps par-worker au lieu du
texte générique (`instructions_text()` `:219-227`). Deux limites
structurelles :

1. **Partage par répertoire** (idem D) : à `dir` égal, un seul bloc
   « worker courant » peut exister ; le remplacer à chaque spawn fait
   qu'un worker déjà lancé peut voir son contexte changer (si OpenCode
   relit le fichier en cours de session — non prouvé dans le repo), et
   des spawns parallèles (`spawn-team`) se disputent le fichier malgré le
   lock (le lock sérialise les écritures, pas la cohérence).
2. **Écriture dans un fichier tracké** quand `dir == root` (le défaut) :
   `AGENTS.md` est le contrat du projet ; y injecter un brief éphémère
   par-worker crée du bruit git et peut fuir la policy d'un worker
   restreint vers le contexte d'un autre.

Le fallback reste valide **si** l'exigence est un brief en rôle
système/contexte et si HA-01b accepte/documente ces limites (ou les borne
par une probe réelle d'OpenCode). Fichiers exacts en §5.

### F. Brief dans `--prompt`, devant la tâche — **recommandé**

`SPEC.args` devient, par exemple :

```rust
args: &["--prompt", "{brief}\n\nYour first task:\n{task}", "--session", "ses_{session}"],
```

- Prouvé en repo : `--prompt` est le canal de livraison actuel de la
  tâche (`opencode.rs:32`), l'expansion `{brief}` existe
  (`src/config/build.rs:33`, `:81-83` pour `args`), single-pass
  (`build.rs:13-14` : une tâche contenant `{dir}` reste littérale — le
  brief injecté ne sera pas ré-expansé).
- Strictement par-worker : argv de la session tmux. Aucune course de
  fichiers, aucun état partagé, `spawn-team` inclus. Le restart suit le
  comportement déjà accepté pour la tâche : `resume_args` vide ⇒ la
  commande est reconstruite et la tâche renvoyée (`opencode.rs:30-31`,
  `src/worker/spawn.rs:215-220`) — le brief sera renvoyé avec, cohérent.
- Précédent maison : free-pi reçoit déjà brief + tâche en texte
  utilisateur, faute de flag système (`session.rs:111-115`,
  `docs/agent-tools.md:291-295`). Pour OpenCode, même sémantique sans le
  risque d'envoi au clavier.
- Diff minimal : le template `args`, le commentaire `opencode.rs:26-36`,
  et les tests qui épinglent `args` (`src/config/tests/parsing.rs:162-165`).

Contreparties assumées (voir risques R1/R3) : le brief devient un message
utilisateur, pas un prompt système ; il est visible dans l'argv de la
session (le brief voyage déjà en env `MX_BRIEF` vers chaque worker,
`spawn_support.rs:238`, et en argv `--append-system-prompt` pour claude —
pas d'exposition nouvelle) ; si `general.brief = false`, le brief est
vide (`spawn_support.rs:176-178`) et le template ne doit pas laisser un
séparateur orphelin visible — traiter dans le template ou accepter un
prefixe « Your first task: » seul, behavior à épingler en test.

## 3. Probe hors-repo (supplémentaire, pas une preuve repo)

Le binaire local est `opencode v2.4.2` — la version épinglée par le
commentaire `opencode.rs:26`. Deux vérifications, hors repo, dans un
répertoire temporaire supprimé ensuite :

- `opencode --help` / `opencode run --help` : flags TUI = `--prompt`,
  `--session`, `--continue`, `--auto`, `--standalone`, `--server`… **aucun
  flag system-prompt** — corrobore l'option A rejetée. `--agent` n'existe
  que sur `run` (one-shot qui sort après une réponse, `opencode.rs:38-41`),
  pas sur le TUI lancé par mx.
- `opencode debug config` avec un `.opencode/opencode.json` contenant
  `"instructions": ["brief-probe.md"]` : la config résolue conserve la
  clé et le chemin. **Non prouvé** : que le contenu du fichier soit
  injecté dans le prompt du modèle — aucun appel modèle n'a été fait dans
  ce spike. L'option D reste donc conditionnelle à une probe en session
  réelle dans HA-01b.

## 4. Risques

- **R1 — Rôle utilisateur vs système (option F/prompt).** Un brief en
  message utilisateur a une précédence plus faible : un message
  ultérieur de l'orchestrateur (`mx worker send`) peut le contredire.
  Accepté pour free-pi aujourd'hui ; à valider explicitement par
  l'intégrateur pour OpenCode. Si inacceptable → fallback §5.
- **R2 — Fichier partagé par répertoire (fallback §5, option D).** Spawns
  parallèles et workers co-dir : dernier écrivain gagnant, contexte
  potentiellement muté sous un worker vivant, fuite de policy entre
  workers. Le lock de `write_instructions` (`capabilities/mod.rs:285`)
  empêche la corruption, pas l'incohérence métier.
- **R3 — Argv long.** Brief + objectif peuvent atteindre plusieurs Ko ;
  argv a déjà cette charge pour les harnesses `--append-system-prompt`
  (`build.rs:97-108`). Borne : `ARG_MAX` système, très au-dessus des
  tailles en jeu ; les objectifs sont bornés (§2 `docs/agent-tools.md:319`).
- **R4 — Override utilisateur de `args`.** Le layering config permet
  `args = []` en projet (`docs/architecture.md:343-344`) : un projet qui
  surcharge les args OpenCode perdrait le brief sans erreur. Même limite
  pour tout canal argv ; la matrice de tests HA-01b doit épingler le
  défaut builtin, et la doc doit le dire.
- **R5 — Dérive de version.** Tout le raisonnement repo est épinglé
  OpenCode 2.4.2 (`opencode.rs:26`). Un flag système ajouté plus tard
  rendrait l'option A préférable ; le spike devra être relu à la montée
  de version, comme les autres builtins.

## 5. Fallback « fichier d'instructions au spawn » — fichiers exacts (HA-01b, non implémenté)

Si l'intégrateur exige le rôle système/contexte, implémenter ainsi
(scope HA-01b uniquement) :

1. **`src/harness/ctx.rs`** — ajouter `brief: &'a str` à `HarnessCtx`
   (`:11-31`) et en paramètre à `HarnessCtx::new` (`:36-55`, défaut `""`
   dans le constructeur actuel pour les appelants sans brief). Le brief
   n'existe pas dans le contexte driver aujourd'hui : vérifié, aucun
   champ `brief`/`task` en `:11-31`.
2. **`src/mcpconfig/setup.rs`** — `setup_in(...)` (`:19-27`) prend
   `brief: &str` et le passe à `HarnessCtx::new` (`:32-34`). Appelants
   mécaniques à mettre à jour : production `src/worker/spawn.rs:162-170`
   (passer `&brief_text`, construit `:99-111`), `src/commands/install.rs:81-89`
   (passer `""` — install ne connaît pas de worker), et les tests directs
   `setup_in` (`opencode.rs:224,268`, `claude.rs:194,257`,
   `codex.rs:338,360,389,428,449`, `pi.rs:161`, `omp.rs:252`).
3. **`src/worker/spawn.rs`** — le littéral `HarnessCtx` de `spawn_plan`
   (`:182-192`) reçoit aussi `brief: &brief_text` si l'écriture est posée
   dans `spawn_plan` plutôt que `setup_mcp` (recommandé : `setup_mcp`,
   car `McpSetup.files` est le canal de fichiers du spawn,
   `spawn.rs:193` ne consomme que les args — le fichier n'a pas besoin
   d'être retourné pour fonctionner, mais doit l'être pour les tests).
4. **`src/harness/builtins/opencode.rs`** — dans `Driver::setup_mcp`
   (`:65-75`), après `write_opencode_config`, écrire le brief :
   - variante AGENTS.md : corps par-worker via un nouvel helper de
     `capabilities` (point 5) dans `<ctx.dir>/AGENTS.md`, fichier ajouté
     à `McpSetup.files` ; corriger le commentaire `:34-35`.
   - variante clé `instructions` (seulement après probe §3 concluante) :
     fichier brief par-worker sous l'état projet
     (`util::project_state_dir(ctx.root)`, précédent
     `claude.rs:49-54` : `.mx/mcp/claude-<slug>.json` nommé par
     `session_key(worker, root)`, `src/mcpconfig/common.rs:121`), et
     extension de `merge_opencode_config` (`:148-185`) pour poser/
     remplacer l'entrée `instructions` mx en préservant celles de
     l'utilisateur. Limite R2 inchangée (pointeur partagé par répertoire).
5. **`src/mcpconfig/capabilities/mod.rs`** — généraliser
   `write_instructions` (`:281-312`) pour accepter un corps/marqueurs
   explicites (aujourd'hui `instructions_text()` `:219-227` est le bloc
   générique tous-outils) ; nouveau `write_worker_brief(dir, brief) -> PathBuf`
   réutilisant `lock_config`/`read_or_empty`/`atomic_write`.
6. **`src/config/brief.rs`** — aucun changement fonctionnel (`brief()`
   `:183` suffit) ; mettre à jour le commentaire contrat `:176-178` pour
   nommer le canal opencode.
7. **Tests HA-01b** : `src/harness/builtins/opencode.rs:221-282` (fichier
   brief écrit, `files` contient config + brief, second worker même
   répertoire = comportement épinglé du risque R2) ;
   `tests/install.rs:320-388` (spawn opencode : brief présent, tâche
   toujours en `--prompt`, rien de tapé ; variante `-d DIR`) ;
   matrice « chaque builtin reçoit le brief » dans `tests/harnesses.rs`
   (la config de test force `brief = false` en `:150` — ajouter une
   variante brief-on, sinon l'option reste intestable).
8. **Doc HA-01b** : `docs/agent-tools.md:326-331` et `:357`,
   `docs/architecture.md:324-325` (ligne opencode analogue à OMP).

Restart : gratuit dans les deux variantes — `respawn_record` repasse par
`spawn` (`src/worker/restart.rs:157-179`), donc le brief est réécrit /
renvoyé à chaque restart, policy re-résolue depuis le record
(`restart.rs:74-76,188-189`).

## 6. Critères de sortie pour HA-01b (rappel, hors spike)

- Matrice : les 7 builtins livrent le brief (claude/codex/pi/unharnessed
  en argv système, omp par `MX_BRIEF`, freepi en `Keys`, opencode par le
  canal choisi) — y compris `brief = false` ⇒ aucun brief livré.
- OpenCode : argv/fichier épinglés par le log fake-tmux
  (`tests/install.rs:320-356` est le modèle), restart et `-d DIR` couverts.
- Aucun changement de comportement pour les autres harnesses.

## Hors périmètre

HA-01b (implémentation), HA-02/03/04, HA-05 reste (timeouts, identité) —
vague 4. Ce spike ne touche que ce document (et `.gitignore` pour HA-05a).
