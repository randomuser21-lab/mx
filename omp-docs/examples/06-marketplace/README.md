# Recette 6 — marketplace minimale + installation (vérifié)

Structure exécutée :

```text
examples/06-marketplace/
  .omp-plugin/marketplace.json          # catalogue
  plugins/mkt-plugin/package.json       # {"omp":{"extensions":["./index.ts"]}}
  plugins/mkt-plugin/index.ts           # outil mkt_ping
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
Pour tester **le chemin d'installation** lui-même (sans `-e`), retirer
`--no-extensions` et n'utiliser que `--tools mkt_ping`.

## Règles de catalogue (sourcées)

`omp://marketplace.md:98-160` :

- `name` : ASCII alphanumérique + `-`/`.`, commence et finit par alphanumérique,
  ≤ 64 caractères ;
- `owner.name` obligatoire ;
- `plugins[]` : `name` et `source` obligatoires ;
- `version` : catalogue → `.claude-plugin/plugin.json` → `plugin.json` racine →
  `package.json` → SHA7 du commit → `0.0.0` ;
- catalogue accepté : `.omp-plugin/marketplace.json` (préféré) ou
  `.claude-plugin/marketplace.json`.

## Pièges mesurés / relevés

- **Sur cette machine, `mkt-plugin@demo-market` est installé** (`omp plugin list`
  → `Marketplace Plugins: mkt-plugin@demo-market (0.1.0) (user)`). Vérifié
  depuis `/tmp` : `omp -p --no-skills --tools mkt_ping "…n=5…"` →
  `marketplace-pong 5` — c'est la résolution user-scope, hors de tout projet.
  Désinstallation : `omp plugin uninstall mkt-plugin`.
- `omp plugin install <nom>@<marketplace>` : sans le suffixe `@marketplace`, la
  source est ambiguë dès qu'un nom existe dans deux catalogues.
- Après install, un **nouvel outil** exige un redémarrage du process ; en TUI,
  `/reload-plugins` recharge le catalogue (`omp://marketplace.md`), mais un
  process `omp -p` déjà lancé ne verra pas le nouveau tool.
- Publication distante (GitHub, `/marketplace add owner/repo`) : `[non vérifié]`
  ici — seul un catalogue local a été installé.
