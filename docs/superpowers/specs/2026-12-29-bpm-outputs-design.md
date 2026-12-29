# Sorties BPM : OSC, Ableton Link, grandMA2 — conception

Statut : approche A et comportement approuvés le 2026-12-29.

## Intention

Envoyer le tempo des platines Pro DJ Link aux logiciels lumière et vidéo, par
trois sorties qui partagent la même lecture du BPM : OSC, Ableton Link et
grandMA2 onPC en Telnet.

## Approches

- **A, retenue : un moteur BPM commun, trois sorties.** Même BPM partout, un seul
  onglet de réglages. Demande de remanier un peu la branche OSC.
- B : trois modules séparés. Branche OSC intacte, mais code en triple et écarts
  possibles entre sorties.
- C : OSC seul et un logiciel passerelle. Presque rien à coder, mais un logiciel
  de plus à surveiller en live.

## Comportement

### Commun
- Point de départ : `origin/feat/bpm-output` (crate `decktector-tempo`).
- Source : platine master par défaut, ou une platine précise (1 à 6).
- Platine en pause ou sans BPM : rien n'est envoyé, le récepteur garde le dernier BPM.
- Chaque sortie s'active seule, est désactivée par défaut, et sa panne ne touche
  ni les autres sorties ni le moteur.
- Les paquets de temps des platines, déjà reçus par l'app, sont transmis au moteur
  BPM pour OSC et Link, au lieu du seul statut à ~5 Hz (jusqu'à 200 ms de retard).

### OSC
- Fonctions de la branche conservées : cibles, messages, déclencheurs, formats.

### Ableton Link
- Bibliothèque `rusty_link` (GPL-2.0-or-later, CMake et bindgen à la compilation).
- Envoie le tempo et cale le premier temps de la mesure (quantum de 4).
- Decktector mène : il ne suit pas le tempo des autres apps.
- Affiche le nombre d'apps connectées.

### grandMA2
- TCP, port 30000 par défaut, lignes terminées par CR LF.
- `Login "user" "motdepasse"`, puis `SpecialMaster 3.N At <BPM entier>`.
- Une ou plusieurs lignes « source vers Speed Master » (3.1 à 3.16).
- Envoi seulement quand le BPM arrondi change, et après chaque reconnexion.
- Reconnexion automatique ; état affiché : connecté, déconnecté, login refusé.
- Utilisateur et mot de passe ne peuvent contenir ni guillemet ni caractère de
  contrôle, pour qu'aucune autre commande ne puisse être injectée.

### Mot de passe
- Stocké avec les autres réglages de l'app, sans trousseau système (décision de l'utilisateur, 2026-12-29).
- Il n'apparaît ni dans les logs, ni dans le statut, ni dans la vue distante.
- Le Telnet le transmet en clair : l'interface conseille un utilisateur MA dédié.

## Hors périmètre
- Suivre le tempo d'une autre app Link ; BPM décimal ou `Learn` sur la grandMA2 ;
  événements de morceau (drop, on-air) ; panneau d'historique ; grandMA3 en Telnet.

## Vérification
- Tests unitaires et fausse console TCP : login, refus, coupure, reconnexion, dédoublonnage.
- Essai de l'app avec les platines simulées.
- À valider par l'utilisateur sur une vraie grandMA2 onPC : texte exact d'un refus
  de login et effet de la commande sur le Speed Master.
