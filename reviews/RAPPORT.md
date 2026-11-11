# Revue de code — multiplexeur (`mx`)

Rapport unique et autonome : chaque constat porte son `fichier:ligne`, sa preuve et son correctif.
Les 8 rapports de lot restent dans `reviews/01..08` comme pièces justificatives ; rien ici n'en dépend.

- Dépôt : `/home/user/multiplexeur` — Rust 2021, **zéro dépendance** (6 954 lignes de Rust
  dont 432 de tests, plus 256 lignes d'extension TypeScript), binaire `mx`.
- Baseline vérifiée : `cargo build --offline` propre, **0 warning** ; `cargo test --offline` →
  **29 tests unitaires + 14 tests d'intégration, tous verts**, 0,30 s.
- `clippy` indisponible (composant absent de la toolchain) ; `grep TODO|FIXME|unsafe src/` → **aucun**.

## Méthode

1. Un agent de reconnaissance lit l'arbre et le découpe en 8 lots indépendants
   (`reviews/brief/01..08`).
2. Huit workers `codex` isolés (sessions tmux `mx-rev1..mx-rev8`) traitent un lot chacun et
   écrivent `reviews/01..08`.
3. L'orchestrateur re-vérifie **tout constat qui change une décision** : relecture de la source,
   ou ré-exécution réelle. Les mentions **« vérifié par exécution »** ci-dessous signifient que
   j'ai reproduit moi-même, pas que le worker l'affirme.
4. Deux rapports de worker ont été corrigés après contradiction par la mesure (voir
   « Rumeurs réfutées ») et un worker a été relancé pour reconstituer un fichier perdu.

Cette passe d'orchestration a elle-même produit deux découvertes qu'aucun des 8 lots ne pouvait
faire seul : le blocage des workers codex (P0-2, visible seulement en les *opérant*) et une
liaison tmux globale corrompue laissée par une sonde de worker (P1-3).

---

# 1. Tableau de bord

| # | défaut | sévérité | fichier:ligne | preuve |
|---|---|---|---|---|
| P0-1 | `tools/list` sort sur plusieurs lignes → aucun client MCP ne parse | P0 | `src/mcp.rs:336-348` + `:36-48` | vérifié par exécution |
| P0-2 | codex livré avec `args = []` → bloqué sur approbation à la 1ʳᵉ commande | P0 | `src/config.rs:95-102`, `:721-767` | vérifié en opérant 8 workers |
| P0-3 | un `.json` profond dans `workers/` abort tout `mx` (exit 134) | P0 | `src/registry.rs:388`, `:318-323` | vérifié par exécution |
| P1-1 | `restart` tue la session avant de valider son remplaçant | P1 | `src/worker.rs:250-256`, `:269-280` | rejoué |
| P1-2 | `restart` reparente via `MX_AGENT` → cycle → `kill` ferme le mauvais côté | P1 | `src/worker.rs:141-146` | rejoué |
| P1-3 | injection de format tmux `#()` dans `status-right` + `prefix` global écrasé | P1 | `src/worker.rs:207-219`, `src/tmux.rs:195-207`, `:215-223` | vérifié par exécution |
| P1-4 | le scan « safe command » consomme un vrai `--root`/`--socket` | P1 | `src/main.rs:86-124` | vérifié par exécution |
| P1-5 | `RegistryLock` pris sur 1 mutateur sur 6 → lost update | P1 | `src/registry.rs:51-70`, seul appel `src/worker.rs:97` | rejoué 5/5 |
| P1-6 | un collage dans le dashboard supprime/redémarre sans confirmation | P1 | `src/tui.rs:1204-1240`, `src/term.rs:41-46` | rejoué sur le vrai parseur |
| P1-7 | l'en-tête TUI imprime des échappements bruts (chemin + orchestrateur) | P1 | `src/tui.rs:200-225`, `src/util.rs:378-398` | rejoué |
| P2 | 34 constats de justesse + 12 écarts de doc | P2 | voir §4 et §5 | mixte |
| P3 | ~11 défauts latents, faible impact | P3 | voir §7 | mixte |

Le socle est sain (§7). Ce qui casse est la **jointure** entre `mx` et ses consommateurs : le
transport MCP, la configuration codex livrée, l'analyse d'argv au lancement, et l'état tmux global
que `mx` mute sans demander.

---

# 2. P0 — le parcours annoncé ne fonctionne pas

## P0-1 · `tools/list` est invalide : découverte MCP impossible

`src/mcp.rs:336-348` renvoie du JSON **indenté sur 10 lignes** ; le cadrage `src/mcp.rs:36-48`
écrit la réponse puis un unique `\n` et ne joint rien. Chaque réponse est donc délimitée par
ligne, mais le contenu ne l'est pas.

```
$ printf '%s\n' '{"jsonrpc":"2.0","id":2,"method":"tools/list"}' | ./target/debug/mx mcp
→ 10 lignes non vides
$ json.loads(ligne 1)
  Expecting value: line 1 column 44
```

Le payload complet n'est valide que concaténé. Le test unitaire `src/mcp.rs:353-357` re-parse
`tools_json()` lui-même : il passe pendant que **tout client réel échoue à la découverte**.

Correctif : compacter sur une ligne et asserter `lines().count() == 1` dans le test.

## P0-2 · Le harness codex généré par `mx` se bloque sur sa première commande

`src/config.rs:95-102` déclare le harness codex avec `args: vec![]`, et `default_config_text`
(`src/config.rs:721-767`) écrit `args = []` dans **tous** les configs projet générés.

Conséquence : codex affiche « Would you like to run the following command? » et attend une touche.

**Observé pendant cette revue.** 8 workers codex lancés, un par lot : tous à `Working` pendant
~11 minutes, **zéro fichier écrit, zéro sortie**. `mx worker capture` montrait l'invite
d'approbation dans chaque pane. Après
`args = ["-a", "never", "-s", "workspace-write"]` + `mx worker restart`, les 8 ont démarré
immédiatement.

Caractère trompeur : le worker paraît *occupé*, pas *bloqué*. C'est le défaut le plus coûteux de
la revue en temps perdu, et il est invisible au code.

Correctif : livrer des args non interactifs par défaut (ou un preset `--non-interactive`), et
faire dire à `doctor` quand les flags d'un harness le laissent en mode prompt.

## P0-3 · Un seul fichier profond dans `workers/` abort toutes les commandes

`src/registry.rs:388` — `JsonParser::value` se rappelle via `array`/`object` **sans compteur de
profondeur** ; `Json::parse` (`src/registry.rs:318-323`) ne fixe aucun budget.

```
$ python3 -c "n=20000; open('.multiplexeur/workers/deep.json','w').write('['*n+']'*n)"
$ mx --root R --socket S worker list
thread 'main' (859281) has overflowed its stack
fatal runtime error: stack overflow, aborting          # exit 134
```

Bisection par l'auteur du lot : debug casse vers 14 970 crochets, release vers 74 843
(~550 octets de pile par frame).

Rayon d'action : `doctor`, `spawn`, `kill --forget` — c'est-à-dire **le chemin de récupération
documenté** pour un fichier corrompu (`src/worker.rs:337-341`) — plus la TUI et
`list_workers` côté MCP. Contraste qui aggrave le diagnostic : un fichier **tronqué** est ignoré
proprement (`src/registry.rs:97-99`) ; les erreurs de parsing sont tolérées, la récursion non.

Correctif : passer `depth: usize` dans `value`/`array`/`object`, renvoyer `Err` au-delà de 64.
Le `let Ok(..) else { continue }` existant fait alors le reste.

---

# 3. P1 — l'état est détruit, ou le mauvais objet est visé

## P1-1 · `restart` tue avant de valider

`src/worker.rs:250-256` tue `old.session`, puis `respawn_record` valide le répertoire et le
harness (`:269-280`) et ne re-sauve l'ancien enregistrement qu'en cas d'échec (`:297-302`).

Repro : spawn `w -d DIR`, déplacer `DIR`, `mx worker restart w` → « working directory no longer
exists » ; `mx-w` a disparu, il ne reste qu'un enregistrement. Même chose si le harness a été
retiré de la config.

Correctif : résoudre/valider d'abord, ou démarrer une session temporaire et permuter après succès.

## P1-2 · `restart` reparente à l'appelant et inverse `kill`

`src/worker.rs:141-146` — `parent` retombe sur `env::var("MX_AGENT")` dès que `request.parent`
est vide ; seul l'auto-parentage est filtré.

Repro : spawn `root`, puis `child` avec `MX_AGENT=root`, puis
`MX_AGENT=child mx … worker restart root`. Les enregistrements portent alors
`root.parent=child` et `child.parent=root`. `mx worker kill child` **tue aussi `root`**.
`depth_of` s'arrête silencieusement à 64 sauts (`:36-45`), `descendants` à 1 000 (`:372-377`) et
peut tirer un ancêtre dans le sous-arbre.

Correctif : distinguer explicitement « pas de parent » de « hériter », et refuser un parent qui
est le worker ou l'un de ses descendants.

## P1-3 · Injection de format tmux — et une liaison globale réellement corrompue

`src/worker.rs:207-219` concatène le nom d'orchestrateur dans la barre de statut ;
`src/tmux.rs:195-207` le passe à `set-option -a status-right`, où tmux **exécute** `#()` via
`/bin/sh`. Puis `src/tmux.rs:215-223` lie `prefix KEY` **au niveau serveur**, sans vérifier
l'existence.

Ce n'est pas théorique, je l'ai déclenché :

```
$ tmux set-option -t '=mx-review:' status-right '#(touch /tmp/PWN9)'   # session attachée
$ ls /tmp/PWN9        →  fichier créé
```

La source n'est pas saisie par l'utilisateur : `orchestrator_session()` (`src/worker.rs:406-420`)
retombe sur `tmux display-message -p '#S'`, donc **n'importe quel nom de session** devient la
charge utile, et `MX_ORCHESTRATOR` est hérité du harness qui a lancé `mx`.

**Artefact trouvé dans l'état tmux vivant pendant la synthèse** :

```
bind-key -T prefix O  switch-client -t =mx-\033[2Jpwn
```

Une sonde de worker avait définitivement réécrit la liaison `prefix O` du serveur avec une cible
contenant un ESC, pointant vers une session inexistante. Ce seul objet prouve les deux défauts
d'un coup — écrasement silencieux d'une liaison utilisateur **et** injection d'échappements — et
montre que la liaison n'est jamais défaite au `kill` : les touches globales périmées s'accumulent.
Action : j'ai délié puis restauré `prefix O` vers `=mx-review`.

Correctif : modificateur littéral `#{l:…}` et doublement des `#` ; rejeter les octets de contrôle
dans `orchestrator_session` ; `list-keys` avant toute liaison ; délier au `kill`.

## P1-4 · Le scan du tail retargète un `--root` légitime

`src/main.rs:86-124` re-scanne le tail des commandes listées (`spawn` en `:95`, `worker
spawn|new|start` en `:100`).

```
$ mx --root /tmp/sp13 --socket sp13probe worker spawn --name r2 --task fix --root /tmp/sp13alt
exit 0 ; l'enregistrement atterrit dans /tmp/sp13alt/.multiplexeur/workers/, pas /tmp/sp13
```

Une tâche dont le **texte** contient un token `--root` ou `--socket` nu déplace le worker vers un
autre arbre ou un autre serveur tmux. Une tâche entre guillemets est épargnée — d'où l'apparence
« ça marche » en usage courant.

`back` n'est pas dans la liste : `mx back --socket zz` traite `zz` comme le nom de session, alors
que `doctor --socket zz` l'honore. Incohérence.

Correctif : supprimer le scan ; les options ne valent qu'avant la commande (`src/main.rs:260-262`).

## P1-5 · `RegistryLock` est décoratif

`src/registry.rs:51-52` promet un verrou « autour des séquences lecture-modification-écriture » ;
`lock()` n'est appelé **qu'une fois** dans tout l'arbre : `src/worker.rs:97`.

Non verrouillés : `set_status` (`src/worker.rs:398-402`), `cmd_send` (`src/main.rs:587-590`),
`kill` (`:356`, `:358-361`), `respawn_record` (`:282`, `:300`), et les chemins MCP qui y mènent.

Reproduit avec deux threads, **5/5** : l'enregistrement final garde `status=running updated=100`
alors que l'écriture logiquement postérieure posait `status=done updated=200`.

Les octets ne sont jamais déchirés (les écritures sont des `rename` atomiques) : c'est une **perte
de mise à jour**, pas une corruption. `mx send` peut effacer un `done` concurrent ; un `restart`
peut ressusciter un `killed`.

Correctif : `registry::lock(root)` autour de chaque lecture-modification-sauvegarde ; `flock`
meurt avec le processus, le coût est d'un syscall.

## P1-6 · Un collage dans le dashboard détruit un worker

`src/term.rs:36-50` n'émet jamais `\x1b[?2004h` (`grep -n 2004 src/*.rs` → **aucun résultat**) et
`next_key` n'a pas de mode collage : chaque octet collé est une frappe.

Sur le vrai `KeyParser` + `handle_key` :

| collage | effet |
|---|---|
| `Xy` | `Delete(victime)` — le `X` ouvre la boîte, le `y` confirme |
| `fix X/Y` | `Kill(victime)` |
| `rg -n 'x' src` | `Restart(victime)` |
| `export X=1\nrm -rf /tmp/X` | `Kill` + deux `Restart` |
| `xy` | `Kill(victime)` — pas besoin de majuscule |

`ConfirmDelete` accepte `Y` (`src/tui.rs:1235`), `ConfirmKill` accepte `Y` **et** `Enter` (`:1223`), et `r`
→ `Action::Restart` **sans aucune boîte de dialogue** (`src/tui.rs:1192-1195`) alors que `x`/`X`,
tout aussi destructeurs, demandent confirmation.

Correctif : activer le bracketed paste, ignorer tout ce qui est entre `ESC[200~` et `ESC[201~`, et
faire passer `r` par un `ConfirmRestart`.

## P1-7 · L'en-tête TUI imprime des échappements bruts

`src/tui.rs:200-225` formate `app.orchestrator` et `shorten_path(&app.root…)` sans
`display_safe` ; `src/util.rs:378-398` se contente de tronquer, et `visible_width` ignore
`ESC[` : la charge utile coûte **0 colonne** et la mise en page ne remarque rien.

Sources non fiables : `--root`, le cwd, et `$MX_ORCHESTRATOR`. `\x1b[2J` efface le dashboard à
chaque frame ; `\x1b]0;…\x07` retitre la fenêtre.

C'est le **seul trou** d'un audit d'échappement par ailleurs correct : la table complète
(`reviews/06-tui-term.md`) montre que tous les autres chemins passent par `Line::push` ou la
toast, donc par `display_safe`.

Correctif : `display_safe(…, false)` sur les deux champs dans `draw_header`, et rejeter les
octets de contrôle dans `orchestrator_session` à la validation de config.

---

# 4. P2 — justesse (34 constats)

### 4.1 Couche tmux

**P2-1 · Les échecs se lisent comme des succès vides.** `src/tmux.rs:324-340` ne propage que les
erreurs de spawn (`?`) : un code de sortie non nul atteint `Ok("")`. Idem `:345-365` (`Vec::new()`)
et `:82-92` (`session_live` → `false`). Résultat : `src/main.rs:797-811` affiche **tous** les
workers en `exited` quand le socket est mort ou les droits refusés. Correctif : renvoyer `Result`
et afficher « tmux injoignable ».

**P2-2 · Le log de crash est inatteignable depuis la CLI.** `src/main.rs:605-607` filtre sur
`session_live`, qui vaut `false` quand `#{pane_dead}` = 1 ; `src/mcp.rs:190` filtre sur
`has_session`. Repro avec `pane_dead=1` et une sortie `SLOWDIE-OUTPUT` : CLI → « worker is not
running », exit 1 ; MCP `read_worker` → renvoie la sortie. C'est exactement ce que
`remain-on-exit` existe pour préserver. Correctif : filtrer sur `has_session` partout.

**P2-3 · `done` n'est pas terminal.** `src/worker.rs:389-403` accepte toutes les transitions ;
`src/mcp.rs:260-264` et `mx status NAME running` (`src/main.rs:639-655`) exposent ça.
Repro : spawn → `done` → `running` → session tuée → `mx restore` **relance** le worker terminé.
`restore` ne saute que d'après le statut enregistré (`src/worker.rs:321-323`), pas d'après le fait
qu'il a fini. Correctif : drapeau terminal, ou interdire `done`/`killed` → `running`.

**P2-4 · `atomic_write` perd les permissions.** `src/util.rs:438-464` crée le temporaire avec
`File::create` puis `rename` : le mode de la cible n'est jamais reporté. Vérifié : un
enregistrement en `0600` devient `0644` après `mx worker status NAME done`. Le reste est sain
(nom pid + aléa 24 bits, `sync_all` avant `rename`, fsync du répertoire après). Correctif :
recopier le mode de la cible sur le temporaire.

**P2-5 · Collisions de slug de session.** `src/worker.rs:55-63` n'ajoute `(hash >> 16) as u16`
que si le nom a été **tronqué** ; `src/util.rs:36-59` replie tout le non-ASCII alphanumérique en
`-` ou en `"agent"`. Conséquences vérifiées : `auth_tests` / `auth.tests` / `auth tests` →
`mx-auth-tests` ; `日本語` / `кириллица` → `mx-agent` ; une paire de noms de 48 caractères partage
`…-1ee1`. Le garde-fou transforme ça en spawn refusé (pas en mauvais ciblage), mais le message
blâme le nom choisi. Correctif : 32 bits au minimum, et hacher dès que `slugify` a modifié le nom.

**P2-6 · `command` multiligne : contradiction doc / `doctor` / exécution.**
`src/config.rs:315-319` met le `command` **entier** entre quotes comme un seul exécutable ;
`src/util.rs:422-429` (`first_token`, découpe sur l'espace) sert à `doctor` et `config`.

`command = "fakeharness --always-approve"` → argv `['fakeharness --always-approve' 'hi']` →
`sh: … command not found`, exit 127, pendant que `mx doctor` affiche « harness probe ok ». Un
chemin avec espaces fonctionne, un chemin **avec flags** non. Trouvé indépendamment par 3 lots.
Correctif : soit lexer réellement la commande, soit rejeter l'espace à la normalisation et retirer
la promesse du README.

**P2-7 · `bind_return_key` écrase une liaison serveur** — recoupé avec P1-3 :
`src/tmux.rs:215-223` `bind-key -T prefix KEY switch-client -t =ORCH` sans vérification ; et
`src/worker.rs:219` ajoute l'indice **avant** que `:221-224` ne tente la liaison, donc la barre
annonce une touche qui peut ne pas exister. `README.md:216-217` n'est vrai que pour la touche
vide (`src/tmux.rs:211-213` retourne avant).

**P2-8 · Émission d'un message multi-ligne : course + buffer partagé.**
`src/tmux.rs:273-302` fait `load-buffer -b mx-<pid>` puis `paste-buffer -d -p`, et `:309` envoie
`Enter` dans une **invocation séparée**. Un harness qui lit le collage en asynchrone peut consommer
cet `Enter` avant que le bloc n'arrive, ou soumettre deux fois. Le nom `mx-<pid>` (`:277`) est
partagé par des envois qui se chevauchent dans un même processus. Le mono-ligne est correct
(`send-keys -l --`, `:304`).

**P2-9 · `=SESSION:` ne vise que le pane actif de la fenêtre courante.** `src/tmux.rs:272,318`,
et `session_live` `:82-92` ne vérifie que cette fenêtre malgré son commentaire « au moins un
pane ». Bénin aujourd'hui (`src/worker.rs:110` crée une seule fenêtre), faux dès qu'un utilisateur
ajoute une fenêtre ou que `remain-on-exit` laisse un pane mort. Correctif : stocker `#{pane_id}` au
spawn.

**P2-10 · Classification d'erreur par prose anglaise.** `src/tmux.rs:68-75` traite
`can't find session` / `session not found` / `no server running` (en minuscules) comme « absente » ;
`:263` traite `session_state == Ok(false)` comme un `kill` réussi. Un tmux localisé ou une erreur
de droits change la classification. Correctif : code de sortie + préflight `list-sessions`.

**P2-11 · `remain-on-exit` non vérifié.** `src/tmux.rs:116` jette le résultat de
`set-option -w remain-on-exit on` (`let _ =`). En cas d'échec, un harness qui sort vite détruit la
session, le poll de `:143-184` ne tourne jamais et `:186-190` ne donne aucune raison tmux.

### 4.2 Configuration (analyseur maison)

**P2-12 · Frontières de l'analyseur** — le plus gros bloc de bugs silencieux :

| bug | `fichier:ligne` | preuve |
|---|---|---|
| backslash avant la quote fermante change la valeur sans erreur | `src/config.rs:610-634`, `:636-658` | `command = "abc\"` → `abc\` (**vérifié**) ; `"/opt/a\"b/c" --danger"` → `/opt/a"b/c" --danger` |
| apostrophe dans une valeur nue avale le commentaire | `src/config.rs:560-567`, `:631-633` | `prompt = fix it's bug # skip perms` garde `# skip perms` (**vérifié**) |
| tableaux imbriqués aplatis en un seul argument | `src/config.rs:668-720` | `args = [["--model"]]` → `["--model"]` avec les quotes ; `[,]` → `[]` |
| backslash dans des quotes simples compte comme échappement | `src/config.rs:511-513,548-551,684-688` vs `:629-630` | `'C:\'` seul passe, `'C:\' # win` → « unterminated string » |
| `\uXXXX`, `\b`, `\f` non décodés ; échappements inconnus acceptés | `src/config.rs:644-655` | `"caf\u00e9"` → `caf\u00e9` ; `"a\qb"` accepté |
| clés dupliquées écrasent ; texte après un en-tête ignoré | `src/config.rs:465-476`, `:369-391` | `args` déclaré deux fois → le second gagne ; `[general] oops` accepté |

Aggravant : `mx init` **remplace** toute config qui ne parse pas (`src/main.rs:396-406`) — une
faute de frappe + un `init` et le fichier est perdu (une sauvegarde `.toml.invalid` est conservée).

**P2-13 · Un harness déclaré par le projet perd le brief et peut seulement remplacer `args`.**
`src/config.rs:190-199`, `:181-183` : `[harnesses.zed] command = "zed-agent"` donne
`brief_args = []`, donc aucun brief sauf à le redéclarer ; et `args` projet **remplace** `args`
global, il n'y a pas d'ajout. `README.md:62` dit seulement « override ».

### 4.3 Injection / argv

**P2-14 · Une tâche commençant par `-` est un flag du harness, pas un prompt.**
`src/config.rs:333-336` ajoute le prompt en dernier argv sans `--`.
`--task '--dangerously-skip-permissions …'` → `claude: unknown option` ;
`--task '--config=approval_policy="never"'` avec codex passe comme un **vrai override** ;
`--task --help` bascule le harness en mode aide. Correctif : émettre `--` avant le prompt.

**P2-15 · Chemin de travail non UTF-8 → `-c ""`.** `src/worker.rs:160,180,203` utilisent
`dir.to_str().unwrap_or("")` ; tmux interprète `-c ""` comme le cwd de son serveur, donc le harness
démarre dans le mauvais arbre et `{dir}` rend vide dans le brief. Correctif : passer
`Path::as_os_str()` (le transport accepte déjà `AsRef<OsStr>`, `src/tmux.rs:33-38`) et refuser le
spawn si la conversion échoue.

**P2-16 · argv non UTF-8 → panic.** `src/main.rs:61` `env::args().skip(1).collect()` déroule les
`Err` : exit 101 avec une backtrace Rust au lieu d'un message. Correctif : `args_os()`.

**P2-17 · Noms non ASCII repliés.** `src/worker.rs:80-86` accepte `is_alphanumeric()` (Unicode),
`src/util.rs:36-59` ne garde que l'ASCII : `日本語` et `кириллица` donnent tous deux `mx-agent`,
`Ωmega` → `mx-mega`. Refus ou hash systématique.

### 4.4 Cycle de vie

**P2-18 · Spawn surdimensionné : session vivante non suivie.** `src/tmux.rs:129-141` — un échec
de transport sur `respawn-pane` (E2BIG, tâche de 300 Ko) revient par `?` **avant** la branche qui
tue la session en cas de statut non nul ; `src/worker.rs:203-204` échoue et n'écrit aucun
enregistrement. Résultat : harness invisible de `mx worker list`, et un nouvel essai échoue avec
« already exists but is not tracked » (`src/worker.rs:110-114`). Le nom reste empoisonné jusqu'à un
`tmux kill-session` manuel ; le message blâme tmux, pas la taille. Aucun contrôle de taille côté
MCP (`src/mcp.rs:117-134`).

**P2-19 · Pas d'idempotence du spawn, et un test qui affirme l'inverse.**
Nom existant + session disparue → « already exists » (`src/worker.rs:98-100`) ; session tmux non
suivie → « already exists but is not tracked » (`:110-114`). Aucun chemin d'adoption.
Le test nommé `spawn_is_idempotent…` (`tests/integration.rs:193-204`) asserte en réalité que **les
deux échouent** — le nom du test ment sur son contenu.

**P2-20 · Enregistrement corrompu à un nom de fichier non dérivé.** `registry::list` le lit mais
`tree_order` / `descendants` le rate : `mx worker kill NAME --forget` sort 0 en n'ayant **rien**
supprimé (observé : `x.json` et `mx-x` subsistent tous les deux).

**P2-21 · `list` préfère la copie legacy `agents/`.** `src/registry.rs:100` compare le candidat
canonique à `dir`, c'est-à-dire au répertoire **en cours de scan**, pas à `workers_dir(root)` : une
copie legacy obtient aussi le rang 1, et `:105-110` départage sur `worker.updated`, donc une copie
`agents/` plus récente gagne — l'inverse du commentaire `:77-79`. Repro : `workers/` à
`updated:1000, running` et `agents/` à `updated:5000, error` → `list` affiche `error`, et `find`
(`:133-137`) diverge, donc `mx send` et le dashboard visent des enregistrements différents.

**P2-22 · Répertoire non UTF-8 réécrit à la sauvegarde.** `src/registry.rs:246`
`to_string_lossy()` : `b"/tmp/bad-\xff\xfe"` revient en
`b"/tmp/bad-\xef\xbf\xbd\xef\xbf\xbd"`. Faible impact (`env::args` panique avant, cf. P2-16).

### 4.5 Registre / JSON

**P2-23 · `capture` peut renvoyer du texte périmé.** `src/tmux.rs:324-340` : primaire
`capture-pane -p -J -S -N` (sans `-e`), repli `-a`. Le repli lit la grille normale sauvegardée,
donc peut renvoyer le texte du shell **avant** que la TUI ne peigne. Le défaut de départ
(« capture vide ») ne se reproduit pas (voir §8), mais ce risque résiduel est réel.
Correctif défensif : conditionner `-a` à `#{alternate_on}` et renvoyer `Err` si les deux échouent.

**P2-24 · Nombres JSON en `u64` seulement.** `src/registry.rs:421-430` accepte chiffres et moins,
puis `parse::<u64>()` : `-1`, `1.5`, `1e9`, dépassement → erreur. Côté MCP cela fait échouer un
`id` numérique non entier (`src/mcp.rs:320-326` renvoie `id:null`) et `id:true` / `id:{}` sont
réémis en `null`. `Json::Array` par ailleurs **jette ses éléments** — un `[` … `]` imbriqué ne
produit pas de valeurs exploitables.

**P2-25 · Récursion non bornée aussi côté tableaux** — même racine que P0-3 ; `Json::Bool` est
analysé mais n'a aucun lecteur (`src/registry.rs:395-400`).

### 4.6 TUI / terminal

**P2-26 · Mise en page et terminal (7 défauts, même surface).** Le module TUI est correct sur
l'assainissement ; ce qui cloche est la géométrie et la robustesse de l'entrée/sortie.

| constat | `fichier:ligne` | preuve |
|---|---|---|
| `clip_text` et `display_width` divergent sur VS16 et drapeaux : une ligne mesurée **71 colonnes dans une boîte de 46** | `src/tui.rs:797-810` vs `src/util.rs:197-318` | `char_width('❤')=1`, `char_width(FE0F)=0`, mais `display_width("❤️")=2` ; `clip("🇫🇷",1)="🇫"` mesure toujours 2 |
| `wrap` découpe les séquences d'échappement **avant** la sanitisation, laissant `1mSECRET` en texte visible | `src/tui.rs:1097-1145`, sanitisation seulement `:329` | tâche `"x"*48 + "\x1b[31mSECRET"`, largeur 50 → `["…\x1b[3", "1mSECRET"]` |
| `wrap` mélange octets et caractères pour l'indentation → texte dupliqué | `src/tui.rs:1109-1112` | `"\u{3000}"*6 + "abc def"`, largeur 8 → `["…a","…ab","…ac","…a"]`, `b`–`f` réémis |
| `ESC` seul rendu immédiatement → une flèche coupée annule le formulaire | `src/term.rs:228-231` | `push(b"\x1b")` → `[Esc]` ; `push(b"[A")` → `[Char('['), Char('A')]` |
| capture et rafraîchissement en ligne, sans timeout : un tmux bloqué gèle l'UI | `src/main.rs:891-930`, `:797` | `Command::output()`, aucun délai ; `q` ignoré pendant le blocage ; `stty size` forké ~20×/s (`src/term.rs:99-110`) |
| SIGTERM/SIGQUIT contournent `Drop` : mode raw + écran alterné survivent | `src/term.rs:112-118`, `:52-58` | aucun handler (`grep signal/SIGTERM/sigaction` → rien) ; `raw` posé même si `stty` échoue |
| `r` redémarre sans confirmation ; README omet `o`/`g`/`G`/`Delete` | `src/tui.rs:1192-1195`, `README.md:42-45` | recoupé avec P1-6 |

Appliqué à `clip`/`pad_right` au lieu de `clip_text` seul, le défaut de largeur touche aussi la
boîte de prévisualisation : `clip("🇫🇷", 1)` renvoie un glyphe de 2 colonnes, et
`pad_right("世", 1)` supprime le glyphe pour le remplacer par une espace.

**P2-27 · Ciblage des sessions par préfixe (faux positif écarté).** Aucun des 18 sites n'utilise
de préfixe nu : tous emploient `=NAME` / `=NAME:`, la correspondance exacte de tmux. Le risque
`mx-a` vs `mx-ab` est **absent**. Table complète dans `reviews/03-tmux-layer.md`.

### 4.7 CLI / MCP

**P2-28 · `install codex` peut nicher une clé dans une autre table.**
`src/mcpconfig.rs:211-215` ajoute à la fin du fichier, mais `:186-208` ne possède que la tranche
`[mcp_servers.mx]`, donc une table `[history]` postérieure capture la clé. Constaté via `tomllib` :
`history.developer_instructions` porte la note, aucune clé au niveau racine. Et `toml_string`
(`:154-156`) n'échappe que `\` et `"` : un chemin racine avec un saut de ligne écrit
`args = ["mcp", "--root", "/tmp/x\nline"]` → « Illegal character ».

**P2-29 · `write_instructions` duplique le bloc si un seul marqueur survit.**
`src/mcpconfig.rs:53-63` exige `<!-- mx:begin -->` **et** `<!-- mx:end -->` ; un `begin` orphelin
tombe dans la branche d'ajout. Repro : `printf '# rules\n\n<!-- mx:begin -->\nold stale\n' >
AGENTS.md` puis `mx install omp` → deux blocs `mx:begin`. Le test (`:288-301`) part d'un fichier
propre et compte un marqueur, il ne peut pas le voir.

**P2-30 · `read_worker` (MCP) n'actualise jamais le statut.** `src/mcp.rs:187-199` imprime
`status_label()` de `find` sans réconciliation, alors que `list_workers` (`:147-160`), `list` CLI
(`src/main.rs:450`) et `status` (`:793-821`) le font. Repro avec un pane mort et un enregistrement
`running` : `read_worker` → « Status: running », `list_workers` → `"status":"exited"`.
`AGENTS.md:11` dit aux agents de suivre le travail avec `read_worker` : un worker planté paraît
**sain**. Correctif : une seule fonction de réconciliation partagée.

**P2-31 · Cinq sites impriment nom/tâche non assainis.** `src/main.rs:476-486` (`list`),
`:438-439` (`config`), `:654` (`status`), `:692-694` (`kill`), `:723-726` (`doctor`).
`shorten_path` (`src/util.rs:378-398`) ne fait que tronquer. Repro : un enregistrement avec
`"name":"esc","task":"line1\u0000line2 \u001b[31mred"` → `mx worker list | cat -v` affiche
`line1^@line2 ^[[31mred`. `sanitize_terminal_text` est **déjà** utilisé à `src/main.rs:609`, trois
lignes plus loin. Les noms ne sont validés qu'au spawn (`src/worker.rs:78-88`), jamais à la lecture
(`src/registry.rs:184-214`).

**P2-32 · L'extension OMP ne peut pas fonctionner pour deux outils.**
`tools/mx-omp.ts:197-207` lit `list --json` comme `{workers:[…]}` alors que la CLI émet un
**tableau nu** — vérifié : `mx worker list --json` → `[{"name":"review",…`. Conséquence :
`message_children` renvoie toujours « no children ». Et `:173` envoie à
`process.env.MX_PARENT || ""` → agent inconnu, là où le MCP (`src/mcp.rs:215-217`) dit proprement
« this worker has no parent ».

**P2-33 · Parité de surface incomplète.** `back_to_orchestrator` est servi par le MCP
(`src/mcp.rs:336-348`) mais absent de `tools/mx-omp.ts` **et** de `AGENTS.md` ; le README
(`:188-190`) en liste six sur huit. `set_worker_status` accepte `killed` côté MCP, l'énumération
OMP ne le connaît pas.

**P2-34 · Analyse d'arguments incohérente.** `mx worker list --bogus` ignore le flag et sort 0 ;
`spawn --help` renvoie une erreur alors que `worker --help` fonctionne ; `--lines` placé avant
`NAME` est lu comme le nom de l'agent (`src/main.rs:169-178`).

---

# 5. Dérive documentaire (12 écarts, tous recoupés en source)

| ce que dit le README | réalité | où |
|---|---|---|
| `command` peut être une ligne de commande complète | mise entre quotes comme un seul exécutable | `README.md:94-95` vs `src/config.rs:315-319` |
| six outils MCP | huit servis (ajoute `message_parent`, `message_children`) | `README.md:188-190` vs `src/mcp.rs:342-343` |
| fichiers tous locaux au projet ; `mx` n'écrit rien dans `~/.codex` | `install codex` écrit `CODEX_HOME/config.toml` ; `install omp` écrit `.omp/extensions/`, pas `.multiplexeur/omp/` | `README.md:206-209` vs `src/mcpconfig.rs:177-228` |
| Rust 1.70+ | `File::lock` n'est stable qu'en 1.89 ; toolchain installée : 1.99.1 | `README.md:30` vs `src/registry.rs:66` |
| états `running/waiting/done/error/paused` | `killed` accepté aussi | `README.md:229` vs `src/main.rs:640` |
| bloc Commandes | omet `mcp`, `install`, `restore`, `config`, `tui` | `README.md:219-235` vs `src/main.rs:146-223` |
| `mx delete` existe | seul `mx worker delete` existe (vérifié : `mx: unknown command 'delete'`) | `README.md:237` vs `src/main.rs:177-185` |
| touches TUI `n r d p x X q` | aussi `o g G Delete` ; `r` non documenté comme destructeur | `README.md:42-45` vs `src/tui.rs:1178-1240` |
| `restore` recrée « parents d'abord » | trie un `depth` **stocké**, pas les liens vivants ; un enfant d'un parent `done` est restauré seul à la profondeur 0 | `src/worker.rs:314-315` |
| `{model}` utilisable dans les args | `expand` n'a pas de variable `model` (`src/config.rs:279-311`) → `{model}` littéral | `README.md:89` |
| les réglages projet « override » le global | un harness projet **remplace** chaque champ, il n'ajoute pas ; `brief_args` oublié = aucun brief | `README.md:62-63` vs `src/config.rs:175-199` |
| le brief liste « claude, codex, pi ou omp » | contredit les harness personnalisés, qui perdent en plus leur brief (P2-13) | `src/config.rs:802` |

---

# 6. P3 — latent, faible impact

- **Brief interpolé sans échappement** : `src/config.rs:791-815` insère nom, `dir`, `root`,
  `parent`, `orchestrateur` dans le texte du brief ; un chemin arbitraire devient du texte de
  système pour le harness.
- **`send_text` mono-ligne** : `send-keys -l --` est sûr, mais le `Enter` séparé (`src/tmux.rs:309`)
  laisse la course décrite en P2-8.
- **Écrasement de config par `init`** : `src/main.rs:396-406` — sauvegarde `.toml.invalid`
  conservée, mais le fichier d'origine disparaît.
- **`human_age(0)` = `"20768d"`**, une date future rend `"0s"` (`src/util.rs:354-376`).
  `shorten_path` sous 8 colonnes tronque sans ellipse ; largeur 0 → `""`.
- **`display_safe` n'est appelé qu'une fois** dans le module TUI (`src/tui.rs:324`) : tout nouveau
  chemin de rendu doit y penser explicitement.
- **Spawn lent bloque les autres** : `worker::spawn` tient le verrou pendant `tmux.new_session` ;
  un tmux lent sérialise les spawns concurrents et un détenteur bloqué bloque indéfiniment (pas de
  timeout).
- **Socket par hash 32 bits** (`src/main.rs:243-253`) : collision possible entre projets ; deux
  racines partageant la valeur partagent un serveur. `project_socket` n'a aucun test (le `-L` est
  retiré par le faux tmux, `tests/integration.rs:30`).
- **Deux projets dans un même arbre** partagent la racine sauf si le projet imbriqué a son propre
  marqueur (`src/main.rs:320-331`) : les spawns se disputent `mx-<nom>`.
- **Code mort / dupliqué** : `harness_kind` en deux exemplaires (`src/main.rs:379-387`,
  `src/mcpconfig.rs:144-152`) ; `_cfg` inutilisé dans `enter_agent` (`src/main.rs:779`) ;
  `Json::Bool` sans lecteur (`src/registry.rs:395-400`) ; `parent_env` est un échafaudage de test
  mort (`tests/integration.rs:272`). `legacy_agents_dir` est **vivant** (utilisé `:72-76`, `:151`),
  à garder — mais voir P2-21.

---

# 7. Ce qui tient (vérifié, aucune action)

- **Ciblage tmux exact** aux 18 sites d'appel : `=NAME` / `=NAME:` partout, aucun préfixe nu.
- **`expand` réellement mono-passe** (`src/config.rs:280-311`) : une tâche `document {dir}` reste
  littérale. Pas d'auto-injection.
- **`shell_quote` tient** (`src/util.rs:89-126`). tmux exécute bien sa commande via un shell
  (`default-shell=/usr/bin/zsh`) : `echo A; touch /tmp/injA` **crée** le fichier, la forme
  quotée du même contenu ne le crée pas. Donc la mise entre quotes est la seule chose qui empêche
  l'injection — et elle est appliquée à chaque composant (`src/config.rs:319,321,324,330,335`).
  Sonde de round-trip (`;`, `&&`, `$( )`, backticks, `'`, sauts de ligne, non-ASCII) : argv
  identique octet pour octet, aucun fichier créé.
- **`atomic_write` sans fenêtre de troncature** (`src/util.rs:438-464`) : temporaire
  pid + aléa, `sync_all` avant `rename`, fsync du répertoire parent après. Seul défaut : les
  permissions (P2-4).
- **Cascade `kill` correcte** (`src/worker.rs:334-365`) : descendants du plus profond au plus haut,
  puis la cible ; `--forget` retire, sinon statut `killed`.
- **`tree_order` termine sur les cycles** (`src/registry.rs:258-286`) : garde `seen` dans le
  parcours **et** dans la passe orphelins.
- **`json_string` échappe tout** `< 0x20` (`src/registry.rs:288-306`) ; `find` re-vérifie le nom,
  donc les tiges de fichier à 64 bits ne peuvent pas s'aliaser.
- **`file_stem` du registre** ajoute bien le FNV-1a 64 bits complet (`src/registry.rs:177-182`) —
  c'est le slug de **session** qui n'a que 16 bits (P2-5).
- **Restauration du terminal** par `Display`/`Drop` au retour normal et au panic ; seul SIGTERM
  échappe (P2-26).
- **`tools/call` en erreur** renvoie `content[0].text` + `isError:true` **dans** un résultat
  réussi (`src/mcp.rs:89-93`) : conforme.
- **`init` / `ping` / notifications / EOF sans newline final** : corrects.

---

# 8. Rumeurs réfutées (ne pas re-signaler)

**« `mx worker capture` renvoie du vide pour les harnesses plein écran » — faux.** Non reproduit :
sur le socket vivant, `capture-pane -p -J -t '=mx-rev1:' -S -30` renvoie 24 lignes (18
alphanumériques), `-a` aussi, et `list-panes -a` montre `alt=1 dead=0 hist=0` pour les huit
workers. La raison est dans le code : `src/tmux.rs:324-340` capture déjà en clair d'abord et ne
retombe sur `-a` qu'ensuite, avec un commentaire qui décrit exactement ce cas. Le lot concerné a
donc rapporté la prémisse comme périmée au lieu d'inventer un bug — le bon réflexe. Conséquence :
seul le risque résiduel P2-23 subsiste.

**« une valeur `-u` est prise pour le drapeau *unset* de `set-environment` » — faux (tmux 3.8).**
Le dernier positionnel est toujours la valeur : `set-environment -t a MX_AGENT -u` laisse
`MX_AGENT=-u` (vérifié par `show-environment`), et `--` n'est pas accepté du tout
(`command set-environment: too many arguments (need at most 2)`). Bout en bout,
`MX_ORCHESTRATOR='-u' mx … worker spawn` donne `MX_ORCHESTRATOR=-u` dans la session. Aucun déliage,
donc aucune perte d'identité pour les `mx` imbriqués. La liaison `bind-key` est en revanche bien
globale (P2-7).

**Nuance à conserver sur `#()`** : l'exécution est réelle — `run-shell` crée le fichier
inconditionnellement, et `status-right` sur une session **attachée** exécute bien la commande
(P1-3, vérifié). En revanche elle ne s'est **pas** déclenchée sur une session détachée
(`display-message -p '#(touch …)'` → vide, aucun fichier). Ne pas présenter ça comme une RCE à
distance : la condition est une session attachée avec une barre de statut.

**Deux rapports de worker contenaient des défauts de forme, corrigés.** `reviews/02` avait son
en-tête tronqué (il commençait au milieu d'un tableau, verdict manquant) : l'auteur l'a réécrit
complet, 129 lignes, verdict + table de splice présents. `reviews/07` a disparu du disque entre
20:13:44 et 20:13:57 (aucune copie nulle part) : réécrit à l'identique sur demande. Les deux
fichiers sont maintenant intacts. **Le lot 2 porte en plus une correction explicite** : sa
trouvaille F6 est marquée `DISPROVEN` par ma vérification, et laissée visible comme trace.

---

# 9. Ordre de correction

1. **P0-1** — compacter `tools_json()` sur une ligne + asserter le nombre de lignes. Débloque
   **tous** les clients MCP ; une heure de travail.
2. **P0-2** — args codex non interactifs par défaut + avertissement `doctor`. Débloque le harness
   phare ; sans ça, tout le reste est théorique pour un utilisateur codex.
3. **P0-3** — compteur de profondeur dans `JsonParser`. Empêche un fichier de briquer la CLI **et**
   son chemin de récupération.
4. **P1-1 + P1-2** — valider avant de tuer, et « pas de parent » explicite. Empêche de détruire un
   worker en marche et d'inverser `kill`.
5. **P1-4** — supprimer le scan du tail. Empêche un retargeting silencieux.
6. **P1-5** — prendre le verrou dans les cinq mutateurs non couverts. Un syscall, supprime les
   pertes de mise à jour.
7. **P1-3 + P1-7** — assainir orchestrateur et racine, `#{l:…}`, `list-keys` avant liaison, délier
   au `kill`.
8. **P1-6** — bracketed paste + `ConfirmRestart` sur `r`. Empêche un collage de supprimer un
   worker.
9. **P2-12 + P2-6 + P2-5** — une passe sur le module config (frontières de l'analyseur, `command`,
   slugs). Les trois se touchent et se testent ensemble.
10. **P2-30 + P2-31 + P2-1** — une passe « lecture » : réconciliation partagée, assainissement des
    cinq sites de sortie, `Result` sur les lecteurs tmux.
11. **Reste du tableau P2**, puis **§5** en une seule réécriture de README.

Tests à ajouter en priorité, par rendement : un test qui parse réellement une réponse `tools/list`
ligne par ligne (P0-1) ; un test de profondeur de parsing (P0-3) ; un test de concurrence
lecture-modification-écriture (P1-5) ; des cas de frontière pour `unquote`/`strip_comment`/
`parse_array` (P2-12). Le faux tmux n'implémente que 7 des 18 sous-commandes
(`tests/integration.rs:29-41`) : les 11 autres sortent 0, donc `remain-on-exit`, `bind-key`,
`switch-client`, `send` et le collage multi-ligne sont **inobservables** — supprimer
`set-option remain-on-exit` laisserait la suite verte alors que le README le vend
(`README.md:103-104`).

---

# 10. État laissé

- `reviews/` : ce rapport + 8 rapports de lot (954 lignes) + 8 briefs (386 lignes). Tout le reste est nettoyé.
- Workers `rev1..rev8` : **`done`**. Enregistrements de registre conservés.
- Résidus de sonde supprimés : `reviews/_probe.txt`, `reviews/_codex_probe.txt`, `.mxreview-tmp/`,
  `.tmp-review/`, 6 sauts de ligne parasites dans `AGENTS.md`, et **une liaison tmux globale**
  écrasée par une sonde (restaurée en `switch-client -t =mx-review`).
- **Une modification de config assumée** : `.multiplexeur/config.toml` `[harnesses.codex]` porte
  désormais `args = ["-a", "never", "-s", "workspace-write"]`. Sans elle, chaque worker codex se
  bloque (P0-2). C'est le correctif que ce rapport recommande de livrer par défaut : ne la
  revertir qu'**avec** P0-2.
- Aucun fichier de `src/`, `tests/`, `README.md` n'a été modifié — vérifié par comparaison des
  comptes de lignes et par `cargo build` + `cargo test` après coup (29 + 14 verts).
