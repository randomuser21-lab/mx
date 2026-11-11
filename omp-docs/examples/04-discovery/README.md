# Recette 4 — découverte automatique (vérifié)

Fichier : `discovered.ts` — outil `discovered_ping`, chargé **sans** `-e` depuis
`<cwd>/.omp/extensions/`.

```bash
# projet jetable (PAS dans le repo mx)
rm -rf /tmp/demo-proj && mkdir -p /tmp/demo-proj/.omp/extensions
cd /tmp/demo-proj && git init -q
cp /home/user/multiplexeur/omp-docs/examples/04-discovery/discovered.ts \
   /tmp/demo-proj/.omp/extensions/

omp -p --no-skills --tools discovered_ping \
  "Call discovered_ping with n=42 and reply with exactly its output."
```

Sortie observée : `pong 42` (6,23 s).

## Ce que ça prouve

- La découverte projet `<cwd>/.omp/extensions/` est réelle : aucun `-e`, aucun
  réglage `extensions`, et l'outil est enregistré.
- `--tools discovered_ping` a validé le nom **après** chargement de l'extension,
  donc le module a bien été importé et son factory exécuté avant la validation.

## Pièges mesurés

- **cwd-only** : depuis `/tmp/demo-proj/sub/`, le même `omp` ne voit **pas**
  l'extension du parent (`Error: Unknown tool in --tools: anc_probe.`).
- `--no-extensions` coupe cette découverte : la commande ci-dessus échoue alors
  avec `Error: Unknown tool in --tools: discovered_ping.`
- L'outil doit être `loadMode: "essential"` pour apparaître dans la liste des
  outils du prompt ; en `"discoverable"` il est monté en `xd://` et invisible
  pour un enfant à outils restreints.
