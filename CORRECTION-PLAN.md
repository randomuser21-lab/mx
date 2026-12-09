# Plan de correction mx — exécution par flotte d'agents en parallèle

> Source : revue des 20 workers unharnessed (`project-review-20`, base `84e9b23`),
> synthèse dans `/tmp/review20-synthesis.md`, résumés bruts `/tmp/review20_summaries.json`,
> et `REVIEW.md` (revue précédente, items 1-3 déjà corrigés — ne pas les rouvrir).
> Ce plan ne corrige rien lui-même : il ordonne le travail pour une flotte.

- **Taille indicative** : ~65 tâches, 5 vagues, 6-10 workers par vague, 1 intégrateur.
- **Légende effort** : S < ½ j · M 1-2 j · L 3-5 j · XL = spike exploratoire timeboxé.
- **Légende sévérité** : reprise des reviewers (P1 = contournement/bloquant, P2 = défaut confirmé, P3 = robustesse/UX).

---

## 0. Mode d'emploi de la flotte (à appliquer avant toute vague)

### 0.1 Rôles
| Rôle | Responsabilité | Nbr |
|---|---|---|
| Orchestrateur | Découpe en vagues, spawn, `wait_workers`, collecte inbox, arbitre les conflits, tient le jeton forge | 1 |
| Intégrateur | Seul à merger dans la branche d'intégration, seul propriétaire de `tests/common/mod.rs` et des fichiers mutex partagés, seul à lancer la suite complète | 1 |
| Worker d'implémentation | 1 tâche = 1 worktree = 1 branche `fix/<slug>` ; code + tests ciblés ; `submit-result` en fin de tâche | 6-10 / vague |

Harness/modèle conseillés pour les workers d'implémentation : ceux de la flotte disponible
(ex. `unharnessed` + `meta/muse-ember-1.1:free`), l'intégrateur de préférence sur un modèle plus fort.

### 0.2 Règles non négociables (rappel AGENTS.md / dev-workflow.md)
1. **Un worktree par tâche**, créé depuis `main` : `git worktree add -b fix/<slug> ../mx-<slug> main`.
   Jamais d'édition dans le checkout principal, jamais deux workers sur le même worktree.
2. **Jamais d'installation globale** depuis un worktree (`mx install …`, copie vers `~/.local/bin` interdits).
   Tester avec `./target/debug/mx` du worktree.
3. **Un seul `forge` à la fois sur toute la machine** : jeton détenu par l'orchestrateur.
   Commande type des workers : `nice -n 10 ionice -c 2 -n 7 forge test --fast -p mx --test <suite> <filtre> 2>&1 | tail -40`.
   Interdits : `forge clean`, `--release`/`--profile dist` sans demande explicite, override de
   `RUSTFLAGS`/`CARGO_BUILD_JOBS`/`RUSTC_WRAPPER`/`RUSTUP_TOOLCHAIN`.
4. Itérer avec `forge check`, jamais `forge build` à chaque édition ; suite complète réservée aux gates d'intégration (0.4).
5. Un worker ne spawn pas de sous-workers sauf demande explicite de l'orchestrateur ; il rend son résultat
   par `mx worker submit-result --summary … --files …` (voir template §9).
6. Fichiers hors périmètre de la tâche = intouchables. Si le fix exige un fichier mutex d'une autre vague :
   arrêter, `submit-result --blocked`, l'orchestrateur re-séquence.
7. Avant de finir : `git diff` + `git status --short` propres dans le worktree (pas de `target/`, `.mx/`, chemins absolus, records de probe).

### 0.3 Groupes mutex (un seul owner à la fois dans une vague)
| Groupe | Fichiers | Owner type |
|---|---|---|
| M-IDENT | `src/worker/identity.rs`, `src/commands/policy.rs`, `src/commands/spawn.rs`, `src/mcp/mod.rs`, `src/mcp/policy.rs`, `src/worker/mod.rs` | w-identity |
| M-LIFE | `src/worker/{status,restart,approve,kill,session,spawn,refresh,wait}.rs`, `src/commands/lifecycle.rs` | w-lifecycle |
| M-REG | `src/registry/{store,record_io,write,snapshot,status,tree,lock}.rs` | w-registry |
| M-DASH | `src/dashboard/{mod,refresh,actions,draw}.rs`, `src/master.rs` | w-dashboard |
| M-TERM | `src/term/**`, `src/tui/**` | w-term |
| M-CLI | `src/commands/mod.rs` + parseurs `src/commands/*.rs`, `src/cli/*.rs` | w-cli |
| M-TEST | `tests/common/mod.rs` | intégrateur uniquement |
| M-DOC | `src/help/**`, `docs/**`, `README.md` | w-docs (vague finale) |

### 0.4 Gates
- **Gate tâche** (worker) : tests ciblés de la suite touchée verts + `forge check` propre.
- **Gate vague** (intégrateur, sur branche d'intégration) : `forge test --fast` complet vert,
  puis `forge clippy -p mx --all-targets` vert. Aucune vague suivante tant que le gate est rouge.
- **Gate final** : INT-02/03 (§8) + `mx doctor` du binaire local.

### 0.5 Ordre de merge conseillé dans chaque vague
S collectifs d'abord (`gitignore`, `display_safe`, dates) → fondations (primitives/interfaces)
→ consommateurs. En cas de conflit hors mutex : l'intégrateur tranche, le worker dont la branche
est la plus petite rebase.

---

## Phase 0 — Décisions et baseline (séquentielle, avant toute vague d'implémentation)

#### DEC-01 — Trust model same-uid : documenter ou durcir `[P1-décision][S][r13,r09]`
- Loc : `docs/agent-tools.md` (Trust model), `docs/architecture.md`, `REVIEW.md` (section Medium identity-by-absence).
- Fait : trancher explicitement — la frontière pane/record est un garde-fou anti prompt-injection/erreur,
  pas une sandbox face à un process hostile du même uid (il peut éditer son record). Décider ce qui reste
  **fail-closed malgré tout** : lignée de spawn et transitions d'état (cf. ID-01..04, LC-01) sont des bugs
  même sous trust model advisory ; l'accès no-tty/setsid aux verbes mutantes se règle ici (fail-closed vs documenté).
- Dépend : décision humaine. Bloque ID-04 et DOC-02, pas le reste.

#### BASE-01 — Baseline verte au commit de départ `[S]`
- Fait : intégrateur seul — `git worktree list`, `forge build`, `./target/debug/mx doctor`,
  `forge test --fast` complet sur `main` (noter le nombre de tests), `forge clippy -p mx --all-targets`.
  Consigner les chiffres en tête de la branche d'intégration. (Le `bench-kilo-proxy/` untracked est préexistant : l'ignorer partout.)

#### BASE-02 — Repro avant fix `[S][r09,r05]`
- Loc : `tests/policy.rs`, `tests/lifecycle.rs` (à venir), `/tmp` pour les probes ad hoc.
- Fait : convertir en tests rouges d'abord — repros dynamiques r09 (lignée CLI env-dépouillée,
  record supprimé, spawn-team `MX_PARENT`) et re-dérivation de la probe tmux r05 `@mx_return`
  (artefact `/tmp/r05-tmux-review.md` perdu : re-prober sur tmux 3.8 avant TM-01).
- Dépend : BASE-01. Ces tests deviennent les critères d'acceptation d'ID-01..03, LC-02, TM-01.

#### SPEC-01 — Table de transitions d'état (contrat gelé) `[M][r03,r19]`
- Loc : nouveau doc de travail (futur `docs/` ou commentaire `src/worker/status.rs` + `src/registry/status.rs`), `src/worker/identity.rs:64-70`.
- Fait : énumérer `pending, running, waiting, done, error, paused, denied, killed` (+ `exited` synthétique)
  et, pour chaque paire (source → cible) et chaque chemin d'écriture (`set_status`, canal status, refresh,
  restore, restart, approve/deny, prune/kill), l'autorisation. Règle cible : terminaux absorbants
  (`killed/denied` définitivement ; `done/error/paused` ne revivent que par restart explicite) ;
  `pending` ne sort que par approve/deny/sweep. Geler la signature de l'helper partagé (ex. `can_transition(from,to,via)`)
  que LC-01/RG-03 implémenteront — c'est ce gel qui rend LC et REG parallélisables.
- Dépend : DEC-01 (lecture). Owner : intégrateur + 1 worker. Bloque LC-01, LC-02, RG-03.

#### SPEC-02 — Contrat de résolution d'identité (gelé) `[M][r09,r20,r13]`
- Loc : `src/worker/identity.rs:146-208`, `src/commands/policy.rs`, doc dans `docs/agent-tools.md`.
- Fait : remplacer le `Option<String>` implicite par un contrat explicite, ex. enum
  `Caller::{Worker(name), Orchestrator, PaneWithoutRecord, NoTty}` (nom libre) avec, pour chaque cas :
  policy appliquée en CLI et en MCP, parent attribué au spawn (single + team), comportement des verbes mutantes vs lectures.
  Règle cible : le parent d'un spawn CLI/team vient du **caller résolu par le pane**, jamais de l'env seul ;
  l'env (`MX_AGENT/MX_WORKER`) ne sert qu'au fallback no-tty documenté DEC-01. Geler avant ID-01..03.
- Dépend : DEC-01, BASE-02. Owner : intégrateur + w-identity. Bloque ID-01..04, CF-04.

---

## Phase 1 — Fondations de test (débloque la preuve pour tout le reste)

#### TST-01 — Fake tmux crédible `[P1-couverture][L][r11,r19]` — owner : intégrateur (M-TEST), sous-vague 1a seul
- Loc : `tests/common/mod.rs:61-119`, `src/tmux/{run,capture,send,session}.rs`.
- Fait : (a) carte `pane_tty` par session dans l'état du fake (aujourd'hui tty unique partagé,
  `mod.rs:95`) ; (b) log argv structuré (pas `echo $@` lossy) et état par socket (pas partagé, `mod.rs:119`) ;
  (c) knobs d'échec par verbe via env : capture plain/alt, send-keys, paste-buffer, load-buffer,
  set-option/configure, respawn, list-panes (erreur générique, `dead=1` en sweep `-a`, colonnes tronquées) —
  aujourd'hui le `*) exit 0` (`mod.rs:108-113`) et `capture-pane` toujours 0 rendent inatteignables
  `tmux/send.rs:86-128` et `tmux/session.rs:119-133,395-423` ; (d) ne plus être aveugle aux appels
  au serveur par défaut (`mod.rs:61` vs commentaire `:228` ; base prod `src/tmux/mod.rs:69-75`).
- Tests : suites existantes inchangées vertes après migration (gate vague).
- Dépend : BASE-01. Parallelisable avec : tout sauf TST-03 et les tests qui consomment les knobs.

#### TST-02 — Tests de matrice manquants `[P2][M×3][r19]` — 3 workers, fichiers disjoints
- TST-02a scanner records : `src/registry/tests_record.rs` + `record_io.rs:80-301` — tronqué, trailing,
  name/session absents, clés dupliquées (first-wins), `mx_tools` en string/number/object ⇒ record ignoré +
  policy deny, clé inconnue profonde (>64) ⇒ skip sans crash, `created` invalide ⇒ sémantique pinnée.
- TST-02b refresh : `tests/lifecycle.rs` — pane mort en sweep ⇒ `exited` ; record `exited` + pane vivant ⇒ `waiting` ;
  chaque terminal + session absente ⇒ inchangé sous refresh ; send sur `paused/error` vivant ne ressuscite pas.
- TST-02c approve/deny : sidecar absent après approve/deny, restauré après approve échoué ;
  deny d'un non-pending refusé ; sweep fallback sans sidecar ; sidecar malformé ; `wait` sur denied termine prompt, sur pending se débloque à l'approbation mid-wait.
- Dépend : TST-01 (knobs) pour 02b/02c ; 02a indépendant. À écrire avant les fixes RG-05/LC-05 pour servir d'acceptance.

#### TST-03 — Identité sous vrai pty `[P1-couverture][M][r19]` — après TST-01 + SPEC-02
- Loc : `tests/policy.rs` (pty :621-646 étendu), `src/worker/identity.rs:146-208`, `src/mcp/mod.rs:105-117`.
- Fait : tty enfant + `MX_AGENT=lead` ⇒ résout enfant, action lead-only refusée ; tty présent non matché +
  `MX_AGENT` ⇒ env ignoré (sémantique `None` pinnée) ; mismatch `--self` MCP sous pty réel refusé.

#### TST-04 — Smoke tmux réel opt-in `[M][r11]`
- Loc : nouveaux `tests/real_tmux.rs` gated par env (ignoré par défaut), CI job séparé non-bloquant au départ.
- Fait : socket `-L` unique, harness `cat`/`false`, spawn→capture→kill réels ; couvre le choix de capture
  plain-vs-alt quand les deux sont non vides (`src/tmux/capture.rs:15-26`, cf. TM-02).

---

## Phase 2 — Identité et policy (P1, groupe M-IDENT, un owner séquentiel)

> Ordre interne obligatoire : ID-01 → ID-02 → ID-03 (même owner, mêmes fichiers).
> ID-05/06/07 peuvent partir en parallèle chez d'autres workers si leurs fichiers sont libres.

#### ID-01 — Parent du spawn single dérivé du pane `[P1-confirmed][M][r09,r20]`
- Loc : `src/commands/spawn.rs:159` (`parent: None`), `src/worker/identity.rs:239-251` (`infer_parent`), `src/worker/mod.rs:51-57` (`inherited_tools`).
- Fait : résoudre le caller via SPEC-02 **avant** construction du `SpawnRequest` ; passer `Some(parent_résolu)`
  (chaîne vide explicite = racine « orchestrateur résolu », distinguée de « inconnu ») ;
  `inherited_tools` : parent vide ⇒ `all()` uniquement si l'appelant est l'orchestrateur résolu,
  sinon erreur ou policy vide selon SPEC-02. L'env ne doit plus décider seul du parent quand un pane est résolu.
- Tests : repro BASE-02 (worker restreint, env `MX_AGENT`/`MX_WORKER` unset, identité pane trouvée ⇒
  petit-enfant `parent=<worker>`, `mx_tools` hérité restreint) dans `tests/policy.rs` ; cas légitime Codex/MCP inchangé.
- Dépend : SPEC-02, BASE-02, TST-03 (preuve). Parallelisable avec : vague 1 (RG/IN/BLD…), pas avec ID-02/03.

#### ID-02 — Parent du spawn-team idem `[P1-confirmed][S][r09,r20]`
- Loc : `src/commands/spawn.rs:412-422`, `src/worker/team.rs:247` ; référence correcte : chemin MCP `src/mcp/tools.rs:114-121`.
- Fait : même résolution que ID-01 pour les membres (aujourd'hui `MX_PARENT` de l'appelant ⇒ membres rattachés au grand-parent) ;
  un membre demandant `mx_tools=all` sous un lead restreint est refusé comme en single.
- Tests : repro team de BASE-02 (lead honnête + membre `all` ⇒ refus / parent=lead).

#### ID-03 — Record supprimé / pane sans record : sentinel restreint `[P1-confirmed][M][r09,r13]`
- Loc : `src/worker/identity.rs:175,193,202-208` (`worker_for_session` exige le record), `src/commands/policy.rs:77-84`,
  `src/mcp/mod.rs:78-80`, `src/mcp/policy.rs:13-15` ; contredit le commentaire `commands/policy.rs:33-36` (à rendre vrai).
- Fait : un tty qui matche un pane mais aucun record ⇒ sentinel « restreint à rien » (policy vide), jamais
  `None`/orchestrateur — en CLI comme en MCP (`policy_for` : agent inconnu non-vide ⇒ vide ; jamais `all()` par absence).
- Tests : unlink du record entre deux appels ⇒ `list` refusé des deux côtés (repro r09) ; test unitaire `caller_identity`.

#### ID-04 — Sans tty (setsid/env nettoyé) : appliquer DEC-01 `[P1][M][r13]`
- Loc : `src/worker/identity.rs:146-154`, `src/commands/policy.rs:77-79`, `src/mcp/mod.rs:78,114-117` (référence : `with_identity` refuse déjà `None`).
- Fait : selon DEC-01 — soit les verbes mutantes exigent une identité résolue (refus explicite « identité irrésoluble »),
  soit documenter le comportement + avertissement dans la sortie ; jamais `ToolPolicy::all()` silencieux pour un caller non résolu côté MCP.
- Dépend : DEC-01, ID-03 (même contrat). Tests : `setsid` + env cleared ⇒ refus documenté (ou succès seulement si DEC-01 l'assume).

#### ID-05 — Gate du formulaire spawn du dashboard `[P2][S][r09]`
- Loc : `src/tui/keys.rs:320` (parse seul), `src/dashboard/actions.rs` (spawn), parité avec la gate CLI `commands/spawn.rs:21-26`.
- Fait : appliquer la même enforcement avant lancement, ou documenter « opérateur seul » dans le TUI + `docs/agent-tools.md` (décision DEC-01).
- Dépend : SPEC-02. Parallelisable avec ID-06/07.

#### ID-06 — Classifications forgeables par l'env `[P2][M][r01]`
- Loc : `src/commands/policy.rs:12,103` + `src/policy/tool_for_command.rs:39-42` (`MX_PARENT` décide `message_parent` vs `message_worker` pour `send`),
  `src/commands/status.rs:92-96` (`MX_AGENT/MX_WORKER`) vs gate self-only `policy.rs:119-124`.
- Fait : utiliser le record du caller **déjà chargé** par pane pour classer la commande ; le shorthand status écrit pour le caller résolu pane, pas pour l'env.
  Un worker restreint ne peut plus forger la classe de sa cible `send` ni le statut d'un autre worker.
- Tests : `tests/policy.rs` — env spoofé (`MX_PARENT`=racine) sans effet sur la classification.

#### ID-07 — MCP : arguments inconnus rejetés + `list_models` borné `[P3][S][r09]`
- Loc : `src/mcp/schema.rs:61+` (`additionalProperties:false` non appliqué), `src/mcp/mod.rs` (fetch par clé connue),
  `src/commands/models.rs:187-190`, `src/mcp/io.rs:20-26` (set bloquant sans `list_models`).
- Fait : rejeter toute clé hors schéma (un typo `mx_tool` ne doit plus élargir en silence) ; `list_models` avec timeout + thread dédié comme les autres appels bloquants.
- Tests : `src/mcp/tests.rs` (aujourd'hui superset seulement, :128-231) + modèle qui hang ⇒ timeout.

---

## Phase 3 — Cycle de vie des workers (P1/P2, groupe M-LIFE)

#### LC-01 — Table de transitions appliquée partout `[P1-confirmed][M][r03]`
- Loc : `src/worker/status.rs:9-32` (`set_status` sans garde source), `src/registry/status.rs:145-148,228-254` (merge canal),
  contraste existant `src/worker/status.rs:143-151` (`send_as` settled).
- Fait : appliquer SPEC-01 via un helper unique aux écritures directe **et** canal : terminaux absorbants,
  `killed` ne peut pas être cible ni source, `pending` ⇒ approve/deny/sweep uniquement, revival uniquement par restart/respawn explicite.
- Tests : `killed/denied/done/error/paused → running` refusés par `mx worker status` **et** par écriture canal ;
  `done → running` via restart toujours permis. (Couvre aussi la suspicion P3 de r19 : trancher et pinner.)

#### LC-02 — Restore/restart ne lancent jamais un `pending` (ni un `denied`) `[P1-confirmed][M][r03]`
- Loc : `src/worker/restart.rs:37-98` (aucun gate), `:197` (`pending:false` au respawn), `:240-252` (restore),
  `src/worker/identity.rs:64-66`, `src/dashboard/mod.rs:186-207` (auto-restore avant refresh/sweep).
- Fait : restore saute/report `pending` (et sweep d'abord si deadline dépassée) ; `restart_with` refuse `pending/denied`
  avant tout kill ; l'ordre dashboard devient sweep → restore ou restore filtré.
- Tests : pending + session absente ⇒ restore ne crée aucune session tmux ; restart d'un denied ⇒ refus sans kill.
  Dépend : SPEC-01, LC-01. Parallelisable avec : RG-03 (fichier status différent, même contrat SPEC-01).

#### LC-03 — Restart : préflight complet avant le kill `[P2-confirmed][L][r03,r15]`
- Loc : `src/worker/restart.rs:24-25` (doc « failure leaves live harness » fausse), `:48-85` (validation partielle puis kill),
  échecs tardifs `src/worker/spawn.rs:162-192,249-264`, restore d'erreur `:99-106,222-227`.
- Fait : exécuter avant le kill tout ce qui peut échouer ensuite — setup MCP, `spawn_plan`/collision, construction de commande,
  validation modèle/policy/dir déjà présente ; soit le record **et** le process survivent à l'échec, soit la doc/statut dit l'inverse.
- Tests : échec post-kill simulé (knob TST-01 respawn/configure) ⇒ ancien harness toujours vivant ; étendre `tests/lifecycle.rs:834-848` (aujourd'hui bogus CLI seulement).

#### LC-04 — Primitives save/remove conditionnelles à l'identité `[P2][L][r04,r14]` — owner w-registry, consommateurs M-LIFE en vague suivante
- Loc : `src/registry/store.rs:34-44` (doc : hazard RMW laissé aux callers), `:65-80` (pattern correct de `update()`),
  `src/worker/approve.rs:47-56`, `src/worker/session.rs:27-28`, `src/worker/restart.rs:222-227`.
- Fait : ajouter `save_if_absent` / `save_if_identity(created,session)` / `remove_if_identity` (compare full-record
  comme `restart.rs:129`) ; migrer les 3 sites unlocked ; écrire les records legacy/renommés à leur chemin réel (voir RG-04).
- Tests : respawn concurrent dans le gap lock-drop ⇒ ni overwrite ni delete du nouveau record (`tests_record.rs`).

#### LC-05 — `wait` conscient des approbations `[P2-confirmed][M][r03]`
- Loc : `src/worker/wait.rs:115` (`cfg=None` ⇒ pas de sweep), `:49-53` (`refresh.rs` sweep conditionnel), `:163-180,268-329` (rapport trompeur « finished:none pending:none » avec `statuses:name=pending`).
- Fait : passer cfg/sweep dans wait ou rapporter les pending en section dédiée tant qu'ils attendent décision/deadline ;
  ne jamais déclarer fini un worker en attente d'approbation.
- Tests : wait sur pending ⇒ blocage jusqu'à approve/deny/timeout puis rapport exact. Dépend : TST-02c. Code de sortie : CLI-04.

#### LC-06 — Prune honnête et revalidée `[P1/P2][M][r01,r14]`
- Loc : `src/commands/lifecycle.rs:282-351`, `src/worker/kill.rs:91-160` (cascade subtree `:124-148`).
- Fait : re-lister/revalider sous verrou au moment du kill (snapshot périmé aujourd'hui : descendant créé après snapshot
  orpheliné, worker restarté hors `done` quand même pruné) ; décider le sort des descendants vivants d'un parent pruné
  (exclure + le dire, au lieu de cascade silencieuse) ; `--dry-run` liste les noms **réellement** affectés ;
  les compteurs rapportent les suppressions réelles.
- Tests : dry-run sur arbre done→running ⇒ descendant absent de la liste et toujours vivant après run réel sans `--yes` (cf. CLI-05 pour `--yes`).

#### LC-07 — Borne d'incarnation de l'outbox `[P2-confirmed][M][r03]`
- Loc : `src/inbox/path.rs:13-49` (chemin par dir+nom), `src/inbox/cursor.rs:172-175` (défaut offset 0),
  `src/worker/kill.rs:143-148` (`--forget` ne touche pas l'OUTBOX).
- Fait : au forget et/ou au spawn même nom/même dir, tronquer/archiver l'ancien outbox ou seed le curseur à EOF ;
  politique explicite pour les fichiers `sandbox/` visibles utilisateur.
- Tests : submit → forget → respawn même nom/dir ⇒ inbox vide (pas de replay du prédécesseur).

#### LC-08 — Nettoyage kill : erreurs propagées, self-guard, sidecars `[P2/P3][M][r03,r15,r20]`
- Loc : `src/worker/kill.rs:104-118,126,143-160`, `src/worker/spawn.rs:140-148` (sidecar deadline écrit avant save, jamais nettoyé par kill),
  `src/worker/approve.rs:48,84,94-111` (nettoyage existant, à factoriser), `src/registry/status.rs:155-161` (canal orphelin).
- Fait : propager l'erreur du record corrompu **avant** remove (aujourd'hui `Ok` avec session orpheline) ;
  appliquer `check_self_kill` aussi au chemin missing-record/forget-dérivé ; clear du sidecar deadline sur tous les chemins kill
  et rollback si le save pending échoue ensuite ; purger le canal status à l'oubli.
- Tests : forget sur record corrompu ⇒ erreur + session toujours là (pas de `Ok` menteur) ; sidecar absent après kill.

#### LC-09 — Rollbacks sans `let _` silencieux `[P2/P3][S][r15]`
- Loc : `src/worker/session.rs:28,46`, `restart.rs:104,226`, `approve.rs:54-55,98-111`.
- Fait : helper « rollback + erreur combinée » (erreur primaire jamais masquée, échec de rollback loggé via `log::warning`) ;
  propager `set_approval_deadline`.
- Dépend : LC-04 (les restores deviennent conditionnels). Parallelisable avec LC-05.

#### LC-10 — Fichiers MCP par worker : purge à l'oubli `[P3][M][r07]` — après LC-08
- Loc : `src/worker/spawn.rs:162-193` (consomme `args` mais pas `files` de `src/mcpconfig/setup.rs:4-7`),
  profils `~/.codex/mx-<slug>.config.toml` (`builtins/codex.rs:162-196`), json claude `.mx/mcp/` (`builtins/claude.rs:49-83`),
  précédent propre : dirs OMP purgés `kill.rs:154`.
- Fait : cleanup ownership-aware au kill/forget (supprimer uniquement les fichiers créés pour ce worker,
  jamais le wiring projet/global partagé) ; rollback des fichiers en cas d'échec `spawn_plan` après `setup_mcp`.
- Tests : spawn échoué après setup ⇒ aucun fichier résiduel du worker ; wiring projet intact.

---

## Phase 4 — Registry : schéma, lectures, canal de statut (groupe M-REG)

#### RG-01 — Version de schéma + champs inconnus préservés `[P2][L][r04]` — **avant tout nouvel ajout de champ**
- Loc : `src/registry/record_io.rs:148` (skip inconnus), `src/registry/write.rs:42-68` (set fermé connu).
- Fait : émettre un `version` ; à la réécriture, préserver les paires inconnues brutes **ou** refuser de réécrire
  un record de version > connue / à clés inconnues (choix à geler en SPEC-01 bis par l'intégrateur) —
  un downgrade ne doit plus supprimer silencieusement un futur champ restrictif (ex. futur deny-list type `mx_tools`).
- Tests : round-trip downgrade (record avec champ inconnu réécrit par un vieux chemin ⇒ champ survit ou refus explicite).

#### RG-02 — Lecture de record sur fd `O_NOFOLLOW` `[P2][S][r04,r14,r19]` — quick win, parallèle dès vague 1
- Loc : `src/registry/record_io.rs:63-70` (check metadata puis `read_to_string` qui re-résout le chemin) ;
  modèle à copier : `src/registry/status.rs:123-138` (`O_NOFOLLOW` + read borné sur le même fd).
- Fait : ouvrir une fois `O_NOFOLLOW`, `fstat` le fd, lire via `take(1MiB+1)` ; même traitement pour tout futur lecteur de fichier hostilé.
- Tests : symlink swappé entre check et read ⇒ refusé/borné (`tests/master.rs:144` étendu).

#### RG-03 — Canal de statut : consommer par rename `[P2][M][r03,r04,r14]`
- Loc : `src/registry/status.rs:45-50` (truncate in-place sans lock), `:130-151,214-260` (merge : read puis unlink sans revalidation).
- Fait : écriture canal via temp+rename ; consommation par rename vers un nom de staging unique,
  suppression uniquement du fichier exactement parsé (inode/contenu revérifiés) — un rapport écrit entre read et unlink n'est plus perdu
  (aujourd'hui un `done` perdu laisse wait/dashboard bloqués sur `running`).
- Dépend : SPEC-01/LC-01 (vocabulaire) pour la partie merge ; le protocole fichier est indépendant.
- Tests : écrivain concurrent pendant le merge ⇒ rapport conservé ; rapport invalide ⇒ loggé une fois, pas de retry silencieux infini (cf. r15).

#### RG-04 — Ordre de liste déterministe `[P3][S][r04]`
- Loc : `src/registry/snapshot.rs:353-411` (« no ordering » assumé), `src/registry/tree.rs`.
- Fait : ordre défini (racines et siblings triés `created,name,session`) ou tri à la présentation ; le dashboard long ne doit
  pas être le seul endroit stable. Inclure l'écriture au chemin réel des records legacy/renommés (sinon fork canonique + résurrection, `store.rs:42` vs `status.rs:183-200`).

#### RG-05 — Défauts qui masquent la corruption + warn-once `[P3][S][r04]`
- Loc : `src/registry/record_io.rs:155-166` (seuls name+session requis ; `created` défaut `now` ⇒ `update()` ne matche jamais),
  `src/registry/snapshot.rs:293-305` (warning répété toutes les 2 s, log qui grossit).
- Fait : exiger `created/updated/harness/status` hors formes legacy connues (ou warning au défaut d'identité) ;
  warn-once par (path, stamp), re-warn si le stamp change. Tests : TST-02a.

#### RG-06 — Memo/lock : durcissements `[Info/P3][S][r04,r14]`
- Loc : `src/registry/snapshot.rs:16-32,101-103` (stamp mtime+len, clé sans root), `src/registry/lock.rs:47-55,131-156,218-221`.
- Fait : ajouter inode (+hash root) au stamp/clé memo ; lier `RegistryLock` à son thread (`!Send` ou assert `ThreadId` — aujourd'hui un drop cross-thread fuit la profondeur et désactive le flock en silence) ;
  lock non-unix : échouer bruyamment plutôt que no-op silencieux ; re-sweep des temps orphelins périodique et dans `agents/` legacy.

---

## Phase 5 — Dashboard et terminal (groupes M-DASH / M-TERM ; DB-01..05 d'abord, DB-06 isolé ensuite)

#### DB-01 — Protocole de drain du refresh : ne plus perdre d'outcome `[P2-confirmed][M][r02]`
- Loc : `src/dashboard/refresh.rs:226-252,315-330` (boucle `while try_recv`, puis **second** `matches!(try_recv)` qui consomme et jette un `Ok(Outcome)` arrivé entre-temps ⇒ `refreshing=true` à jamais, single-flight `maybe_request` ne renvoie plus rien) ; race jumelle helper `:208-214`.
- Fait : une seule boucle qui traite `Empty/Disconnected/Ok` sans consommer pour tester ; retirer le drain post-send du helper (ou le rendre sans perte) ; watchdog : si `refreshing` dépasse borne, relancer un pass et logger.
- Tests : injection d'outcome entre les deux lectures (test unitaire du drain) ; passe suivante toujours demandée après perte simulée.

#### DB-02 — Thread de refresh mort ⇒ respawn `[P2-confirmed][S][r02]`
- Loc : `refresh.rs:154,230-240,325-330` (branche disconnected : clear `refreshing`, mais `send` échoue pour toujours, avalé/reset ; seul spawn à `mod.rs:57`).
- Fait : sur `Disconnected`, respawn le thread (une fois, cooldown) ou état « refresh mort » visible ; ne plus afficher une liste silencieusement figée jusqu'au restart de mx.
- Tests : tuer le thread ⇒ liste rafraîchie reprend sans restart du dashboard.

#### DB-03 — Tête de résultat persistante entre passes `[P2][S][r02]`
- Loc : `refresh.rs:189-198` (lit seulement les outbox « grew this pass »), `:298` (remplacement wholesale) vs `src/tui/mod.rs:70-72`, rendu `src/tui/paint/rows.rs:292`.
- Fait : retenir/merger la dernière tête par worker vivant au lieu de la perdre à la passe suivante.

#### DB-04 — Toast : deadline sans spin `[P2][S][r02]`
- Loc : `src/dashboard/draw.rs:34-40` (expire `now > until+4`) vs `:104-110` (wait saturé à 0 à l'égalité ⇒ poll sauté, `term/mod.rs:170-176` boucle).
- Fait : aligner `>=` et deadline `Instant` sous-seconde ; jamais d'attente nulle en boucle active.

#### DB-05 — Quit effectif en plein batch `[P2][S][r02]`
- Loc : `src/dashboard/mod.rs:83-92` (toutes les touches d'un read dispatchées, pas de break après `q`/Ctrl-C/switch-client quit ; des touches suivantes peuvent encore attacher/spawner).
- Fait : `break` après quit + vider le parser d'entrée. Test : batch `[q, x]` ⇒ aucune action après `q`.

#### DB-06 — Actions lifecycle hors thread UI `[P2][L][r02]` — **tâche isolée, vague dédiée, dernier de M-DASH**
- Loc : `src/dashboard/actions.rs:113,138-139,174-204,215-228,240-244,261,279-285` (spawn = `worker/session.rs:158-187` avec sleeps ; restart/kill/delete/status inline ; OpenLog read ; Input = 1 tmux send par caractère).
- Fait : job asynchrone + état « busy » + complétion par le canal de refresh (réutiliser DB-01) ; l'UI ne bloque jamais sur tmux/registry ; Input coalescé par ligne/rafale.
- Tests : spawn lent (fake tmux ralenti) ⇒ touches toujours traitées pendant l'action ; échec d'action visible en toast.
- Dépend : DB-01/02 (canal fiable). Risque élevé : à merger **seul** dans sa vague, gate complète obligatoire.

#### DB-07 — Dirty/cache : prédicat honnête + invalidation `[P3][M][r02]`
- Loc : `refresh.rs:266-271,314` (prédicat `name/status/updated` seul ⇒ backoff 10/30 s à tort ; dirty forcé ⇒ recompose complète) ;
  `actions.rs:138,174,204,228,279` (remplacements inline sans `rebuild_tree_cache`, seulement `mod.rs:232,refresh.rs:295` ; validité cache = longueur seule `tui/paint/rows.rs:336-344`, `tui/tree.rs:115-125`).
- Fait : prédicat incluant feed/activity/results/task ; `rebuild_tree_cache` (ou invalidation par génération) après chaque remplacement inline ; sélection par identité, pas par index.

#### DB-08 — Mode master : parité resize/refresh/signaux `[P3][M][r02]`
- Loc : `src/master.rs:306-397` (pas de clear au resize ⇒ queues périmées ; snapshot jamais re-scanné sauf touche `r` malgré recompose 500 ms ; Ctrl-C ignoré).
- Fait : clear plein écran au resize (comme `dashboard/draw.rs:12-29`), re-scan périodique ou à la demande visible, Ctrl-C = quit propre.

#### DB-09 — Ouvertures de fichiers hostiles du refresh `[P2][S][r14]`
- Loc : `src/dashboard/refresh.rs:55-73` (metadata check puis `File::open` sans `O_NOFOLLOW`/`O_NONBLOCK` : un outbox swappé en FIFO bloque le thread ; seul un panic est détecté `:316-330`).
- Fait : même patron que RG-02 (`O_NOFOLLOW` + `fstat` + non-blocking ou timeout sur open) ; le drain doit détecter un thread bloqué, pas seulement mort (watchdog DB-01).

#### TUI-01 — Restauration terminal sur signaux et panics `[P2][M][r08,r02-suspicion]`
- Loc : absence confirmée de tout handler (`set_hook`/`SIGWINCH`/`SIGINT` absents de `src/`) ; restauration normale `src/term/mod.rs:202-209` + `dashboard/mod.rs:99` ;
  en profil dist `panic=abort` (`Cargo.toml:44`) le `Drop` ne tourne pas ⇒ raw/alt-screen/curseur caché/bracketed-paste figés.
- Fait : panic hook + handlers SIGINT/SIGTERM/SIGHUP restaurant le termios/screen sauvegardés puis re-raise/exit ; chemin unwind inchangé.
- Tests : `kill -TERM` sur dashboard en pty ⇒ termios restauré (test pty ou fake term) ; revue manuelle décrite dans le submit.

#### TUI-02 — Clipping des lignes d'arbres profonds `[P3][S][r08]`
- Loc : `src/tui/paint/mod.rs:308-311` (`Line::append` sans clip), `rows.rs:267,275-277` (append du statut même à `room=0`) ;
  débordement dès profondeur ≥14 à 48 cols (préfixe `7+3*depth`, cap 32 `tree.rs:46`). Tests actuels : profondeur 0 seulement (`layout.rs:91-184`).
- Fait : clipper `append` à `self.width` ou réserver le statut avant les guides. Test : chaîne profonde 48×12.

#### TUI-03 — Paste et séquences coupées `[P3][M][r08]`
- Loc : `src/term/key.rs:96-99,142-172,223-243` (paste consommé sans émettre d'event ⇒ coller dans form/filter/typing ne fait rien ;
  ESC+char en mode typing devient Esc+char ⇒ Alt-q/x/d agit sur le dashboard ; read finissant en ESC solitaire mal parsé ;
  SS3 `ESC O` sans abandon « one-read » comme CSI).
- Fait : event Paste routé selon le mode ; garde one-read SS3 ; timeout ESC court ou abandon documenté.

#### TUI-04 — Resize et fallbacks de taille `[Info/P3][S][r08]`
- Loc : `src/dashboard/draw.rs:12-29,89-110` (poll par tick, attente ≤1 s ⇒ resize peint tardivement), `src/term/mod.rs:111-115` (non-Linux : `wait_readable` toujours true ⇒ spin), `:185` (`COLUMNS/LINES`=0 accepté malgré la doc),
  EOF/HUP tty sans sortie de boucle (`term/mod.rs:170-176`, `sys.rs:92-106` POLLIN seul — suspicion).
- Fait : handler SIGWINCH qui réveille la boucle **ou** doc explicite du cap 1 s ; refuser 0 dans le fallback ; détecter EOF/HUP et sortir proprement. Décision par plateforme dans le submit.

---

## Phase 6 — Inbox, log, util, tmux (dossiers disjoints, fort parallélisme)

#### IN-01 — Curseur : la génération prime sur la monotonie `[P2-confirmed][M][r10]` — **le bug données/reports le plus net après les P1**
- Loc : `src/inbox/read.rs:130-138` (reset à 0 si offset > taille) défait par `src/inbox/cursor.rs:250-251` (`existing.max(cursor)` : l'offset persisté reste > taille pour toujours ⇒ replays à chaque lecture, jusqu'à ce que le fichier repousse) ;
  rotations concernées `src/inbox/append.rs:113-122`, `src/messages/append.rs:80`. Test actuel `inbox/tests.rs:122-144` ne vérifie que la 1ʳᵉ lecture post-troncature.
- Fait : quand une troncature/rotation est détectée, passer un reset explicite de génération (bypass du max monotone) ou stocker taille/mtime/génération dans le curseur.
- Tests : **deuxième** lecture après troncature et après `rotate_past` ⇒ pas de doublons, unread se vide.

#### IN-02 — Sémantique de livraison : nommer l'at-least-once `[P3][S][r10]`
- Loc : `src/inbox/read.rs:76-94,270-276` (scan sans lock, save avant retour ⇒ fenêtre de perte si tué entre save et affichage ;
  consommateurs concurrents reçoivent les mêmes lignes), doc honnête `inbox/mod.rs:8-15` mais test `concurrent_reads_do_not_double_deliver` (`tests.rs:352-376`) qui sérialise et affirme exactly-once.
- Fait : soit renommer/redocumenter (fenêtre de perte assumée, test renommé en conséquence), soit protocole ack-après-livraison ; dans tous les cas le test doit affirmer ce que le code garantit.
- Dépend : IN-01 (même fichier curseur/read — même owner séquentiel).

#### IN-03 — Écritures append/atomiques durcies `[P3][M][r10,r13]`
- Loc : `src/inbox/append.rs:54-93` (checks symlink puis open sans `O_NOFOLLOW`/`create_new`, `writeln!` sans fsync ⇒ ligne de résultat perdue sur power loss après `submit-result` « succès »),
  `src/util/fs.rs:38,45` (`create(true).truncate(true)`, id 24 bits `src/util/id.rs:31` ⇒ symlink pré-planté suivi).
- Fait : `O_NOFOLLOW`/`openat` (ou `create_new` + retry), fsync fichier (+dir à la création) pour les lignes de résultat, un seul `write_all` ; `atomic_write` en `create_new` + id élargi (64 bits + compteur).
- Tests : symlink swappé en course dans son propre sandbox ⇒ append refusé/tronqué nulle part ailleurs ; mode 0600 préservé (existant `util/tests.rs:339-347`).

#### IN-04 — `load_cursor` borné `[P3][S][r10]`
- Loc : `src/inbox/cursor.rs:173` (`read_to_string` sans cap type/taille — curseur énorme/remplacé ⇒ OOM à chaque lecture) ; modèles : records 1 MiB, canal 4 MiB (`read.rs:20`).
- Fait : fichier régulier vérifié + cap 64 KiB, fallback warning+défaut. Test : curseur > cap ⇒ lecture dégradée propre, pas d'OOM.

#### LOG-01 — `mx log` voit le fichier tourné `[P3][S][r10]`
- Loc : `src/log.rs:186-199` (rotation vers `.1`) vs `:217-245` + `src/commands/logcmd.rs:50` (lecture du seul fichier courant ⇒ « vide » juste après rotation) ; `:179-181` (erreur lock avalée, append unlocked ⇒ race de rotation rouverte).
- Fait : `read_tail` fusionne `.1` + courant (ou affiche le chemin `.1` en hint) ; échec lock remonté en warning, jamais d'append silencieux déverrouillé.
- Tests : rotation forcée ⇒ `mx log` montre la queue des deux fichiers.

#### LOG-02 — History : redacter les argv libres `[P3][M][r10,r17]`
- Loc : `src/main.rs:82` (`args.join(' ')` complet — task/brief/messages, tout secret en argv — vers `~/.mx/history.log`, `src/log.rs:130-161`, tronqué 2000 c.) ;
  warnings sans ligne `cmd=` (`log.rs:81-84` vs erreurs).
- Fait : logger nom de commande + noms d'options (+ hash/longueur pour les valeurs libres `--task/--feedback/message`) ;
  ajouter `cmd=` aux warnings aussi. Arbitrage audit vs fuite à écrire dans le submit (HISTORY_HELP donne l'exemple à mettre à jour, vague DOC).

#### UT-01 — Dates RFC3339 calendaires `[P3][S][r10]`
- Loc : `src/util/time.rs:30-33,101-109` (jour 1..31 seul ; 2023-02-31 roule en mars ⇒ filtres `--before` décalés).
- Fait : validation jours-par-mois + bissextile. Tests table : 29/02/2024 ok, 29/02/2023 et 31/04 refusés.

#### UT-02 — Largeurs unicode : marks combinants `[P3-suspicion][M][r10,r08]`
- Loc : `src/util/width.rs:20-29,181-210` (zero-width limité 0300-036F/FE00-FE0F/200B-D ; continuations limitées ⇒ marks 20D0/1DC0/signes indiens comptés largeur 1, coupe base+mark possible) ;
  tests `util/tests.rs:157-239` comparent à une référence qui implémente les mêmes tables (ne peut pas détecter la divergence terminal).
- Fait : élargir les plages Mn/Me ou documenter la divergence acceptée ; tests contre des attentes type wcwidth (fixtures figées), pas contre la même table.

#### UT-03 — Contrôles bidi strippés `[P3-suspicion][S][r10,r13]`
- Loc : `src/util/sanitize.rs:80`, `src/util/width.rs:353` (seuls les Cc tombent ; U+202A-202E/U+2066-2069 Cf passent ⇒ spoof visuel par réordonnancement, pas d'évasion d'échappement).
- Fait : stripper les bidi controls dans les **deux** implémentations du filtre (ou factoriser le filtre — risque de drift noté en code) ; étendre `tests/sanitize.rs`.
- Parallelisable avec UT-01/02 (fichiers distincts, même dossier : un seul worker util séquentiel pour éviter les conflits).

#### TM-01 — Injection `run-shell` via `@mx_return` `[P2-probé][M][r05]`
- Loc : à re-dériver en BASE-02 (valeur d'option tmux interpolée dans un `run-shell`) ; validation `return_key` côté config
  (`src/config/mod.rs:312-337` zone), consommateurs `src/tmux/session.rs`.
- Fait : échapper/quoting de toute valeur injectée dans un contexte shell tmux, ou allowlist stricte (`return_key=';'` doit être refusé ou traité comme littéral sûr, cf. TM-03) ;
  le nom d'orchestrateur ne doit jamais porter de syntaxe shell.
- Tests : probe de BASE-02 verte (pas d'exécution), + smoke réel TST-04 si disponible.

#### TM-02 — Sémantique d'erreur de `capture()` `[P3][S][r19-suspicion,r11]`
- Loc : `src/tmux/capture.rs:15-34` (statut ignoré ; échec du probe alt jette une capture plain déjà bonne ? — suspicion r19 à trancher) ;
  commentaire `tests/capture.rs:5-8` contredit le code (plain préféré sauf vide).
- Fait : décider et coder — contenu plain non vide prime, erreur seulement si les deux échouent (propager la 1ʳᵉ erreur) ; aligner le commentaire de test.
- Tests : les deux non vides différents ⇒ plain ; plain ok + alt ko ⇒ plain ; les deux ko ⇒ erreur.

#### TM-03 — Échecs de transport visibles + fallback `;` `[P3][M][r05,r15]`
- Loc : bool helpers `src/tmux/session.rs:8-12` (`has_session`/`sessions`), `src/commands/mod.rs:76`, `src/commands/logcmd.rs:50` (`named_in/log` avalent les erreurs) ;
  fallback littéral `;` cassé `src/tmux/session.rs:395-423` (`configure_session`).
- Fait : variantes `Result` pour les helpers de probe là où l'erreur change la décision (kill/restart/listing) ; corriger le fallback `;`
  (un orchestrateur nommé exactement `;` via TOML quoté est le cas d'école) ; garder les booléens seulement là où « erreur = absent » est la sémantique voulue et commentée.
- Tests : knobs TST-01 (serveur mort vs session absente distingués dans les appelants critiques).

---

## Phase 7 — Config, harnesses, CLI, sécurité d'affichage (après Phase 2 pour les fichiers M-IDENT)

#### CF-01 — Localisation du config projet : une seule vérité `[P1-doc/code][L][r06]` — décision + implémentation
- Loc : `src/util/paths.rs:69-99` (défaut global sauf `MX_STATE_MODE=local`, tests forcés local `tests/common/mod.rs:144`),
  `src/config/mod.rs:188-192` ; docs/help contraires : `docs/architecture.md:341-346`, `src/help/commands.rs:110,179`,
  `src/config/brief.rs:136`, `src/worker/restart.rs:58,149`, marqueur racine `src/cli/resolve_root.rs:41-43`.
- Fait : décider la source de vérité (charger `<root>/.mx/config.toml` comme couche projet **ou** assumer le global partout).
  Dans tous les cas : aligner code+docs+help+messages+brief, avertir quand un `<root>/.mx/config.toml` existe mais est ignoré en mode global,
  `mx init`/`mx config`/`doctor` disent le vrai chemin (déjà partiellement fait `commands/install.rs:152-228`).
- Tests : intégration en mode **global** (non-`local`) — quasi aucun test actuel ne couvre le défaut livré.

#### CF-02 — `harness_binary` unique et cohérent avec spawn `[P2][M][r06]`
- Loc : spawn = commande expansée comme **un** exécutable quoté (`src/config/build.rs:78-80`, vars réelles `worker/spawn.rs:207-210`) ;
  doctor = `first_token` non expansé (`src/commands/doctor.rs:84-85,99-101`, `util/shell.rs:28-34`) ⇒ `/opt/My Tools/agent` et `{home}/bin/agent` faux-négatifs,
  `claude --foo` faux-positif ;
  helper existant mais vars vides (`src/commands/install.rs:124-149`, seul usage mcp install `:76-80`) ; hint `spawn_support.rs:19-23`.
- Fait : une fonction partagée — expansion avec les vraies `Vars` de spawn, chaîne entière = l'exécutable — utilisée par
  doctor/config/mcp-install/spawn-hint. Tests : chemin avec espaces, `{home}`, commande avec args embarqués.

#### CF-03 — Doublons TOML : rejeter ou assumer `[P3][S][r06]`
- Loc : `src/config/parse.rs:53-72,157-225` (sections/clés répétées ⇒ last-wins silencieux, diverge de TOML annoncé `architecture.md:75`).
- Fait : rejeter doublons de clés/sections avec n° de ligne (préféré) ou documenter last-wins explicitement ; harmoniser le lenient superset
  (`value.rs:13-15` bare strings acceptées, junk après header ignoré `:53-58` vs rejet après quote `:37-39`).
- Tests : `config::` parse — doublon `[general]`, clé répétée, junk après header.

#### CF-04 — Lookup TUI : ne plus avaler un config cassé `[P3][S][r06]` — après ID-03 (M-IDENT)
- Loc : `src/worker/identity.rs:265-268` (`Config::load(root).unwrap_or_default()` ⇒ `orchestrator_session` configuré perdu en silence ; caller `dashboard/mod.rs:208`).
- Fait : dernier config valide connu ou warning loggé (et visible) — jamais un défaut muet en pleine session dashboard.

#### CF-05 — Placeholders validés tôt `[Info/P3][S][r06]`
- Loc : `src/config/build.rs:25-44` (inconnus laissés littéraux ⇒ typo `{hom}` échoue tard au spawn), `src/config/mod.rs:262-337,377-379`
  (`objective_text` dans `Vars` mais jamais expansé — utilisé directement par `brief.rs:158-169`), `session_prefix=''` reset silencieux `:312-315`.
- Fait : valider les noms de placeholders à la normalize (allowlist `architecture.md:307-311`, comme `{model}` déjà fait `:276-283`) ;
  supporter `{objective_text}` ou le retirer de `Vars` ; `session_prefix` vide ⇒ erreur/warning explicite.

#### HA-01 — OpenCode reçoit le brief `[P2-confirmed][L][r07]` — commencer par un spike
- HA-01a (spike XL) : quelle surface OpenCode livre un texte par-worker au lancement (prompt/config/AGENTS.md par worker) ?
  Timebox : si aucun canal propre, écrire le brief dans le fichier d'instructions du worker au spawn.
- HA-01b : implémenter — Loc : `src/harness/builtins/opencode.rs:32-36` (`brief_args=[]`, commentaire faux : spawn n'écrit jamais cet AGENTS.md ;
  seul l'install l'écrit via `mcpconfig/install.rs:25`), `opencode.rs:69` (setup écrit seulement `.opencode/opencode.json`), contrat `config/brief.rs:176-178`.
- Tests : matrice « chaque harness builtin reçoit le brief » (7 builtins + fallback custom) — le seul harness sans brief devient testé.
- Dépend : aucun code ; le spike décide la forme. Parallelisable dès vague 1 comme spike.

#### HA-02 — `doctor` d'accord avec `mcp install` sur le wiring `[P3][S][r07]`
- Loc : opencode doctor `opencode.rs:58-66` (`<root>/opencode.json`) vs install `opencode.rs:69,188` (`<root>/.opencode/opencode.json`) ;
  omp doctor `.omp/extensions/…` (`omp.rs:49-54`) vs install-all `.mx/omp/…` (`omp.rs:111-119`) ; `doctor.rs:122` promet l'accord.
- Fait : doctor accepte les deux emplacements opencode ; install-all omp utilise la sémantique `install()`. Tests doctor par harness installé/non installé.

#### HA-03 — `wiring_path=None` ne doit pas mentir `[P3][S][r07]`
- Loc : définition `builtins/mod.rs:65-67` ; contre-exemples `claude.rs:41,88` (`.mcp.json` projet persistant), `codex.rs:47,110` (`~/.codex/config.toml` global) — doctor affiche « n/a » (`doctor.rs:136-139`), un chemin mx périmé global passe inaperçu.
- Fait : donner un vrai `wiring_path` (codex scope global) ou resserrer la définition + diagnostic du chemin mx global. Test : doctor signale un binaire mx absent dans le config codex.

#### HA-04 — Codex install : ne pas écraser `developer_instructions` global en silence `[P3][S][r07]`
- Loc : `src/harness/builtins/codex.rs:132,249,284,292` (rewrite du config **global** substitue le prompt_note, sans backup/warning ; le spawn a déjà son override `-c` scopé `:31`).
- Fait : backup horodaté + warning, ou note scopée au seul override par-worker. Test : config existant ⇒ instructions préservées ou backup créé.

#### HA-05 — Hygiène install/timeout/identité des builtins `[P3/Info][S-M][r07]`
- `.gitignore` : ajouter `/opencode.json` (cible install avec chemin absolu `current_exe`, `mcpconfig/common.rs:9-11` ; les autres cibles sont ignorées/sentinel — quick win vague 1).
- Timeouts : entrée install claude `timeout_ms=None` (`claude.rs:102`) et entrée unharnessed sans champ (`unharnessed.rs:131-140`) vs `TOOL_TIMEOUT_SEC=130` ailleurs — expliciter ou documenter les défauts harness (suspicion, pas défaut confirmé).
- Identité : pi/freepi sans `--socket` en argv (`pi.rs:117-119`, mitigé par l'env toujours exporté `spawn_support.rs:244`) et omp `MX_TOOLS` env sans fallback (`tools/mx-omp.ts:87-106`, leak d'enregistrement seulement, appels refusés côté serveur) — documenter ou aligner ; dates de fraîcheur des extensions natives.
- `from_name` alias heuristic (`builtins/mod.rs:122-148`) : un custom `pi-tools` hérite le driver strict pi — documenter en sharp-edges (DOC-02), ne pas changer sans décision.

#### CLI-01 — `ArgCursor` partagé, migration par groupes `[P2-maint][L][r18,r17]` — le helper d'abord, puis 3 sous-vagues
- Loc : ~20 boucles `while`-i manuelles (`src/commands/spawn.rs` ×4 :40,205,249,318…), 28 messages « needs a value » ;
  incohérences de détection de flags (`any()` scans `list.rs:15`, `logcmd.rs:42-43`, `lifecycle.rs:250,253` vs parse in-loop).
- Fait : petit helper dans `commands/mod.rs` (fetch valeur, erreur option inconnue avec `display_safe`, positions payload/free-tail préservées — sémantique pinnée par `commands/mod.rs:171`) ;
  migrer par famille en sous-vagues séparées : (a) spawn, (b) capture/log/list/status, (c) objective/feedback/lock/channel. Chaque sous-vague = 1 worker, merge = gate de tests de la famille.
- Dépend : rien pour (a) ; (b)/(c) après le merge de (a). Ne pas mélanger avec CLI-02/03/05 dans le même worker (mêmes fichiers, une tâche à la fois).

#### CLI-02 — Parseurs stricts + aide inconnue `[P2][M][r17,r12]`
- `objective list/show/rm` : aujourd'hui seul le 1ᵉʳ arg compte (`objective.rs:20-21,89-92,170-176` — `objective rm a b` supprime `a` en silence) ⇒ rejeter positionnels/options inattendus avec usage.
- `mx log` : positionnels avalés par `_ => {}` (`logcmd.rs:39`), `--json`+`--path` ⇒ `--path` gagne en silence ⇒ strict idem.
- Aide sur chemin inconnu : `mx help typo` et `mx worker typo --help` rendent l'aide générale en exit 0 (`dispatch.rs:39-42,72-75`, `help/mod.rs:127-130,198-207`) ⇒ erreur stderr + suggestion (did-you-mean), exit 1 ; vue générale seulement pour le préfixe nu.
- Commandes-groupe nues unifiées : `worker`→list 0, `objective/feedback`→help 0, `lock`→erreur 1 ⇒ choisir help+0 partout.

#### CLI-03 — `--root/--socket` partout où ils sont sûrs + `--flag=value` `[P2/P3][M][r17]`
- Loc : `src/cli/globals.rs:14-34,65,79,85,126-127`, `dispatch.rs:80-95`.
- Fait : ajouter objective/log/feedback/lock/history/models aux listes SAFE post-commande (strip partout sauf queues libres send/spawn/broadcast) ;
  documenter les positions acceptées + `-C` dans l'index (`help/mod.rs:83-86` les liste sans règle alors que `objective show --root X` slugifie `--root` comme nom) ;
  parser partagé `--flag=value` pour les flags valeur (aujourd'hui exact-match spawn/capture/log, `-n` caché et polysémique) — ou documenter/désactiver les shorts cachés.

#### CLI-04 — Codes de sortie publiés et cohérents `[P2][M][r17,r12]`
- Loc : `worker wait` toujours 0 (`commands/lifecycle.rs:148-160`) ; divergences broadcast (1 si rien livré) vs spawn-team (1 si échec partiel) vs `submit-result --fail` ⇒ 0 ;
  `doctor` one-liner sans sémantique d'exit (`help/commands.rs:125-126`, doublon stderr `main.rs:96-97`).
- Fait : wait ⇒ 1 (code distinct si pertinent) sur timeout/incomplet + champ `--json` ; table des exit codes dans l'index d'aide et chaque sous-help concernée ; aligner ou justifier chaque cas.
- Dépend : LC-05 (wait pending).

#### CLI-05 — Verbes à risque resserrés `[P2/P3][M][r17,r12]`
- `prune` : `--dry-run` par défaut ou `--yes` obligatoire pour l'exécution réelle, « irréversible » dans l'index (après LC-06 ; aucun prompt interactif — inadapté aux agents).
- `lock acquire` : exiger `--ttl` ou `-- CMD` en non-TTY (aujourd'hui boucle 3600 s, `lock.rs:129-135`) ; token JSON sur stderr (stdout pollué avant CMD) ; mapping d'exit d'un CMD tué par signal documenté.
- Divers confirmés r12 : `feedback --limit 0` accepté malgré « positive integer » ⇒ rejeter ; `--stdin` écrase `--feedback` en silence ⇒ expliciter ; message `status` invalide liste `killed` comme utilisable (`worker/status.rs:9-15`) ⇒ corriger ; erreurs harness inconnu listent les désactivés (`spawn_support.rs:67-71`) ⇒ filtrer enabled ; `mx models` exit 0 silencieux sur liste vide/fallback statique ⇒ signaler.

#### DOC-01 — Dérive help/docs `[P2/P3][M][r12]` — vague finale, owner unique M-DOC
- Aliases non documentés à publier ou retirer : `submit/submit_result/--error/--ok=/--fail=/--artifact=`, `feedback submit/ls/--message`, `lock ls`, variantes de durées.
- `spawn-team` CLI : clés top-level harness/budget et cap 12 absents de l'aide (`help/spawn.rs:79-94,125-126` vs `worker/team.rs:227,320,328`) ; budgets invalides et clés inconnues ignorés en silence (`team.rs:106-115`) ⇒ rejeter avec erreur ; exit code du cas d'échec partiel documenté.
- `broadcast` : `--objective` préféré à `--parent` en silence (`channel.rs:413-414`) alors que MCP les déclare mutuellement exclusifs (`mcp/messaging.rs:160-161`) ; alias `-O` absent (`channel.rs:381`) ⇒ parité + erreur explicite.

#### DOC-02 — `sharp-edges.md` + trust model resynchronisés `[P3][S][r20]` — après DEC-01
- Bullets périmés : preview disparu (`dashboard/actions.rs:70`, `tmux/session.rs:211-212` commentaire dangling), `pane_activity` construit jamais lu (`worker/refresh.rs:140-163`, `tui/mod.rs:48`) ⇒ supprimer ou revivre ; exemple slug `agent` faux ⇒ `worker` (`util/slug.rs:20`) ; « neuf fichiers provider » non énumérable ⇒ énumérer ou retirer ; mesure badge ~13 ms marquée non reproduite.
- `feedback list/path` : lectures machine-wide non gatées (`dispatch.rs:190`, `feedback.rs:24,108`) malgré l'en-tête « human-only » ⇒ appliquer la même gate que `prune` (SEC-02) et documenter.
- Trust model DEC-01 écrit dans `docs/agent-tools.md`.

#### SEC-01 — Affichage sanitisé aux sites manqués `[P3][S][r13]` — quick wins parallélisables par fichier
- Loc : sink central garde les newlines (`main.rs:95`, `display_safe(err,true)` — forgery visuelle seulement, logs re-sanitizés `log.rs:94,142`) mais interpolations brutes : `master.rs:176-178 {arg}`, `cli/dispatch.rs:147-149 {flag}`, `commands/feedback.rs:97,102-104,141-143 {value,other}`, harness names `commands/models.rs:74-77` (atteignable via clé TOML quotée avec `\n`, `config/value.rs:61`) ;
  **vrai ESC possible** : stdout feedback brut `commands/feedback.rs:76-79,137,243,256` (`file.display()`, source env `feedback/mod.rs:52-62`) alors que le JSON est correct (`json_string`) et l'entry display sanitisée (`feedback/display.rs:15-26`).
- Fait : `display_safe` sur tous les `Err`/interpolations et les chemins feedback stdout ; étendre les motifs de `tests/sanitize.rs:254,315` aux sites master/dispatch/models/feedback. 2 workers parallèles (fichiers disjoints) possibles.

---

## Phase 8 — Build et CI (1 worker, indépendant du code Rust — démarrable vague 1)

#### BLD-01 — Zéro-dépendance réellement interdit `[P2][S][r16]`
- Loc : `deny.toml:3-35` (une dép crates.io permissive exacte **passe** le texte actuel malgré le commentaire `:3-5`), `Cargo.toml:1-45` (aucune clé deps aujourd'hui), CI `:42-77` (`--offline` implicite seulement).
- Fait : gate CI explicite — `Cargo.lock` = exactement 1 package — et/ou ban cargo-deny testé ; `--locked` partout où supporté.
- Tests : job CI rouge sur fixture avec une dép ajoutée (à prouver en inversant localement).

#### BLD-02 — CI épinglée `[P2][S][r16]`
- Loc : `.github/workflows/ci.yml:16-77` (actions par tag mutable `checkout@v4`, `install-action@v2` ; nextest/deny « latest » exécutés non épinglés ; pas de `permissions:`, pas de `persist-credentials:false`, `ubuntu-latest` flottant, pas de timeouts).
- Fait : SHA complets pour les actions, versions épinglées des outils, `permissions: contents: read`, `timeout-minutes` par job, runner épinglé.

#### BLD-03 — Version reproductible `[P2/P3][M][r16]`
- Loc : `build.rs:25-44` (count+hash+`.dirty` depuis `git status --porcelain` — les untracked comptent), checkout CI sans `fetch-depth` (`ci.yml:28,38,52,69`, shallow ⇒ count différent du local 723 observé) ; watch index absent du code malgré le commentaire (`build.rs:33-37` vs `:69-83`) ⇒ `.dirty` périmé après `git add`.
- Fait : `fetch-depth: 0` sur les jobs version/dist ou version = HEAD/tag seul ; honorer `SOURCE_DATE_EPOCH` ; décider le sort des untracked ; watcher sur l'index (worktree-aware) ou commentaire corrigé.

#### BLD-04 — `deny.toml` explicite + MSRV `[P3][S][r16]`
- Loc : `deny.toml:24-27` (seul `yanked=deny` ; commentaire promet « vulnerable=hard-error » sans clé), `Cargo.toml:4` (pas de `rust-version`), `rust-toolchain.toml:1-2` (channel seul).
- Fait : épeler `vulnerability/unmaintained/unsound/notice = deny` (outil épinglé via BLD-02) ; ajouter `rust-version` + `components` au toolchain après vérification 1.100.1.

#### BLD-05 — Binaire dist fumé + provenance clarifiée `[P3][M][r16]` — exécution dist seulement sur demande humaine explicite
- Loc : CI build dist (`ci.yml:45-46`) sans jamais lancer le binaire ; divergences forge-dist livré (`README.md:10-19`, `docs/dev-workflow.md:166-167`) vs cargo CI, réglages machine-locaux `~/.cargo/config.toml` (mold observé ; suspicion d'injection forge non vérifiée).
- Fait : smoke CI `target/dist/mx --version` + `doctor` ; documenter la provenance forge-vs-cargo (version/flags) ou commiter `.cargo/config` ; trancher les chemins `Err` de `join` inatteignables sous `panic=abort` (`dashboard/refresh.rs:344-348`, `mcp/mod.rs:198-199`) : les documenter morts ou changer de profil.

---

## Compléments (reliquat explicite des reviews, pour couverture exhaustive)

#### CLI-06 — `children` scopé + warnings de refresh remontés `[P3][S][r01,r15]`
- Loc : `src/commands/list.rs:140-161` (un worker `message_children`-only peut viser un parent nommé arbitraire) ;
  warnings refresh jetés `src/commands/status.rs:33`, `capture.rs:63`, `src/mcp/tools.rs:158,240`, `src/worker/team_spawn.rs:43` ;
  workers à nom préfixé `-` inatteignables via children/inbox, valeurs d'options qui avalent le token suivant (à traiter dans CLI-01).
- Fait : restreindre la cible `children` au sous-arbre du caller comme les autres canaux scopés ; logger/surfacer le warning de refresh partout (une fois par incident).

#### LOCK-01 — `mx lock` : Token Drop par slot + séquence FIFO atomique `[P2/P3][M][r14]`
- Loc : `src/lock/mod.rs:55-72` (Drop ignore `self.slot` et dépile le sommet ⇒ drop non-LIFO corrompt `HELD`, ré-acquisition qui spin pour toujours `acquire.rs:88-140`) ;
  `src/lock/tickets.rs:107-122` (chemin ticket inclut le pid ⇒ même `seq` gagne deux fois, commentaire contredit).
- Fait : Drop retire par valeur de slot ; claim de séquence atomique (mkdir) ; tests d'acquisition deux-slots en drop désordonné.
- Dépend : CLI-05 (même dossier lock, ordre libre) — owner `src/lock/**` unique dans sa vague.

#### MSG-01 — Drain messages : pertes journalisées `[P3][S][r15]`
- Loc : `src/messages/drain/mod.rs:135,146,157,180,195,199,385-386`, `src/messages/reclaim.rs:81,86` (rename-back/requeue partiels surtout non loggés) ;
  `src/registry/status.rs:78-80,138-151` (rapports invalides disparus, retries silencieux — couvert côté merge par RG-03).
- Fait : `warn_once` par cause persistante sur les chemins de perte ; jamais de perte silencieuse d'un message.

#### REF-01 — Schémas MCP générés depuis la spec typée `[P3-optionnel][L][r18]`
- Loc : `src/mcp/schema.rs:61-102` (12 littéraux JSON à la main, plus long 3357 c.), chaîne d'ajout d'outil en 7 endroits.
- Fait : générer les schémas depuis le registre typé (`registry::Json` builder) en gardant des octets identiques sous les tests de synchro existants (`mcp/tests.rs:129`, `capabilities/tests.rs:97`).
- Optionnel : à ne lancer que si une vague a un worker libre **après** CLI-01 ; sinon reporter sans regret (dette de maintenabilité, pas un défaut).

---

## Phase 9 — Intégration finale et clôture de flotte (intégrateur + 1 worker repro)

#### INT-01 — Train de merge `[M]`
- Ordre conseillé : TST-01 → RG-01/RG-02 → IN-01 → ID-01..04 → LC-01/02 → LC-04 (+migrations) → LC-03/05/06/07/08/09 → DB-01..05/07/08/09 → TUI-* → TM-* → CF-* → HA-* → CLI-* (DEC-01/DOC-02 en dernier pour la doc).
- Chaque merge : branche worker rebasée sur la branche d'intégration à jour, gate de vague (§0.4) verte avant la suivante.
  Les branches `fix/<slug>` ne sont jamais mergées directement dans `main` par les workers.

#### INT-02 — Gate complète `[S]`
- Intégrateur seul : `forge test --fast` complet + `forge clippy -p mx --all-targets` sur la branche d'intégration ;
  compter les tests (référence BASE-01) et lister les suites ajoutées. Tout rouge ⇒ retour à l'owner de la tâche fautive, pas de fix « au passage » par l'intégrateur hors mutex.

#### INT-03 — Repro dynamiques rejouées `[M][r09,r05,r02]`
- Rejouer les 3 repros r09 (spawn restreint env-dépouillé, record supprimé, team `MX_PARENT`) sur le binaire de la branche d'intégration : refus attendus.
- Re-prober l'injection tmux (BASE-02/TM-01) avec le fake puis TST-04 réel si dispo.
- Scénario dashboard : outcome perdu simulé (DB-01) + thread tué (DB-02) ⇒ l'UI se remet sans restart.

#### INT-04 — Clôture et nettoyage `[S]`
- Merge de la branche d'intégration dans `main` par un humain (la flotte ne merge pas `main`, n'installe rien globalement ; install seulement depuis le checkout principal après merge, sur demande explicite).
- Nettoyage : `git worktree remove` de chaque worktree de tâche, `mx worker kill <nom> --forget` pour tout worker de flotte résiduel,
  suppression des artefacts `/tmp` de probe, `git status` final propre (hors `bench-kilo-proxy/` préexistant).
- Mettre à jour `REVIEW.md` (statut des items, comme l'addendum 2026-12-07) et ce plan (cases cochées / liens commits).

---

## 7. Carte des vagues d'exécution (qui fait quoi, en parallèle de qui)

| Vague | Workers (8-10 max) | Tâches | Condition d'entrée | Gate de sortie |
|---|---|---|---|---|
| 0 — Décider/geler | Intégrateur + w-identity (review), humain pour DEC-01 | DEC-01, BASE-01, BASE-02, SPEC-01, SPEC-02 | — | baseline notée, contrats gelés |
| 1a — Fake tmux | Intégrateur seul (M-TEST) | TST-01 | BASE-01 | suites existantes vertes sur le nouveau fake |
| 1b — Parallèle large | w-registry, w-inbox, w-util, w-tmux, w-dashboard, w-ci, w-config, w-sec | RG-01, RG-02, IN-01, UT-01..03, TM-01 (probe+fix), DB-01..05+DB-09, BLD-01..04, CF-03, HA-05 (gitignore), SEC-01, HA-01a (spike) | SPEC-01/02 gelés (pour les interfaces) | gate vague complète |
| 2 — P1 identité/lifecycle | w-identity (ID-01→02→03 séquentiel), w-lifecycle, w-registry, w-tests×2, w-term | ID-01, ID-02, ID-03 (1 owner), LC-01, LC-02, RG-03, TST-02a/b, TST-03 | TST-01, SPEC-02 | repros r09 rouges→vertes |
| 3 — Lifecycle + gros œuvre dashboard | w-lifecycle, w-registry, w-dashboard, w-term, w-inbox, w-cli | LC-04 puis LC-03, LC-05, LC-06, LC-07, LC-08, LC-09, LC-10 ; DB-06 (**seul dans son sous- créneau**), DB-07, DB-08 ; TUI-01..04 ; IN-02..04, LOG-01, LOG-02, MSG-01 ; CLI-06, LOCK-01 | LC-01, DB-01 | gate vague ; DB-06 mergé isolément |
| 4 — Config/harness/CLI | w-config, w-harness, w-cli×2 (séquentiels CLI-01a→b→c), w-identity (CF-04) | CF-01, CF-02, CF-05, CF-04 ; HA-01b, HA-02, HA-03, HA-04, HA-05 (reste) ; CLI-01a/b/c, CLI-02, CLI-03, CLI-04, CLI-05 ; SEC-02 ; RG-04, RG-05, RG-06 ; ID-04, ID-05, ID-06, ID-07 ; TM-02, TM-03 | ID-03 (M-IDENT libéré), LC-05 (CLI-04) | gate vague |
| 5 — Docs + intégration | w-docs (unique, M-DOC), intégrateur, w-repro | DOC-01, DOC-02 ; INT-01..04 ; BLD-05 (smoke dist sur demande humaine) ; REF-01 seulement si capacité reste | toutes vagues mergées | INT-02/03 verts, nettoyage fait |

Règles de lecture de la carte : deux tâches de la même vague ne partagent jamais un groupe mutex ;
une tâche « après X » démarre dans la vague ≥ celle de X + merge de X dans la branche d'intégration ;
le jeton forge peut sous-utiliser une vague (les workers codent pendant que les tests des autres tournent) — c'est voulu.

## 8. Risques et parades

| Risque | Parade |
|---|---|
| Migration du fake tmux (TST-01) casse toutes les suites d'intégration | Sous-vague 1a isolée, gate dédiée ; ne jamais la mélanger à un fix métier dans le même merge |
| Refactor identité (ID-01..03) casse les enfants MCP légitimes sans env (Codex, cf. `tests/mcp.rs:21`) | TST-03 pty + cas positif conservé dans BASE-02 ; gel SPEC-02 avant code |
| Contention forge (machine partagée) | Jeton unique orchestrateur, files d'attente de tests par suite, pas de suite complète hors gates |
| Conflits de merge sur fichiers mutex | Groupes M-* (§0.3) : un owner par vague ; l'intégrateur tranche, la plus petite branche rebase |
| RG-01 (schéma) diverge entre workers qui ajoutent des champs | RG-01 en vague 1b avant tout ajout de champ ; choix préservation/refus gelé par l'intégrateur |
| DB-06 (async actions) explose en taille | Tâche isolée vague 3, critères d'acceptation étroits (UI jamais bloquée prouvée par test), merge seul |
| CF-01 change le défaut de localisation ⇒ migration de tests massive | Décision DEC en vague 0 ; si le défaut change, tâche dédiée « tests/common mode global » avant CF-01b |
| Spike HA-01a conclut « aucun canal propre » | Fallback prévu : brief écrit au spawn dans le fichier d'instructions du worker ; décision consignée dans le submit du spike |
| Détails perdus (artefact r05 absent, rapports « final message » de r12/r15 condensés) | BASE-02 re-probe tmux ; en cas de doute, l'orchestrateur relit le JSONL de session du worker concerné avant de lancer la tâche |

## 9. Template de prompt worker (une copie par tâche)

```text
Tu es le worker d'implémentation <ID> (<titre>) de la flotte de correction mx, vague <N>.
Référence : CORRECTION-PLAN.md §<ID> (lis la section entière + AGENTS.md + docs/architecture.md module(s) concerné(s) + docs/sharp-edges.md).
Worktree : git worktree add -b fix/<slug> ../mx-<slug> main (depuis le checkout principal), travaille uniquement dedans.
Périmètre fichiers (ownership) : <liste>. Tout autre fichier = interdit ; si le fix l'exige, arrête et submit-result --blocked.
Ne spawne aucun sous-worker. N'installe rien globalement. Tests : forge via le jeton de l'orchestrateur (demande-le),
  commandes ciblées uniquement : nice -n 10 ionice -c 2 -n 7 forge test --fast -p mx --test <suite> <filtre> 2>&1 | tail -40.
Critères d'acceptation : <depuis la fiche tâche, tests inclus>.
Fin : git diff + git status propres dans le worktree, puis
  mx worker submit-result --summary "<fait + preuves file:line + commandes de test exactes et résultats>" --files "<fichiers modifiés>".
Harness : unharnessed, modèle meta/muse-ember-1.1:free, --mx-tools parent-only (sauf edit/bash requis par l'implémentation : voir §0.1).
```

## 10. Matrice de couverture (reviewer → tâches)

| Reviewer | Couvert par |
|---|---|
| r01 dispatch | ID-06, LC-06, CLI-01 (valeurs d'options), CLI-02, CLI-06 ; suspicions ⇒ DEC-01 |
| r02 dashboard | DB-01..09, TUI-01 (suspicion signaux), TUI-04 |
| r03 lifecycle | LC-01..10, RG-03, TST-02c |
| r04 registry | RG-01..06, LC-04 |
| r05 tmux | TM-01..03, TST-04 ; détail à re-prober (BASE-02) |
| r06 config | CF-01..05 |
| r07 harnesses | HA-01..05, LC-10 |
| r08 tui/term | TUI-01..04, DB-08 |
| r09 mcp/policy | ID-01..07, TST-03 |
| r10 inbox/util/log | IN-01..04, LOG-01, LOG-02, UT-01..03 |
| r11 tests | TST-01, TST-04, TM-02 |
| r12 help/docs | CLI-02, CLI-05, DOC-01 |
| r13 security | ID-04, SEC-01, IN-03, UT-03 |
| r14 concurrency | LC-04, LC-06, RG-02, RG-03, RG-06, DB-09, LOCK-01 |
| r15 errors | LC-08, LC-09, TM-03, CLI-06, MSG-01, LOG-01 |
| r16 build | BLD-01..05 |
| r17 cli/ux | CLI-01..06, LOG-02, LC-06 (`--yes`) |
| r18 duplication | CLI-01, REF-01 (optionnel) ; « pas de code mort » ⇒ BASE-01/clippy en gate |
| r19 test-gaps | TST-01..04, LC-01 (suspicion revival pinnée) |
| r20 sharp-edges | ID-01/02, LC-08, DOC-02, SEC-02 (via DOC-02) |

## 11. Définition de « terminé » pour le plan entier

- [ ] Toutes les tâches P1/P2 mergées et leurs tests d'acceptation verts (P3 : mergés ou explicitement reportés avec raison dans `REVIEW.md`).
- [ ] `forge test --fast` + clippy verts sur `main` après merge d'intégration (INT-02), repros INT-03 fermées.
- [ ] `docs/help` resynchronisés (DOC-01/02), trust model écrit (DEC-01), compte de tests consigné.
- [ ] Aucun worktree/worker de flotte résiduel, `git status` propre, ce plan annoté des commits correspondants.


---

## Statut final d'exécution (INT)

Exécution par flotte (vagues 0→4, unharnessed / meta/muse-ember-1.1:free) terminée sur
la branche d'intégration `integ/correction`, poussée sur `origin/integ/correction`.

- Baseline `84e9b23` : 584/584 tests, clippy propre (`mx doctor` exit 0).
- Gates intégrateur successives : 625 → 659 → 726 → 786 → 790 → 798 tests verts ;
  gate finale : **798/798** + `forge clippy -p mx --all-targets -- -D warnings` EXIT 0.
- Décisions appliquées : DEC-C (NoTty averti sur mutantes, `--self` refusé si irrésolu,
  `submit-result` toujours possible pour un caller adossé à un record) ; SPEC-01 table de
  transitions gelée (`can_transition`) ; SPEC-02 `Caller` pane-first ; CF-01 défaut global
  conservé avec warning si un `.mx/config.toml` local est ignoré.
- Écart accepté documenté : `mx worker list --objective --json` traite `--json` comme
  valeur payload de `--objective` (fin du pré-scan `any(--json)`), aucun test ne pinnait
  l'ancien double emploi.
- Reporté sans regret : REF-01 (génération des schémas MCP depuis la spec typée, optionnel).
- Reste à la charge de l'humain : merge `integ/correction` → `main`, installation depuis le
  checkout principal seulement, sur demande explicite. Aucun merge ni installation globale
  n'a été fait par la flotte.
