# SPEC-01 — Contrat gelé des transitions d'état (statuts worker)

Statut : **proposition gelée pour LC-01 / RG-03**, rédigée sur la base `84e9b23`
(branche `fix/spec-transitions`, worktree `../mx-spec01`). Aucun code modifié
par cette tâche : ce document est le livrable. Les implémenteurs de LC-01 et
RG-03 codent contre §6 sans renégocier la matrice §4 ; toute déviation exige
une nouvelle décision SPEC-01 consignée ici.

Sources lues : `CORRECTION-PLAN.md` (checkout principal, lu par chemin absolu
hors dépôt — fichier non commité, absent de ce worktree par construction),
`AGENTS.md`, `docs/architecture.md`, `docs/sharp-edges.md` (extraits statuts),
et le code actuel cité en `fichier:ligne` tout au long du document. Les
numéros de ligne sont ceux de la base `84e9b23`.

Règle cible du plan (CORRECTION-PLAN.md, SPEC-01, LC-01, LC-02) :

- terminaux absorbants : `killed`/`denied` définitivement ;
  `done`/`error`/`paused` ne revivent que par restart explicite ;
- `pending` ne sort que par approve ⌁ deny ⌁ sweep ;
- `done → running` via restart reste toujours permis (LC-01).

---

## 1. Vocabulaire et classification

Neuf valeurs existent dans le système. Trois listes cohabitent aujourd'hui
sans se recouvrir, ce qui est une partie du problème :

| Statut | Persisté sur disque ? | Liste actuelle | Classe cible |
|---|---|---|---|
| `pending` | oui (spawn `--approve`) | hors `RECORD_STATUSES` | porte d'approbation |
| `running` | oui | `RECORD_STATUSES`, `SETTABLE_STATUSES` | vivant |
| `waiting` | oui | `RECORD_STATUSES`, `SETTABLE_STATUSES` | vivant |
| `done` | oui | `RECORD_STATUSES`, `SETTABLE_STATUSES` | terminal révivible (restart seul) |
| `error` | oui | `RECORD_STATUSES`, `SETTABLE_STATUSES` | terminal révivible (restart seul) |
| `paused` | oui | `RECORD_STATUSES`, `SETTABLE_STATUSES` | terminal révivible (restart seul) |
| `denied` | oui (deny/sweep) | hors `RECORD_STATUSES` | absorbant définitif |
| `killed` | oui (kill sans `--forget`) | `RECORD_STATUSES`, hors `SETTABLE_STATUSES` | absorbant définitif |
| `exited` | **non, synthétique** | aucune | vue refresh en mémoire seulement |

Faits de code qui fondent ce tableau :

- `src/registry/record.rs:8-9` — `RECORD_STATUSES = [running, waiting, done,
  error, paused, killed]` ; commentaire `record.rs:4-7` : `exited` est
  synthétisé par refresh et jamais persisté, `pending` est posé au spawn et
  jamais par une écriture de statut. `pending` et `denied` sont pourtant
  persistés, hors de cette liste.
- `src/registry/record.rs:14` — `SETTABLE_STATUSES = [running, waiting, done,
  error, paused]` : ce qu'un worker peut se poser à lui-même ; le schéma MCP
  `set_worker_status` énumère exactement cette liste
  (`src/mcp/mod.rs:51-55`, garde-fou `src/mcp/messaging.rs:214-220`).
- `src/worker/identity.rs:64-66` — `is_terminal_status` =
  `killed | done | error | paused | denied` ; `identity.rs:69-71` —
  `is_finished_status` ajoute `exited`. Note : `paused` y est terminal alors
  que la règle cible le classe « révivible par restart », et `pending` n'y
  est pas terminal. Ces prédicats servent à la **classification**
  (refresh, restore, wait), pas à l'**autorisation** d'écriture (§6).
- `src/registry/record.rs:98-116` — `status_label()` connaît les 9 valeurs et
  retombe sur la chaîne brute (`other`) pour toute valeur inconnue ;
  `record.rs:101-103` surface un `running` oisif en `waiting` sans toucher
  au statut persisté.
- `src/registry/record_io.rs:166` — toute chaîne lue sur disque est acceptée
  comme statut (défaut `waiting` si la clé est absente) : un record édité à
  la main peut donc porter `exited` ou une valeur inconnue. La matrice §4
  couvre ces deux cas explicitement.
- `src/registry/write.rs:49-56,98-105` — le JSON de présentation
  (`list --json`) passe par `status_label()` (donc peut afficher `exited`),
  le JSON disque (`to_json`) stocke le statut brut. `exited` n'atteint jamais
  le disque par les chemins actuels : `refresh` ne mute que le vecteur en
  mémoire de l'appelant (`src/worker/refresh.rs:116,123,126`) et aucun
  appelant ne sauvegarde la liste rafraîchie.
- Dérive documentaire à corriger hors SPEC-01 : `docs/architecture.md:297-299`
  omet `pending`/`denied` des statuts persistables ; `:377-379` dit que
  restore saute `done`/`killed`/`paused` alors que le code saute aussi
  `error`/`denied` (`src/worker/restart.rs:246,278`).

Naissance (création, pas une transition — hors helper §6) :

- `→ pending` : uniquement `spawn` avec `pending: true`
  (`src/worker/spawn.rs:116-148`, pose `spawn.rs:147`).
- `→ running | waiting` : `build_record`, `waiting` si la tâche est vide,
  sinon `running` (`src/worker/spawn_support.rs:270-274,283`).
  Approve/restart/restore passent par cette naissance après suppression de
  l'ancien record (§2).

## 2. Chemins d'écriture (les `via`)

| `via` | Chemin | Point d'écriture actuel |
|---|---|---|
| `Direct` | `set_status` (CLI `worker status`, MCP `set_worker_status`, dashboard, `submit-result`) | `src/worker/status.rs:7-34` ; appelants `src/commands/status.rs:112`, `src/commands/status.rs:294`, `src/dashboard/actions.rs:271-272`, `src/mcp/messaging.rs:221` |
| `Channel` | merge du canal `.mx/status/<stem>.status` dans le record ; le repli de `set_status` quand le lock échoue écrit d'abord dans le canal | merge `src/registry/status.rs:76-264` (application `:243-245`) ; écriture canal `src/registry/status.rs:25-58` ; repli `src/worker/status.rs:44-56` |
| `Refresh` | synthèse refresh (`exited`, `exited → waiting`) + échec de tour borné (`→ error`) | `src/worker/refresh.rs:99-132` ; `src/worker/diagnose.rs:85-145` (écriture `:131-139`), appelée depuis `refresh.rs:131` |
| `Restart` | restart explicite (`restart_with` → `respawn_record` → `spawn`) | `src/worker/restart.rs:26-108`, respawn `:111-231`, naissance `:157-200` (`pending: false` `:197`) |
| `Restore` | restauration automatique après reboot / au démarrage du dashboard | `src/worker/restart.rs:240-295`, respawn `:281-282` ; déclencheur dashboard `src/dashboard/mod.rs:186-207` |
| `Approve` | `approve` : vérifie `pending`, retire le record, relance en `pending: false` ; rollback restaure le record `pending` si le lancement échoue | `src/worker/approve.rs:13-59` (garde `:20-26`, rollback `:54`) |
| `Deny` | `deny` explicite | `src/worker/approve.rs:64-87` (garde `:70-76`, écriture `:77`) |
| `Sweep` | expiration du délai d'approbation, pendant refresh si config présente | `src/worker/approve.rs:126-172` (gardes `:131`, `:147-150`) ; invoqué `src/worker/refresh.rs:51-53` |
| `Kill` | kill **sans** `--forget` : ferme la session puis pose `killed` ; `prune` est un kill `--forget` en masse (voir suppression ci-dessous) | `src/worker/kill.rs:81-164` (écriture `:156-161`, pose `:158`) |
| `Send` | `send_as` : délivre le texte si la session est vivante, puis pose `running` sauf si le statut est terminal | `src/worker/status.rs:80-160` (garde pane `:90-99`, pose `:143-151`) |

Hors helper, explicitement :

- **Suppression du record** (`kill --forget`, `prune`) : n'est pas une
  transition — après coup il n'y a plus de statut. Aucune passe par
  `can_transition`. Aujourd'hui : `src/worker/kill.rs:143-148` (remove),
  cage de sélection prune `src/commands/lifecycle.rs:327-333,347`.
  Le garde-fou self-kill s'applique avant (`kill.rs:126`), sauf le chemin
  record-absent `kill.rs:104-118` (cf. LC-08 du plan, hors SPEC-01).
- **Naissance** (§1) : pas de `from`, pas d'appel au helper, sauf quand
  approve/restart/restore la réutilisent après suppression — l'autorisation
  est alors jugée sur l'ancien statut (§4, colonnes `Approve`/`Restart`/
  `Restore`), puis le nouveau record naît `running|waiting`.
- **Rollbacks** : approve échoué restaure le record `pending`
  (`approve.rs:54`) ; restart échoué restaure l'original s'il a disparu
  (`restart.rs:99-106,222-227`). Restaurations, pas transitions (§5.C7).
  Le fixup de tâche post-respawn ne touche pas au statut
  (`restart.rs:207-219`, garde `!is_terminal_status` `:212`).

## 3. Règles cibles (sémantique)

1. **Vocabulaires par via.** `Direct`/`Channel` n'écrivent que
   `running|waiting|done|error|paused` (`SETTABLE_STATUSES`) — jamais
   `killed` (seul `Kill` le pose), `pending`, `denied`, `exited`.
   `Refresh` ne produit que `exited|waiting|error`.
   `Approve`/`Restart`/`Restore` produisent `running|waiting` (naissance).
   `Deny`/`Sweep` produisent `denied`. `Kill` produit `killed`.
   `Send` ne produit que `running`.
2. **Sources.** `Direct`/`Channel` : seuls `running|waiting` (vivants)
   peuvent changer de statut. `pending` sort uniquement via
   `Approve`/`Deny`/`Sweep`. `done|error|paused` ne revivent que via
   `Restart`. `denied|killed` ne sortent par aucun via.
   `Restore` ne respawn que `running|waiting|exited`.
   `Send` ne pose `running` que depuis `running|waiting` ;
   la **délivrance** à un terminal dont la session est vivante reste
   légale et ne change pas le statut (comportement actuel préservé,
   `status.rs:90-92,143-146`).
3. **Identité (`from == to`).** No-op autorisé pour `Direct`/`Channel`
   seulement si la cible est dans `SETTABLE_STATUSES` (donc `done→done`
   oui, `killed→killed`/`pending→pending`/`denied→denied` non — ce sont
   des refus de vocabulaire, pas des changements) ; pour `Refresh`, tout
   statut connu inchangé ; pour `Send`, tout statut persisté inchangé.
   Jamais pour `Restart`/`Restore`/`Approve`/`Deny`/`Sweep`/`Kill`
   (cibles fixes, cf. §4). L'identité ne « fait pas sortir » un terminal.
4. **Inconnus.** Toute valeur hors des 9 statuts : refusée sur tous les
   via (identité comprise). Refresh laisse alors le statut intact.
5. **Ordre et fraîcheur.** Le jugement se fait sur le statut **relu sous
   lock** au moment d'écrire, jamais sur un snapshot antérieur
   (canal : record frais, `registry/status.rs:221-245` ; sweep :
   relecture gardée `approve.rs:146-152`). Un rapport refusé par le canal
   est consommé (fichier retiré) et journalisé une fois via
   `log::warning` — pas de retry silencieux (exigence RG-03).

## 4. Matrice gelée

Lecture : chaque cellule liste les **cibles autorisées** depuis la ligne ;
`id` = identité seule (§3.règle 3) ; `—` = tout refusé.
`Kill` = sans `--forget` (§2). `Restart`/`Restore`/`Approve` : la cible est
le statut du **nouveau** record après respawn.

| from \ via | Direct | Channel | Refresh | Restart | Restore | Approve | Deny | Sweep | Kill | Send |
|---|---|---|---|---|---|---|---|---|---|---|
| `pending` | — | — | id | — | — | running, waiting | denied | denied | — | id |
| `running` | running, waiting, done, error, paused | running, waiting, done, error, paused | id, exited, error | running, waiting | running, waiting | — | — | — | killed | running |
| `waiting` | running, waiting, done, error, paused | running, waiting, done, error, paused | id, exited, error | running, waiting | running, waiting | — | — | — | killed | running |
| `done` | id | id | id | running, waiting | — | — | — | — | killed | id |
| `error` | id | id | id | running, waiting | — | — | — | — | killed | id |
| `paused` | id | id | id | running, waiting | — | — | — | — | killed | id |
| `denied` | — | — | id | — | — | — | — | — | — | id |
| `killed` | — | — | id | — | — | — | — | — | — | id |
| `exited` (synth.) | — | — | id, waiting | running, waiting¹ | running, waiting¹ | — | — | — | — | — |
| inconnu | — | — | —² | — | — | — | — | — | — | — |

¹ `exited` n'existe pas sur disque en régime normal (§1) : ces deux cellules
ne sont atteignables que pour un record édité à la main portant `exited`.
`Restart`/`Restore` relisent le disque ; en mémoire, un `exited` de refresh
doit d'abord redevenir `waiting` (refresh, pane vivant) ou être respawné
par ces via explicites.
² Refresh ne *transite* pas un inconnu (refus helper) ; il le laisse intact,
ce qui est l'équivalent observable actuel (`refresh.rs:115,122` ne gardent
que `pending` + terminaux).

Précisions par cellule non évidentes :

- `Refresh: exited → error` refusé en une transition ; la composition en
  un passage (`exited → waiting` à `refresh.rs:125-126`, puis échec de tour
  `error` à `refresh.rs:131`) reste possible par deux transitions.
- `Refresh: running|waiting → error` = uniquement l'échec de tour borné
  (`diagnose.rs:118-139`), pas une synthèse libre.
- `Send: done|error|paused|denied|killed → id` : la délivrance réussit si
  et seulement si la pane est vivante (§3.règle 2) ; le statut ne bouge pas.
  `Send: pending → id` est formel : en pratique la garde pane
  (`status.rs:94-99`) échoue, `pending` n'ayant pas de session.
- `Kill` depuis `done|error|paused` : fermeture explicite d'une session
  possiblement encore vivante — exception de clôture, pas une résurrection
  (§7.D2). Depuis `pending`/`denied` : refusé (`pending` doit être
  deny/sweep d'abord ; `denied` garde sa trace d'audit ; §7.D1).
  `killed → killed` refusé par le helper ; un kill déjà-`killed` est un
  sans-opération à la charge de l'appelant, pas une écriture.
- `Approve` réussie remplace le record : `pending → running|waiting`
  décrit le nouveau record (`approve.rs:27-51`, naissance
  `spawn_support.rs:270-274`).

## 5. Code actuel vs cible (contradictions)

### C1 — `Direct` sans garde de source

`src/worker/status.rs:9-16` ne valide que la **cible** (vocabulaire
`RECORD_STATUSES`, donc `killed` listé dans le message d'erreur), `:20-25`
refuse la cible `killed` (conforme), puis `:26-32` pose
`agent.status = status` (`:30`) **sans regarder l'ancien statut**.
Aujourd'hui : `pending|done|error|paused|denied|killed → running` (et
toute cible settable) passe. Cible §4 : refusés. C'est le cœur de LC-01
(plan : `worker/status.rs:9-32`), et il se propage à tous les appelants
§2 (`Direct`) — corriger le point central corrige CLI, dashboard, MCP,
`submit-result`.

### C2 — repli canal de `set_status` sans garde

`src/worker/status.rs:44-56` : si le lock/écriture échoue, le statut est
écrit dans le canal (`:50`) sans garde de source, et le record retourné
porte déjà le statut demandé en mémoire (`:54-55`) alors qu'il n'est pas
persisté. La contradiction C1 est donc différée au merge (§C3), qui doit
juger en `Channel` sur le record frais relu (§3.règle 5).

### C3 — canal : vocabulaire trop large, aucune garde de source

`src/registry/status.rs:145-151` accepte comme rapport
`running|waiting|done|error|paused|killed` — la cible `killed` y est
acceptée (contrairement à `Direct`) ; `pending|denied|exited` sont déjà
refusés à ce stade. L'application `:243-245` pose le statut rapporté sur
le record frais avec comme seuls contrôles l'antériorité
(`:172`, `:237-240`) et l'identité `created+session` (`:228-233`).
Aujourd'hui : tout `from` (y compris `pending`, `denied`, `done`, `killed`)
peut transiter vers toute cible du vocabulaire canal si l'horodatage est
frais. Cible §4 `Channel` = `Direct`. C'est le volet merge de LC-01
(plan : `registry/status.rs:145-148,228-254`) et le vocabulaire de RG-03.

### C4 — `Refresh` : synthèse conforme, deux bords non gelés

Conforme : pane absente/morte ⇒ `exited` seulement si non-`pending` et
non-terminal (`src/worker/refresh.rs:113-123`) ; pane vivante +
`exited` ⇒ `waiting` (`refresh.rs:125-127`) ; les terminaux ne sont jamais
touchés par la synthèse. Non gelés aujourd'hui :

- un statut **inconnu** passe la garde `!is_terminal_status` (`:115,122`)
  et devient `exited` ; cible : refus (§4, ligne inconnu).
- l'échec de tour (`src/worker/diagnose.rs:96,131-135`) garde
  `!is_terminal_status`, donc admettrait en théorie `pending→error` et
  inconnu→`error`. Inatteignable dans l'ordre actuel (`refresh.rs:108-131`
  ne l'appelle qu'avec une pane présente, et `pending` n'a pas de session),
  mais non gelé par construction ; cible : `running|waiting` seulement.

### C5 — `Restart` sans aucun gate de statut

`src/worker/restart.rs:37-38` trouve le record ; les validations `:40-82`
portent sur dir/harness/modèle/policy, jamais sur le statut ; la session
est tuée `:83-94` puis `respawn_record` (`:98`) recrée avec
`pending: false` (`:197`). Aujourd'hui : `pending`, `denied`, `killed`
redémarrent comme `done`/`error`/`paused`. Cible : `pending|denied|killed`
refusés **avant** tout kill de session (exigence LC-02 du plan).
`done|error|paused → running|waiting` reste permis — c'est la résurrection
légitime, et le test LC-01 associé.

### C6 — `Restore` respawn les `pending` (+ ordre dashboard)

`src/worker/restart.rs:246,278` saute les terminaux
(`done|error|paused|denied|killed` — conforme), mais `pending` n'est pas
terminal (`identity.rs:64-66`) : un `pending` sans session est respawné
(`restart.rs:281-282` → `pending: false` `:197` → `running|waiting`).
Agravant : le dashboard restaure **avant** le premier refresh/sweep
(`src/dashboard/mod.rs:186-207`) alors que le sweep des délais vit dans
refresh (`refresh.rs:51-53`) — un `pending` expiré peut être respawné
avant que le sweep puisse le deny. Cible (LC-02) : restore filtré
`running|waiting|exited` seuls, ou ordre sweep → restore.

### C7 — `Approve`/`Deny`/`Sweep` : conformes

`src/worker/approve.rs:20-26` (approve exige `pending`), `:70-77` (deny
exige `pending`, pose `denied`), sweep `:131-132` + relecture gardée sous
lock `:146-152`. Aucune contradiction de source. Le rollback d'approve
(`:53-57`, restauration du record `pending` `:54`) et le nettoyage du
sidecar délai (`:48,55,84,161`) sont hors transitions (§2). Reste la
portée §2 : `wait` appelle refresh avec `cfg = None`
(`src/worker/wait.rs:115`), donc sans sweep — frontière LC-05, pas SPEC-01.

### C8 — `Kill`/`prune` sans gate de statut

`src/worker/kill.rs:127-162` : pour tout le sous-arbre, ferme la session
si présente, retire le canal (`:142`), puis `--forget` ⇒ remove (`:144`)
ou pose `killed` (`:158`) — sans regarder le statut source. Aujourd'hui :
`pending→killed`, `denied→killed`, `killed→killed` (réécriture) passent.
Cible §4 `Kill` : refus de ces trois-là ; `done|error|paused→killed`
reste la clôture explicite. `prune` sélectionne sur un snapshot possiblement
périmé (`src/commands/lifecycle.rs:327-333`) puis tue en `--forget`
(`:347`) — suppression hors helper, mais la revalidation LC-06 du plan
doit empêcher qu'un worker ressorti de `done` entre-temps soit pruné.

### C9 — `Send` : conforme sauf `pending`/`exited`

`src/worker/status.rs:90-99` juge la délivrance sur la pane vivante (pas
sur le statut) — conforme §3. `:143-149` ne pose `running` que si
`!is_terminal_status` : `done|error|paused|denied|killed` ne revivent pas
(conforme, c'est le contraste cité par LC-01). Mais `pending` et `exited`
(absent sur disque sauf édition manuelle) ne sont pas terminaux
(`identity.rs:64-70`) : la garde les laisserait passer à `running` si une
pane était vivante. Probabilité faible (pas de session pour `pending`),
mais le contrat doit être porté par l'helper, pas par l'accident de la
pane. Cible : `can_transition(..., "running", Send)` (§6).

### C10 — classifieurs existants ≠ autorisation

`is_terminal_status` (`identity.rs:64-66`) est déjà utilisé comme garde
d'écriture par endroits (`send_as` `:147`, diagnose `:96,132`, fixup
restart `:212`) et comme garde de lecture ailleurs (refresh `:115,122`,
restore `:246,278`, santé `src/worker/health.rs:93`, wait via
`is_finished_status` `src/worker/wait.rs:167,271`). Son périmètre
(`paused` terminal, `pending` non-terminal, `exited` ni l'un ni l'autre
pour `is_terminal`) ne recouvre pas la matrice §4 : LC-01 doit brancher
l'autorisation sur `can_transition` et laisser les prédicats à la
classification/affichage, en documentant l'écart à chaque site touché.

## 6. Signature gelée de l'helper partagé

```rust
// src/registry/record.rs — à côté de RECORD_STATUSES / SETTABLE_STATUSES
// (record.rs:8-14), ré-exporté par src/registry/mod.rs (mod.rs:31).

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TransitionVia {
    Direct,   // set_status (CLI / MCP / dashboard / submit-result)
    Channel,  // merge du canal statut (registry::status)
    Refresh,  // synthèse refresh + échec de tour borné
    Restart,  // restart_with explicite
    Restore,  // restore automatique
    Approve,  // approve
    Deny,     // deny explicite
    Sweep,    // expiration du délai d'approbation
    Kill,     // kill sans --forget (cible killed)
    Send,     // send_as (pose running)
}

pub(crate) fn can_transition(from: &str, to: &str, via: TransitionVia) -> bool;
```

Placement (§7.D3) : `registry/record.rs` est le propriétaire unique du
vocabulaire (`record.rs:4-7`) ; `worker` dépend déjà de `registry`
(`docs/architecture.md:92-103`), et le merge canal — dans `registry` —
appelle le helper en voisin sans nouveau cycle. Déplacer le helper dans
`worker/identity.rs` forcerait `registry → worker`, sens inverse du
graphe documenté. Les signatures restent en `&str` (le code est
stringly-typed partout : `status: Arc<str>`, `record.rs:37`) ; `via` est
un enum fermé, les 10 variantes ci-dessus sont gelées — un nouveau chemin
d'écriture ajoute une variante **et** une colonne à §4 dans le même commit.

Sémantique gelée (équivalente à §4, dans cet ordre) :

```rust
match via {
    TransitionVia::Direct | TransitionVia::Channel =>
        SETTABLE_STATUSES.contains(&to)
            && (from == to || matches!(from, "running" | "waiting")),
    TransitionVia::Refresh =>
        (from == to && KNOWN.contains(from))
            || (to == "exited" && matches!(from, "running" | "waiting"))
            || (to == "waiting" && from == "exited")
            || (to == "error" && matches!(from, "running" | "waiting")),
    TransitionVia::Send =>
        (from == to && PERSISTED.contains(from))
            || (to == "running" && matches!(from, "running" | "waiting")),
    TransitionVia::Restart =>
        matches!(to, "running" | "waiting")
            && matches!(from, "running" | "waiting" | "done" | "error" | "paused" | "exited"),
    TransitionVia::Restore =>
        matches!(to, "running" | "waiting")
            && matches!(from, "running" | "waiting" | "exited"),
    TransitionVia::Approve =>
        from == "pending" && matches!(to, "running" | "waiting"),
    TransitionVia::Deny | TransitionVia::Sweep =>
        from == "pending" && to == "denied",
    TransitionVia::Kill =>
        to == "killed"
            && matches!(from, "running" | "waiting" | "done" | "error" | "paused"),
}
```

avec `KNOWN` = les 9 statuts §1 et `PERSISTED` = `KNOWN \ {exited}`.
Ne pas étendre `RECORD_STATUSES` pour y loger `pending`/`denied` :
cette liste alimente le message d'erreur de `set_status`
(`worker/status.rs:9-14`) et le schéma MCP passe par `SETTABLE_STATUSES`
(`mcp/mod.rs:55`) ; l'helper porte ses voisins en littéraux dans le seul
match ci-dessus. Hors helper : naissance (§1), suppression (§2),
rollbacks (§2) — les appelants ne l'appellent pas pour ces cas.

## 7. Décisions d'interprétation gelées (à valider par l'intégrateur)

- **D1 — `pending → killed` (Kill sans `--forget`) refusé.** Lecture
  littérale du plan (« `pending` ne sort que par approve/deny/sweep »).
  Le nettoyage reste possible : deny (trace `denied`) puis
  `kill --forget`, ou `kill --forget` direct — suppression, hors helper.
  C'est un changement de comportement par rapport à C8, à pinner en test.
- **D2 — `done|error|paused → killed` via Kill autorisé.** « Absorbant »
  vaut contre les écritures de statut et le refresh/restore ; Kill est la
  clôture explicite d'une session encore ouverte, pas une résurrection.
  Symétriquement `denied → killed` refusé : pas de session à fermer, et
  l'étiquette `denied` est la trace d'audit (`approve.rs:61-63`).
- **D3 — placement dans `registry/record.rs`** (§6), signatures en `&str`.
- **D4 — identités no-op** limitées à `Direct`/`Channel` (cibles
  `SETTABLE`), `Refresh`, `Send` (§3.règle 3). `submit-result` répété sur
  un `done` reste donc accepté (`done→done` via `Direct`) ; sa ligne
  outbox est appendue avant l'appel (`commands/status.rs:293-294`) —
  la déduplication du rapport relève de LC-05/CLI, pas de SPEC-01.
- **D5 — rapport canal refusé = consommé + loggé.** Le fichier est retiré
  et un `log::warning` (format `src/log.rs`, règle AGENTS.md) nomme
  `from → to refusé`. Ni retry infini, ni application partielle.

## 8. Impacts par fichier — LC-01 et RG-03

### LC-01 — appliquer la matrice aux écritures directe et canal

| Fichier | Changement attendu (aucun dans SPEC-01) |
|---|---|
| `src/registry/record.rs` (+ `src/registry/mod.rs:31`) | ajouter `TransitionVia` + `can_transition` (§6) ; doc-comment croisé avec `RECORD_STATUSES`/`SETTABLE_STATUSES` (`:8-14`) |
| `src/worker/status.rs:7-32` | après `find` sous lock (`:27-29`), refuser si `!can_transition(&agent.status, status, Direct)` — message nommant `from → to` et la sortie légale (approve/deny pour `pending`, restart pour terminaux révivibles, rien pour `denied`/`killed`) ; ne poser `agent.status` (`:30`) qu'après accord ; liste d'erreur sur `SETTABLE_STATUSES` et non `RECORD_STATUSES` (`:9`) |
| `src/worker/status.rs:44-56` | repli canal : juger `can_transition(relu, status, Channel)` avant `write_status_channel` (`:50`) ; si refus, erreur sans écriture canal et sans statut « affirmé » en mémoire (`:54`) |
| `src/worker/status.rs:143-151` | `send_as` : remplacer `!is_terminal_status(&agent.status)` (`:147`) par `can_transition(&agent.status, "running", Send)` — délivrance pane-vivante inchangée (`:90-99`), plus de revival `pending`/`exited` (C9) ; garder la garde d'identité de session (`:135-142`) |
| `src/worker/identity.rs:59-71` | conserver `is_terminal_status`/`is_finished_status` (classification : refresh, restore, wait, santé) ; ajouter le commentaire d'écart C10 pointant vers `can_transition` ; ne pas les redéfinir via l'helper (périmètres différents, §5.C10) |
| tests (`tests/lifecycle.rs`, tests unitaires `registry`) | pinner la matrice : chaque terminal/`pending` `→ running` refusé en `Direct` **et** en `Channel` ; `done → running` via restart accepté ; cibles `killed`/`pending`/`denied`/`exited` refusées en `Direct`/`Channel` (étend `tests/lifecycle.rs:1339` `a_status_write_cannot_set_killed`) ; identités D4 ; `pending` non movable par `status` (nouveau, à côté de `tests/lifecycle.rs:1582-1664`) |

Consommateurs aval de LC-01 dans la même vague (plan LC-02, même owner
M-LIFE) : gate statut dans `restart_with` **avant** le kill de session
(`src/worker/restart.rs:37-94`, C5), filtre `pending` dans `restore`
(`restart.rs:246,278`, C6) et/ou ordre sweep → restore au dashboard
(`src/dashboard/mod.rs:186-207`). `respawn_record` reste agnostique du
`via` : les deux appelants jugent avant de l'appeler (`Restart` :
`restart.rs:98` ; `Restore` : `restart.rs:281-282`).

### RG-03 — canal consommé par rename, merge gardé par §4

| Fichier | Changement attendu (aucun dans SPEC-01) |
|---|---|
| `src/registry/status.rs:145-151` | vocabulaire canal ramené à `SETTABLE_STATUSES` : retirer `killed` du `matches!` (un rapport `killed` est consommé + loggé, D5, jamais appliqué) |
| `src/registry/status.rs:221-245` | après relecture fraîche sous lock et contrôles d'identité/antériorité (`:228-240`), exiger `can_transition(&live.status, status, Channel)` **sur le record frais** avant `:244` ; refus ⇒ retirer le fichier canal + `log::warning` une fois (D5) ; acceptation ⇒ chemin actuel (`:244-255`) |
| `src/registry/status.rs:25-58,130-151,214-260` | protocole fichier du plan RG-03 (écriture temp+rename là où le montage le permet, consommation par rename vers staging unique, suppression du seul fichier parsé revérifié inode/contenu) : **indépendant de SPEC-01 mais ne doit pas contourner la garde** — l'ordre gelé est : obtenir le fichier exact → parser → juger `Channel` sur le record frais → appliquer ou consommer-logguer. Tension à trancher dans RG-03 : le commentaire `:36-39` dit qu'un rename ne marche pas sur le fichier bind-monté read-only côté worker ; SPEC-01 ne tranche pas le protocole, seulement le point de jugement |
| `src/registry/mod.rs:36` | ré-export inchangé pour `merge_status_channels_into` ; l'export `can_transition` vient de `record.rs` (§6) |
| tests (`src/registry/tests_record.rs`, `status_tests.rs`) | rapport concurrent pendant le merge conservé (existant RG-03) ; rapport invalide/`killed` loggé une fois, sans retry ; rapport `done→running` refusé et consommé ; rapport légitime inchangé (ex. `tests_record.rs:149-161`) |

Hors périmètre SPEC-01 mais dépendants de ce gel : LC-02 (§8, ci-dessus),
LC-05 (`wait` sans sweep, `src/worker/wait.rs:115` ; `pending` ne doit
jamais être déclaré fini), TST-02b/02c (matrices refresh et approve/deny
du plan Phase 1), CLI-05 (message d'erreur nommant `killed` comme
utilisable, corrigé de fait par la ligne `Direct` de LC-01).

## 9. Vérification de cette tâche

- Worktree créé depuis le checkout principal (`main`) :
  `git worktree add -b fix/spec-transitions ../mx-spec01 main` — revu via
  `git worktree list` (voir le `submit-result` pour la preuve).
- `CORRECTION-PLAN.md` lu au chemin absolu du checkout principal
  (716 lignes, non commité, absent du worktree : vérifié).
- Aucun fichier de code touché : `git status`/`git diff` du worktree ne
  montrent que ce document (voir `submit-result`). Aucune commande
  `forge` : changement docs-only, aucun codegen à valider — la gate
  « forge ciblé » du plan ne s'applique pas. Aucune installation globale,
  aucun sous-worker spawn.
