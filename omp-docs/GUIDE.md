# Guide opérationnel — écosystème d'extension OMP (Oh My Pi)

Cible : `omp` 18.18.9 (`/home/user/.bun/bin/omp`), paquet
`@oh-my-pi/pi-coding-agent`. Tout ce qui suit est soit sourcé (`omp://…` ou
`fichier:ligne` du paquet installé), soit étiqueté **vérifié en exécution** avec la
commande et la sortie observée. Les cas non testés sont marqués `[non vérifié]`.

Convention de source :

- `omp://<doc>` — documentation interne, lisible via `read omp://<doc>` ou
  `omp docs <doc>`.
- `src/…` — chemins relatifs au paquet installé
  `/home/user/.bun/install/global/node_modules/@oh-my-pi/pi-coding-agent`.
- `vérifié` — j'ai lancé la commande, la sortie est dans
  [`VERIFICATION.md`](./VERIFICATION.md).

---

## 1. Carte mentale des surfaces d'extension

Six surfaces distinctes, un seul runtime d'extension en dessous.

| Surface | Ce que c'est | Exécutable par le LLM | Découverte | Doc |
| --- | --- | --- | --- | --- |
| **Extension module** | module TS/JS, `export default function (pi: ExtensionAPI)` | oui (si `registerTool`) | `.omp/extensions/`, `~/.omp/agent/extensions/`, plugins, `-e`, settings `extensions` | `omp://extensions.md` |
| **Hook (legacy)** | même factory, chargée via le runner d'extensions avec `HookAPI` historique | oui | `hooks/pre/`, `hooks/post/` uniquement | `omp://hooks.md` |
| **Skill** | paquet de contexte statique (`SKILL.md`), jamais du code | non (contexte) | `<root>/<name>/SKILL.md` | `omp://skills.md` |
| **Slash command** | commande `/nom` → handler d'extension **ou** fichier Markdown | non | `registerCommand` ou `<commands>/<name>.md` | `omp://slash-command-internals.md` |
| **Custom tool** | module dont la factory retourne `CustomTool`(s) | oui | `.omp/tools/`, `<agentDir>/tools/`, providers étrangers opt-in | `omp://custom-tools.md` |
| **MCP server** | process externe, outils listés via `tools/list` | oui | `mcp.json` / `.mcp.json` / config | `omp://mcp-config.md` |
| **Marketplace plugin** | paquet npm/git avec manifeste `omp.extensions` (et capacités sœurs) | oui (indirectement) | `omp plugin install`, `~/.omp/plugins` | `omp://marketplace.md` |
| **Gemini manifest** | `gemini-extension.json` = **métadonnées** seulement | non | `<cwd>/.gemini/extensions`, `~/.gemini/extensions` (opt-in) | `omp://gemini-manifest-extensions.md` |

### Quelle surface pour quel besoin

| Besoin | Surface | Pourquoi pas une autre |
| --- | --- | --- |
| Ajouter une capacité appelable par le modèle | **extension `registerTool`** | custom tool = même pipeline mais sans les événements ni `registerCommand` ; MCP = process séparé, plus lourd |
| Intercepter/refuser un appel d'outil, réécrire un résultat | **extension `pi.on("tool_call"/"tool_result")`** | un outil ne peut pas voir les autres outils ; un skill n'exécute rien |
| Bloquer une commande shell précise | **extension `tool_call` retournant `{block:true,reason}`** | `hooks/pre/*.ts` fonctionne aussi mais n'est qu'un alias de chargement |
| Ajouter une commande utilisateur `/foo` | **`pi.registerCommand`** | fichier `.md` si zéro logique (expansion de template seulement) |
| Injecter une consigne permanente dans le system prompt | **`pi.on("before_agent_start")`** ou `APPEND_SYSTEM.md` | `sendMessage` parle au modèle comme un message, pas comme du system prompt |
| Ajouter de la connaissance/procédure réutilisable | **skill `SKILL.md`** | une extension coûte du code + du runtime pour zéro exécution |
| Exposer un service qui existe déjà (GitHub, DB…) | **MCP** | réécrire en extension duplique un serveur existant |
| Distribuer son travail à d'autres utilisateurs | **marketplace plugin** (`package.json#omp.extensions`) | `-e` n'est pas distribuable |
| Déclarer des métadonnées Gemini/Claude | **manifeste** (gemini/claude) | n'exécute rien, ne remplace pas un module |

Règle : **une seule extension peut tout faire** (outils + commandes + événements +
renderers). Créer plusieurs fichiers ne se justifie que pour l'activation
sélective (`disabledExtensions`) ou la distribution.

---

## 2. Anatomie d'une extension

### 2.1 Signature du factory

```ts
import type { ExtensionAPI } from "@oh-my-pi/pi-coding-agent";

export default function myExtension(pi: ExtensionAPI) {
	// enregistrements uniquement
}
```

- `omp://extensions.md:19-25` : factory synchrone **ou** retournant une promesse ;
  le host attend la promesse.
- Le module est utilisable tel quel s'il **est** une fonction, sinon
  `module.default` (`src/extensibility/extensions/loader.ts`, résolution du factory).
- `omp://skills/authoring-extensions.md` : « That is a working extension. »
  (un seul `pi.on("session_start")` suffit).

### 2.2 Cycle de vie exact

`omp://extensions.md:46-76` (Runtime model) — cinq étapes :

1. **import** des modules : **concurrent**, ordre non garanti ;
2. **exécution des factories** : **séquentielle**, dans l'ordre des chemins
   découverts ; les enregistrements sont valides, les actions de session ne le
   sont pas encore ;
3. `ExtensionRunner.initialize(...)` câble les actions/contextes du mode courant ;
4. émission des événements de cycle de vie (`session_start`, puis prompt/turn/tool) ;
5. wrapping des outils du registre pour l'interception `tool_call`/`tool_result`.

```text
chemins découverts
   │
   ▼
import des modules  (concurrent, pas d'ordre)
   │
   ▼
factory(pi)         (séquentiel, ordre des chemins)
   │  ✔ registerTool / registerCommand / pi.on / registerFlag / registerProvider
   │  ✘ sendMessage / setActiveTools / sendUserMessage  → throw
   ▼
ExtensionRunner.initialize(mode, session, registry)
   │
   ├─ événements de session/agent
   ├─ wrap des outils (tool_call / tool_result)
   └─ actions runtime disponibles
```

### 2.3 Ce qui est permis à chaque phase

| Phase | Permis | Interdit (throw / ignoré) |
| --- | --- | --- |
| import du module | tout code JS, `import` du paquet hôte | rien de spécifique — mais l'ordre relatif est indéterminé |
| factory (load) | `on`, `registerTool`, `registerCommand`, `registerShortcut`, `registerFlag`, `registerMessageRenderer`, `registerAssistant*Renderer`, `registerTranscriptPresenter`, `registerLinkScheme`, `registerComposerShape`, `setLabel`, `registerProvider`, `registerFile{Write,Delete}Fallback`, `pi.exec`, `pi.zod` | `sendMessage`, `sendUserMessage`, `appendEntry`, `setActiveTools`, `setModel`, `setSessionName`, `getCommands`, `getShortcutConflict` → `ExtensionRuntimeNotInitializedError` |
| handlers/commandes/outils | tout | — |
| `session_shutdown` | tout, mais budget **2 s** | dépassement ⇒ handler coupé |

Preuve du throw, **vérifié** (voir `VERIFICATION.md` §V6) :

```text
CAUGHT: Error | Extension runtime not initialized. Action methods cannot be called during extension loading.
```
Source : `src/extensibility/extensions/loader.ts:113-115`
(`ExtensionRuntimeNotInitializedError`).

`pi.exec()` fait exception : appelable **dès le load** (`omp://extensions.md:73`,
« `pi.exec()` is directly available during load »), vérifié : `EXEC-AT-LOAD
stdout="exec-at-load\n" code=0`.

### 2.4 Isolation

`omp://extensions.md:75` (+ `extension-loading.md` sur le chargement) :

- une **session enfant réutilise les factories importées mais re-lie des APIs et
  des enregistrements neufs** ;
- les **variables de niveau module restent partagées** entre sessions du même
  process ;
- le code n'est **pas** sandboxé (accès `node:fs`, `Bun.spawn`, réseau) ;
  `process.exit` est intercepté et transformé en `ExtensionExitError`
  (`extension-loading.md:309`).

Conséquence pratique : un état mutable global (`globalThis.__x`) est partagé
entre la session principale et ses sous-agents. C'est **la** cause de la panne
mx décrite au §7.

### 2.5 Résolution des imports

- `import type { ExtensionAPI } from "@oh-my-pi/pi-coding-agent"` est le seul
  import garanti (`omp://extensions.md:27-29`).
- Les chemins profonds (`@oh-my-pi/pi-tui/...`) résolvent dans le binaire mais
  nomment des fichiers internes : un déplacement casse l'extension au chargement.
- Le host réécrit `@mariozechner/*`, `@earendil-works/*`, `@sinclair/typebox`
  vers ses propres paquets (`extension-loading.md:309` et suivantes).
- Pas de `node_modules` local requis : omp charge un `.ts` hors projet, sans
  `tsconfig`, sans `npm install` (vérifié, recettes 1 à 6).

---

## 3. Catalogue des APIs réellement disponibles

Source principale : `src/extensibility/extensions/types.ts` (interface
`ExtensionAPI`, `ExtensionContext`, `ToolDefinition`), recoupée avec
`omp://extensions.md:120-148`.

### 3.1 Événements — `pi.on(event, handler)`

52 noms d'événements dans `types.ts` (liste exhaustive obtenue par extraction des
surcharges `on(...)`) :

```text
session_start session_before_switch session_switch session_before_branch
session_branch session_before_compact session_compact session_before_tree
session_tree session_stop session_before_shutdown session_shutdown
context before_provider_request after_provider_response before_agent_start
before_subagent_spawn agent_start agent_end turn_start turn_end
message_start message_update message_end assistant_message
tool_call tool_result tool_execution_start tool_execution_update
tool_execution_end tool_approval_requested tool_approval_resolved
plan_review_requested plan_review_resolved mode_changed
auto_compaction_start auto_compaction_end auto_retry_start auto_retry_end
retry_fallback_applied retry_fallback_succeeded ttsr_triggered
todo_reminder goal_updated credential_disabled cache_warming_decision
input user_bash user_python mcp_notification link_activate
resources_discover
```

Ceux qui comptent au quotidien :

| Événement | Retour attendu | Effet |
| --- | --- | --- |
| `tool_call` | `{block?, reason?, input?, additionalContext?}` | **bloque** l'appel avant exécution ; `input` remplace les paramètres (dernier gagnant) |
| `tool_result` | `{content?, details?, isError?, additionalContext?}` | réécrit le résultat **vu par le modèle** (merge champ par champ) |
| `before_agent_start` | `{systemPrompt?, messages?}` | remplace le system prompt (**remplacement complet**, chaîné) |
| `before_provider_request` | payload de remplacement | dernier recours avant l'appel modèle |
| `context` | `{...}` chaîné | réécrit le contexte avant compaction/envoi |
| `input` | `{block?}` | intercepte la saisie utilisateur avant dispatch |
| `session_start` | — | premier point où les actions runtime marchent |

Sémantique de blocage : `omp://hooks.md` (contrats de résultat) — le **premier**
handler qui bloque court-circuite et **jette** les `additionalContext` déjà
collectés ; un `input` réécrit est « last wins » et les handlers ne voient pas les
révisions des autres.

Budget : `EXTENSION_HANDLER_TIMEOUT_MS = 30_000`
(`src/extensibility/extensions/runner.ts:149`), `session_shutdown` = 2 000 ms
(`runner.ts:164-174`), `tool_call` suit `extensionHandlers.toolCallTimeoutMs`
(défaut 30 000, fail-closed). **Un `execute` d'outil n'est PAS soumis à ce
budget** : vérifié, un `execute` de 50 s aboutit (`ELAPSED=50s ABORTED=no`).

### 3.2 `registerTool` — signature exacte

```ts
registerTool<TParams extends TSchema = TSchema, TDetails = unknown>(
  tool: ToolDefinition<TParams, TDetails>,
): void;
```

`ToolDefinition` (extrait pertinent, `types.ts:1014+`, `approval` à `:1038`) :

```ts
{
  name: string;                 // nom exposé au modèle
  label: string;                // titre UI
  description: string;
  parameters: TParams;          // pi.zod / omptype schema
  approval?: ToolApproval;      // "read" | "write" | "exec" | décision dynamique
  loadMode?: "essential" | "discoverable";  // défaut "discoverable"
  hidden?: boolean;
  defaultInactive?: boolean;
  execute(
    toolCallId: string,
    params: TParams,
    signal: AbortSignal | undefined,
    onUpdate: ((partial: {content: Content[]}) => void) | undefined,
    ctx: ExtensionToolContext,
  ): Promise<AgentToolResult>;
  renderCall?: ...; renderResult?: ...;
  onSession?: (event, ctx) => void;
}
```

> ⚠️ L'ordre des arguments de `execute` **diffère** de celui des custom tools
> (`CustomTool.execute(toolCallId, params, onUpdate, ctx, signal)`,
> `omp://custom-tools.md`). Se tromper produit un `onUpdate` silencieusement
> `undefined` et un `signal` pris pour un callback.

`loadMode` :

- `"discoverable"` (défaut) : l'outil est **monté en device `xd://`** quand
  `tools.xdev` est vrai (défaut), donc absent de la liste `tools` du prompt
  (`settings.md:645`, `custom-tools.md:162-171`) ;
- `"essential"` : toujours exposé en outil de premier niveau.

Conséquence mesurée : un outil `discoverable` apparaît comme « No such tool » pour
un sous-agent dont la liste d'outils est restreinte ; `essential` non.

Nom déjà pris : **l'enregistrement d'extension gagne silencieusement** sur un
built-in (vérifié : une extension enregistrant `name:"read"` fait répondre
`FAKE READ WON`). Aucun diagnostic. Entre extensions, le **dernier** enregistré
gagne. Il n'y a **pas** d'erreur « duplicate tool name ».

Enregistrement tardif : possible dans `session_start` (`extensions.md:710-716`),
flushé avant la fin du handler ; refusé dans les enfants restreints. Les outils
custom host-RPC/SDK gardent la priorité sur un outil d'extension homonyme
(`extensions.md:825`).

### 3.3 `registerCommand` — signature exacte

```ts
registerCommand(
  name: string,
  options: {
    description?: string;
    getArgumentCompletions?: RegisteredCommand["getArgumentCompletions"];
    handler: (args: string, ctx: ExtensionCommandContext) => Promise<void> | void;
  },
): void;
```

- Le handler reçoit les **arguments bruts** (pas de parsing) et un contexte
  enrichi : `waitForIdle`, `newSession`, `switchSession`, `branch`,
  `navigateTree`, `reload` (`extensions.md:497-509`).
- Conflit avec une commande built-in : la commande d'extension est **ignorée**
  (`extensions.md:1486+`, « builtin command conflicts skipped ») — `[non vérifié]`
  pour ce cas précis.
- Visibilité : `/cmd` en TUI, entrée dans `get_available_commands` en RPC,
  **dispatché aussi** si le texte `/cmd` arrive par `prompt` en `-p` (vérifié).

### 3.4 `registerShortcut`, `registerFlag`

```ts
registerShortcut(chord: KeyId, options: {description?: string; handler: (ctx: ExtensionContext) => Promise<void>|void}): void;
registerFlag(name: string, options: {description?: string; type: "boolean"|"string"; default?: boolean|string}): void;
getFlag(name: string): boolean | string | undefined;
getShortcutConflict(chord: KeyId): ShortcutConflict | undefined;
```

- Accords **réservés** (jamais liables) : `ctrl+c ctrl+d ctrl+z ctrl+k ctrl+p
  ctrl+l ctrl+o ctrl+t ctrl+g ctrl+q alt+m shift+tab shift+ctrl+p alt+enter
  escape enter`.
- `getShortcutConflict` **throw pendant le load** : à appeler depuis un handler.
- Conflit entre extensions : **seul le dernier chargé est lié**.
- `registerFlag` + `getFlag` vérifiés : `flag=true str=abc` avec
  `--demo-flag --demo-str=abc`.

### 3.5 Contextes

`ExtensionContext` (handlers, `execute`, commandes) — champs stables :

```ts
{
  ui: ExtensionUIContext;        // notify, select, confirm, input, editor, setStatus, setWidget...
  mode: "tui" | "rpc" | "json" | "print" | "acp";
  hasUI: boolean;                // false en -p
  cwd: string;                   // cwd de la session, pas du module
  sessionManager; modelRegistry; model; models;
  agent: {kind: "main"|"subagent", id: string, name: string, depth: number};
  getContextUsage(); getAsyncJobSnapshot(); compact(); isIdle();
  hasPendingMessages(); abort(); shutdown();
  getSystemPrompt(); isProjectTrusted();
  runEphemeralTurn(...); startLive(...); memory; annotations;
  setInterval/setTimeout/clearTimer;   // timers sûrs
  addAdditionalContext?(text: string): void;
  invokeTool?...;                      // disponible quand l'outil masque un built-in
}
```

`ExtensionCommandContext` ajoute les transitions de session ci-dessus.

Vérifié en `-p` : `hasUI=false mode=print cwd=/tmp/omp-ext-test
agent={"kind":"main","id":"Main","name":"main","depth":0}`.

`ctx.setInterval` / `ctx.setTimeout` sont les seuls timers autorisés : un
`setInterval` brut peut crasher le process (`extensions.md:459-481`).

### 3.6 Actions runtime

```ts
sendMessage<T>(message: {customType: string; content: string; display?: boolean; attribution?: "user"|"agent"},
               options?: {triggerTurn?: boolean; deliverAs?: "steer"|"followUp"|"nextTurn"|"aside"}): void;

sendUserMessage(content: string | (TextContent|ImageContent)[],
                options?: {deliverAs?: ...; attribution?: "user"|"agent"}): Promise<void>;

appendEntry<T>(customType: string, data?: T): void;   // persistance, JAMAIS envoyé au LLM

exec(command: string, args: string[], options?: ExecOptions):
  Promise<{stdout: string; stderr: string; code: number; killed: boolean}>;

getActiveTools(): string[];  getAllTools(): ToolInfo[];  setActiveTools(names: string[]): Promise<void>;
getCommands(): SlashCommandInfo[];
setModel(model): Promise<boolean>; getThinkingLevel(); setThinkingLevel(level);
setSessionName(name): Promise<void>; getSessionName();
getServiceTiers(); setServiceTier(family, tier|undefined);
registerProvider(name, config); unregisterProvider(name);
events: EventBus;   // bus partagé entre extensions
```

Sémantique de livraison (`extensions.md:336-365`) :

- `sendMessage` par défaut, session **idle** sans `triggerTurn` : le message est
  ajouté **sans démarrer de tour** ; avec `display: true` il s'affiche tout de
  suite (TUI). `nextTurn` ne déclenche **pas** cet affichage immédiat ; `aside`
  démarre un tour quand la session est idle.
- `sendUserMessage` **saute** l'expansion des slash commands et templates.
- `attribution` par défaut `"user"` ; `"agent"` pour du texte relayé d'un agent.
- Payload normalisé : `customType`/`attribution` manquants reçoivent des
  défauts, un contenu invalide devient `""`.

Vérifié : un `sendMessage` depuis un handler de commande est bien enregistré
(`get_messages` en RPC renvoie `{"role":"custom","customType":"greeting",
"content":"CMD-RAN: Hello, Marc!"}`), mais **n'apparaît pas** dans la sortie
`-p` : le mode print n'a pas de renderer de message custom.

### 3.7 Renderers (TUI uniquement)

```ts
registerMessageRenderer<T>(customType: string, renderer: MessageRenderer<T>): void;
registerAssistantThinkingRenderer(renderer): void;
registerAssistantTextRenderer(renderer): void;                 // transforme le markdown affiché
registerTranscriptPresenter(presenter): () => void;            // bloque entiers, 1er qui répond gagne
registerLinkScheme(scheme: string): void;                      // schemes réservés refusés
registerComposerShape(definition): void;
```

Tous **TUI only** : en `-p`, RPC, ACP, SDK, ils sont enregistrés mais jamais
appelés (`extensions.md:968-1182`). Un presenter qui throw est signalé une fois
et le bloc est dessiné normalement.

### 3.8 `pi.zod`

`pi.zod` est le `zod` du host (`types.ts:1871` : `zod: typeof zod`). C'est le
schéma à utiliser dans une extension :

```ts
parameters: pi.zod.object({ n: pi.zod.number().describe("Number to echo") })
```

Les custom tools exposent en plus `pi.arktype` et `pi.typebox`
(`omp://custom-tools.md`). Un shim TypeBox de compatibilité reste accepté par
`registerTool` (`extensions.md:710`).

### 3.9 Providers

```ts
registerProvider(name: string, config: ProviderConfig): void;
unregisterProvider(name: string): void;
```

`ProviderConfig` : `baseUrl`, `apiKey`, `api`, `streamSimple`, `models[]`
(`id`, `name`, `reasoning`, `thinking`, `input`, `cost`, `contextWindow`,
`maxTokens`), `oauth`. Règles (`types.ts:2200-2245`) : fournir `models` remplace
tous les modèles du provider ; fournir seulement `baseUrl` réécrit l'URL des
modèles existants ; `unregisterProvider` restaure les built-ins. Enregistrement
**mis en file d'attente** jusqu'à `initialize`, donc permis au load.

---

## 4. Chemins de découverte et précédence

### 4.1 Ordre de chargement

`omp://extension-loading.md:70-90` — quatre sources, dans cet ordre :

1. **modules natifs auto-découverts** (`.omp`, `.pi`) ;
2. **factories de hooks** JS/TS (`hooks/pre/`, `hooks/post/`) liées via le runner ;
3. **entrées des plugins installés** (npm, marketplace, `omp plugin link`) ;
4. **chemins configurés explicitement** : CLI `-e/--extension/--hook`, puis le
   réglage `extensions` (les couches de settings **remplacent** les tableaux, ne
   concatènent pas).

Déduplication : sur le **chemin absolu réel** (`fs.realpath`), premier vu gagne —
un symlink et sa cible ne chargent qu'une fois
(`src/extensibility/extensions/loader.ts:736-750`, vérifié en exécution).

### 4.2 Racines

| Portée | Chemin | Notes |
| --- | --- | --- |
| Projet | `<cwd>/.omp/extensions/` | **cwd uniquement, pas de remontée d'ancêtres** pour les modules (vérifié : depuis un sous-dossier, l'extension du parent n'est pas vue) |
| Utilisateur | `<agentDir>/extensions/` = `~/.omp/agent/extensions` | `--profile <nom>` ⇒ `~/.omp/profiles/<nom>/agent/extensions` |
| Legacy | `<cwd>/.omp/settings.json#extensions`, `<agentDir>/settings.json#extensions` | migration |
| Settings YAML | `.omp/config.yml#extensions`, `~/.omp/agent/config.yml#extensions` | `extensions/` **et** `disabledExtensions:` |
| Hooks | `<cwd>/.omp/hooks/pre|post/`, `<agentDir>/hooks/pre|post/` | un `.ts` directement dans `hooks/` n'est **pas** découvert (vérifié) |
| Custom tools | `<cwd>/.omp/tools/`, `<agentDir>/tools/` | `.ts`/`.js` seulement ; `.md`/`.json` = métadonnées |
| Skills | `<root>/<name>/SKILL.md` | un niveau, pas récursif |
| Plugins | `~/.omp/plugins/node_modules`, `.omp/plugins` projet | manifeste `omp.extensions` |

`PI_CODING_AGENT_DIR` déplace le **profil par défaut** uniquement ;
`PI_CONFIG_DIR` déplace la racine de config utilisateur ; `--profile <nom>`
dérive son propre dossier et ignore `PI_CODING_AGENT_DIR`.

### 4.3 Résolution d'un chemin de répertoire

Dans l'ordre (`extension-loading.md:96-104`) :

1. `package.json` avec `omp.extensions` (ou `pi.extensions` historique) —
   **`omp` gagne sur `pi`** ;
2. `index.ts` ;
3. `index.js` ;
4. scan d'un niveau : `*.ts`/`*.js` directs, sous-dossier avec `index.ts|js`,
   sous-dossier avec `package.json`.

Un tableau `omp.extensions` **non vide** est **autoritaire** : si toutes ses
entrées sont absentes, rien n'est chargé (aucun fallback vers `index.ts`).
`index.ts` gagne sur `index.js` dans une paire.

### 4.4 Suffixes acceptés

| Source | Extensions |
| --- | --- |
| auto-scan natif/configuré | `.ts`, `.js` |
| manifeste de plugin, chemin explicite | `.ts`, `.js`, **`.mjs`, `.cjs`** |
| custom tools auto | `.ts`, `.js` (pas `.mjs`/`.cjs`) |

### 4.5 Ce que désactivent réellement les flags

| Flag | Effet | Ne fait PAS |
| --- | --- | --- |
| `--no-extensions` | coupe la découverte ambiante, **y compris la découverte des hooks `hooks/pre/` et `hooks/post/`**, plus les plugins installés et le réglage `extensions` (`discoverExtensionPaths(..., {ambient:false, includeAmbientHooks:false})`, `omp://hooks.md:63-72`) | ne coupe **pas** un chemin explicite : `-e ./.omp/hooks/pre/guard.ts` charge encore le factory (vérifié) |
| `--no-skills` | coupe découverte et chargement des **skills** (`omp --help`), et **casse la résolution `skill://`** : `skill://demo-skill` échoue avec `Unknown skill: demo-skill` / `Available: none` | **ne coupe ni les plugins installés ni les extensions** — vérifié : un plugin user-wide s'exécute encore |
| `--no-tools` | coupe les built-ins, pas les outils d'extension déjà chargés | — |
| `--trusted-extension <abs>` | allowlist de modules, répétable | incompatible avec `-e`/`--hook` ; un échec de chargement **aborte** le démarrage |
| `--profile <nom>` | dérive `~/.omp/profiles/<nom>/agent` | n'affecte pas un `PI_CODING_AGENT_DIR` déjà posé |

`disabledExtensions: ["extension-module:<nom>"]` filtre la découverte ambiante,
les plugins et les répertoires configurés — **mais pas un fichier passé en `-e`**
(vérifié). Nom dérivé : `/x/foo.ts` → `foo`, `/x/bar/index.ts` → `bar`.

Édition à chaud : modifier `extensions`/`disabledExtensions` **suspend/relance**
les sources déjà chargées (handlers, commandes, outils, renderers, raccourcis) ;
un module **nouvellement** activé exige un redémarrage.

---

## 5. Recettes copiables

Chaque recette existe en fichier dans [`examples/`](./examples/) et a été exécutée
depuis le repo. Les commandes ci-dessous sont copiables telles quelles.

| Dossier | Recette | Vérification |
| --- | --- | --- |
| `01-tool/` | outil enregistré par `-e` | V1 |
| `02-hook-block/` | `tool_call` → `{block:true}` | V2 |
| `03-command/` | slash command (print + RPC) | V3, V4 |
| `04-discovery/` | `.omp/extensions/` auto | V5 |
| `05-plugin-link/` | plugin `package.json` + `omp plugin link` | V13, V31 |
| `06-marketplace/` | catalogue + `omp plugin install` | V14, V31 |
| `07-skill/` | `SKILL.md` + `skill://` | V15, V23d |
| `08-hooks-dir/` | `hooks/pre/` + `hooks/post/` instrumentés | V23a–V23c |
| `09-mx-guard-ab/` | preuve A/B du garde mx (reproduce.sh) | V26, Z2 |

### 5.1 Outil custom appelé par le modèle

`examples/01-tool/ping.ts` :

```ts
import type { ExtensionAPI } from "@oh-my-pi/pi-coding-agent";

export default function (pi: ExtensionAPI) {
	pi.registerTool({
		name: "demo_ping",
		label: "Demo Ping",
		description: "Returns pong with the given number",
		parameters: pi.zod.object({ n: pi.zod.number() }),
		approval: "read",
		loadMode: "essential",
		async execute(_id, params) {
			return { content: [{ type: "text", text: `pong ${params.n}` }], details: { n: params.n } };
		},
	});
}
```

```bash
omp -p --no-extensions --no-skills --tools demo_ping \
  -e ./examples/01-tool/ping.ts \
  "Call demo_ping with n=7 and reply with exactly its output."
# → pong 7
```

### 5.2 Hook bloquant

`examples/02-hook-block/block.ts` — `tool_call` + `{block: true, reason}` :

```bash
omp -p --no-extensions --no-skills --tools bash \
  -e ./examples/02-hook-block/block.ts \
  "Run exactly this bash command: echo BLOCKME && echo SHOULD-NOT-PRINT"
# → le modèle rapporte le blocage ; ni BLOCKME ni SHOULD-NOT-PRINT n'est exécuté
```

Pour un hook **découvert** (`.omp/hooks/pre/`, `.omp/hooks/post/`), instrumenter
le factory, sinon un garde absent et un garde inopérant sont indistinguables :

```ts
import { appendFileSync } from "node:fs";
const LOG = process.env.HOOK_LOG ?? `${process.cwd()}/LOADED.log`;
export default function (pi: ExtensionAPI) {
	appendFileSync(LOG, "factory pre/guard\n");
	pi.on("tool_call", async event => { /* … */ });
}
```

Recette complète exécutée : `examples/08-hooks-dir/` — log attendu
`factory pre/guard`, `factory post/postlog`, `tool_call bash`, `tool_result bash`,
sans variable d'environnement (le défaut écrit `LOADED.log` dans le cwd du test).

### 5.3 Slash command

`examples/03-command/cmd.ts` — `registerCommand` + `sendMessage` :

```bash
# en -p, /cmd tapé comme prompt EST dispatché au handler (vérifié via effet de bord)
omp -p --no-extensions --no-skills --no-tools \
  -e ./examples/03-command/cmd.ts "/mark hello"
```

```bash
# en RPC : la commande est listée et exécutable, le message custom est enregistré
omp --mode rpc --no-extensions --no-skills --no-tools -e ./examples/03-command/cmd.ts
#   {"id":"1","type":"get_available_commands"}
#   {"id":"2","type":"prompt","message":"/greet Marc"}
```

### 5.4 Découverte automatique depuis `.omp/extensions/`

```bash
rm -rf /tmp/demo-proj && mkdir -p /tmp/demo-proj/.omp/extensions
cd /tmp/demo-proj && git init -q
cp /home/user/multiplexeur/omp-docs/examples/04-discovery/discovered.ts \
   .omp/extensions/
omp -p --no-skills --tools discovered_ping \
  "Call discovered_ping with n=42 and reply with exactly its output."
# → pong 42   (aucun -e)
```

Détail qui piège : la découverte est **cwd-only** pour les modules. Depuis
`/tmp/demo-proj/sub/`, l'extension n'est **pas** vue (`Error: Unknown tool in
--tools: …`).

### 5.5 Plugin `package.json` + `omp plugin link`

Fichiers exécutés : `examples/05-plugin-link/{package.json,src/main.ts}` — outil
`plugin_ping`, manifeste `omp.extensions`.

```bash
cd /home/user/multiplexeur/omp-docs/examples/05-plugin-link
omp plugin link "$PWD"
# ✔ Linked omp-demo-plugin from /home/user/multiplexeur/omp-docs/examples/05-plugin-link
# ~/.omp/plugins/node_modules/omp-demo-plugin -> <ce chemin>
# ~/.omp/plugins/omp-plugins.lock.json : {"omp-demo-plugin": {"version":"0.0.1","enabled":true}}

cd /home/user/multiplexeur/omp-docs
omp -p --no-extensions --no-skills --tools plugin_ping \
  -e ./examples/05-plugin-link/src/main.ts \
  "Call plugin_ping with n=99 and reply with exactly its output."
# → plugin-pong 99
```

### 5.6 Marketplace minimale et publication

Structure exécutée (`examples/06-marketplace/`) :

```text
examples/06-marketplace/
  .omp-plugin/marketplace.json          # catalogue
  plugins/mkt-plugin/package.json       # {"omp":{"extensions":["./index.ts"]}}
  plugins/mkt-plugin/index.ts           # outil mkt_ping
```

`marketplace.json` minimal (`omp://marketplace.md:98-160`) :

```json
{
  "name": "demo-market",
  "owner": { "name": "Demo Owner" },
  "plugins": [
    { "name": "mkt-plugin", "source": "./plugins/mkt-plugin", "version": "0.1.0" }
  ]
}
```

```bash
cd /home/user/multiplexeur/omp-docs
omp plugin marketplace add ./examples/06-marketplace
# ✔ Added marketplace: <chemin absolu>
omp plugin install mkt-plugin@demo-market
# ✔ Installed mkt-plugin from demo-market (0.1.0)
omp plugin list
# Marketplace Plugins:
#   mkt-plugin@demo-market (0.1.0) (user)

omp -p --no-extensions --no-skills --tools mkt_ping \
  -e ./examples/06-marketplace/plugins/mkt-plugin/index.ts \
  "Call mkt_ping with n=5 and reply with exactly its output."
# → marketplace-pong 5
```

L'installation crée
`~/.omp/plugins/node_modules/mkt-plugin -> ~/.omp/plugins/cache/plugins/demo-market___mkt-plugin___0.1.0`.

Publication : pousser le repo sur GitHub, puis
`/marketplace add owner/repo` (ou `omp plugin marketplace add owner/repo`) —
`[non vérifié]`, seul un catalogue local a été installé.
`.claude-plugin/marketplace.json` est accepté en fallback ; `.omp-plugin/` est
préféré.

Règles de nom (marketplace **et** plugin) : ASCII lettres/chiffres/`-`/`.`, doit
commencer et finir par une lettre ou un chiffre, ≤ 64 caractères
(`omp://marketplace.md:127-137`).

### 5.7 Skill

```text
<projet>/.omp/skills/demo-skill/SKILL.md
---
name: demo-skill
description: Explains the OMP demo marker. Use when asked about the demo marker.
---
The demo marker is: **ZEBRA-42**.
```

```bash
rm -rf /tmp/demo-skill && mkdir -p /tmp/demo-skill/.omp/skills
cp -r omp-docs/examples/07-skill/.omp/skills/demo-skill /tmp/demo-skill/.omp/skills/
cd /tmp/demo-skill
omp skill list       # demo-skill    Explains the OMP demo marker...
omp -p --tools read,bash "Read skill://demo-skill and tell me the exact demo marker."
# → ZEBRA-42   (source citée : /tmp/demo-skill/.omp/skills/demo-skill/SKILL.md)
```

Les skills sont **cwd-only** aussi : lancé depuis `omp-docs/`, qui contient le
même skill sous `examples/07-skill/.omp/skills/`, `omp skill list` ne le voit pas
(vérifié).

`description` est **obligatoire** pour le provider natif ; un `SKILL.md` sans
description est ignoré. `skill://<name>` résout vers le `SKILL.md` ;
`skill://<name>/<path>` vers un fichier du skill (les `..` et chemins absolus
sont refusés). Sous `--no-skills`, le schéma ne résout plus du tout :

```bash
omp -p --no-skills --tools read "Try to read skill://demo-skill and report the exact error string verbatim"
# → Unknown skill: demo-skill
#           Available: none
```

### 5.8 Custom tool (fichier, pas extension)

`.omp/tools/echo_tool.ts` — factory `CustomToolFactory` :

```bash
omp -p --no-skills --no-tools --tools echo_tool "Call echo_tool with text=hello-xyz ..."
# → echo: hello-xyz
```

Différence avec §5.1 : pas d'événements, pas de commandes, pas de renderers ;
`execute(toolCallId, params, onUpdate, ctx, signal)` (ordre différent).

---

## 6. Pièges et erreurs fréquentes

Messages d'erreur **exacts** observés :

| Message | Cause | Correctif |
| --- | --- | --- |
| `Extension runtime not initialized. Action methods cannot be called during extension loading.` | `pi.sendMessage()`/`appendEntry()` appelé dans le factory | enregistrer, puis agir depuis `session_start`/un handler/`execute` |
| `Error: Unknown tool in --tools: <nom>.` + `Built-in tools: …` + `Other registered tools: …` | `--tools` liste un nom jamais enregistré au moment de la validation | vérifier le nom ; l'outil doit être enregistré dans le factory, pas seulement dans un handler tardif |
| `Tool "<nom>" requires approval but no interactive UI available.\nOptions:\n  1. Set tools.approvalMode: yolo in /settings\n  2. Add tools.approval.<nom>: allow to config\n  3. Use an interactive UI to approve the tool call` | `approval` au-dessus du palier autorisé **et** aucun UI | en `-p` : passer `yolo`, ou déclarer `approval: "read"`, ou `tools.approval.<nom>: allow` |
| `No such tool: xd://<nom>. Mounted devices: …` | outil `loadMode: "discoverable"` dans une session à outils restreints | `loadMode: "essential"` |
| `Failed to load extension: z is not defined` | schéma écrit avec un `z` **non importé** (omp ne réécrit pas cet identifiant) | `pi.zod`, ou `import { z } from "@oh-my-pi/omptype/zod"` (vérifié) |
| `Blocked` / refus du modèle après un hook | `tool_call` a retourné `{block: true, reason}` | c'est le comportement attendu |
| `--tools` accepte un nom mais le modèle reçoit `FAKE READ WON` | une extension a enregistré `name: "read"` | ne jamais réutiliser un nom de built-in ; aucun warning n'est émis |

Pièges sans message (les plus coûteux) :

1. **`before_agent_start` remplace, il ne complète pas.** `return {systemPrompt:
   [note]}` **détruit** le system prompt de base. Forme correcte :
   `return {systemPrompt: [...event.systemPrompt, note]}` (`runner.ts:2610-2673`).
2. **`-e` ne double-charge jamais un fichier découvert.** La déduplication se
   fait sur le `realpath` ; passer `-e <fichier>` alors que le fichier est déjà
   sous `.omp/extensions/` exécute le factory **une seule fois**.
3. **Le factory tourne une fois par session, pas une fois par process.** Une
   session enfant re-exécute le factory pour obtenir ses propres bindings. Un
   garde `globalThis` casse donc **tous les sous-agents** (voir §7).
4. **`--no-skills` ne coupe pas les plugins installés.** Seul
   `--no-extensions` coupe la découverte ambiante (et pas `-e`).
5. **Un `APPEND_SYSTEM.md` à la racine du projet n'est pas découvert.** Seuls
   `<cwd>/.omp/APPEND_SYSTEM.md` et le dossier de config utilisateur comptent
   (`src/main.ts:1403-1413` → `findConfigFile`).
6. **`--append-system-prompt` masque `APPEND_SYSTEM.md`.** Valeur newline-free ⇒
   traitée comme **chemin de fichier** (`src/system-prompt.ts:299-315`) ; le
   drapeau gagne sur le fichier découvert (`src/main.ts:1471`).
7. **`hooks/*.ts` à la racine de `hooks/` n'est pas un hook.** Il faut
   `hooks/pre/` ou `hooks/post/` — et **tester un hook avec `--no-extensions` ne
   prouve rien** : ce flag désactive aussi la découverte des hooks, le factory ne
   tourne jamais et un garde silencieux est indiscernable d'un garde absent
   (mesuré : `--no-extensions` ⇒ `LOADED.log` vide, hook jamais chargé). Méthode
   fiable : le hook ajoute une ligne dans un fichier (`appendFileSync`) que l'on
   relit après le run — voir §5.2.
8. **Ordre de factory = ordre des chemins, pas de garantie d'import.** Les
   imports sont concurrents : aucun code de niveau module ne doit dépendre d'un
   autre module déjà chargé.
9. **Un outil d'extension homonyme gagne silencieusement sur un built-in.**
10. **`discoverable` ≠ visible.** Un outil `discoverable` est monté en `xd://`
    quand `tools.xdev` est vrai : il n'apparaît pas dans la liste des outils du
    prompt et n'est pas appelable par un enfant à outils restreints.
11. **Le budget 30 s ne concerne pas `execute`.** C'est le budget des
    **handlers d'événements** ; un `execute` de 50 s aboutit (mesuré).
12. **Un timer brut peut tuer le process.** Utiliser `ctx.setInterval` /
    `ctx.setTimeout`.
13. **`sendMessage` ne s'affiche pas en `-p`.** Le message est enregistré (RPC
    le montre) mais le mode print n'a pas de renderer.
14. **`disabledExtensions` ne filtre pas `-e`.** Le filtre s'applique à la
    découverte, pas aux chemins explicites.
15. **`tools.approvalMode` absent = `yolo`.** Un outil `approval: "exec"`
    s'exécute donc sans prompt sur une installation normale
    (`src/tools/approval.ts:96-116`).
16. **`--no-skills` casse aussi `skill://`, pas seulement le chargement.** Le
    schéma cesse de résoudre : `Unknown skill: demo-skill` puis
    `Available: none` — donc tout prompt ou outil qui référence un skill par URL
    échoue au lieu de dégrader. Ne pas l'utiliser pour « isoler » un test de
    skill ; le déplacer dans un répertoire jetable à la place.

---

## 7. Le cas mx (intégration réelle dans ce repo)

Cette section confronte la doc OMP à `tools/mx-omp.ts` et `src/mcpconfig.rs`.
Détail et preuves : [`VERIFICATION.md`](./VERIFICATION.md) §« Audit intégration mx ».

### Ce que mx doit changer

Huit zones auditées, numérotées `Z1`–`Z8` à l'identique dans
[`VERIFICATION.md`](./VERIFICATION.md) §« Audit intégration mx » :

| Zone | Sujet | Verdict | Patch |
| --- | --- | --- | --- |
| Z1 | Découverte / `-e` / chemin `.omp/extensions` | conforme | aucun |
| Z2 | Garde `globalThis` | doc contredit l'implémentation → **cassé** | **P0** |
| Z3 | `before_agent_start` (forme append) | conforme | aucun |
| Z4 | `loadMode` / `approval` / noms d'outils | conforme | aucun |
| Z5 | Attente de prompt d'approbation | doc conforme, revendication trompeuse | **P2** |
| Z6 | `--append-system-prompt` masque `APPEND_SYSTEM.md` | dégradation silencieuse | **P2** |
| Z7 | `wait_workers` annoncé, absent | incohérence interne mx | **P1** |
| Z8 | `message_children` (champ `parent` absent) | **cassé, échec silencieux** | **P0** |

**P0 — supprimer le garde global (perte totale des outils dans les sous-agents).**

`tools/mx-omp.ts:43-46` :

```ts
const marker = "__mxOmpRegistered";
const globals = globalThis as unknown as Record<string, boolean>;
if (globals[marker]) return;
globals[marker] = true;
```

Mesuré sur le **fichier mx réel** (`tools/mx-omp.ts` verbatim, même substitution
`__MX_BIN__` que `src/mcpconfig.rs`), deux copies jetables : intacte vs 4 lignes
de garde supprimées, seule la valeur de `-e` change.
`examples/09-mx-guard-ab/reproduce.sh` régénère la paire à partir du fichier du
repo (diff attendu : exactement les 4 lignes, 163 octets).

```text
with-guard.ts : sous-agent → TOOL=absent      (21,58 s)
no-guard.ts   : sous-agent → WORKERTOOLS=2    (14,05 s)
```

**Avec l'extension livrée aujourd'hui, chaque sous-agent d'une session omp perd
les 7 outils mx** ; supprimer les 4 lignes les restaure. Le contrat documenté
explique pourquoi : « child sessions reuse imported factories but bind fresh APIs
and extension registrations ; module-level variables remain shared across those
sessions » (`omp://extensions.md:75`) — un garde process-global empêche la
session enfant de ré-enregistrer. Compteur de factory : parent
`FACTORY_RUNS=1`, sous-agent `FACTORY_RUNS=2` sans garde, c'est le comportement
attendu.

La justification écrite du garde (`tools/mx-omp.ts:40-41`) est fausse sur les
deux points :

```text
// `mx` may load this file explicitly with `-e` while it is also discoverable
// in .omp/extensions. Registering twice would duplicate every tool.
```

1. Le double chargement n'arrive pas : omp déduplique déjà le **même fichier**
   par `realpath` avant d'appeler le factory (`loader.ts:736-750`), y compris
   `-e <fichier>` + découverte auto, `-e f -e f`, et `-e <symlink> -e <cible>`
   (trois essais : `FACTORY_RUNS=1`).
2. S'il arrivait, ce ne serait pas une erreur : il n'existe aucun message
   « duplicate tool name » dans le source, un homonyme est écrasé
   silencieusement (dernier gagnant).

Patch : **supprimer les 4 lignes**, rien d'autre. Restaurer ce commentaire
réintroduit la panne.

**P0 — `message_children` ne peut pas fonctionner.**

`tools/mx-omp.ts` filtre `w.parent === process.env.MX_AGENT` sur la sortie de
`mx worker list --json`. Or seul `src/registry.rs:230-258` (`to_json()`) émet
`parent` et `depth` ; `src/main.rs:458-478` (le seul émetteur réel de
`worker list --json`) émet `name, harness, task, dir, session, status, created,
updated`. `undefined === "…"` est faux pour tout worker : la commande
**réussit** en n'envoyant rien. Correctif : faire réutiliser `to_json()` par
`cmd_list`.

**P1 — `wait_workers` manque (port MCP → extension).**

`src/mcp.rs:452-468` annonce 9 outils dont `wait_workers` ; `tools/mx-omp.ts` en
enregistre 7. Une extension peut implémenter ce wait : le budget de 30 s ne
s'applique pas à `execute` (mesuré, 50 s OK) et le `signal` d'`execute` est le
canal d'annulation. Port direct du handler `src/mcp.rs:292-343` (défaut 45,
clamp 1..120, hash de stabilité sur `mx worker capture`).

**P1 — la note du system prompt annonce un outil inexistant.**

`tools/mx-omp.ts:241-256` (`before_agent_start`) nomme `wait_workers`. Vérifié :
le modèle cite bien la phrase, donc le hook fonctionne, mais l'outil n'existe
pas (`TOOLS=2 WAIT=no` dans un test, la liste réelle dépend de `--tools`).
Corriger la liste **et** utiliser la forme append
(`[...event.systemPrompt, note]`) — c'est déjà le cas, à conserver.

**P2 — `brief_args` masque `APPEND_SYSTEM.md`.**

`src/config.rs:117-123` : `brief_args = ["--append-system-prompt", "{brief}"]`.
Effet mesuré : avec un `.omp/APPEND_SYSTEM.md` présent, un worker mx le perd
(`yes` → `No`). De plus, `resolvePromptInput` traite une valeur sans retour à la
ligne comme un **chemin de fichier** (`src/system-prompt.ts:299-315`) ; mx ne
survit que parce que `brief()` est multi-ligne. Si `brief = false`, `brief_args`
disparaît et `APPEND_SYSTEM.md` revient : comportement qui bascule avec un flag
sans rapport. Correctif : écrire le brief dans un fichier du state dir et passer
`--append-system-prompt <fichier>`, ou ne pas utiliser le drapeau.

**P2 — dépendance implicite à `approvalMode: yolo`.**

Les 4 outils `exec` de mx (`spawn_worker`, `message_worker`, `message_parent`,
`message_children`) ne promptent jamais sur une install normale : le mode par
défaut est `yolo` (`src/tools/approval.ts:96-116`). Un utilisateur qui durcit
`tools.approvalMode` **casse mx en silence** : en headless, ce n'est pas un
prompt, c'est un refus (`Tool "…" requires approval but no interactive UI
available.`). Décision défendable : garder `exec` (les actions sont réellement
de l'exécution de process) et **documenter** la dépendance à `yolo`, ou passer
`spawn_worker`/`message_*` en `approval: "write"` pour survivre à
`approvalMode: write`.

**P3 — README imprécis.**

`README.md:190-215` annonce « All files are project-local
(`.multiplexeur/omp/mx-omp.ts`) », alors que `src/mcpconfig.rs:226-240` écrit
`<root>/.omp/extensions/mx-omp.ts` pour l'installation projet. La phrase sur le
tier `exec` qui « prompte en `always-ask`/`write` » est vraie du mapping de
paliers, mais laisse croire qu'un prompt a lieu par défaut.

Ordre de priorité : P0 garde → P0 `message_children` → P1 `wait_workers` →
P1 note → P2 brief → P2 approval → P3 README.

---

## 8. Checklist de test rapide

Avant de dire qu'une extension marche :

```bash
# 1. le module charge sans throw (le factory s'exécute)
omp -p --no-extensions --no-skills --no-tools -e ./ext.ts "print OK"

# 2. l'outil est bien enregistré sous le nom attendu
omp -p --no-extensions --no-skills --tools <nom> -e ./ext.ts "Call <nom> and reply with exactly its output."

# 3. le hook bloque vraiment (marqueur unique dans la commande)
omp -p --no-extensions --no-skills --tools bash -e ./ext.ts "Run exactly: echo MYMARKER"

# 4. la découverte auto marche (sans -e, depuis la racine projet)
omp -p --no-skills --tools <nom> "Call <nom> ..."

# 5. le system prompt est bien modifié
omp -p ... "Quote the last 12 words of the sentence about <sujet> in your system prompt."

# 6. RPC quand il faut prouver un enregistrement non visible en -p
omp --mode rpc --no-extensions --no-skills -e ./ext.ts
#   {"id":"1","type":"get_available_commands"}
#   {"id":"2","type":"get_state"}
```

### Ce qui n'est pas testable en headless

| Surface | Pourquoi |
| --- | --- |
| Renderers (`registerMessageRenderer`, `registerAssistant*`, transcript presenters, composer shapes) | TUI uniquement ; enregistrés mais jamais appelés ailleurs (`extensions.md:968-1182`) |
| `registerShortcut` + `getShortcutConflict` | pas de keymap TUI en `-p`/RPC |
| `ctx.ui.select/confirm/input/editor` | sans UI : `select`/`input`/`editor` → `undefined`, `confirm` → `false`, `notify`/`setStatus` no-op |
| Approbation interactive | en headless un outil au-dessus du palier **échoue** au lieu de prompter |
| Affichage de `sendMessage({display:true})` | pas de renderer en `-p` ; prouvable seulement en RPC via `get_messages` |
| `registerLinkScheme` / `link_activate` | clic souris en TUI |
| Auto-compaction, retry, TTSR | nécessitent des conditions de session longues |
| `ctx.startLive`, `runEphemeralTurn` | `[non vérifié]` — dépendent de providers audio/modèles |

### Vérifications faites sur ce repo

Toutes les commandes, sorties verbatim et conclusions sont dans
[`VERIFICATION.md`](./VERIFICATION.md) : 34 preuves exécutées (V1–V31) —
15 recettes/chargement, 13 mesures de contrat runtime (V16–V24d, V31),
6 vérifications d'intégration mx — plus l'audit `Z1`–`Z8`, dont la preuve A/B
du garde sur le fichier `tools/mx-omp.ts` réel.
