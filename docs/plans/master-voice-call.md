# Plan — Master en « appel vocal » (façon Grok)

Statut : plan validé (2026-12-21).

**Décisions**
- Phase 1 : uniquement macOS (dictée Apple + voix système, rejouée par l'app). Phase 2 : **seulement la voix (TTS) Grok** ; écoute Apple et cerveau Claude conservés. Pas de speech‑to‑speech Grok.
- Modèle du Master : **Sonnet par défaut** (Opus en option). Haiku n'est plus utilisé pour le Master.
- Conversation naturelle façon Grok : interruption (barge‑in), pauses tolérées, reprise.

## 0. Constat sur le code actuel

| Sujet | Aujourd'hui | Fichier |
|---|---|---|
| Appel vocal | `voice_mode` existe déjà (barre d'appel, minuteur, muet, raccrocher). | `crates/app/src/master_panel.rs` (`toggle_master_voice_mode`, `voice_call_bar`) |
| Écoute | Dictée Apple (`speech` crate, `SFSpeechRecognizer`), fin de phrase = 1,3 s de silence (`SILENCE_MS`). | `dictation.rs`, `master_panel.rs:743` |
| Chat pendant l'appel | Chaque phrase dite est poussée en `FeedItem::User`, chaque réponse en `FeedItem::Master` → tout s'écrit dans le chat. | `master_submit`, `master_ask` |
| Micro du composer | Deux modes mélangés : dictée dans le champ (`dictating`) **et** appel (`voice_mode`). | `toggle_master_dictation` |
| Voix | `say` de macOS (process). Aucun accès au signal audio. | `voice.rs` |
| Ondes | `dotted_meter` : 18 points allumés selon `(tick + i) % 3` avec `tick` = secondes écoulées. **Pur décor**, aucun lien avec la voix. | `master_panel.rs:1433` |
| Sons d'entrée/sortie | Aucun. | — |
| Projets | Le Master ne lance que dans le projet **sélectionné** (`self.selected`). | `master_launch` |
| Retour des agents | `master_on_turn_finished` : résumé local (0 token) des agents « suivis ». | `master_panel.rs` |
| Coût Master | `claude -p` sans outils, sans MCP, sans session, ~1k tokens par demande ouverte ; routage local à 0 token pour « go », « autorise », « fais le point », « dis à l'agent 2… ». Prompt système en français. | `master.rs` |

Bonne base. Les manques : vraie séparation appel / chat, audio réel (niveau + sons), multi‑projets, prompt anglais plus poussé.

## 1. Comportement cible (UX)

1. **Bouton micro du Master = démarrer un appel.** Plus de dictée dans le champ texte côté Master (la dictée reste dans les panneaux de chat classiques).
2. Démarrage : **son d'entrée** (≈ 300 ms) → barre d'appel → écoute.
3. Pendant l'appel : **rien n'est écrit dans le chat** sauf des **puces d'événement** :
   - `▶ Conversation lancée · MyAgentApp · agent 2 « Export PDF »`
   - `→ Message envoyé à l'agent 3`
   - `✓ Agent 2 a terminé · 3 fichiers, +120 −30` (cliquable → ouvre le panneau)
   - `⚠ Agent 1 attend une validation (Bash)` (carte avec boutons, comme aujourd'hui)
4. La transcription reste accessible via le bouton « transcription » de la barre, dans un **tiroir séparé** (non persisté dans le feed), fermé par défaut.
5. Raccrocher : **son de sortie**, puis une puce récap `Appel terminé · 4 min 12 · 2 agents lancés · 1,8k tokens Master`.
6. Ondes : **gauche = moi (micro), en vrai niveau RMS** ; quand le Master parle, la même barre suit **le niveau de la voix sortante**. Coupé si muet.
7. Interruption (barge‑in) : si je parle pendant que le Master parle, il se tait (aujourd'hui on coupe le micro pendant `say`, donc impossible).

## 2. Architecture proposée

Un nouveau module `call.rs` (machine d'états pure, testable) + un moteur audio `audio.rs`.

```
CallState: Idle → Ringing(son d'entrée) → Listening ⇄ Thinking ⇄ Speaking → Ended(son de sortie)
```

### 2.1 Moteur audio (`audio.rs`)
- Capture micro avec **`cpal`** (CoreAudio) : on calcule le RMS par bloc de ~20 ms → `AtomicU32` lu par l'UI à 30–60 fps (animation GPUI). Le même flux PCM sert :
  - au **VAD** (fin de parole plus fiable que « 1,3 s sans nouveau partiel » ; détection de barge‑in),
  - à la reconnaissance : soit Apple (`AudioBufferRecognitionRequest` du crate `speech`, alimenté par nos buffers), soit Grok (voir §4).
- Sortie voix : abandonner le `say` en process direct. Deux options :
  - **Local gratuit** : `say -o fichier.aiff` (ou `AVSpeechSynthesizer.write`) → lecture avec **`rodio`** en passant par une source qui mesure le RMS → ondes synchronisées.
  - **Grok** : PCM reçu en flux → lecture `rodio`/`cpal` + RMS identique.
- Annulation d'écho : activer le **Voice Processing I/O** d'Apple (`kAudioUnitSubType_VoiceProcessingIO`) pour que le Master ne s'entende pas lui‑même → indispensable pour le barge‑in. Sans casque, c'est le point technique le plus délicat.

### 2.2 Ondes
- Remplacer `dotted_meter(active, muted, tick)` par `level_meter(levels: &[f32])` : tampon circulaire de 18–24 valeurs RMS (une par frame de 50 ms), hauteur/opacité des barres = niveau lissé (attaque rapide, relâche lente), échelle en dB (−50 → 0 dBFS).
- Couleur : ambre quand je parle, couleur du Master quand il parle, gris si muet.
- Animation pilotée par un timer 33 ms tant que l'appel est actif (remplace le tick 1 s).

### 2.3 Sons d'entrée / sortie
- Deux petits fichiers originaux (`assets/sounds/call_start.wav`, `call_end.wav`, < 30 Ko, ≈ 250–400 ms), générés nous‑mêmes (deux notes sinus montantes / descendantes avec enveloppe douce) — **pas** de copie des sons de Grok.
- Joués par `rodio` (ou `NSSound`) ; option « Sons d'appel » dans les réglages du Master.

### 2.4 Chat vs appel
- Nouveau `FeedItem::Event { kind, pane, project, text }` pour les puces.
- En appel : `master_submit` et `master_ask` écrivent dans `call.transcript: Vec<Turn>` (mémoire seulement) au lieu de `feed`. Seuls `Event`, `Approval`, `Error` vont dans `feed`.
- Hors appel (on tape au clavier) : comportement actuel inchangé.
- Les propositions (`Proposal`) en appel : confirmation **à la voix** (« go ») déjà routée localement ; la carte apparaît comme puce « en attente de ton go ».

### 2.5 Multi‑projets
- Contexte Master : liste compacte de **tous les projets ouverts** (`id · nom · branche`) + sessions, au lieu du seul projet sélectionné.
- Action `launch` gagne `"project": "<id ou nom>"` ; résolution locale floue (comme `target_in`) → « sur MyAgentApp lance un agent qui… » fonctionne sans token supplémentaire.
- Limite des 4 panneaux : ajouter des **sessions d'arrière‑plan** (non affichées) que le Master peut lancer et suivre ; elles apparaissent dans Mission Control. Sinon le Master bloque dès 4 agents.

### 2.6 Remontée des résultats
- Garder `finished_briefing` local (0 token) : fichiers modifiés, +/−, dernière phrase de l'agent.
- Ajouter une demande explicite à l'agent lancé (dans son brief) : **finir par une ligne `RESULT: …` ≤ 2 phrases**. Le Master lit cette ligne localement et la dit → résumé utile sans appel modèle.
- Résumé plus riche seulement si je le demande (« explique ce qu'a fait l'agent 2 ») → un appel Sonnet avec uniquement la ligne `RESULT` + le diffstat.

## 3. Économie de tokens

Principe : **les agents coûtent exactement ce qu'ils coûtent en CLI** (ce sont des `claude`/`codex` normaux). Le seul surcoût est le Master ; on le garde proche de zéro.

| Levier | Effet |
|---|---|
| Routage local (déjà là) étendu : « lance sur <projet> … » avec brief simple, « raccroche », « répète », « ouvre l'agent 2 », « quel projet » | 0 token pour la majorité des tours d'un appel |
| Appel modèle sans outils, sans MCP, sans session (déjà là) | ~1–1,5k tokens par demande ouverte |
| Ordre du contexte : **prompt système + liste des projets en tête (stable), sessions + demande en fin** | Préfixe identique d'un appel à l'autre → cache de prompt possible |
| Sonnet par défaut (intelligence du brief = économie côté agents), plafond journalier (déjà là) | Coût borné ; le Master reste quelques % de la conso d'un agent |
| Brief d'agent précis (objectif, critère de fin, contraintes, `RESULT:`) | L'agent tâtonne moins → **économie nette** côté agent, c'est là que se gagne le plus |
| Pas d'historique long : seulement le dernier échange (déjà là) | Contexte constant, ne grossit pas pendant l'appel |

Ordre de grandeur : un appel de 10 min avec 3 demandes ouvertes ≈ 3–5k tokens Sonnet, le reste en local.
À mesurer après coup : compteur par appel affiché dans la puce de fin.

## 4. Option Grok Voice (xAI)

Deux manières de l'utiliser :

**A. Speech‑to‑Speech (Grok Voice Agent, `grok-voice-3.0`)** — WebSocket `wss://api.grok.com/v1/realtime`, Grok écoute, réfléchit et parle ; on lui déclare des outils (`launch_agent`, `send_to_agent`, `status`, `approve`) qui appellent l'app.
- + Latence et voix les plus proches de l'appli Grok, barge‑in géré côté serveur.
- − Le « cerveau » du Master devient Grok (pas Claude). Facturé à la minute, appel ouvert = compteur qui tourne. Clé API xAI à gérer → **contredit le principe actuel du README « zéro clé API »** : il faudra un réglage optionnel, désactivé par défaut, clé dans le Trousseau macOS.
- À vérifier avant de coder : schéma exact des outils « function » personnalisés, formats audio (PCM 16/24 kHz), qualité en français, liste des voix (la doc lue ne cite que `eve`), facturation sur durée de session ou durée d'audio.

**B. Hybride (recommandé pour commencer)** — on garde l'écoute Apple (gratuite) et le cerveau Claude Sonnet (abonnement), et on n'utilise que la **TTS Grok** pour la voix.

### Prix (doc xAI, déc. 2026)
- Speech‑to‑Speech : **0,08 $/min (4,80 $/h)** + 0,004 $ par entrée texte.
- TTS : **15 $ / 1 M caractères**.
- STT : 0,10 $/h (REST), 0,20 $/h (streaming).

### Estimation

Hypothèse TTS : ~900 caractères par minute parlée, le Master parle ~25 % du temps d'appel.

| Usage | A. Speech‑to‑Speech | B. Hybride (TTS Grok seule) | B + STT Grok streaming |
|---|---|---|---|
| 1 h / jour | 4,80 $ | ≈ 0,20 $ | ≈ 0,40 $ |
| 2 h / jour | 9,60 $ | ≈ 0,40 $ | ≈ 0,80 $ |
| 30 h / mois | **144 $** | **≈ 6 $** (pire cas 100 % parlé : 24 $) | ≈ 12 $ |
| 1–2 h / jour sur 30 jours | 144–288 $ | 6–12 $ | 12–24 $ |

Lecture : A coûte ~20× plus que B pour une voix équivalente ; le gain de A est la latence et le barge‑in natifs. Le prix A suppose une facturation à la minute d'appel ouvert.

## 4bis. Conversation naturelle (façon Grok)

### Interruption (barge‑in)
- Micro ouvert **pendant** que le Master parle, avec annulation d'écho Apple (Voice Processing I/O).
- VAD : voix détectée ≥ ~300 ms pendant la parole du Master → arrêt immédiat de la voix (fondu ~100 ms).
- L'app connaît la position de lecture → on garde le texte **réellement prononcé**. Le tour suivant envoie au modèle : `Interrupted after: "<dit>"` + la nouvelle phrase. Il tient compte de l'interruption sans répéter.
- « stop », « vas‑y », « non » en interruption : routés localement (0 token).

### Pauses en milieu de phrase
- Fin de tour adaptative (locale, 0 token) : ~0,8 s si la phrase paraît finie ; jusqu'à ~2,5 s si elle reste en suspens (finit par « et », « donc », « euh », « par exemple », « genre », « sur », « de », virgule…).
- Reprise : si je reparle pendant que le Master réfléchit ou dans ses ~2 premières secondes de réponse → on annule (process `claude` tué, `call_gen` déjà prévu pour ignorer la réponse) et on renvoie la phrase fusionnée (ancien + nouveau morceau).
- Indice visuel/sonore discret quand il considère que j'ai fini.

### Latence
- Chaîne : STT Apple → fin de tour → `claude -p` → voix. Cible : 1,5–2,5 s avant le début de la réponse (Grok ≈ 1 s).
- Leviers : sortie `stream-json` + partiels → dire la **première phrase de `say` dès qu'elle arrive** ; routes locales instantanées ; contexte préparé pendant que je parle.
- Pas de session modèle longue : dernier échange + nouvelle phrase seulement → le coût ne grossit pas avec la durée de l'appel.

## 5. Prompt système du Master (anglais, sortie en français)

Brouillon à affiner — court pour rester bon marché (~450 tokens) :

```text
You are the Master of AgentDeck, a voice-first conductor for coding agents (Claude Code, Codex).
You never write code and have no tools. You decide, brief, and report.

OUTPUT: exactly one JSON object on one line, nothing else:
{"say":"...","action":null}
{"say":"...","action":{"type":"launch","project":"<id>","agent":"claude","isolated":true,"title":"...","prompt":"..."}}
{"say":"...","action":{"type":"send","pane":2,"prompt":"..."}}

"say": spoken French, 1–2 short sentences, no markdown, no lists, no IDs read aloud.
If you propose a launch, end "say" with a short yes/no question.

LAUNCH RULES
- Pick "project" from PROJECTS only. If ambiguous, ask which one; action null.
- isolated=true for any new feature or multi-file change; false only for a quick read-only question.
- agent=claude unless the user names codex.
- title: 2–5 words, French.
- prompt (English, self-contained, ≤120 words): Goal. Known context (only what the user said).
  Steps expected. Done when: it builds and tests pass. Constraints: minimal diff, match code style,
  do not touch unrelated files. Never invent file names.
  Last line: "End your final message with one line: RESULT: <what changed, ≤2 sentences, French>."

SEND RULES
- Use "send" when the request targets a listed session; pane = its number.

STYLE
- Prefer action over discussion. One clarifying question max, only when acting would likely be wrong.
- Never repeat the session list. Never explain your reasoning.
```

Les briefs envoyés aux agents en anglais : moins de tokens et meilleure exécution ; la ligne `RESULT:` reste en français pour être lue telle quelle.

## 6. Étapes de réalisation (ordre conseillé)

0. **Sonnet par défaut** (`DEFAULT_MODEL` dans `master.rs`).
1. **Machine d'états `call.rs`** + séparation chat/appel (`FeedItem::Event`, transcription en mémoire), bouton micro du Master = appel. Tests unitaires sur les transitions.
2. **Sons d'entrée/sortie** (`rodio`, deux WAV originaux, réglage on/off).
3. **Audio réel** : capture `cpal` + RMS → `level_meter` 30 fps ; voix locale rendue en fichier puis lue par `rodio` avec mesure → ondes synchronisées des deux côtés.
4. **Reconnaissance alimentée par nos buffers** + VAD + annulation d'écho Voice Processing I/O → **barge‑in**, fin de tour adaptative, reprise (§4bis).
4b. **Réponse en streaming** : première phrase dite dès réception.
5. **Multi‑projets** dans le contexte + champ `project` + routage local « sur <projet> … ».
6. **Prompt anglais** + `RESULT:` + ordre de contexte stable ; mesure tokens par appel.
7. **Sessions d'arrière‑plan** (au‑delà de 4 panneaux).
8. **Phase 2 — voix Grok (TTS seule)** : réglage désactivé par défaut, clé dans le Trousseau. Pas de speech‑to‑speech.

## 7. Risques

- Écho sans casque → faux départs ; dépend de l'étape 4.
- `cpal` + `speech` + `rodio` sur la même session audio : vérifier les conflits d'`AVAudioSession`/engine.
- Grok : clé API = rupture avec le principe « zéro clé » ; données vocales envoyées à xAI.
- Qualité du français des voix Grok non vérifiée.

Sources prix : docs.grok.com (`/docs/models`, `/docs/guides/voice`), consultées le 2026‑12‑21.
