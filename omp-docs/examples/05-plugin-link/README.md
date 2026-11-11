# Recette 5 — plugin `package.json` + `omp plugin link` (vérifié)

Contenu : `package.json` (manifeste `omp.extensions`) et `src/main.ts` (outil
`plugin_ping`).

```bash
cd /home/user/multiplexeur/omp-docs/examples/05-plugin-link
omp plugin link "$PWD"
# ✔ Linked omp-demo-plugin from /home/user/multiplexeur/omp-docs/examples/05-plugin-link

cd /home/user/multiplexeur/omp-docs
omp -p --no-extensions --no-skills --tools plugin_ping \
  -e ./examples/05-plugin-link/src/main.ts \
  "Call plugin_ping with n=99 and reply with exactly its output."
# → plugin-pong 99
```

Effets observés après `omp plugin link` :

```text
~/.omp/plugins/node_modules/omp-demo-plugin -> <chemin source>
~/.omp/plugins/omp-plugins.lock.json
  {"plugins": {"omp-demo-plugin": {"version": "0.0.1", "enabledFeatures": null, "enabled": true}}}
omp plugin list → ● omp-demo-plugin@0.0.1
```

Sans `-e`, le plugin lié est chargé par la découverte (source n°3 de
`extension-loading.md`) ; `--no-extensions` le coupe, `-e` non.

## Pièges mesurés

- **Sur cette machine, ce plugin est actuellement lié** (`● omp-demo-plugin@0.0.1`
  dans `omp plugin list`) : un lecteur qui relance la recette doit s'attendre à
  le voir. Vérifié depuis `/tmp` (hors de tout projet, donc aussi preuve de la
  résolution user-scope) : `omp -p --no-skills --tools plugin_ping "…n=99…"` →
  `plugin-pong 99` (13,47 s). Désinstallation : `omp plugin uninstall omp-demo-plugin`.
- Le nom d'outil (`plugin_ping`) n'a **pas** besoin d'être préfixé par le nom du
  plugin : `--tools plugin_ping` valide le nom d'outil, pas le paquet.
- Le manifeste doit utiliser `omp.extensions` (ou `pi.extensions` en legacy) ;
  un `main`/`exports` npm classique n'est pas lu.
- `omp plugin link` sur un chemin déjà lié réécrit le symlink ; le lock garde
  `enabled: true` et `version` lue depuis `package.json`.
- Un plugin lié reste actif pour **tous** les projets de l'utilisateur : c'est un
  effet global, pas un réglage projet. `--no-skills` ne le coupe pas ; seul
  `--no-extensions` le fait.
