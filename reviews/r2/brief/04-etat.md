# Slice 4 — Paradigme libre : état, cohérence, crash-safety

Tu es `mx` (Rust, zéro dépendance), un orchestrateur de sessions tmux. La vérité sur l'état
d'un worker est **répartie sur trois supports qui peuvent diverger** :

1. le fichier `.multiplexeur/workers/<name>.json` (registre disque, source affichée par le TUI
   et `list`), écrit par `registry.rs` / `worker.rs` ;
2. la session tmux réelle (existe / n'existe pas / session homonyme d'un autre projet) ;
3. le champ `status` (`running|waiting|done|error|paused`) que l'agent lui-même met à jour via
   `mx worker status`.

Personne ne réconcilie ces trois vues de façon centralisée : c'est là que vivent les bugs
intéressants (worker affiché `running` alors que sa session est morte ; `kill` qui laisse un
fichier ; `restart` qui perd le nom ou la profondeur ; deux `mx` concurrents qui écrasent le
registre ; `spawn` à moitié réussi qui laisse une session orpheline).

## Périmètre

`src/worker.rs` (spawn/restart/kill/restore/descendants/set_status), `src/registry.rs`
(lock, atomic_write, workers.lock, list/find/save), `src/main.rs` (dispatch, résolution de
root/socket/agent), `src/tmux.rs` (exist? kill-session, capture), `src/tui.rs` (actions
destructives, `ConfirmKill`/`ConfirmDelete`, restore).

## Ce qu'on attend de toi

Un **modèle d'état explicite** (diagramme ou table : état disque × état tmux × ce que l'UI
affiche) puis les transitions qui violent l'invariant, avec reproduction.

Axes obligatoires :
1. **Divergence disque/tmux** — un worker `done` dont la session tourne encore ; un worker
   `running` dont la session a été tuée à la main (`tmux kill-session`) : que voit `mx list` ?
   que fait `mx worker capture` ? Le TUI ? Prouve-le en vrai.
2. **Atomicité multi-étapes** — `spawn` = créer la session tmux puis écrire le JSON (ou
   l'inverse ?). Si le processus meurt entre les deux : session orpheline ? fichier fantôme ?
   Idem `kill --forget` (kill-session puis suppression) et `restart` (kill puis re-spawn dans
   la **même** session : que se passe-t-il si le nom de session est occupé ?).
3. **Concurrence** — `registry::lock` (`src/registry.rs:59`, fichier `workers.lock`) :
   qui le prend et qui ne le prend pas ? `list` est-il lock-free par choix, et est-ce sûr face
   à une écriture concurrente (fichier tronqué, JSON partiel) ? Lance 8 `mx worker spawn`
   simultanés sur un root `/tmp` et regarde ce qui reste dans le registre et dans tmux. Puis
   `atomic_write` sous concurrence : le nom temporaire est-il vraiment unique ?
4. **Idempotence** — `spawn` avec un nom existant, `kill` d'un worker absent, `kill --forget`
   deux fois, `restart` d'un worker `done`, `restore` (au démarrage) qui re-spawn des sessions
   déjà présentes. Chaque cas mérite un verdict : idempotent / erreur / effet de bord.
5. **Profondeur / arbre** — `depth_of` et `descendants` : cycle possible (A parent de B, B
   parent de A) ? Le walk de `registry.rs` a-t-il une protection contre les cycles et un
   plafond ? Un worker dont le parent n'existe plus apparaît-il à la racine ?
6. **Frontière de confiance de l'état** — `status` est écrit librement par l'agent : un agent
   peut-il se marquer `done` sans que rien ne soit fait, et le TUI le croit-il ? (Ce n'est pas
   forcément un bug, mais le modèle doit le dire.)

## Méthode

- Reproduis **en vrai** sur `--root /tmp/mx-state-<ton nom>` et `tmux -L /tmp/mx-review-<nom>`
  (options `-L`/`--socket` de mx). Jamais le `.multiplexeur/` du projet, jamais le serveur
  tmux par défaut.
- Harness de test : `--harness` peut pointer vers n'importe quelle commande de ta config
  locale, mais si les 4 harness réels ne sont pas pratiques, utilise une config de test avec
  `command = "sleep"`, `args = ["600"]` — vérifie d'abord dans `src/config.rs` que c'est
  accepté et documente-le.
- Pour chaque constat : la séquence exacte de commandes et sa sortie (verbatim), l'invariant
  violé, la ligne `fichier:ligne`.
- Ne modifie aucun fichier de `src/`/`tests/`. Rapport + scripts dans `/tmp` seulement.

## Livrable

`reviews/r2/04-etat.md`, en français :
- le modèle d'état (table ou diagramme ASCII) et l'invariant censé tenir ;
- une table `gravité | transition violée | reproduction | fichier:ligne` ;
- une section par violation avec les commandes et sorties ;
- une liste de « cas non idempotents » et le correctif recommandé ;
- maximum 250 lignes utiles.
