# Slice 1 — Sécurité

Tu es `mx` (Rust, zéro dépendance externe, ~6700 lignes dans `src/`), un dashboard tmux qui
lance des harness de code (claude, codex, pi, omp) avec des tâches fournies par un agent
orchestrateur. Modèle de menace réel : **le texte de tâche, les noms de workers, les chemins de
projet et les fichiers `.multiplexeur/workers/*.json` sont du contenu non fiable** qu'un agent
LLM ou un dépôt cloné peut faire arriver dans le système. Les harness tournent sous le compte
de l'utilisateur, sans sandbox.

## Périmètre

`src/tmux.rs` (spawn/send-keys/capture, ciblage des sessions), `src/worker.rs` (spawn, kill,
restart, send), `src/mcpconfig.rs` (écriture MCP dans les configs Claude/Codex/OMP/pi),
`src/registry.rs` (parse JSON maison), `src/mcp.rs` (serveur MCP stdio), `src/config.rs`
(parse TOML maison, validation), `src/main.rs` (dispatch CLI, parsing argv).

## Ce qu'on attend de toi

Trouve des vulnérabilités **exploitables**, pas des « best practices ». Pour chacune :
- chemin d'attaque concret depuis une entrée non fiable jusqu'à l'effet (injection de shell,
  écriture hors du projet, exécution de binaire arbitraire, écrasement de config utilisateur,
  fuite de secrets, DoS du dashboard) ;
- la ligne exacte `fichier:ligne` ;
- une **preuve** : soit un test/commande exécuté avec sa sortie, soit un raisonnement qui cite
  le code qui neutralise l'entrée (et pourquoi il neutralise).

Axes à couvrir obligatoirement :
1. **Quoting / argv** — comment `task`, `name`, `command`, `args`, `session_prefix`, `return_key`
   atteignent `Command::new`/`sh -c`/`tmux send-keys`. Un nom de worker qui commence par `-`
   peut-il devenir un flag ? Un nom avec `\n` peut-il injecter une commande tmux ?
2. **Ciblage tmux** — exact-match partout ? Que se passe-t-il sur un socket tmux partagé
   (`[general] socket`), une session qui n'appartient pas à mx, un nom de session contrôlé par
   l'attaquant ?
3. **Écritures disque** — `atomic_write`, `mcpconfig::setup/install`, `install_into_harness` :
   une entrée peut-elle faire écrire hors de `root`/`HOME` (traversée `..`, nom absolu, symlink
   suivi, `CODEX_HOME` contrôlé) ? Écrasement de config utilisateur existante ?
4. **Parseurs maison** — `registry.rs` JSON et `config.rs` TOML : profondeur, taille, allocations,
   panics, comportements divergents du vrai parseur.
5. **MCP stdio** — un client peut-il faire exécuter autre chose que les tools prévus, lire des
   fichiers arbitraires via un argument, ou faire planter le serveur ? Vérifie le framing.
6. **Secrets** — `mx worker capture`, `--json`, logs, instructions injectées dans les configs :
   quelque chose qui fuit des variables d'environnement ou des tokens ?

## Règles

- Tu peux lancer `cargo build --offline`, `cargo test --offline`, et exécuter `./target/debug/mx`
  avec `--root`/`--socket` pointant vers `/tmp` **uniquement**. N'utilise jamais le vrai
  `.multiplexeur/` du projet ni le tmux serveur par défaut (`-L /tmp/mx-review-<ton nom>`).
- Ne modifie **aucun** fichier de `src/`, `tests/`, ni la config. Tu produis un rapport, pas un
  patch. Les seuls fichiers que tu écris sont ton rapport et tes scripts jetables dans `/tmp`.
- Un `reviews/` contient une review précédente en 8 slices (`reviews/00-SYNTHESIS.md`). Elle a
  déjà documenté : `tools/list` multi-ligne, `args = []` pour codex, récursion JSON sans garde,
  injection via `send-keys` avec `\n`, `kill-session` sur des sessions non-mx. **Ne les re-liste
  pas** : pour chacun, en une ligne, dis si c'est corrigé (avec la ligne de code) ou toujours
  présent. Puis va au-delà : ce qui reste après ces correctifs.
- Si tu ne trouves pas de faille sur un axe, dis-le explicitement avec la preuve négative
  (ex. « les args passent par `Process::new(...).arg(...)`, jamais `sh -c`, donc pas d'injection
  shell — vérifié en exécutant ... »). Un axe vide sans preuve n'est pas acceptable.

## Livrable

`reviews/r2/01-securite.md`, en français, avec :
- une table `sévérité | titre | fichier:ligne | preuve | correctif en une phrase` ;
- puis une section par constat : entrée non fiable, chemin, effet, preuve (sortie de commande
  citée verbatim), correctif recommandé (code, pas intention) ;
- une section « axes vérifiés sans faille » avec la preuve négative ;
- maximum 250 lignes utiles, pas de remplissage.
