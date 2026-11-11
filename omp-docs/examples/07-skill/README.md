# Recette 7 — skill (vérifié)

Fichier : `.omp/skills/demo-skill/SKILL.md` (un niveau, pas de récursion). La
découverte est **cwd-only** : le skill doit être dans `<cwd>/.omp/skills/`, pas
dans un sous-dossier du repo. Le test se fait donc dans un projet jetable.

```bash
rm -rf /tmp/demo-skill && mkdir -p /tmp/demo-skill/.omp/skills
cp -r /home/user/multiplexeur/omp-docs/examples/07-skill/.omp/skills/demo-skill \
      /tmp/demo-skill/.omp/skills/
cd /tmp/demo-skill

omp skill list
# demo-skill	Explains the OMP demo marker. Use when asked about the demo marker.

omp -p --tools read,bash "Read skill://demo-skill and tell me the exact demo marker."
# → `ZEBRA-42`
#   Source: `/tmp/demo-skill/.omp/skills/demo-skill/SKILL.md` — "The demo marker for this installation is: **ZEBRA-42**."
```

## Ce que ça prouve

- Le `SKILL.md` est découvert, listé par `omp skill list`, et résolu par l'URI
  `skill://<name>` (contenu lu, ligne citée par le modèle ; 9,10 s).
- La `description` du frontmatter est **obligatoire** pour le provider natif :
  sans elle, le skill n'est pas listé.
- La découverte est bien **cwd-only** : lancé depuis `omp-docs/`, qui contient le
  même skill sous `examples/07-skill/.omp/skills/`, `omp skill list` ne le voit
  pas (vérifié : aucune ligne `demo-skill`).

## Non vérifié

- L'injection **automatique** du skill par le modèle (déclenchement spontané sur
  la description) : le test lit le skill explicitement.
- Les providers étrangers (claude/codex/opencode), `globs`, `alwaysApply`,
  `disableModelInvocation` : `[non vérifié]`.
