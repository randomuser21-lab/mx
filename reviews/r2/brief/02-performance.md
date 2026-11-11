# Slice 2 — Performance

Tu es `mx` (Rust, **aucune dépendance externe** : pas de serde, pas de regex, pas de ratatui),
~6700 lignes dans `src/`. C'est un dashboard TUI + un CLI + un serveur MCP qui pilotent tmux.
Les deux surfaces qui doivent rester rapides :

1. **`mx` (TUI)** — boucle interactive, rafraîchissement toutes les 2 s, capture du pane actif,
   rendu ANSI redessiné à chaque frame. Objectif : aucune frame > 16 ms sur 50 workers, et pas de
   CPU qui tourne à vide.
2. **`mx worker spawn` / `list` / `kill`** — chemins appelés par un orchestrateur, souvent en
   boucle par un LLM. Objectif : rester sous ~50 ms hors latence tmux incompressible.

## Périmètre

`src/tui.rs` (1373 l. — rendu, preview, refresh), `src/util.rs` (largeur d'affichage,
`shorten_path`, `atomic_write`, `random_id`), `src/registry.rs` (lecture/écriture de N fichiers
JSON par frame ?), `src/tmux.rs` (un `tmux` CLI par opération), `src/term.rs` (`stty`),
`src/main.rs`, `src/mcpconfig.rs` (génération de texte).

## Comment mesurer (obligatoire, pas d'estimation à vue de nez)

- Diagnostics : `cargo build --offline --release` puis `hyperfine` si dispo, sinon
  `for i in $(seq 20); do /usr/bin/time -f %e ./target/release/mx worker list --json; done`
  et cite le min/médiane.
- TUI : `mx` avec `--root /tmp/...` et un `strace -f -c -e trace=execve,openat,read,write`
  de 10 s, ou `perf stat` ; compte les `execve` par frame et les `openat` par frame. Le
  dashboard peut être alimenté par des workers factices : écris-les toi-même dans
  `/tmp/<ton nom>/.multiplexeur/workers/*.json` (format visible dans `src/registry.rs`).
- Allocation : compte les `clone()`/`to_string()`/`format!` sur le chemin chaud (avec
  `grep -n` et la ligne citée), et si tu peux, `valgrind --tool=massif` ou
  `perf stat -e page-faults`. Un chiffre mesuré vaut mille intuitions.

## Ce qu'on attend de toi

Pour chaque problème : le coût **mesuré** (temps, exec, octets), la ligne `fichier:ligne`, le
mécanisme (ex. « capture du pane = 1 exec tmux + 1 lecture complète de l'historique, à chaque
frame de 2 s, même quand le pane n'a pas changé »), et le correctif concret.

Axes à couvrir obligatoirement :
1. **Boucle TUI** — que fait une frame ? Combien d'exec, combien d'I/O, combien d'allocations ?
   Le refresh de 2 s est-il un timer qui bloque la lecture des touches (latence clavier) ?
   Le rendu réécrit-il tout l'écran ou diff-t-il ? `write!` par petite chaîne (syscall par
   fragment) vs buffer ?
2. **Chemins O(n²) ou O(n·fichier)** — `registry::list` ouvre-t-il un fichier par worker à
   chaque frame/commande ? Le tri/tree (`registry.rs`, fonction de profondeur) est-il
   quadratique ? `util::display_width` sur des chaînes larges ?
3. **Spawns de processus** — chaque opération a-t-elle besoin d'un `tmux` séparé ? Les
   informations (statut, capture, liste) peuvent-elles être obtenues en un seul appel ?
4. **Allocations évitables** — `.clone()` sur des structures entières, `to_string()` sur des
   littéraux, `format!` dans une boucle, `Vec<char>` collecté pour parser (`registry.rs`), copies
   de la liste complète des workers par frame.
5. **`atomic_write` + `sync_all`** — coût réel sur le chemin chaud ; est-il appelé alors qu'aucune
   donnée n'a changé (écriture inutile à chaque `list`, `doctor`, spawn-restore) ?
6. **Serveur MCP** — latence par requête, sérialisation du schéma des tools à chaque appel
   (`mcp.rs`), allocation du JSON à la main.

## Règles

- Aucune optimisation proposée sans mesure avant/après ; si tu proposes un correctif, donne
  l'ordre de grandeur attendu et le test qui le vérifierait.
- Ne modifie **aucun** fichier de `src/`, `tests/`. Rapports et scripts jetables seulement,
  dans `reviews/r2/` et `/tmp`. `--root /tmp/...` et `tmux -L /tmp/mx-review-<nom>` uniquement,
  jamais le vrai `.multiplexeur/` ni le serveur tmux par défaut.
- La review précédente (`reviews/00-SYNTHESIS.md`) existe ; ne la duplique pas. Elle parle de
  correction, pas de performance : ton angle est neuf, ignore-la sauf pour les lignes de code
  qu'elle cite.

## Livrable

`reviews/r2/02-performance.md`, en français :
- table `impact mesuré | fichier:ligne | mécanisme | correctif` triée par coût décroissant ;
- une section par constat avec la commande de mesure et sa sortie verbatim ;
- une section « chemins chauds vérifiés sains » avec les chiffres qui le prouvent ;
- maximum 250 lignes utiles.
