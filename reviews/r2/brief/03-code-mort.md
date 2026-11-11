# Slice 3 — Code mort, duplication, dette

Tu es `mx` (Rust, **zéro dépendance externe**, ~6700 lignes dans `src/`, 46 tests dans
`src/` + `tests/integration.rs`). Projet sans git : pas d'historique, donc tu ne peux pas
distinguer « vieux » de « neuf » par le log — tu dois le prouver par l'usage.

## Périmètre : tout `src/` et `tests/`

## Ce qu'on attend de toi

Du **sur-mesure vérifié**, pas du goût. Chiffre chaque catégorie.

1. **Code mort réel** — items jamais atteignables. Preuve exigée : `cargo build` sans warning
   `dead_code` n'est PAS une preuve (les `pub` items d'un binaire… attention à ce que Rust
   signale vraiment ici — vérifie-le, c'est un point d'intérêt) ; utilise plutôt la recherche
   d'appelants (`grep -rn`) et, pour les items qui ne sont atteignables que par un test,
   vérifie si le test teste du code mort. Candidats à instruire : variantes d'alias CLI
   (`main.rs:93-100` : `open|attach|go|tail|read|new|start|ls|rm|delete|restore|install`),
   `util::fnv1a`, `util::which`, `util::first_token`, `util::clip`, `util::visible_width`,
   `util::truncate_slug`, `worker::orchestrator_session_for_tui`, `worker::depth_of`,
   `registry::find`, `mcpconfig::install` vs `install_into_harness` vs `setup`.
2. **Duplication structurelle** — même logique écrite deux fois, qui divergera :
   - `harness_kind` existe en `src/main.rs:379` **et** `src/mcpconfig.rs:146`. Sont-elles
     identiques ? Si non, quelle divergence est un bug ?
   - trois façons de trouver un worker : `registry::find` (`src/registry.rs:131`),
     `main.rs:751 find_agent`, `mcp.rs:366 find`. Les erreurs sont-elles les mêmes ? Les cas
     « absent » vs « illisible » sont-ils traités pareil ?
   - deux façons de trouver la session de l'orchestrateur : `worker::orchestrator_session`
     et `worker::orchestrator_session_for_tui`.
   - parsing d'arguments : `main.rs` traite `--root`, `--socket`, `--json`, `--forget` à
     plusieurs endroits (`sub_args`, `tail`). Combien de boucles de parsing distinctes ?
3. **Abstraction morte** — paramètres jamais utilisés autrement que par un appelant, `bool`
   qui devrait être un enum, `Option<String>` qui encode trois états, structs à moitié
   construites (`mcp_args: &[]` dans 5 tests de `config.rs` — que teste-t-on encore ?).
4. **Erreurs avalées** — 29 `let _ =` dans `src/` (`term.rs` 7, `tmux.rs` 7, `mcpconfig.rs` 7,
   `mcp.rs` 3, `util.rs` 2, `worker.rs` 2, `main.rs` 1). Pour chacun : l'échec est-il
   volontaire (cleanup) ou cache-t-il un bug (écriture perdue, session restée ouverte, config
   non installée) ? Classe-les : **intentionnel / acceptable / bug**.
5. **Tests qui ne testent rien** — assertions tautologiques, tests qui re-pinnent une
   implémentation, tests dupliqués. Cite le test et la ligne.
6. **Poids mort textuel** — commentaires qui décrivent un comportement qui n'existe plus
   (vérifie au moins 5 commentaires au hasard en lisant le code qu'ils commentent), doc README
   en désaccord avec le CLI (`mx worker list --json` existe ? `mx capture` nu ? vérifie `--help`).

## Règles

- Aucune modification de `src/`, `tests/`, `README.md`. Tu livres un rapport + éventuellement
  un script jetable dans `/tmp`. Si tu veux prouver la suppression, copie le fichier dans
  `/tmp` et patche la copie, pas l'original.
- Chaque « mort » doit être accompagné de la commande de vérification et de sa sortie.
- Ne recopie pas la review précédente (`reviews/00-SYNTHESIS.md` couvre 8 slices fonctionnels).
  Ton angle est la dette, pas les bugs fonctionnels — mais si une suppression révèle un bug
  (duplication divergente), c'est le jackpot : documente-le.

## Livrable

`reviews/r2/03-code-mort.md`, en français :
- un tableau de bord chiffré : « N items morts / ~M lignes supprimables », « D duplications,
  dont K divergentes (bugs latents) », « E erreurs avalées, dont B bug » ;
- un plan de suppression ordonné (quoi, où, ce qui casse, comment vérifier) ;
- les constats détaillés avec `fichier:ligne` et preuve d'appelants ;
- maximum 250 lignes utiles.
