# mx × corpus Codex — audit de conformité

Base : 194 pages de docs officielles (`/tmp/codex-docs/md/docs/`), CLI `codex-cli 0.167.1`,
schémas JSON-RPC générés par le binaire (`/tmp/codex-docs/schema-exp/`), et **sondes live**
sur le binaire installé. Chaque constat ci-dessous a été reproduit, pas déduit.

---

## P0 — cassent une session réelle

### 1. `tool_timeout_sec = 60` tue `wait_workers` au-delà de 60 s

| lieu | valeur |
|---|---|
| `src/mcpconfig.rs:111` (bloc launch-args) | `tool_timeout_sec=60` |
| `src/mcpconfig.rs:210` (bloc `~/.codex/config.toml`) | `tool_timeout_sec = 60` |
| `src/mcp.rs:299` (`wait_workers`) | `.unwrap_or(45).clamp(1, 120)` |

Codex applique le timeout par serveur côté client. Preuve : serveur MCP factice avec
`tool_timeout_sec=20` et un outil dormant 70 s →

```
tool call error: tool call failed for `slow/sleepy`
Caused by:
    timed out awaiting tools/call after 20s
```

Conséquence : tout `wait_workers` demandé entre 61 et 120 s est coupé net, et le modèle reçoit
une erreur au lieu du résultat. Les deux bornes doivent être dérivées l'une de l'autre.

### 2. `mx install codex` corrompt `~/.codex/config.toml` quand `developer_instructions` est multi-ligne

`rewrite_codex_config` (`src/mcpconfig.rs:316-367`) supprime les lignes commençant par
`developer_instructions` mais **ne consomme pas la valeur multi-ligne TOML** (`"""…"""`).

Entrée :

```toml
developer_instructions = """
Always run the linter.
Never touch main.
"""
```

Sortie de `mx install codex` (avec `CODEX_HOME` isolé) :

```toml
Always run the linter.
Never touch main.
"""

developer_instructions = "You have the mx worker tools: …"
```

Codex refuse alors de démarrer :

```
Error loading config.toml:
/tmp/fakehome/config.toml:4:8: key with no value, expected `=`
```

C'est le seul constat qui **empêche Codex de fonctionner**, pas seulement mx. Fix : parser la
valeur (gérer `"""`, `'''`, littéraux multi-lignes, tableaux) ou ne jamais réécrire un fichier
qu'on n'a pas produit ; au minimum détecter la forme multi-ligne et abandonner avec un message.

### 3. Le parseur JSON de `registry` rejette les flottants que le schéma annonce

`src/registry.rs:453-464` :

```rust
while matches!(self.peek(), Some('0'..='9' | '-')) { self.pos += 1; }
raw.parse::<u64>()   // ni '.', ni 'e', ni dépassement
```

Le schéma de `wait_workers` déclare pourtant `"timeout_seconds":{"type":"number"}`
(`src/mcp.rs:460`). Preuve :

```
→ {"id":2,"method":"tools/call","params":{"name":"wait_workers","arguments":{"timeout_seconds":1.5}}}
← {"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"parse error"}}
```

Le `id` est `null` : la réponse ne peut pas être corrélée, la requête entière est perdue. Même
effet sur `{"limit":-1}`. Fix : `f64` (ou `i64` + `f64`) et `type: "integer"` dans le schéma si
les flottants restent interdits.

### 4. `initialize` ne négocie pas `protocolVersion` et n'expose pas `instructions`

`src/mcp.rs:93` renvoie en dur `"protocolVersion":"2024-11-05"` quel que soit ce que le client
demande. Preuve : `initialize` avec `2025-06-18` → réponse `2024-11-05`.

Ce que dit le corpus : `manual.md:26995` documente le champ `instructions` de l'`InitializeResult`
(spec `2025-06-18`), et les exemples du manuel utilisent `2025-03-26` (`manual.md:29919`) puis
`2026-01-26` (`manual.md:30550`). Codex et Claude tolèrent le décalage, mais :

- `instructions` est le **seul canal agnostique du harness** pour dire « tu as ces outils ».
  `AGENTS.md` n'est lu que par Codex/Claude ; `pi` et un futur harness n'auront rien.
- Un client strict qui refuse `2024-11-05` voit le serveur comme incompatible.

Fix : renvoyer la version demandée si elle est connue, sinon la plus haute supportée, et remplir
`instructions` avec `instructions_text()`.

---

## P1 — dégradent la qualité sans casser

### 5. Le harness `codex` par défaut n'envoie aucun brief — le commentaire est faux

`src/config.rs:95-102` :

```rust
// Codex treats -c/--enable/--disable as command-line config overrides and then
// refuses the shared background server.
// ... the worker brief stays out of argv.
brief_args: vec![],
```

Démenti par sonde : `codex -c developer_instructions=… --no-daemon -a never -s read-only exec …`
fonctionne. `-c` + `--no-daemon` + `-a`/`-s` se combinent sans erreur (probe `bp3`/`bp4`, y
compris avec `#`, `\` et `"` dans le brief non quoté). Le vrai mécanisme est documenté :
`--no-daemon` est incompatible avec `--remote` et `codex agents` (`manual.md:17686`), rien d'autre.

Conséquence : hors du repo `multiplexeur` (qui corrige via `.multiplexeur/config.toml:41`), tout
worker codex démarre **sans** la phrase qui lui apprend que les outils mx existent. Fix : mettre
`brief_args: vec!["-c", "developer_instructions={brief}"]` par défaut, comme le fait déjà le
config du projet.

### 6. `-a never` + `default_tools_approval_mode="approve"` = approbation inopérante

Preuve end-to-end : `codex --no-daemon -a never -s read-only -c 'mcp_servers.mx={…default_tools_approval_mode="approve"}' exec … "Call mx list_workers"`
→ `mcp: mx/list_workers started` / `completed`, aucune demande d'approbation, 13 434 tokens.

`approve` est donc du décor tant que l'agent tourne en `never`. La voie documentée pour un agent
autonome qui garde un garde-fou est `--approve-for-me` (= `workspace-write` + `on-request` +
`auto_review`, `docs/sandboxing/auto-review.md`). À choisir explicitement, pas par accident.

### 7. L'écran alterné de Codex vide `read_worker`

Mesure sur un vrai worker mx (codex par défaut) :

| | `alternate_on` | `history_size` | lignes capturées (`-p`, `-S -200`) |
|---|---|---|---|
| codex par défaut | `1` | `0` | 24 / 24 |
| codex `--no-alt-screen` | `0` | `9` | 24 viewport, **33 avec `-S -200`** |

Le worker avait imprimé 30 nombres : 15 seulement sont restés dans le viewport, le reste est
parti avec l'écran alterné. `src/tmux.rs:327-352` a déjà contourné le symptôme (capture simple
puis repli `-a`), mais aucune option n'empêche la perte. Fix documenté : ajouter
`--no-alt-screen` (ou `-c tui.alternate_screen="never"`, `docs/config-file/config-reference.md:1618-1622`)
aux args par défaut du harness codex. C'est ce que `wait_workers` attend aussi : son heuristique
« hash stable 6 s » lit le viewport, donc elle rate tout ce qui défile.

### 8. Trois sources de vérité incohérentes sur la liste des outils

| source | contenu |
|---|---|
| `src/mcp.rs:451-464` (`tools/list`) | 9 outils, inclut `back_to_orchestrator` |
| `enabled_tools` (`src/mcpconfig.rs:111`, `:210`) | 8 outils, **sans** `back_to_orchestrator` |
| `instructions_text()` (`src/mcpconfig.rs:30-47`) | 7 outils, **sans** `wait_workers` |
| `tools/mx-omp.ts` (7 `registerTool`) | 7 outils, **sans** `wait_workers` |
| `brief()` (`src/config.rs:795-819`) | recommande explicitement `wait_workers` |

Un modèle à qui on ordonne « utilise `wait_workers` » puis dont on cache l'outil va poller
`list_workers` en boucle — exactement ce que `wait_workers` existe pour éviter. Et
`back_to_orchestrator` est annoncé, jamais activé, et son implémentation se limite à renvoyer une
phrase (`src/mcp.rs:381`). Fix : une seule constante, réutilisée par les quatre sites.

### 9. `claude` et `pi` n'ont aucun outil mx

`setup_for_worker` (`src/mcpconfig.rs:86-160`) ne câble que `omp` et `codex` ; tout le reste
renvoie un setup vide, et `mx mcp install` imprime `not supported yet`. Ces deux harnesses ne
reçoivent donc que le brief texte, sans appel d'outil possible : la hiérarchie `spawn_worker` /
`wait_workers` y est indisponible. C'est cohérent avec le README (`README.md:209`) mais le brief
les mentionne quand même — d'où des appels hallucinés. Fix : soit brancher `claude` sur un
`--mcp-config` (Claude accepte un serveur stdio par fichier/flag), soit filtrer le brief par
harness.

---

## P2 — dette, pas de bug visible

| # | constat | preuve |
|---|---|---|
| 10 | `{root}` est déclaré dans `Vars` mais aucune branche de `expand()` ne le résout → placeholder mort | `src/config.rs:279` vs `src/config.rs:296-310` |
| 11 | Sections TOML inconnues absorbées en silence, pas d'équivalent `--strict-config` | `Config::parse`, `Section::Ignored` |
| 12 | `list_workers` réécrit `status` en mémoire (`exited`/`waiting`) sans persister → deux appelants voient deux vérités | `src/mcp.rs:164-205` |
| 13 | Codex expose un hook `notify` (`agent-turn-complete`, JSON sur argv) ; mx ne l'utilise pas et garde l'heuristique « hash stable 6 s » | `docs/notifications.md`, `src/mcp.rs:317-345` |
| 14 | Un harness dont le binaire manque n'est détecté qu'après création de la session tmux, en texte brut | probe : `command not found: no-such-binary-xyz` remonté comme « harness exited immediately » |
| 15 | `status` accepté par `set_worker_status` n'est validé par aucune énumération partagée avec `status_label()` | `src/mcp.rs:462`, `src/registry.rs:26-38` |

---

## Ce qui est déjà conforme (ne pas « corriger »)

- Le bloc launch-args reprend les vraies clés Codex : `command`, `args`, `startup_timeout_sec`,
  `tool_timeout_sec`, `enabled_tools`, `default_tools_approval_mode` (`docs/extend/mcp.md:370-390`).
  `codex mcp list` l'accepte : `mx  mx  mcp --parent probe  -  -  enabled  Unsupported`
  (`Unsupported` est la valeur normale pour l'auth d'un serveur stdio).
- `--no-daemon` autour d'un `-c` par worker est le bon choix : sans lui, tous les workers
  partageraient le même serveur daemon et leur `--parent` serait écrasé.
- Passer `--parent` en argument de lancement plutôt que par `MX_AGENT` est correct — l'env d'un
  serveur MCP enfant n'est pas garanti (commentaire `src/mcp.rs:143-147`).
- Écrire `developer_instructions` en clé racine (avant la première table) est nécessaire : TOML
  le lie sinon à `[mcp_servers.mx]`. Le bug n°2 porte sur la **valeur**, pas sur la position.
- `enabled_tools` en liste blanche plutôt que `disabled_tools` : le bon choix pour un serveur qui
  grossit.
