# DEC-01 — Mémo de décision : trust model same-uid (no-tty / setsid)

> **Statut : pour décision de l'orchestrateur / de l'humain. Ce mémo ne tranche pas.**
> Il recommande (§3), l'orchestrateur choisit (§3.1 case à cocher), puis SPEC-02 / ID-04
> implémentent. **Aucun code modifié** : ce fichier est le seul livrable de DEC-01.
> Base vérifiée dans ce worktree : `main` @ `84e9b23`, branche `fix/dec-trust-model`.
> Sources lues avant rédaction : `CORRECTION-PLAN.md` (checkout principal, non commité,
> donc absent de ce worktree — lu en chemin absolu, hors worktree), `AGENTS.md`,
> `docs/architecture.md` (modules `worker`/`policy`/`mcp`, § State, config, identity),
> `docs/agent-tools.md`, `docs/sharp-edges.md`, `REVIEW.md`. Tous les `file:line`
> ci-dessous ont été relus dans ce worktree (`../mx-dec01`), pas dans le checkout principal.

Plan de référence : DEC-01 `CORRECTION-PLAN.md:69-75` (« trancher explicitement …
l'accès no-tty/setsid aux verbes mutantes se règle ici (fail-closed vs documenté) »,
bloque ID-04 et DOC-02), SPEC-02 `CORRECTION-PLAN.md:99-106` (remplacer le
`Option<String>` implicite par un `Caller` explicite ; l'env ne sert qu'au
fallback no-tty documenté DEC-01), ID-01..04 `CORRECTION-PLAN.md:151-178`.

---

## 1. État actuel vérifié

### 1.1 Résolution d'identité : un `Option<String>` qui conflie quatre cas

`caller_identity` (`src/worker/identity.rs:146-154`) :

1. `caller_from_pane_or_tty` trouve un nom → `Some(name)`
   (tty contrôlant du process ↔ tty d'un pane tmux ↔ record dont le champ
   `session` matche : `src/worker/identity.rs:163-208`, `worker_for_session`
   en `202-208` exige le record).
2. Sinon, si le process a un tty contrôlant → `None` immédiat (`:150-152`) :
   l'env n'est **pas** consulté.
3. Sinon (aucun tty : pipe, `setsid`, hôte non-Linux) → fallback env
   `MX_AGENT` puis `MX_WORKER` (`:153`, `env_nonempty` en `:156-161`),
   sans vérifier que le record existe.

Le commentaire de la fonction (`src/worker/identity.rs:134-145`) dit l'intention :
le pane est le lien durable (« resolved without trusting its environment »),
l'env n'est qu'un fallback sans tty, et « `None` means "the orchestrator, or a
plain terminal" ». Le tty contrôlant vient de `/proc/self/stat`, champ 7,
pty Unix98 (major 136) seulement, `0` → `None`
(`src/worker/identity.rs:215-231`). Le matching pane ne fait jamais confiance à
`TMUX_PANE` exporté : seul le tty du caller compte
(`src/worker/identity.rs:164-170`), `MX_TMUX_SOCKET` ne choisit que le serveur
interrogé en fast-path avant le slow-path multi-sockets (`:171-199`).

**Le problème DEC-01 tient en une ligne de sémantique** : `None` conflie
(a) l'orchestrateur humain en terminal plain (tty présent, aucun pane worker),
(b) un pane worker dont le record a été supprimé (tty = pane, mais
`worker_for_session` échoue, donc `caller_from_pane_or_tty` rend `None`),
(c) un worker détaché de son tty (`setsid`, `script -qec …` : le tty contrôlant
n'est plus celui du pane, ou est absent), (d) l'automatisation légitime sans tty
(script, CI, service). (a) et (d) sont des orchestrateurs légitimes ;
(b) et (c) sont les deux échappées d'un worker restreint. Le code actuel
traite les quatre de la même façon : orchestrateur.

### 1.2 Côté CLI : `None` = jamais gaté

- `caller_name` délègue tel quel (`src/commands/policy.rs:20-22`).
- `enforce_worker_policy_for` : `let Some(agent) = caller_name(root) else {
  return Ok(()) }` (`src/commands/policy.rs:77-79`). Un caller non résolu
  n'est jamais restreint, sur aucun verbe gaté au dispatch
  (`src/cli/dispatch.rs:203` pour `mx worker <sub>`, `:119/:133/:137` pour
  `init`/`master`/`install`, `:174` `restore`, `:241` `back`).
- Si le nom résolu a un record sans `mx_tools` → `ToolPolicy::all()`
  (`src/commands/policy.rs:81-82`, comportement historique assumé) ;
  si le nom résolu n'a **aucun record** → policy vide (`:83`) — ce cas n'est
  atteignable que via le fallback env no-tty (`:153`), puisque le chemin pane
  exige déjà le record.
- Exemptions avant le contrôle de policy : `submit-result`
  (`src/commands/policy.rs:85-91`, canal de complétion propre au caller) et la
  lecture de statut (`:96-98`).
- **Contradiction documentée** : le commentaire `src/commands/policy.rs:33-36`
  affirme « a pane whose record was deleted is restricted to nothing », mais le
  code ci-dessus fait l'inverse : record supprimé + pane intact → tty présent →
  `caller_identity` rend `None` (`identity.rs:150-152`) → `Ok(())`. C'est
  exactement le bug ID-03 du plan (`CORRECTION-PLAN.md:167-172` :
  « contredit le commentaire `commands/policy.rs:33-36` (à rendre vrai) »).
- La gate objective a la même forme permissive : caller `None` → `Ok`
  (`src/commands/policy.rs:52-54`), record absent → `Ok` (`:55-57`), alors que
  l'écriture objective est censée être réservée à l'orchestrateur
  (`docs/agent-tools.md:447-450`).

### 1.3 Côté MCP : `None` = `all()`, sauf `--self` qui refuse déjà

- `Server::new` : `caller_identity(&root).unwrap_or_default()` puis
  `policy_for(&root, &agent)` (`src/mcp/mod.rs:72-80`).
- `policy_for` : agent vide → `ToolPolicy::all()` (`src/mcp/policy.rs:13-15`) ;
  record présent sans `mx_tools` → `all()` (`:17-20`) ; record absent /
  illisible → policy vide (`:23`). Le commentaire (`:8-11`) assume :
  « An unnamed server is the orchestrator's own `mx mcp` and is unrestricted. »
- **Asymétrie déjà en place** : `Server::with_identity` (chemin `--self`)
  recouple le nom déclaré à l'identité réelle et **refuse si elle est
  irrésoluble** — `None => mismatch = true` (`src/mcp/mod.rs:105-117`),
  message « this process has no worker identity (no pane tty, no MX_AGENT) »
  (`:120`, refus en `:128-132`), puis policy du nom déclaré seulement si match
  (`:135`). La doc de la fonction dit pourquoi (`:97-104`) : `--self` n'est
  écrit que par le câblage spawn de mx, dans la session du worker, là où le
  tty du pane résout le caller. Donc : `mx mcp --self X` sans identité
  résoluble est fail-closed aujourd'hui, mais `mx mcp` sans `--self` et sans
  identité reçoit `all()`. ID-04 (`CORRECTION-PLAN.md:174-178`) demande de
  trancher cette asymétrie : refus explicite des mutations, ou avertissement
  documenté — « jamais `ToolPolicy::all()` silencieux ».

### 1.4 Lignée de spawn : le parent vient de l'env, pas du pane résolu

Même quand le caller pane est correctement identifié et gaté, le parent
attribué au spawn CLI ne l'utilise pas :

- Spawn single : `parent: None` (`src/commands/spawn.rs:159`) →
  `infer_parent` ne lit que `MX_AGENT`/`MX_WORKER`
  (`src/worker/identity.rs:239-251`, fallback env en `:246-250`) → chaîne vide
  → `inherited_tools` rend `all()` (`src/worker/mod.rs:51-54` ; parent nommé
  sans record ou sans `mx_tools` → `all()` aussi, `:55-56`).
  Conséquence ID-01 (`CORRECTION-PLAN.md:151-159`) : un worker restreint dont
  l'env a disparu dans un sous-agent du harness, mais que le pane identifie,
  engendre un petit-enfant racine sans restriction héritée.
- Spawn-team CLI : parent = `MX_PARENT` de l'appelant d'abord
  (`src/commands/spawn.rs:412-414`, donc le grand-parent), sinon
  `infer_parent` env (`:419-426`). Le chemin MCP fait l'inverse de correct :
  `self.agent` (`src/mcp/tools.rs:114-118`, commentaire `:45-48` pour le
  single MCP en `:51-54`). C'est ID-02 (`CORRECTION-PLAN.md:161-165`).

Ces deux bugs existent **sans aucun setsid** : l'appelant reste dans son pane,
l'env suffit à perdre la lignée. Ils sont des défauts dans tous les modèles de
confiance (plan DEC-01, `CORRECTION-PLAN.md:73-74`).

### 1.5 Ce que dit REVIEW.md (Medium « identity-by-absence »)

`REVIEW.md:58-74` : un caller sans identité env ni tty rattaché est classé
orchestrateur et reçoit tout (`policy_for` nom vide → `all()`,
`src/mcp/policy.rs:13` à l'époque) ; vérifié par pty détaché (`script`) +
`MX_AGENT` non exporté → `mx mcp` expose les outils et la gate CLI laisse
passer `mx worker list` ; un worker restreint peut s'affranchir via
`script -qec 'mx …'` / `setsid` + unset de `MX_AGENT`/`MX_WORKER`.
Puis la limite inhérente (`REVIEW.md:69-74`) : « la frontière est le pane
tmux, et un process du même uid peut toujours créer un pty ou éditer
directement son propre record `.mx/workers/*.json` » ; le trust model est
« advisory contre un process hostile du même uid » ; le bloquer vraiment
demande un uid séparé, hors portée. Le High `--self` de la même revue
(`REVIEW.md:27-56`) est, lui, déjà corrigé et recoupé (`REVIEW.md:8-11`,
code `src/mcp/mod.rs:105-142` ci-dessus) — le Medium identité-par-absence est
le résidu ouvert que DEC-01 doit trancher. Ce mémo n'a pas re-exécuté le repro
dynamique : il est cité de REVIEW.md, et le comportement statique actuel est
vérifié par la lecture §1.1-1.3 dans ce worktree.

### 1.6 Docs actuelles : trois affirmations à réaligner

| Source | Affirmation | Vérification |
|---|---|---|
| `docs/agent-tools.md:410-415` | « The MCP server reads it [record] at connection setup instead of `MX_TOOLS`, so unsetting the environment does not widen the policy. The CLI gate identifies the caller by its tmux pane (`MX_TMUX_SOCKET` plus `TMUX_PANE`)… » | Vrai seulement si le tty du pane survit. Le code matche par tty contrôlant, jamais par `TMUX_PANE` (`identity.rs:164-170`) ; désindexer le tty (`setsid`/`script`) élargit au contraire à orchestrateur (§1.2-1.3). |
| `docs/agent-tools.md:418-419` | « A worker whose record was deleted while it still runs is restricted to no tools until it is killed. » | Faux côté CLI et côté MCP sans nom (§1.2) ; vrai seulement côté MCP nommé par env (record absent → vide, `mcp/policy.rs:23`, test `tests/policy.rs:820-865`). C'est ID-03. |
| `docs/sharp-edges.md:90-91` | « Residual: a process that fully detaches from its pty (`setsid`) is indistinguishable from an orchestrator. » | Exact aujourd'hui (§1.1 cas c) — mais dit dans sharp-edges, pas dans le modèle de confiance opérateur de `agent-tools.md`. DEC-01/DOC-02 doit le dire au même endroit que les promesses de policy. |
| `docs/architecture.md:351-355` | Env informatif pour la policy ; « the CLI identifies the caller by its tmux pane first » | Vrai pour le chemin pane ; silencieux sur le résidu setsid (§1.1 cas c-d). |

### 1.7 Cas légitimes qui dépendent du comportement actuel

1. **Enfant MCP Codex sans env propagé.** Le dispatch le dit :
   « Codex does not pass the worker environment to MCP children, so the spawn
   site states the parent explicitly » (`src/cli/dispatch.rs:266-267`) ; le
   câblage Codex passe `--self NAME [--parent P]` dans les args du serveur
   (`src/harness/builtins/codex.rs:80-88`, résumé `docs/agent-tools.md:282`).
   Ce cas survit à `with_identity` parce que l'enfant garde le controlling tty
   du pane du worker : la résolution pane retrouve le worker, le recoupement
   (`src/mcp/mod.rs:113-117`) matche le nom déclaré, et la policy vient du
   record (`:135`). REVIEW le formule ainsi (`REVIEW.md:53-56`) : « l'enfant
   MCP de Codex garde le tty du pane du worker, donc `caller_identity` le
   rattache ». **Le tty, pas l'env, est le support de ce cas légitime.**
2. **`tests/mcp.rs:21` (mcp_spawn_records_the_calling_worker_as_parent).**
   Le test lance `mx mcp --self child --parent lead` avec env
   `MX_AGENT=child` (`tests/mcp.rs:20-24`), via `run_stdin` sans pty ni
   `MX_FAKE_PANE_TTY` (le fake ne répond un pane tty que si cette variable
   est posée, `tests/common/mod.rs:84-97`). Tel qu'écrit, son chemin positif
   ne peut donc venir que du fallback env no-tty (`identity.rs:153`) —
   c'est le témoin du plan pour ne pas casser les enfants MCP légitimes en
   refactorant l'identité (`CORRECTION-PLAN.md:159`, risque `:661`).
   Le cas pane sans env est épinglé séparément par
   `the_tmux_pane_keeps_a_restricted_worker_identified`
   (`tests/policy.rs:618-646`, pty réel + `MX_FAKE_PANE_TTY=1`, aucun
   `MX_AGENT`/`MX_WORKER`), et le refus `--self` irrésoluble par
   `mcp_self_flag_needs_a_resolvable_identity` (`tests/policy.rs:913-927`).
3. **Orchestrateur hors pane.** Terminal plain, script/CI/service sans tty,
   `mx mcp` standalone (harness `unharnessed` : « No baked identity…
   `mx mcp` walks up to the nearest project root »,
   `docs/agent-tools.md:287` → `Server::new` agent vide → `all()`),
   dashboard `mx` sans arguments (`src/cli/dispatch.rs:166-172`).
   Toute la suite de tests repose sur ce chemin pour son setup :
   `Project::run_env` scrubbe tous les `MX_*`
   (`tests/common/mod.rs:23-42`, appliqué en `:141-143`) puis spawn le worker
   « lead » comme orchestrateur ; sous un runner sans tty, c'est le cas
   `None` (§1.1 d) qui fait passer chaque test.

---

## 2. Options pour le cas no-tty / setsid (caller irrésolu)

Cas visé par DEC-01 uniquement : §1.1 (c) indistinguable de (a)/(d) — process
sans nom résolu (tty détaché ou absent, env nettoyée). « Verbes mutantes »
ci-dessous = ceux qui écrivent ou font agir : spawn, spawn-team, restore,
approve/deny, restart, kill, prune, `status` en écriture, send/message,
broadcast, `objective write`, init/install, `mcp install`, master, back/open
(la liste exacte est à geler dans SPEC-02 ; le canal `submit-result` et
`report_feedback` restent ouverts dans les trois options —
`src/commands/policy.rs:85-91`, `docs/agent-tools.md:392-400`).

### Option A — Fail-closed sur les mutations non résolues

Règle : caller irrésolu → lectures tolérées en terminal plain, **mutations
refusées** (« identité irrésoluble ») en CLI ; côté MCP, `Server::new` sans
identité → policy vide (seul `report_feedback` subsiste), `--self` déjà refusé.
C'est la branche « refus explicite » d'ID-04 (`CORRECTION-PLAN.md:176-178`).

- **Gain** : ferme l'échappée en un shell — `setsid env -i mx worker …` ou
  `script -qec` lancé depuis un pane par un agent prompt-injected ne donne
  plus `all()`. Le worker doit passer par une falsification overt
  (éditer son record, usurper un nom via le fallback env, manipuler tmux),
  hors surface mx.
- **Limite structurelle** : contre un process hostile du même uid, A reste un
  garde-fou, pas une sandbox. Il peut éditer `.mx/workers/*.json` directement
  (`REVIEW.md:69-71`), poser `MX_AGENT=<nom riche>` en no-tty (le fallback
  `identity.rs:153` fait confiance à l'env quand il n'y a pas de tty — A ne
  ferme ce trou que si l'on supprime aussi le fallback env, ce qui casse
  §1.7-2), ou créer son propre pane tmux. Bloquer vraiment = uid séparé
  (`REVIEW.md:73-74`).
- **Coût certain** : casse l'orchestrateur légitime sans credential positif —
  terminal plain (tty présent mais aucun pane worker : même `None`),
  scripts/CI/ssh sans tty, `mx mcp` standalone, et le setup de toute la suite
  de tests (§1.7-3). A exige donc d'**inventer un signal orchestrateur
  positif** (fichier, env, config) pour distinguer (a)/(d) de (c) — signal
  qu'un même-uid peut aussi présenter. Effort réel : bien au-delà du `[S]`
  de la décision ; c'est un spike SPEC-02 + migration des surfaces.
- **ID-01..04** : ID-04 = A. ID-01/02/03 restent nécessaires tels quels
  (bugs du caller résolu, indépendants de A).

### Option B — Advisory documenté (statu quo assumé, docs seulement)

Règle : irrésolu = orchestrateur, comme aujourd'hui ; on écrit le trust model
honnêtement et on ne change pas le comportement no-tty.

- **Gain** : zéro casse (§1.7-1/2/3 tous préservés), zéro coût de migration ;
  cohérent avec le fait qu'un worker a de toute façon un shell du même uid —
  `--mx-tools` borne un agent bienveillant, il ne confine pas un processus.
- **Coût** : l'échappée `setsid`/`script` + env nettoyée donne silencieusement
  `all()` côté MCP sans `--self` et aucun gate côté CLI, y compris spawn,
  kill, status-write, objective-write. Une prompt-injection n'a qu'à dicter
  cette commande à l'agent dans son pane. Et si B sert d'excuse pour ne pas
  faire ID-03, la promesse `docs/agent-tools.md:418-419` (record supprimé)
  reste fausse alors que ce cas, lui, est **distinguable** (§3).
- **ID-01..04** : ID-04 = une mention dans les docs (+ éventuellement rien
  d'autre). ID-01..03 restent des correctifs séparés, recommandés dans tous
  les cas ; B pur peut les inclure sans changer sa règle no-tty.

### Option C — Hybride : fail-closed où l'identité est résoluble, bruyant où elle ne l'est pas

Règle proposée pour SPEC-02 (noms libres, aligné `CORRECTION-PLAN.md:101-106`) :

1. `Worker(pane)` : policy du record (existant), parent de spawn = ce caller
   (ID-01/02 : `spawn.rs:159` et `spawn.rs:412-426` cessent de dériver le
   parent du seul env ; `all()` hérité seulement pour l'orchestrateur résolu).
2. `PaneWithoutRecord` : tty du process = tty d'un pane tmux, mais aucun
   record pour la session → **sentinel policy vide** en CLI comme en MCP
   (seuls `submit-result`/`report_feedback` passent). Jamais orchestrateur.
   C'est ID-03, et c'est fail-closed parce que la preuve est positive :
   le process roule sur un pane mx.
3. `WorkerEnv` (no-tty + `MX_AGENT`/`MX_WORKER` nommant un record) :
   policy du record nommé, comme aujourd'hui (`identity.rs:153`,
   `mcp/policy.rs:23` pour un nom inconnu → vide). Préserve §1.7-2
   (`tests/mcp.rs:21`). Résidu accepté et documenté : en no-tty, ce nom est
   forgeable par le même uid — mais un nom restreint forgé reste restreint,
   et forger un nom riche est déjà l'échappée record-env.
4. `Unresolved` (aucun tty rattaché à un pane, aucun env) : équivalence
   orchestrateur conservée (lectures + mutations), **mais jamais silencieuse** :
   warning visible + ligne de log sur chaque mutation CLI
   (`log::warning` écrit déjà stderr + journal projet, `src/log.rs:111-115`)
   nommant le verbe et le motif (« identité non résolue — traité comme
   orchestrateur ») ; `Server::new` irrésolu → warning de démarrage au log,
   policy `all()` conservée pour le standalone légitime, `--self` toujours
   refusé (`src/mcp/mod.rs:114-117`). Répond à « jamais `all()` silencieux »
   d'ID-04 (`CORRECTION-PLAN.md:177`).

- **Gain** : corrige les bugs sans hostile (ID-01/02 lignée, ID-03
  record-supprimé — le seul cas où l'échappée ne demande même pas de se
  détacher), préserve §1.7-1/2/3 sans nouveau credential, et rend l'échappée
  setsid **auditable** : le détachement du tty est exactement le geste que
  le warning marque, chez un orchestrateur scripté comme chez un worker
  en fuite — un opérateur qui reviewe `mx log` voit la mutation sans identité.
- **Coût / résidu assumé** : une mutation setsid délibérée réussit encore
  (bruyamment). Même uid : édition du record, nom env forgé en no-tty,
  création de pty restent possibles (`REVIEW.md:69-74`). C ne prétend pas
  le contraire — c'est le paragraphe §4 qui le dit.
- **Réversibilité** : le futur enum SPEC-02 est le prérequis commun à A et C.
  Si l'humain choisit A plus tard, il suffit de brancher le refus sur la
  branche `Unresolved` de C (plus le credential orchestrateur) — C ne
  ferme aucune porte, A oui : il casse l'automatisation tant que le
  credential n'existe pas.

### Conséquences comparées ID-01..04

| Tâche | A fail-closed | B advisory pur | C hybride (reco §3) |
|---|---|---|---|
| ID-01 parent single depuis le pane (`spawn.rs:159`) | à faire (caller résolu inchangé) | à faire | à faire |
| ID-02 parent team (`spawn.rs:412-426`) | à faire | à faire | à faire |
| ID-03 pane sans record → sentinel (`identity.rs:175,193`, `commands/policy.rs:77-84`) | oui, inclus dans A | optionnel dans B ; sinon réécrire `agent-tools.md:418-419` pour admettre l'échappée | oui, cœur de C (preuve positive) |
| ID-04 setsid/env nettoyé | mutations refusées ; credential orchestrateur à inventer ; setup tests (§1.7-3) à migrer | inchangé, documenté ; `all()` MCP reste silencieux | mutations permises + warning/log ; test `setsid` + env cleared épingle warning (pas le refus) |

---

## 3. Recommandation (à ratifier, pas à appliquer d'office)

**Recommandation : Option C.**

Arguments, dans l'ordre :

1. **Le distinguable doit être fail-closed, l'indistinguable ne peut pas
   l'être gratuitement.** Un pane mx sans record (§1.1-b) et un parent de
   spawn faux (§1.4) sont des bugs même sans adversaire : ils se corrigent
   sans casser aucun cas légitime vérifié (§1.7). À l'inverse, un caller
   irrésolu (§1.1-c) est bit-à-bit identique à l'orchestrateur légitime
   (§1.1-a/d) : A ne peut pas les séparer sans credential positif nouveau,
   et tout credential lisible par le même uid ne sépare rien face à un
   hostile — il ne fait qu'ajouter une friction puis casser scripts, CI,
   terminal plain et le harnais de tests. Le rapport coût/gain de A est
   donc mauvais **pour l'adversaire qu'il vise**, tout en étant certain
   pour l'utilisateur légitime.
2. **Le modèle de menace réel a déjà une frontière ailleurs.** Un worker
   mx a un shell, un checkout et des fichiers écrits sous le même uid :
   `--mx-tools` ne l'a jamais confiné hors de `mx` (il peut éditer son
   record, `REVIEW.md:69-71`). La valeur de la policy est de borner
   l'agent bienveillant + les accidents et prompt-injections ordinaires —
   exactement ce que C renforce (lignée §1.4, record supprimé §1.1-b,
   `--self` déjà recoupé §1.3) sans prétendre confiner un processus hostile.
3. **B pur laisse le silence.** Le seul repro de REVIEW est une décroissance
   silencieuse du tty ; la réponse proportionnée, sans rupture, est de
   rendre cette décroissance visible (warning + log), pas de la nier
   (B) ni de payer un credential (A). Un audit trail qui crie à chaque
   mutation sans identité vaut mieux, en exploitation, qu'un refus global
   que les scripts contourneront par un env forgé de toute façon.
4. **C est le chemin d'upgrade vers A.** SPEC-02 (enum explicite) est de
   toute façon la première étape d'ID-01..04 ; C y branche sentinel +
   warning. Si l'humain veut A un jour (containement plus dur, credential
   orchestrateur, uid séparé), la branche `Unresolved` se durcit sans
   refonte — alors que B pur n'aurait construit ni l'enum ni le sentinel.

Ce que C n'achète pas, pour que la décision soit éclairée : un agent
prompt-injected qui lance `setsid env -i mx worker kill …` réussira le
kill, avec un warning au log. Si ce scénario précis est inacceptable pour
l'opérateur, il faut choisir A en connaissance du coût §2-A (credential +
migration), ou sortir du same-uid (uid séparé, `REVIEW.md:73-74`) — C ne
doit pas être vendu comme une fermeture de ce trou.

### 3.1 Décision demandée à l'orchestrateur (une case)

- [ ] **C — hybride** (recommandé) : ID-01/02/03 + warning ID-04 ; paragraphe §4.
- [ ] **A — fail-closed mutations** : assumer la conception d'un credential
      orchestrateur positif et la migration §1.7-3, en spike séparé avant ID-04.
- [ ] **B — advisory pur** : assumer `all()` silencieux résiduel et, si ID-03
      n'est pas fait, réécrire `docs/agent-tools.md:418-419`.

Questions subsidiaires à geler dans SPEC-02 quel que soit le choix
(recommandations du mémo entre parenthèses) : fallback env no-tty conservé ?
(oui — `tests/mcp.rs:21`) ; lectures permises pour caller irrésolu ?
(oui — terminal plain) ; warning au log seulement, ou aussi en sortie
stderr CLI ? (les deux, via `log::warning`, `src/log.rs:111-115`) ;
liste exacte des verbes « mutantes » (§2) à figer avant ID-04 (oui).

Inconnues non vérifiées dans ce mémo (à ne pas confondre avec les faits §1) :
repro dynamique setsid/`script` non re-exécuté (cité de `REVIEW.md:64-67`) ;
marche d'ancêtres `/proc` (retrouver le pane ancêtre après `setsid`) non
évaluée — piste future possible, contournable par double-fork, hors DEC-01 ;
comportement d'un harness qui mettrait volontairement ses enfants MCP en
`setsid` sans env ni tty : aucun cas de ce type n'a été trouvé dans les
sources lues, et s'il existe, A le casserait et C le loguerait.

---

## 4. Paragraphe trust-model prêt à coller dans `docs/agent-tools.md`

À coller **en remplacement** de la section `### Trust model` actuelle
(`docs/agent-tools.md:408-419`), après implémentation de C (ID-03 rend la
phrase « pane without a record » vraie ; sans C validée, adapter la dernière
phrase selon la case cochée en §3.1). Rédigé en anglais comme le document cible.

> ### Trust model
>
> The policy is stored in the worker's record under `.mx/workers/`, and the
> record is the host-side authority for a resolved worker. The MCP server
> reads it at connection setup instead of `MX_TOOLS`, so unsetting the
> environment does not widen the policy of a worker the pane can name. The
> CLI gate and `mx mcp` resolve the caller by their controlling tty against
> the tmux panes (never by a `TMUX_PANE` the caller exports; `MX_AGENT` /
> `MX_WORKER` are consulted only for a process with no controlling tty).
> A worker that cannot write its own record reports through its own status
> channel (`.mx/status/<stem>.status`), which carries a status report only;
> the host merges it into the record. A process running on a tmux pane but
> with no record (`PaneWithoutRecord`) is restricted to no tools — only the
> completion channel (`mx worker submit-result`, own record only) and
> `report_feedback` stay open — until it is killed.
>
> This is a guardrail, not a sandbox, against a hostile process running as
> the same uid. Such a process can edit its own record, forge an env name on
> a no-tty fallback, create a pty, or detach from its tty (`setsid`,
> `script`), and a process with no resolvable identity — a plain terminal,
> a script or CI job without a tty, or a worker that detached from its pane
> — is indistinguishable from the orchestrator and is treated as one, with
> every mutation logged as identity-unresolved. `--mx-tools` therefore
> shapes a well-behaved agent and stops prompt-injected or accidental misuse
> from inside the pane; confining a hostile same-uid worker would need a
> boundary outside the process (a separate uid), which mx does not provide.

(Variante si A est choisi : remplacer « is treated as one, with every
mutation logged… » par « is refused every mutating verb (reads, the
completion channel and `report_feedback` stay open) » — et §1.7-3 devient
le chantier credential à documenter ici avant tout collage.)

---

## Annexe — vérification de cette tâche

- Worktree créé depuis le checkout principal, exactement :
  `git worktree add -b fix/dec-trust-model ../mx-dec01 main`
  (sortie vérifiée : `HEAD is now at 84e9b23`, `git worktree list` montre
  `../mx-dec01 84e9b23 [fix/dec-trust-model]` ; `CORRECTION-PLAN.md` absent
  du worktree, comme attendu pour un fichier non commité).
- Aucun code modifié : seul `docs/correction-dec01-memo.md` est ajouté
  (vérifié par `git status --short` / `git diff` dans le worktree, § résultats
  du submit-result). Aucune installation globale, aucun sous-worker spawn,
  checkout principal jamais édité (lectures + création du worktree seulement).
- Aucune commande `forge` lancée : livrable docs-only, et le jeton forge
  séquentiel est détenu par l'orchestrateur (suite complète réservée à
  w0-base01) ; les affirmations §1 sont des lectures de code dans ce worktree,
  pas des résultats d'exécution. Le repro dynamique REVIEW (`REVIEW.md:64-67`)
  est cité, pas re-joué.
