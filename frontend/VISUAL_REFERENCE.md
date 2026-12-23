# Référence visuelle (CA-05)

Ce document relie le design system au prototype UX de référence et sert de base à
la comparaison visuelle exigée par le critère transversal CA-05 (Outline r7).

## Fichiers et vues consultés

- `docs/a2a-studio.html` : prototype UX cliquable complet (CSS et JS inline),
  empreinte SHA-256 `0708298f93676449434d3dfc5b2261fd527bd818ee00fb35292a3df5b781911e`.
- `docs/README.md` : document de passation (inventaire des écrans, principes de design).

Le prototype ne se limite pas au shell. Il rend 13 vues (`#overview`,
`#onboarding`, `#new`, `#flows`, `#detail`, `#agents`, `#projects`, `#workflows`,
`#providers`, `#skills`, `#execution`, `#settings`, `#license`) et expose les
composants visuels transverses de l'US : shell, boutons, cartes, tables, champs et
formulaires, statuts, modales, assistants, inspecteurs et timelines.

États réels montrés par le prototype : read-only, empty, loading, erreur,
stale/disconnected, licence non accordée ; principalement nominal, bloqué, idle,
waiting, offline et historique.

Palette sémantique de référence : bleu = actif, violet = revue, vert = vérifié,
ambre = attente/blocage, rouge = erreur. Le texte d'état est toujours affiché.

## Correspondance prototype → stories comparées

| Référence prototype | Composant | Stories (comparées en Light et Dark) |
| - | - | - |
| Shell des vues `#overview`/`#flows`/`#detail` | AppShell, Sidebar, TopBar, InspectorPanel | `Shell/AppShell` (Full, Narrow), `Shell/Sidebar`, `Shell/TopBar`, `Shell/InspectorPanel` |
| Boutons des topbars et formulaires | Button | `Primitives/Button` (variantes, loading, disabled, icône seule) |
| Cartes de projets récents et d'éléments | Card | `Primitives/Card` (Static, Interactive, Disabled, Loading) |
| Tables de flows, tickets et sessions | DataTable | `Primitives/DataTable` (Default, Interactive, Loading, Empty) |
| Champs et selects des assistants et formulaires | Input, Select | `Primitives/Input`, `Primitives/Select` |
| Statuts et badges (palette sémantique) | StatusIndicator, Badge | `Primitives/StatusIndicator` (Statuses, Loading, Disabled), `Primitives/Badge` (Tones) |
| Modales de confirmation et navigation rapide ⌘K | Dialog, CommandPalette | `Primitives/Dialog` (Open, Loading), `Shell/CommandPalette` (Default, EmptyResults) |
| Thèmes clair/sombre (bouton de thème) | tokens + ThemeProvider | `Foundations/Theme matrix` (Light, Dark, System) |

## Conformité au prototype

- Tokens repris verbatim des variables CSS `:root` et `[data-theme=dark]` du
  prototype (décision D1), vérifiés par `scripts/check-tokens.mjs` (empreinte du
  prototype et valeurs des 23 variables Light, 23 Dark et du rayon partagé).
- Palette sémantique : tons `accent` (bleu, actif), `violet` (revue), `green`
  (vérifié), `amber` (attente/blocage), `red` (erreur), appliqués par Badge et
  StatusIndicator ; le texte d'état accompagne toujours la couleur.
- Gabarits : sidebar 222 px, topbar 55 px, inspecteur 322 à 360 px, contenu max
  1600 px. Rythme d'espacement 8/12/16/24 px, rayons 7 à 12 px.
- Typographie : police système, taille de base 13 px, letter-spacing -.08px.
- Modales (Dialog, palette ⌘K) : le voile reprend le traitement du prototype dans
  les deux thèmes, un voile sombre fixe `--overlay-scrim` (`#15161e55`, constante
  de la règle `.dialog` du prototype) avec un flou de 3 px, et un panneau de
  largeur maximale 560 px. Le traitement du plan arrière est donc identique en
  Light et en Dark, sans polarité claire propre au mode clair.

Le HTML de démonstration n'est pas intégré tel quel et aucun système visuel
concurrent n'est créé.

## Écarts justifiés

L'US livre les composants visuels transverses, pas les écrans métier. Les
compositions propres aux vues (DAG à colonnes et timeline de `#detail`, flux
complets des assistants `#onboarding` et `#new`, contenus spécifiques des routes)
relèvent de l'Épic 2 et sont hors périmètre. Ces compositions ne sont donc pas
reproduites ici ; elles seront assemblées par les US d'écrans à partir de ces
composants. Tout écart de rendu d'un composant transverse par rapport au prototype
est soit corrigé, soit justifié dans ce document.

## Preuve visuelle et régénération

Les captures d'écran réelles sont produites par la recette navigateur :

```bash
VISUAL_OUT=<dossier absolu> pnpm verify:browser
```

Le test-runner écrit une capture par story et par thème résolu, nommée
`<story-id>__<light|dark>.png`, dans `VISUAL_OUT`. Les stories système sont
capturées en Light et en Dark via l'émulation `prefers-color-scheme` ; les stories
à thème fixe (matrice) sont capturées dans leur thème. L'auditeur compare ces
captures et le relevé `getComputedStyle` de la recette au prototype et au design
system, puis consigne la preuve et les écarts.
