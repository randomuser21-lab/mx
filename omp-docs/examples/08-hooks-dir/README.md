# Recette 8 — hooks `pre/` / `post/` (vérifié, instrumenté)

Contenu exécuté sous `<cwd>/.omp/hooks/` :

```text
.omp/hooks/pre/guard.ts      # découvert : tool_call, bloque HOOKBLOCK
.omp/hooks/post/postlog.ts   # découvert : tool_result
.omp/hooks/root-guard.ts     # JAMAIS découvert (pas de pre/ ni post/)
```

Chaque factory ajoute une ligne dans `$HOOK_LOG`, qui vaut par défaut
`$(pwd)/LOADED.log` : un garde **chargé mais inopérant** et un garde **jamais
chargé** sont indiscernables dans la transcription du modèle — seule la trace
fichier tranche. Le défaut pointe dans le répertoire du test, pas dans un `/tmp`
partagé, pour qu'un run sans `HOOK_LOG=` reste lisible (`cat LOADED.log`).

```bash
rm -rf /tmp/hookprobe && mkdir -p /tmp/hookprobe
cp -r /home/user/multiplexeur/omp-docs/examples/08-hooks-dir/.omp /tmp/hookprobe/
cd /tmp/hookprobe

# 1. hook qui bloque
omp -p --no-skills --tools bash "Run exactly: echo HOOKBLOCK && echo AFTER"
# → « Blocked by the pre-hook `.omp/hooks/pre/guard.ts`. The command never executed »
cat LOADED.log
```

```text
factory pre/guard
factory post/postlog
tool_call bash
```

Le modèle peut réessayer : chaque tentative ajoute un `tool_call bash` **et** un
`tool_result bash` (un appel bloqué émet quand même un résultat, en erreur). Un
run réel a produit 3 tentatives. Ce qui compte : `HOOKBLOCK` n'est jamais exécuté
et `pre/guard.ts` a bien tourné. Le log canonique à 4 lignes est celui de
l'étape 2.

```bash
# 2. hook qui laisse passer : il voit passer tool_call PUIS tool_result
rm -f LOADED.log
omp -p --no-skills --tools bash "Run exactly: echo PLAINMARK"
cat LOADED.log
```

```text
factory pre/guard
factory post/postlog
tool_call bash
tool_result bash
```

```bash
# 3. contre-exemple : le fichier à la racine de hooks/ n'est jamais chargé
rm -f LOADED.log
omp -p --no-skills --tools bash "Run exactly: echo ROOTMARK"
grep -c "ROOT-guard" LOADED.log    # → 0
```

```bash
# 4. --no-extensions désactive AUSSI les hooks : aucun log n'est produit
rm -f LOADED.log
omp -p --no-extensions --no-skills --tools bash "Run exactly: echo PLAINMARK2"
cat LOADED.log 2>/dev/null    # → rien : le fichier n'est même pas créé
```

## Ce que ça prouve

| Fait | Sortie |
| --- | --- |
| `hooks/pre/` reçoit `tool_call` et peut bloquer | `Blocked by the pre-hook` + ni `HOOKBLOCK` ni `AFTER` |
| `hooks/post/` reçoit `tool_result`, pas `tool_call` | log : `tool_call bash` puis `tool_result bash` — le `tool_call` vient de `pre/guard.ts` uniquement |
| un fichier directement dans `hooks/` n'est **pas** découvert | `ROOTMARK` imprimé, `factory ROOT-guard` absent du log |
| `--no-extensions` coupe la découverte des hooks | `LOADED.log` **non créé**, `PLAINMARK2` exécuté |

## Piège opérationnel

Tester un hook avec `--no-extensions` (sans `-e`) **ne prouve rien** : le factory
n'est jamais exécuté et le run réussit. C'est la façon la plus simple de croire
qu'un garde fonctionne alors qu'il n'est pas chargé.
