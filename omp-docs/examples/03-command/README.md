# Recette 3 — slash command (vérifié en print et en RPC)

Fichier : `cmd.ts` — enregistre `/mark` (effet de bord, observable en print) et
`/greet` (message custom, observable en RPC).

## Mode print : la commande est dispatchée

```bash
cd /home/user/multiplexeur/omp-docs/examples/03-command
omp -p --no-extensions --no-skills --no-tools -e ./cmd.ts "/mark hello"
cat CMD_RAN.txt
```

Sortie observée : `args=hello|cwd=…/examples/03-command|mode=print|hasUI=false`

Ce que ça prouve : le texte `/mark hello` saisi comme **prompt** en `-p` est
dispatché au handler d'extension avec `args = "hello"`, et `ctx.mode` vaut bien
`print`.

## Mode RPC : la commande est listée et son message enregistré

```bash
cd /home/user/multiplexeur/omp-docs
omp --mode rpc --no-extensions --no-skills --no-tools -e ./examples/03-command/cmd.ts
# stdin :
#   {"id":"1","type":"get_available_commands"}
#   {"id":"2","type":"prompt","message":"/greet Marc"}
#   {"id":"3","type":"get_messages"}
```

Sorties observées (extraits reproduits depuis `omp-docs/`) :

```json
{"id":"1","type":"response","command":"get_available_commands","success":true,
 "data":{"commands":[{"name":"greet","description":"Send a greeting into the conversation",
 "input":{"hint":"arguments"},"source":"extension"}, …]}}
{"type":"extension_ui_request","method":"notify","message":"Greeted Marc","notifyType":"info"}
{"type":"message_start","message":{"role":"custom","customType":"greeting",
 "content":"CMD-RAN: Hello, Marc!","display":true,"attribution":"user"}}
{"id":"2","type":"response","command":"prompt","success":true}
{"type":"prompt_result","id":"2","agentInvoked":false,"status":"completed","sessionSettled":true}
{"id":"3","type":"response","command":"get_messages","success":true,
 "data":{"messages":[{"role":"custom","customType":"greeting","content":"CMD-RAN: Hello, Marc!"}]}}
```

Détail utile : `prompt_result.agentInvoked === false` — une commande d'extension
n'appelle pas le modèle par elle-même ; il faudrait `triggerTurn: true` sur
`sendMessage` (ou `ctx.runEphemeralTurn`).

Ce qui **n'est pas** vérifié : l'affichage TUI de `/greet` (autocomplétion,
historique, rendu du message custom) — la TUI n'est pas scriptable ici.
`sendMessage({display:true})` n'apparaît pas dans la sortie `-p` : le mode print
n'a pas de renderer de message custom.
