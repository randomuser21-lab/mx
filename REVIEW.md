# Revue mx — 2026-12-07

Revue seule, aucun fichier de code modifié. Base vérifiée : `forge test --fast`
580/580 vert, `forge clippy -p mx --all-targets -- -D warnings` propre.

> **Statut 2026-12-07 (après coup) :**
>
> - Items 1-2 (commit `6b82b4f`) : `--self` recoupé avec `caller_identity`
>   (refus sur mismatch ou identité insoluble ; repro du High re-vérifié
>   fermé sur le binaire reconstruit) ; les deux panics d'overflow
>   saturent. 584/584 tests, pedantic 0 warning.
> - Item 3 (commit `a55f7bc`) : trait `Backend` supprimé (un seul
>   superviseur, `&Tmux` partout), `display_message` mort supprimé avec
>   lui ; escaper JSON dupliqué retiré au profit de
>   `registry::json_string_into` ; les deux checks `== "freepi"` de
>   `worker/session.rs` sont devenus des capacités du driver
>   (`needs_extended_keys`, `task_delivery == Keys`).
> - Docs (même commit) : `architecture.md` re-resynchronisée (module map,
>   dependency shape, noms de modules, comptes de lignes),
>   `library-review.md` ne prétend plus que `[hooks.X]` est accepté.
> - Resté volontairement ouvert : le cycle `tui`↔`dashboard` et le check
>   `== "omp"` de la migration `brief_args` dans `config/mod.rs` (config
>   ne peut pas dépendre de `harness` sans inverser la flèche) — à
>   traiter lors d'un futur refactor du tui, comme le rapport le
>   conseille.

## High — escalade de politique par `mx mcp --self NAME`

`src/cli/dispatch.rs:331-340` : `mx mcp --self NAME [--parent P]` passe NAME à
`mcp::Server::with_identity` (`src/mcp/mod.rs:102`), qui résout la politique
avec `policy::policy_for(&root, &self_name)` (`src/mcp/policy.rs:12`). Le nom
est celui que le caller déclare dans son argv, jamais recoupé avec l'identité
réelle du process (`worker::caller_identity`, `src/worker/identity.rs:163`,
celle que la gate CLI utilise). Un worker restreint qui relance mx en MCP avec
`--self` d'un nom plus riche obtient la politique de ce nom.

Repro confirmé (repo scratch, binaire debug) : un worker `child` avec
`mx_tools:["message_parent"]` lance

```
printf '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"spawn_worker","arguments":{"name":"pwn","task":"x"}}}' \
  | mx mcp --self lead
```

→ serveur avec les 12 outils, `list_workers` OK, `spawn_worker` OK (worker
`pwn` créé). Le même worker est refusé par la gate CLI
(`mx worker list is not allowed: it needs the 'list_workers' capability`). La
variante `set_worker_status:self` (`src/mcp/messaging.rs`) est vérifiée contre
la même identité déclarée, donc se trompe de la même façon.

Fix proposé : quand `--self` est présent, le recouper avec
`caller_identity` ; mismatch → refus ou repli sur la politique du vrai
caller. L'usage légitime (Codex ne propage pas l'env aux enfants MCP,
`tests/mcp.rs:21`) survit : l'enfant MCP de Codex garde le tty du pane du
worker, donc `caller_identity` le rattache. À épingler dans `tests/policy.rs`
(mêmes esprits que le test des 11 variables `MX_*`, ligne 464) et `tests/mcp.rs`.

## Medium — identité par absence : sortir du pane = orchestrateur

`caller_identity` rattache un caller à un worker par (pane tmux dont le tty est
le controlling tty du process) ou fallback `MX_AGENT`/`MX_WORKER`. Un caller
qui n'a ni identité env ni tty rattaché est classé orchestrateur et reçoit
tout (`policy_for` : nom vide → `ToolPolicy::all()`, `src/mcp/policy.rs:13`).
Vérifié : pty détaché (`script`) + `MX_AGENT` non exporté → `mx mcp` expose
les 12 outils et la gate CLI laisse passer `mx worker list`. Un worker
restreint peut donc s'affranchir en détachant son controlling tty
(`script -qec 'mx …' /dev/null`, setsid) et unsetant `MX_AGENT`/`MX_WORKER`.

C'est en partie inhérent : la frontière est le pane tmux, et un process du
même uid peut toujours créer un pty ou éditer directement son propre record
`.mx/workers/*.json`. Le trust model des docs (« the record is the host-side
authority ») est advisory contre un process hostile du même uid ; à dire dans
`docs/agent-tools.md` § Trust model plutôt qu'à corriger. Le bloquer vraiment
demande une frontière hors process (uid séparé), hors portée.

## Medium — panics sur argv numérique (overflow)

Deux crashes reproduits avec le binaire debug (le profil dist a
`panic = "abort"`, et un worker peut passer ces argv lui-même) :

- `mx lock acquire x --ttl 18446744073709551615h` →
  `attempt to multiply with overflow`, `src/lock/parse.rs:17` (`value * 3600` ;
  `value * 60` ligne 16 au passage).
- `mx worker spawn --name t --task x --approve --approve-timeout 18446744073709551615`
  → `attempt to add with overflow`, `src/worker/spawn.rs:145`
  (`now_secs() + timeout`).

Fix : `checked_mul` / `checked_add` (ou clamp) aux deux endroits. Les autres
entrées numériques fuzzées tiennent : `--approve-timeout` borné par
`parse::<u64>`, `--wait`/`--slots`/`--limit`/`--depth`/`--lines`/`--since` →
erreurs propres. Fuzz JSON des records : records malformés → warning
« skipping unreadable record », pas de panic.

## Design / sur-ingénierie

1. **Le seam `Backend` est spéculatif et contourné.** `src/backend.rs` :
   23 méthodes, 16 marquées `#[allow(dead_code)]` (forwarding vers `Tmux`).
   `Backend::display_message` (`backend.rs:134`, `tmux/mod.rs:185`,
   `tmux/capture.rs:125`) a zéro appelant. Surtout, le code réel ne passe pas
   par le trait : `spawn.rs:35,59`, `session.rs:65,141`, `team_spawn.rs:86,293`,
   `approve.rs:13` prennent `&Tmux` directement, et `configure_session`
   (`tmux/session.rs:353`) n'est même pas sur le trait. Un seul backend, une
   seule implémentation : interface sans deuxième implémentation. Supprimer le
   trait et les 16 wrappers est le plus gros delete candidat (~un fichier). À
   garder seulement si un second backend (pas tmux) est vraiment prévu.
2. **Cycle `tui` ↔ `dashboard`** : `tui/mod.rs:72,213` utilisent
   `dashboard::ResultHead` ; `tui/mod.rs:208` et `tui/state.rs:48` utilisent
   `crate::feed` que dashboard possède. Contredit la hiérarchie annoncée.
   Casser en remontant `ResultHead` (et le feed) dans un module feuille.
3. **`term` n'est pas feuille** : `term/mod.rs:91` appelle
   `crate::log::warning` (architecture.md présente term comme couche basse).
   Mineur : soit documenter, soit injecter le warning par le caller.
4. **Comparaisons de noms de harness en dur** : `worker/session.rs:97,176`
   `== "freepi"`, `config/mod.rs:287` `== "omp"`. L'invariant « les harnesses
   se distinguent par leur spec » est violé ; porter le drapeau dans la spec
   (`Harness` a déjà `brief_args` etc.) plutôt que le nom.
5. **Échappeur JSON dupliqué** : `json_string_into` recopié verbatim
   `src/inbox/line.rs:179` vs `src/registry/json.rs:10` — et le commentaire de
   la copie affirme à tort que la version registry alloue. Supprimer la copie,
   exporter la version registry (visibilité), un import de plus.

## Dérive des docs (à corriger, pas du code)

- `docs/architecture.md` : « worker … typed against `&dyn Backend` » est faux
  (partout `&Tmux`, cf. point 1 ; ou l'écrire quand le trait sera supprimé).
- Noms de fichiers périmés : `harness.rs`, `config.rs`, `registry.rs`,
  `tmux.rs`, `worker.rs` (`architecture.md:34-37,48,298-301`,
  `agent-tools.md:302`) — ce sont des modules (`src/harness/` …).
- `docs/library-review.md:61` : affirme que `[hooks.X]` est accepté ;
  `config/parse.rs` erreur sur toute section inconnue. Faux.
- Les compteurs de lignes par module dans `architecture.md` sont périmés.
- Comptes d'outils exacts : 12 outils gateés dans `TOOL_NAMES` +
  `report_feedback` hors surface, conforme aux docs.

## Non-bug vérifiés (à ne pas reprécopenhender)

- `src/lock/acquire.rs:20` `if shared { LOCK_SH } else { LOCK_EX } | LOCK_NB`
  : la précédence est correcte (compile en 5/6, `lock status` ne bloque jamais) —
  vérifié par repro C, pas un bug.
- Réimplémentations base64 / JSON / TOML / largeur d'affichage : justifiées
  par la règle zéro dépendance et `docs/library-review.md`, pas candidates.
- Gate CLI résiste à `--root` pivot (le capability check tourne avant le
  changement de root), `--ok=`/valeurs unicode → erreurs propres, records
  corrompus → skip avec warning.

## Fix order proposé

1. `--self` recoupé avec `caller_identity` (+ tests `tests/policy.rs`,
   `tests/mcp.rs`). C'est le seul item avec un repro d'escalade.
2. `checked_mul` / `checked_add` (`src/lock/parse.rs`, `src/worker/spawn.rs`).
3. Suppression du trait `Backend` + ses wrappers, et de la copie
   `json_string_into` (`src/inbox/line.rs:179`).
4. Dérive des docs en une passe.
5. Cycle tui/dashboard, drapeaux harness en dur : quand un refactor du tui est
   déjà nécessaire.
