# Sorties BPM (OSC, Ableton Link, grandMA2) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Envoyer le BPM des platines en OSC, Ableton Link et Telnet grandMA2 depuis un même moteur.

**Architecture:** La branche `origin/feat/bpm-output` apporte le crate `decktector-tempo` et la sortie OSC. Un `TempoFeed` commun lit platines et battements ; chaque sortie a son propre service et sa propre tâche, pour qu'une panne reste isolée. Le shell Tauri expose commandes et statuts, l'onglet « BPM output » les affiche.

**Tech Stack:** Rust 2021, Tokio, Tauri 2, React/Zustand, `rusty_link` 0.4.9, `keyring` 3, `socket2`.

**Spec:** `docs/superpowers/specs/2026-12-29-bpm-outputs-design.md`

## Global Constraints

- Sorties désactivées par défaut ; textes de l'interface en anglais, comme le reste de l'app.
- Source : `TempoSource` existant (`Master` ou `Deck { deck_id }`, 1 à 6).
- Platine à l'arrêt ou BPM inconnu : aucun envoi.
- grandMA2 : TCP, port 30000 par défaut, fin de ligne `\r\n`, BPM entier, Speed Masters 3.1 à 3.16.
- Mot de passe : trousseau du système uniquement ; jamais dans réglages, logs, statuts, erreurs ou vue distante. Tout type qui le contient a un `Debug` masqué.
- Les types TypeScript de `src/renderer/src/model` sont générés par `npm run test:rust`, jamais écrits à la main ; seul `index.ts` est manuel.
- Commits locaux sur `feat/bpm-outputs` ; aucun push.

## Review Focus

- Console éteinte, puis allumée en plein set : reconnexion seule et renvoi du BPM (tâche 3).
- Câble débranché sans fermeture TCP : la connexion morte est détectée (tâche 3, keepalive).
- Console qui renvoie en écho la ligne de login : le mot de passe n'apparaît nulle part (tâche 3).
- Changement de platine master : tempo et mesure Link suivent la nouvelle platine (tâche 5).
- Statut de platine périmé juste après un battement : pas de double battement OSC (tâche 2).

---

### Task 1: Intégrer la branche OSC

**Files:** merge de `origin/feat/bpm-output` ; conflits attendus dans `src/renderer/src/state/settings.ts` et `src/renderer/src/assets/main.css`.

**Interfaces — Produces:** `TempoOutputService`, `TempoReading`, `read_tempo`, `TempoSource`, `MAX_DECK_ID`, `TempoOutputSection`.

- [ ] Committer la conception et le plan, puis `npm ci`, `npm run build:renderer`, `npm run test:rust`, `npm test` : noter la base avant fusion.
- [ ] `git merge --no-ff origin/feat/bpm-output` ; garder les deux côtés de chaque conflit (`deckOrder` **et** `tempoOutput*` dans l'interface, les défauts, `mergePersistedSettings` et `pickSettings`).
- [ ] Vérifier : `npm run test:rust && npm run lint:rust && npm test && npm run typecheck && npm run lint` passent. Committer la fusion.

### Task 2: Battements réels et lecture commune

**Files:**
- Modify: `crates/decktector-core/src/engine.rs`, `crates/decktector-core/src/lib.rs`, `crates/decktector-core/src/sim/engine.rs`, `crates/prolink-engine/src/engine.rs`
- Create: `crates/decktector-tempo/src/feed.rs`
- Modify: `crates/decktector-tempo/src/{lib,service,output}.rs`
- Test: modules `tests` de `engine.rs` et `feed.rs`, `crates/decktector-tempo/tests/osc_output.rs`

**Interfaces — Produces:**
```rust
// decktector-core : canal séparé, donc interface et vue distante inchangées
pub struct DeckBeat { pub deck_id: DeckId, pub beat_in_measure: u8, pub at: std::time::Instant }
impl EngineHandle {
    pub fn report_beat(&self, beat: DeckBeat);
    pub fn subscribe_beats(&self) -> broadcast::Receiver<DeckBeat>;
}
// decktector-tempo
pub(crate) enum FeedUpdate { Decks, Beat(DeckBeat) }
pub(crate) struct TempoFeed { /* decks, derniers battements, récepteurs */ }
impl TempoFeed {
    pub fn new(handle: &EngineHandle) -> Self;
    /// Sûr à annuler dans un `select!` ; `None` quand le moteur s'arrête.
    pub async fn next(&mut self, handle: &EngineHandle) -> Option<FeedUpdate>;
    pub fn reading(&self) -> TempoReading;
}
```
Règle : pendant `BEAT_PACKET_FRESHNESS = 2 s` après un battement, `reading()` prend le temps de ce battement et ignore celui du statut. Un retard (`Lagged`) recharge le snapshot.

- [ ] Tests (échec d'abord) : `reported_beats_reach_beat_subscribers_only` ; `a_fresh_beat_overrides_a_stale_status` (battement 2 puis statut 1 donne 2) ; `status_beat_is_used_when_no_beat_packet_is_fresh` ; `a_disconnected_deck_leaves_the_reading` ; en OSC, `beat_packet_sends_without_waiting_for_a_status` et `a_stale_status_does_not_repeat_a_beat`.
- [ ] Implémenter. Dans `prolink-engine`, appeler `report_beat` à côté de `position.record_beat`, seulement pour les appareils 1 à 6 (les tables de mixage émettent aussi des battements).
- [ ] Simulateur : à chaque changement de temps d'une platine en lecture, `report_beat` avec `at` reculé de la phase déjà écoulée. Test : `a_playing_sim_deck_reports_its_beats`.
- [ ] `TempoOutputService::run` lit `TempoFeed` au lieu du flux moteur ; `Output` ne garde plus les platines et reçoit un `TempoReading`. Retirer de la doc du crate la limite des 200 ms.
- [ ] `npm run test:rust && npm run lint:rust` passent. Committer.

### Task 3: Sortie grandMA2

**Files:**
- Create: `crates/decktector-tempo/src/ma2/{mod,config,command,reply,session,service}.rs`
- Modify: `crates/decktector-tempo/src/lib.rs`, `crates/decktector-tempo/Cargo.toml` (`socket2`)
- Test: `crates/decktector-tempo/tests/ma2_output.rs` (fausse console sur `TcpListener`)

**Interfaces — Consumes:** `TempoFeed`, `TempoReading::source`. **Produces:**
```rust
pub struct Ma2OutputConfig { pub enabled: bool, pub host: String, pub port: u16, pub user: String, pub routes: Vec<SpeedMasterRoute> }
pub struct SpeedMasterRoute { pub id: String, pub source: TempoSource, pub speed_master: u8 }
pub enum Ma2State { Off, Invalid, Connecting, Connected, LoginUnconfirmed, LoginRefused, Disconnected }
pub struct Ma2RouteStatus { pub route_id: String, pub bpm: Option<u16> }
pub struct Ma2OutputStatus { pub state: Ma2State, pub message: Option<String>, pub routes: Vec<Ma2RouteStatus> }
pub struct Password(/* privé, Debug = "Password(***)" */);
impl Password { pub fn new(value: String) -> Result<Self, CredentialProblem>; }
impl Ma2OutputService {
    pub fn new(engine: Arc<dyn Engine>) -> Arc<Self>;
    pub fn set_config(&self, config: Ma2OutputConfig);
    pub fn set_password(&self, password: Option<Password>);
    pub fn status(&self) -> Ma2OutputStatus;
    pub fn subscribe(&self) -> broadcast::Receiver<Ma2OutputStatus>;
    pub async fn run(self: Arc<Self>);
}
```

- [ ] Tests de commande : `login_line` donne `Login "vj" "secret"\r\n` ; `speed_line(1, 127.6)` donne `SpecialMaster 3.1 At 128\r\n` ; guillemet, CR, LF et tout caractère de contrôle refusés dans l'utilisateur et le mot de passe ; Speed Master 0 ou 17, hôte non IPv4, port 0 et utilisateur vide donnent `Invalid` ; `Debug` ne montre pas le mot de passe.
- [ ] Tests de réponse, `classify_reply(&str) -> Option<LoginOutcome>`, sans tenir compte de la casse ni des séquences ANSI et Telnet IAC : `logged in as` donne accepté ; `no login`, `login failed`, `wrong password` donnent refusé ; sinon `None`. Ces textes sont une hypothèse à valider sur une vraie console, à noter dans la doc du module.
- [ ] Tests avec la fausse console :
  - `logs_in_then_sends_the_bpm` ;
  - `sends_nothing_while_the_rounded_bpm_is_unchanged` (127.6 puis 128.2) ;
  - `routes_two_decks_to_two_speed_masters` ;
  - `a_paused_deck_sends_nothing` ;
  - `reconnects_and_resends_after_the_console_restarts` ;
  - `connects_when_the_console_starts_late` ;
  - `a_refused_login_is_reported_and_sends_no_bpm` ;
  - `an_unknown_reply_still_sends_and_reports_unconfirmed` ;
  - `an_echoed_login_never_leaks_the_password` (statut, message et traces capturées).
- [ ] Implémenter. Délais : connexion 5 s, réponse au login 2 s, nouvel essai 3 s, 30 s après un refus. Keepalive TCP : inactivité 5 s, intervalle 2 s. Lire en continu pour vider le tampon ; EOF ou erreur vaut déconnexion. Un changement de config ou de mot de passe coupe l'attente et rouvre la session. Sans mot de passe enregistré, envoyer `""`. Ne jamais tracer le contenu envoyé ou reçu.
- [ ] `npm run test:rust && npm run lint:rust` passent. Committer.

### Task 4: Mot de passe et commandes Tauri grandMA2

**Files:**
- Create: `src-tauri/src/ma2.rs`, `src-tauri/src/ma2_password.rs`
- Modify: `src-tauri/src/lib.rs`, `src-tauri/Cargo.toml`, `Cargo.toml`

**Interfaces — Produces:** commandes `ma2_output_status() -> Ma2OutputStatus`, `set_ma2_output_config(config)`, `set_ma2_password(password: String)`, `clear_ma2_password()`, `has_ma2_password() -> bool` ; événement `tempo:ma2-status`. Aucune commande ne renvoie le mot de passe.

- [ ] `keyring` 3 avec les fonctions natives macOS et Windows, et Secret Service vendored sous Linux. Trait `PasswordStore { load, save, clear }`, réel et en mémoire.
- [ ] Tests avec le magasin en mémoire : `a_saved_password_reaches_the_service`, `clearing_forgets_it`, `an_unusable_password_is_not_saved`, `the_store_is_not_read_while_the_output_is_off` (évite une demande du trousseau au lancement).
- [ ] Appels au trousseau dans `spawn_blocking` ; en cas d'échec, erreur lisible sans le secret. Brancher service et commandes sur le modèle de `tempo.rs`.
- [ ] `cargo test -p decktector && npm run lint:rust` passent (adapter le nom du paquet à `src-tauri/Cargo.toml`). Committer.

### Task 5: Sortie Ableton Link

**Files:**
- Create: `crates/decktector-tempo/src/link/{mod,align,session,service}.rs`, `src-tauri/src/link.rs`
- Modify: `Cargo.toml`, `crates/decktector-tempo/{Cargo.toml,src/lib.rs}`, `src-tauri/src/lib.rs`, `.github/workflows/build.yml` (`clang` et `libclang-dev` dans le conteneur), `README.md` (CMake et libclang requis pour compiler)

**Interfaces — Consumes:** `TempoFeed`, `FeedUpdate::Beat`. **Produces:**
```rust
pub struct LinkOutputConfig { pub enabled: bool, pub source: TempoSource }
pub struct LinkOutputStatus { pub running: bool, pub peers: u32, pub bpm: Option<f64> }
pub struct LinkOutputService; // new, set_config, status, subscribe, run : mêmes formes que Ma2OutputService
pub(crate) trait LinkSession {
    fn tempo(&self) -> f64;
    fn set_tempo(&mut self, bpm: f64);
    fn phase_at(&self, at: Instant) -> f64;            // 0..4
    fn force_phase_at(&mut self, phase: f64, at: Instant);
    fn peers(&self) -> u32;
}
```
Commandes `link_output_status`, `set_link_output_config` ; événement `tempo:link-status`.

- [ ] Tests de `align` : `phase_error` revient dans `[-2, 2)` (3.9 contre 0 donne -0.1) ; `BeatAligner` ne corrige qu'après deux battements de suite à plus de 0.05 temps d'écart ; un seul battement en retard ne corrige rien ; un changement de platine source remet le compteur à zéro.
- [ ] Tests du service avec une fausse session : `follows_the_master_tempo`, `takes_back_a_tempo_changed_by_a_peer`, `a_paused_master_keeps_the_last_tempo`, `a_new_master_realigns_the_bar`, `beats_of_other_decks_are_ignored`, `disabling_leaves_the_session`.
- [ ] Implémenter avec `rusty_link` 0.4.9 : quantum 4, tempo réécrit au-delà de 0.005 BPM d'écart et seulement entre 20 et 999, `force_beat_at_time` pour la mesure (Decktector relaie une horloge externe), `Instant` converti par `clock_micros()` moins le temps écoulé. La session n'existe que si la sortie est active. Nombre d'apps relu chaque seconde.
- [ ] Test `#[ignore]` `two_real_sessions_share_the_tempo`, lancé à la main car il dépend du multicast.
- [ ] `npm run test:rust && npm run lint:rust` passent, puis le test ignoré. Committer.

### Task 6: Onglet de réglages

**Files:**
- Create: `src/renderer/src/lib/{link-output-config,ma2-output-config}.ts` et leurs `.test.ts`, `src/renderer/src/state/{link-output,ma2-output}.ts`, `src/renderer/src/components/{LinkOutputSection,Ma2OutputSection,Ma2PasswordRow,Ma2RoutesEditor}.tsx`
- Modify: `src/renderer/src/state/{settings,tempo-output-sync}.ts`, `src/renderer/src/components/{SettingsDialog,SettingControls}.tsx`, `src/renderer/src/model/index.ts`, `src/renderer/src/assets/main.css`

**Interfaces — Produces:** réglages `linkOutput: LinkOutputConfig` et `ma2Output: Ma2OutputConfig` ; `sanitizeLinkOutput(raw)`, `sanitizeMa2Output(raw)` ; `describeLinkStatus`, `describeMa2Status`.

- [ ] Tests : une valeur stockée invalide redonne les défauts (`enabled: false`, `127.0.0.1`, `30000`, utilisateur vide, une route master vers 3.1) ; une clé `password` présente dans le stockage est supprimée ; chaque `Ma2State` a un texte distinct ; les réglages persistent et se synchronisent.
- [ ] Construire les deux sections sous l'OSC. grandMA2 : adresse, port, utilisateur, mot de passe (`type="password"`, boutons Save et Clear, champ vidé après enregistrement, « Saved » si présent), routes, état. Aide fixe : « Telnet sends the password unencrypted. Use a dedicated grandMA2 user. » et « On the console: Setup → Console → Global Settings → Telnet → Login Enabled. »
- [ ] Ajouter `CHANGELOG.md` (`[Unreleased]`) et une section README « BPM output ».
- [ ] `npm test && npm run typecheck && npm run lint` passent. Committer.

### Task 7: Vérification de bout en bout

- [ ] Suite complète : `cargo fmt --all --check`, `npm run test:rust`, `npm run lint:rust`, `npm test`, `npm run typecheck`, `npm run lint`, `git diff --exit-code src/renderer/src/model`.
- [ ] Lancer `npm run dev:sim` avec un récepteur OSC, une fausse console et un pair Link locaux ; vérifier lecture, pitch, pause, changement de master, redémarrage de la console.
- [ ] Vérifier que ni les réglages stockés, ni la sortie de l'app, ni le flux de la vue distante ne contiennent le mot de passe de test.
- [ ] Lister pour l'utilisateur ce qui reste à valider sur grandMA2 onPC : textes de réponse au login et mouvement du Speed Master.
