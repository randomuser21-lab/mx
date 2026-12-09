# SPEC-02 — Contrat gelé de résolution d'identité

> Statut : **gelé pour ID-01..04 et CF-04** (Phase 0 du plan de correction).
> Base vérifiée : `main` @ `84e9b23` (worktree `fix/spec-identity`, créé depuis
> `/home/lancelot/projet/mx`). SPEC-02 ne modifie **aucun code** : ce document
> fige le type, l'algorithme de détection, la matrice policy/parent et les
> signatures que ID-01..04/CF-04 doivent implémenter, dans cet ordre, par un
> seul owner (groupe mutex M-IDENT).
>
> Références plan (non commité, lu en chemin absolu) :
> `CORRECTION-PLAN.md:99-106` (SPEC-02), `:151-178` (ID-01..04), `:481-483`
> (CF-04), `:69-75` (DEC-01). Le seul sous-cas non clos par ce gel est le bras
> « NoTty sans env » de DEC-01 (§5) ; il ne bloque que ID-04.

---

## 1. Le problème : `Option<String>` fusionne au moins quatre cas

Aujourd'hui `worker::caller_identity(root) -> Option<String>`
(`src/worker/identity.rs:146-154`) écrase quatre situations dans deux valeurs :

| Valeur actuelle | Cas réels fusionnés | Preuve |
|---|---|---|
| `Some(name)` | worker résolu par pane **ou** nom env en no-tty (record peut être absent) | `identity.rs:147-149,153` |
| `None` + tty présent | orchestrateur (tty non matché) **et** pane sans record | `identity.rs:150-152` + `worker_for_session` (`:202-208`) exige le record |
| `None` sans tty | orchestrateur headless/sans env **et** worker qui a détaché tty+env | `identity.rs:153` + `controlling_tty` (`:215-231`) |

Conséquences vérifiées dans le code, que ce contrat doit rendre impossibles :

1. **Pane sans record = orchestrateur en CLI.** Le tty matche un pane mais
   `worker_for_session` ne trouve aucun record (`identity.rs:175,193`) : la
   boucle continue, `caller_from_pane_or_tty` rend `None` (`:199`), tty présent
   ⇒ `None` (`:150-152`), et `enforce_worker_policy_for` laisse passer
   (`src/commands/policy.rs:77-79`). Cela contredit le commentaire du même
   fichier (`:33-36`, « a pane whose record was deleted is restricted to
   nothing ») et `docs/agent-tools.md:418-419`.
2. **Même cas = `all()` en MCP.** `Server::new` fait
   `caller_identity(...).unwrap_or_default()` (`src/mcp/mod.rs:78`), donc
   `agent == ""`, et `policy_for` rend `ToolPolicy::all()` pour un nom vide
   (`src/mcp/policy.rs:13-15`).
3. **Record absent incohérent selon la surface.** Nom env sans record :
   CLI ⇒ policy vide (`commands/policy.rs:83`), MCP ⇒ vide
   (`mcp/policy.rs:23`), mais `enforce_objective_policy` ⇒ passe
   (`commands/policy.rs:55-57`).
4. **Parent de spawn décidé par l'env seul (CLI).** Single :
   `parent: None` (`src/commands/spawn.rs:159`) puis
   `infer_parent` env (`identity.rs:239-251`, via
   `src/worker/spawn_support.rs:307-314`) ; env dépouillé ⇒ parent `""` ⇒
   `inherited_tools` rend `all()` (`src/worker/mod.rs:51-57`) : un worker
   pane-restreint qui détient `spawn_worker` enfante un worker sans restriction.
   Team : `MX_PARENT` d'abord, sinon env (`spawn.rs:412-426`) ⇒ membres
   rattachés au grand-parent (corrigé côté MCP, `src/mcp/tools.rs:114-121`).
5. **Relectures env divergentes hors gate.** `inbox_caller`
   (`src/commands/channel.rs:15-26`) réintroduit l'env même avec tty ;
   `status` utilise `env_agent` (`src/commands/status.rs:92-104`,
   `commands/policy.rs:153`). Ces classifications sont le périmètre ID-06 ;
   ce contrat fige leur entrée (le `Caller` résolu), pas leur logique.

## 2. Le type gelé

```rust
// src/worker/identity.rs — nouveau, remplace caller_identity
pub(crate) enum Caller {
    /// Worker résolu. `via: Pane` = tty du process matché sur un pane tmux
    /// dont la session a un record. `via: EnvFallback` = seulement construit
    /// quand controlling_tty() est None et MX_AGENT/MX_WORKER nomme un
    /// record existant (voir §3, étape 3) : via ne sert qu'aux logs/tests.
    Worker { name: String, via: CallerVia },
    /// controlling tty (pts) présent, aucun pane ne matche : terminal humain
    /// / dashboard. L'env est ignoré, même s'il nomme un worker.
    Orchestrator,
    /// Le tty matche un pane tmux, mais aucun record ne porte cette session
    /// (record supprimé, registry illisible). Preuve positive d'appartenance
    /// à un pane worker, sans nom invocable.
    PaneWithoutRecord { tty: String, session: String },
    /// Aucun controlling tty. `env_name` = MX_AGENT sinon MX_WORKER
    /// (trimés, non vides), sinon None. C'est un nom *déclaré*, pas encore
    /// un Worker : il ne devient effectif qu'après lookup du record (§4).
    NoTty { env_name: Option<String> },
}

pub(crate) enum CallerVia { Pane, EnvFallback }
```

`resolve_caller` ne retourne jamais `Worker{via: EnvFallback}` directement :
la conversion `NoTty{Some}` + record existant → `Worker{via: EnvFallback}`
se fait dans `policy_for_caller` / `spawn_parent`, après le lookup record.

Helpers gelés (signatures §7) :

- `Caller::claimed_name(&self) -> Option<&str>` — `Worker` ⇒ son nom ;
  `NoTty{Some(n)}` ⇒ `n` ; autres ⇒ `None`. Nommer « claimed » partout où un
  lookup record reste requis (ne jamais traiter un claimed comme résolu).
- `Caller::spawn_parent(&self, root: &Path) -> Result<String, String>` —
  parent à inscrire dans `SpawnRequest.parent` (voir §4) ; `Err` explicite
  pour `PaneWithoutRecord` et `NoTty{Some}` sans record.
- `policy_for_caller(root: &Path, caller: &Caller) -> ToolPolicy` — source
  unique CLI+MCP (remplace `commands/policy.rs:80-84` et
  `mcp/policy.rs:12-25`).

`SpawnRequest.parent: Option<String>` (`src/worker/mod.rs:22`) reste inchangé :
`None` = inférence legacy (chemins internes restart/restore, §4), `Some("")` =
racine explicite, `Some(name)` = parent explicite. ID-01 fait passer aux
surfaces spawn CLI/MCP toujours un `Some(..)` issu du `Caller`.

## 3. Algorithme de détection gelé (remplace `identity.rs:146-208`)

Ordre inchangé, seule la perte d'information disparaît :

1. `tty = controlling_tty()` (`identity.rs:215-231`) : `/proc/self/stat`,
   champ 7 ; `Some("/dev/pts/N")` ssi major == 136 ; `None` si 0, autre major,
   ou lecture impossible.
2. **Si `tty` est `Some`** — chercher le pane dont `pane_tty == tty`, jamais
   `TMUX_PANE` (spoof frère/sœur déjà épinglé, `identity.rs:164-170` et test
   `:423-491`) : serveur `MX_TMUX_SOCKET` d'abord (`:171-181`), puis tous les
   sockets du socket dir (`:182-199`). Le **premier match tty fait foi** :
   - `worker_for_session(root, session)` (`:202-208`) trouve un record
     (erreur de listing = absent, fail-closed) ⇒ `Worker{name, via: Pane}` ;
   - aucun record pour cette session ⇒ **`PaneWithoutRecord{tty, session}` et
     STOP** (ne pas continuer la boucle, ne pas retomber sur l'env, ne pas
     rendre `Orchestrator`) ;
   - aucun pane ne matche ⇒ `Orchestrator` et STOP (l'env est ignoré : c'est
     la sémantique déjà pinnée visée par TST-03, plan `:136-137`).
3. **Si `tty` est `None`** (pipe, setsid, host non-Linux) :
   `NoTty{ env_name: env_nonempty("MX_AGENT").or_else(|| env_nonempty("MX_WORKER")) }`
   (`identity.rs:153,156-161` ; trim + non-vide, source unique — supprimer le
   doublon non-trimé `env_agent`, `commands/policy.rs:27-32`, lors de ID-06).

`caller_from_pane_or_tty` est refactoré en résolution totale interne
(match / sans-record / no-match) ; `worker_for_session` est réutilisé tel quel.

## 4. Matrice sémantique gelée

Policy par cas : `Worker` ⇒ record (`mx_tools: None` ⇒ `all()`, `Some` ⇒
`from_names`), identique CLI (`commands/policy.rs:80-84`) et MCP
(`mcp/policy.rs:16-20`). `NoTty{Some}` ⇒ policy du record s'il existe, sinon
**vide**. `PaneWithoutRecord` ⇒ **vide, CLI et MCP** (ID-03 : sentinel
« restreint à rien », jamais `None`/orchestrateur). `Orchestrator` ⇒ `all()`.
`NoTty{None}` ⇒ voir §5.

| Cas | CLI (`enforce_worker_policy_for`, `commands/policy.rs:71-132`) | MCP (`Server`, `mcp/mod.rs:57-89` ; allowlist `:349-362`) | Parent spawn single | Parent spawn team |
|---|---|---|---|---|
| `Worker{name, Pane}` | policy du record ; mapping `tool_for_command` (`src/policy/tool_for_command.rs:7-49`) | idem via `policy_for_caller` | `Some(name)` | `Some(name)` (`spec.requests`, `src/worker/team.rs:236-247`) |
| `NoTty{Some}` + record | idem Worker (`via: EnvFallback`) | idem ; `--self name` accepté si match (§6 cas 6-8) | `Some(name)` — env seulement ici, jamais avec tty | `Some(name)` |
| `NoTty{Some}` sans record / erreur | policy vide : verbes gatés refusés (branche `:83` conservée) | policy vide (branche `mcp/policy.rs:23` conservée) | refusé avant `SpawnRequest` (gate vide) ; `spawn_parent` ⇒ `Err` | idem |
| `PaneWithoutRecord` | policy vide : **tout verbe gaté refusé, lectures comprises** (`list` refusé, ID-03) | policy vide : tout outil gaté refusé ; **jamais `all()` par `agent == ""`** | refusé ; `spawn_parent` ⇒ `Err` | refusé |
| `Orchestrator` | jamais restreint (`:77-79` devient le bras explicite) | `all()` (`mcp/policy.rs:13-15` devient le bras explicite) | `Some("")` racine explicite, depth 0 | `Some("")` |
| `NoTty{None}` | équivalent orchestrateur **averti** (§5) | équivalent orchestrateur **averti** (§5) ; `--self` refusé | `Some("")` + warning | `Some("")` + warning |

### Lectures vs verbes mutantes (gelé, inchangé sauf les bras ci-dessus)

- **Exemptions existantes conservées pour `Worker`** : lecture `status`
  non gatée (`commands/policy.rs:96-98`), lecture `objective`
  (`list/show`, `:45-51` — y compris pour sentinel/vide : le document est
  déjà dans le brief, `:37-43`), `submit-result` exempt de policy mais
  **soi-même seulement** (`:89-91` + `src/commands/status.rs:270-278` :
  `Worker{name}` ne peut soumettre que `name`).
- **`submit-result` pour `PaneWithoutRecord` / claimed sans record : refusé.**
  Pas de nom de record à cibler, pas d'auto-check possible ; l'exemption
  `:89-91` ne s'applique qu'à un `Worker` résolu (y compris `EnvFallback`
  avec record).
- **Feedback toujours ouvert** (`report_feedback` avant allowlist,
  `mcp/mod.rs:343-348` ; CLI `report` non gaté, `src/commands/feedback.rs:20-24`)
  pour tous les cas, sentinel compris. `feedback prune` (mutant admin,
  `feedback.rs:24-29`) : refusé pour tout `Worker`/claimed/sentinel, permis
  seulement `Orchestrator`/`NoTty{None}`.
- **Mutantes** = spawn/spawn-team/restore, send/message/broadcast, écritures
  `status`, approve/deny/kill/restart/prune, écriture `objective`, install/
  init/mcp-install. Pour un `Worker` restreint : mapping existant, `None` du
  mapping = refus (`tool_for_command.rs:43-48`). Pour sentinel/vide : refus
  par policy vide sur toute la surface gatée.
- **Garde self-kill** (`src/worker/kill.rs:24-26`) : ne matche que
  `Worker{name}` ; `PaneWithoutRecord` n'a pas de nom — garde inactive,
  documentée (le kill CLI est de toute façon refusé au sentinel par la gate).

## 5. NoTty sans env : branche DEC-01 gelée (à ratifier, bloque ID-04 seul)

Choix gelé : **`NoTty{env_name: None}` est un quatrième état, jamais confondu
avec `Orchestrator`, et n'est jamais un `all()` silencieux.**

- MCP sans `--self` : policy `all()` **avec avertissement visible une fois au
  démarrage** (`log::warning`, `src/log.rs`) et mention dans les instructions
  `initialize` ; parent spawn `Some("")`.
- CLI : laissé passer comme orchestrateur, warning au spawn seulement
  (pas de bruit par lecture).
- MCP avec `--self` : **refus inchangé** — une identité déclarée exige un
  `Worker` résolu matchant (§7) ; `NoTty{None}` et `Orchestrator` refusent.

Argument (pourquoi pas fail-closed) : le harness d'intégration lui-même
lance le binaire en pipe, env scrubée, sans pty
(`tests/common/mod.rs:135-158,23-42`) : le fail-closed casserait la surface
opérateur headless légitime pour ne fermer qu'un contournement same-uid que
DEC-01 de toute façon classe advisory (`REVIEW.md:69-74` : un process du même
uid peut fabriquer un pty ou éditer son record ; la frontière pane/record est
un garde-fou anti prompt-injection/erreur, pas une sandbox). La branche
fail-closed reste possible sans changer les signatures : seul le bras
`NoTty{None}` de `policy_for_caller`/`spawn_parent` bascule, décision humaine
DEC-01 (`CORRECTION-PLAN.md:69-75`) avant ID-04.

## 6. Matrice de tests requise (acceptation ID-01..04, TST-03, BASE-02)

| # | Scénario | Setup | Attendu gelé | Couvre |
|---|---|---|---|---|
| 1 | Worker restreint (capacité `spawn_worker`, reste `parent-only`), env `MX_AGENT/MX_WORKER` unset, spawn single CLI | pty réel (`tests/policy.rs:638-645` pattern) | enfant `parent=<worker>`, `mx_tools` hérité restreint, pas `all()` | ID-01 |
| 2 | Idem team CLI : membre demande `mx_tools=all` sous lead restreint ; membre sans demande | spec fichier | refus (`resolve_tools`, `spawn_support.rs:128-134`) / `parent=lead` pour l'autre | ID-02 |
| 3 | Record supprimé entre deux appels (« unlink » r09) | pane matché, record absent | `list` refusé CLI **et** MCP ; policy vide ; spawn refusé | ID-03, BASE-02 |
| 4 | tty enfant + `MX_AGENT=lead` | pty (`MX_FAKE_PANE_TTY`, `tests/common/mod.rs:89-97`) | résout l'enfant ; action lead-only refusée | TST-03 |
| 5 | tty présent non matché + `MX_AGENT=<worker>` | pty, pane de personne | `Orchestrator`, env ignoré (sémantique pinnée) | TST-03 |
| 6 | **Légitime préservé** : MCP pipe sans tty, `MX_AGENT=child`, `--self child --parent lead`, `spawn_worker` | `run_stdin` | `grand`: `parent=child`, `depth=2` (inchangé) | `tests/mcp.rs:20-35` |
| 7 | **Légitime préservé** : idem `read_worker inbox` scopé sous-arbre | helper `tests/mcp.rs:161-169` | enfant lit soi/descendants, sibling refusé (inchangé) | `tests/mcp.rs:176-236` |
| 8 | **Légitime préservé** : enfant MCP Codex sans env propagé mais **tty du pane conservé** | pty + `--self` matchant / mismatch | match ⇒ `Worker{Pane}` accepté ; mismatch ⇒ refus | `docs/agent-tools.md:282`, `REVIEW.md:53-56`, ID-01 cas « Codex/MCP inchangé » |
| 9 | `--self <nom plus riche>` relancé par un worker restreint | pane résolu ≠ déclaré | refus (comportement actuel `mcp/mod.rs:114-133`, messages adaptés aux nouveaux cas) | non-régression |
| 10 | `setsid` + env cleared, CLI `list`/`spawn` et MCP nu sans `--self` | no-tty, aucun env | §5 : passe + warning tracé ; `--self X` refusé | ID-04 |
| 11 | NoTty, `MX_AGENT=ghost` sans record | pipe | policy vide CLI+MCP, `list` refusé | ID-03/04 |
| 12 | Orchestrateur tty, spawn single + team | shell humain | `parent=""`, depth 0, `all()` hérité | ID-01/02 |
| 13 | Worker `mx_tools=None` (record sans policy) via pane | pty | `all()` inchangé (comportement historique) | non-régression |
| 14 | `submit-result` par worker `none` via pane ; par sentinel | pty / record unlink | soi-même permis, autre nom refusé ; sentinel refusé | §4 |
| 15 | `feedback report` par sentinel et par `none` ; `feedback prune` par sentinel | — | report permis ; prune refusé | §4 |
| 16 | `worker_for_session` ligne manquante mais session présente sur un **autre** socket (slow path) | fake multi-sockets (dépend TST-01) | premier match tty décisif, cf. §3.2 | ID-03 |

## 7. Signatures impactées (gelées)

| Fichier | Actuel | Gelé (ID concerné) |
|---|---|---|
| `src/worker/identity.rs:146` | `caller_identity(root) -> Option<String>` | `resolve_caller(root) -> Caller` (§2-3) ; `caller_from_pane_or_tty` devient résolution totale interne (ID-01..04) |
| `src/worker/identity.rs:239` | `infer_parent(Option<&str>) -> String` | **inchangée** : `Some(p)` explicite (restart/restore, `:235-238`) préservé ; `None` réservé aux chemins internes legacy, plus de décision spawn CLI/team (ID-01/02) ; `src/commands/list.rs:142` relève de ID-06 |
| `src/worker/identity.rs:265-268` | `orchestrator_session_for_tui(tmux, root) -> String`, `Config::load(...).unwrap_or_default()` | `-> Result<String, String>` ; l'appelant `src/dashboard/mod.rs:208` logue/propage au lieu d'un défaut muet (dernier cfg connu ou warning visible), jamais défaut silencieux en pleine session (CF-04, après ID-03) |
| `src/commands/policy.rs:11-22,71-84` | `caller_name -> Option<String>` ; `enforce_worker_policy_for(root, sub, args, parent: Option<&str>)` lit `MX_PARENT` (`:12`, `spawn.rs:25,309`) | `enforce_worker_policy_for(root, sub, args, caller: &Caller, caller_parent: Option<&str>)` ; `caller_parent` dérivé du record du caller résolu — implémentation dans ID-06 (`tool_for_command.rs:39-42`), paramètre gelé ici ; `enforce_objective_policy` prend `&Caller`, record absent côté claimed ⇒ refus d'écriture (corrige `:55-57`) |
| `src/commands/spawn.rs:21-26,159` | gate puis `parent: None` | résoudre `Caller` une fois avant `SpawnRequest` ; `parent: Some(caller.spawn_parent(root)?)` (ID-01) |
| `src/commands/spawn.rs:305-310,412-426` | gate puis `MX_PARENT` sinon `infer_parent(None)` | même résolution qu'en single ; `requests(parent.as_deref(), ..)` avec `""` explicite pour racine (ID-02) |
| `src/worker/mod.rs:51-57` | `inherited_tools(root, parent: &str)` : `""` ⇒ `all()` | `inherited_tools(root, parent, caller: &Caller)` : `""` ⇒ `all()` ssi `Orchestrator`/`NoTty{None}`, sinon `Err` (défense en profondeur ; le chemin normal refuse avant) via `resolve_tools` (`spawn_support.rs:119-139`) (ID-01) |
| `src/mcp/mod.rs:57-69,78-80` | `Server{agent: String, parent: String, policy}` ; `agent = caller_identity().unwrap_or_default()` | `Server{caller: Caller, parent: String, policy}` + `agent_name()` (`""` si non-claimed, pour le JSON `calling_agent`, `tools.rs:166-172`) ; `new` = `resolve_caller` + `policy_for_caller` + warning §5 (ID-03/04) |
| `src/mcp/mod.rs:105-142` | `with_identity` : `real: Option<String>`, `None` ⇒ refus | `real: Caller` ; accepté ssi `Worker{name == declared}` (toute `via`) ; `PaneWithoutRecord` ⇒ refus nommant la session ; `Orchestrator`/`NoTty` ⇒ refus (texte adapté, cas `None` actuel préservé) |
| `src/mcp/policy.rs:12` | `policy_for(root, agent: &str)` | `policy_for_caller(root, &Caller)` ; invariant : inconnu non-vide ⇒ vide (`:23`) conservé, `all()` seulement `Orchestrator`/`NoTty{None}`/`Worker` sans policy |
| `src/mcp/tools.rs:51-55,114-118` | `parent = agent.is_empty() ? None : Some(agent)` | `parent = Some(caller.spawn_parent(root)?)` (`""` racine) ; `self.agent/self.parent` lus via accesseurs (`messaging.rs:53,207` : `parent` pour `message_parent` reste déclaré `--parent`/`MX_PARENT` jusqu'à ID-06) |
| Consommateurs `caller_name`/`env_agent` | `channel.rs:24-26,422`, `list.rs:142`, `status.rs:92,173`, `feedback.rs:24`, `lifecycle.rs:61`, `worker/kill.rs:24`, `messages/append.rs:53` | migrés sur `Caller` (`claimed_name` / `Worker` seul selon §4) ; dans ID-01..04 pour ceux touchés par spawn/policy, le reste explicitement ID-06 — l'inventaire est gelé, aucun consommateur ne doit relire l'env en présence d'un tty |

## 8. Hors périmètre et dépendances

- **DEC-01** (§5) : ratification humaine du bras `NoTty{None}` ; bloque ID-04
  et DOC-02 seulement (plan `:75,105`). ID-01..03 et CF-04 ne dépendent pas
  de ce sous-cas.
- **BASE-02** : repros rouges d'abord (lignée env-dépouillée, record supprimé,
  team `MX_PARENT`) — ce sont les cas 1-3 de §6.
- **TST-01/TST-03** : le fake actuel partage un tty unique
  (`tests/common/mod.rs:84-97`) ; les cas multi-pane (§6.16) exigent la carte
  `pane_tty` par session de TST-01.
- **ID-05** (gate formulaire dashboard), **ID-06** (classifications env
  `send`/`status`), **ID-07** (MCP args inconnus) : consommateurs du
  `Caller` gelé, hors de SPEC-02.
- **DOC-02** : reporter ce contrat dans `docs/agent-tools.md` § Trust model
  (`:408-419`) après implémentation ; les affirmations actuelles y sont déjà
  la cible (§1.1), le code doit les rendre vraies.

## 9. Preuves (base `84e9b23`)

- Détection : `src/worker/identity.rs:146-154,163-208,215-231,239-251`.
- CLI gate : `src/commands/policy.rs:11-14,20-36,71-132` ;
  `src/policy/tool_for_command.rs:39-42`.
- Spawn : `src/commands/spawn.rs:21-26,159,305-310,412-426` ;
  `src/worker/spawn_support.rs:86-113,119-139,307-314` ;
  `src/worker/mod.rs:51-57` ; `src/worker/team.rs:236-247`.
- MCP : `src/mcp/mod.rs:72-89,105-142,343-362` ; `src/mcp/policy.rs:12-25` ;
  `src/mcp/tools.rs:51-55,114-122`.
- Cas légitimes : `tests/mcp.rs:20-35,161-169` ; `tests/policy.rs:621-646` ;
  `docs/agent-tools.md:282,408-419` ; `REVIEW.md:53-74`.
- Plan : `CORRECTION-PLAN.md:99-106,151-178,481-483` (chemin absolu, hors worktree).
