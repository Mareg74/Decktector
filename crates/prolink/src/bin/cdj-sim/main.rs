//! Standalone dev tool that broadcasts fake Pro DJ Link traffic — keep
//! -alives, status packets and beat packets — so decktector's real engine
//! (`prolink-engine::ProlinkEngine`) can be exercised against something that
//! actually speaks the wire protocol, without real CDJs on the network.
//! Unlike `decktector_core::sim::SimEngine`, which bypasses the protocol
//! entirely, this makes `cargo run -p decktector` (with `DECKTECTOR_SIM`
//! unset) show live decks end to end through the real parsing path. Run it
//! on the same machine as decktector — no virtual-CDJ startup dance, just
//! the same broadcasts a real player settles into once it's up.
//!
//! It can also stop inventing traffic altogether and **replay a recorded
//! one** (`--replay DIR`, a session directory from `prolink-capture` or
//! `prolink-pcap`), sending every datagram back out with the timing it was
//! recorded with. Generated traffic is regular in a way a real booth never
//! is — a fixed tempo, an unwavering status rate, no pitch bends, no
//! loading, no gaps — so replay is what exercises the parsing path against
//! what actually happens on a stage.
//!
//! One difference is unavoidable and worth knowing: the replayed packets
//! come from this machine, so the source address a receiver sees is the
//! replay target rather than the player's own. Device identity is not
//! affected — status packets carry the device number, and the app keys off
//! that — but a discovered device's *address* is the address it is replayed
//! from.
//!
//! Beat Link (and so Beat Link Trigger) ignores every packet sent from the
//! address its own virtual player uses. A sim sharing that address is seen,
//! ignored once Beat Link is online, expired ten seconds later, and seen
//! again, forever. `--bind` gives the sim an address of its own. On macOS an
//! alias on the loopback interface does it, as Beat Link never picks that
//! interface for itself. The alias has to be an unused address of the
//! machine's network, and `--broadcast` the machine's own address, because
//! Beat Link's status socket is bound to it and gets no broadcasts:
//!   sudo ifconfig lo0 alias 192.0.2.250 netmask 255.255.255.255
//!   cdj-sim --bind 192.0.2.250 --broadcast 192.0.2.30
//!
//! Each player has a made-up track loaded, and answers for its title,
//! waveform, beat grid and cues over TCP as a real one does (see
//! [`metadata_server`]). Beat Link running as a device above 4 only asks
//! when every player is a model it knows to take its requests, by exact
//! name: `CDJ-3000`, what `--count` uses, is one. Running as one of the four
//! players, which it does when fewer than four are there, it needs an address
//! per player: give `--bind` as many, separated by commas.
//!
//! The first player is tempo master, or the one `--master` names. Typing a
//! player's number and Enter while the sim runs hands the role over.
//!
//! Usage:
//!   cdj-sim [--count N] [--names CDJ-2000,CDJ-3000] [--mixer]
//!           [--interval-ms 1500] [--broadcast 255.255.255.255]
//!           [--bpm 128] [--precise-position] [--bind IP[,IP...]]
//!           [--master N]
//!   cdj-sim --replay DIR [--replay-target 127.0.0.1] [--speed 1.0] [--loop]

mod metadata_server;
mod tracks;

use std::collections::BTreeMap;
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Context;
use prolink::beat::{build_beat_packet, build_precise_position};
use prolink::capture::{stream_jsonl, UdpRecord};
use prolink::discovery::{build_keepalive, DeviceKind};
use prolink::status::{build_status, RawPlayState};
use prolink::{ANNOUNCE_PORT, BEAT_PORT, STATUS_PORT};
use tokio::net::UdpSocket;
use tokio::sync::watch;
use tokio::time;

use metadata_server::Player;
use tracks::{beat_in_bar, next_beat, SimTrack};

/// How often a status packet goes out per simulated deck — matches a real
/// player's own rate (see `prolink::status`'s module doc).
const STATUS_INTERVAL: Duration = Duration::from_millis(200);
/// How long a freshly "loaded" deck sits cued before this tool starts it
/// playing — long enough to see the cued state in the UI before it moves.
const CUE_DURATION: Duration = Duration::from_secs(2);

/// Where a status packet says whether an SD card is in, and that none is.
/// Left at zero it says there is one, and Beat Link keeps asking about it.
const SD_STATE_OFFSET: usize = 0x73;
const SD_EMPTY: u8 = 4;

/// `udp.jsonl` within a session directory: the file replay reads.
const UDP_LOG: &str = "udp.jsonl";
/// How often replay reports progress. A recorded evening runs to hundreds
/// of thousands of datagrams, and silence for minutes looks like a hang.
const REPLAY_PROGRESS_EVERY: u64 = 20_000;

struct SimulatedDevice {
    device_number: u8,
    name: String,
}

struct Config {
    devices: Vec<SimulatedDevice>,
    interval: Duration,
    broadcast_addr: Ipv4Addr,
    /// The local addresses to send from and announce: one for all devices, or
    /// one per player. Picked when empty.
    bind: Vec<Ipv4Addr>,
    /// One tempo for every player; each track's own when absent.
    bpm: Option<f64>,
    /// The player that starts as tempo master; the first one when absent.
    master: Option<u8>,
    precise_position: bool,
    replay: Option<ReplayConfig>,
}

impl Config {
    fn players(&self) -> Vec<u8> {
        self.devices
            .iter()
            .map(|device| device.device_number)
            .filter(|&number| DeviceKind::from_device_number(number) == DeviceKind::Player)
            .collect()
    }

    fn has_mixer(&self) -> bool {
        self.devices
            .iter()
            .any(|device| DeviceKind::from_device_number(device.device_number) == DeviceKind::Mixer)
    }
}

/// Set only by `--replay`, and mutually exclusive with everything the
/// generator uses: replaying a recording means sending exactly what it
/// holds.
struct ReplayConfig {
    session: PathBuf,
    /// Where the recorded datagrams are re-sent. Loopback by default, since
    /// replay exists to drive an app on this machine.
    target: Ipv4Addr,
    /// Multiplier on the recorded timing; 2.0 replays an evening in half
    /// the time.
    speed: f64,
    repeat: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            devices: vec![
                SimulatedDevice {
                    device_number: 1,
                    name: "CDJ-2000".to_string(),
                },
                SimulatedDevice {
                    device_number: 2,
                    name: "CDJ-3000".to_string(),
                },
            ],
            interval: Duration::from_millis(1500),
            broadcast_addr: Ipv4Addr::new(255, 255, 255, 255),
            bind: Vec::new(),
            bpm: None,
            master: None,
            precise_position: false,
            replay: None,
        }
    }
}

fn parse_args() -> Config {
    let defaults = Config::default();
    let mut interval = defaults.interval;
    let mut broadcast_addr = defaults.broadcast_addr;
    let mut bind = defaults.bind;
    let mut bpm = defaults.bpm;
    let mut master = defaults.master;
    let mut precise_position = defaults.precise_position;
    let mut replay_session: Option<PathBuf> = None;
    let mut replay_target = Ipv4Addr::LOCALHOST;
    let mut speed = 1.0f64;
    let mut repeat = false;
    let mut names: Option<Vec<String>> = None;
    let mut count: u8 = defaults.devices.len() as u8;
    let mut mixer = false;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--count" => {
                count = args
                    .next()
                    .and_then(|v| v.parse().ok())
                    .expect("--count needs a number");
            }
            "--names" => {
                names = args
                    .next()
                    .map(|v| v.split(',').map(str::to_string).collect());
            }
            "--mixer" => mixer = true,
            "--interval-ms" => {
                let ms: u64 = args
                    .next()
                    .and_then(|v| v.parse().ok())
                    .expect("--interval-ms needs a number");
                interval = Duration::from_millis(ms);
            }
            "--broadcast" => {
                broadcast_addr = args
                    .next()
                    .and_then(|v| v.parse().ok())
                    .expect("--broadcast needs an IPv4 address");
            }
            "--bind" => {
                bind = args
                    .next()
                    .and_then(|v| v.split(',').map(|ip| ip.parse().ok()).collect())
                    .expect("--bind needs IPv4 addresses, separated by commas");
            }
            "--bpm" => {
                bpm = Some(
                    args.next()
                        .and_then(|v| v.parse().ok())
                        .expect("--bpm needs a number"),
                );
            }
            "--master" => {
                master = Some(
                    args.next()
                        .and_then(|v| v.parse().ok())
                        .expect("--master needs a player number"),
                );
            }
            "--precise-position" => precise_position = true,
            "--replay" => {
                replay_session = Some(PathBuf::from(
                    args.next().expect("--replay needs a session directory"),
                ));
            }
            "--replay-target" => {
                replay_target = args
                    .next()
                    .and_then(|v| v.parse().ok())
                    .expect("--replay-target needs an IPv4 address");
            }
            "--speed" => {
                speed = args
                    .next()
                    .and_then(|v| v.parse().ok())
                    .filter(|value: &f64| *value > 0.0)
                    .expect("--speed needs a positive number");
            }
            "--loop" => repeat = true,
            "--help" | "-h" => {
                print_usage();
                std::process::exit(0);
            }
            other => {
                eprintln!("unknown argument: {other}\n");
                print_usage();
                std::process::exit(1);
            }
        }
    }

    let mut devices: Vec<SimulatedDevice> = match names {
        Some(names) => names
            .into_iter()
            .enumerate()
            .map(|(index, name)| SimulatedDevice {
                device_number: index as u8 + 1,
                name,
            })
            .collect(),
        None => (1..=count)
            .map(|device_number| SimulatedDevice {
                device_number,
                name: "CDJ-3000".to_string(),
            })
            .collect(),
    };
    if mixer {
        devices.push(SimulatedDevice {
            device_number: 33,
            name: "DJM-900NXS2".to_string(),
        });
    }

    let replay = replay_session.map(|session| ReplayConfig {
        session,
        target: replay_target,
        speed,
        repeat,
    });
    Config {
        devices,
        interval,
        broadcast_addr,
        bind,
        bpm,
        master,
        precise_position,
        replay,
    }
}

fn print_usage() {
    eprintln!("cdj-sim — broadcasts fake Pro DJ Link traffic for testing without hardware");
    eprintln!();
    eprintln!("Options:");
    eprintln!("  --count N            number of simulated players (default 2)");
    eprintln!("  --names A,B,C        explicit player names, overrides --count");
    eprintln!("  --mixer              also simulate a mixer at device 33");
    eprintln!("  --interval-ms MS     keep-alive broadcast interval in ms (default 1500)");
    eprintln!("  --broadcast ADDR     broadcast address (default 255.255.255.255)");
    eprintln!("  --bind IP[,IP...]    local address to send from and announce: one for");
    eprintln!("                       all devices, or one per player");
    eprintln!("  --bpm BPM            one tempo for every deck (default: each track's own)");
    eprintln!("  --master N           player that starts as tempo master (default: the first);");
    eprintln!("                       type a number and Enter to change it while running");
    eprintln!("  --precise-position   also emit CDJ-3000-style precise-position packets");
    eprintln!("                       for the first simulated player");
    eprintln!();
    eprintln!("Replay mode (ignores every option above):");
    eprintln!("  --replay DIR         replay a capture session's udp.jsonl as recorded");
    eprintln!("  --replay-target IP   where to send the replayed datagrams (default 127.0.0.1)");
    eprintln!("  --speed N            multiplier on the recorded timing (default 1.0)");
    eprintln!("  --loop               start the recording over when it ends");
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let config = parse_args();
    let peer_count = config.devices.len() as u8;
    let players = config.players();
    let first_player = players.first().copied();

    if let Some(replay) = &config.replay {
        let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await?;
        socket.set_broadcast(true)?;
        return replay_session(replay, &socket).await;
    }

    let master = match config.master {
        Some(number) => pick_master(&number.to_string(), &players)?,
        None => first_player.unwrap_or_default(),
    };
    let (master_tx, master_rx) = watch::channel(master);

    let mut endpoints = Vec::new();
    for bind in assign_addresses(&config.bind, config.devices.len(), config.has_mixer())? {
        let (socket, ip) = open_socket(bind).await?;
        endpoints.push((Arc::new(socket), ip));
    }

    println!(
        "Broadcasting {} simulated device(s) to {}:{{{},{},{}}} every {:?}",
        peer_count, config.broadcast_addr, ANNOUNCE_PORT, STATUS_PORT, BEAT_PORT, config.interval
    );
    for device in &config.devices {
        println!("  device {} — {}", device.device_number, device.name);
    }
    serve_metadata(&config, &endpoints).await;
    println!("  deck {master} is tempo master");
    println!("Type a deck number and Enter to make it master, Ctrl+C to stop.");
    std::thread::spawn(move || read_masters(&players, &master_tx));

    for (device, (socket, _)) in config.devices.iter().zip(&endpoints) {
        if DeviceKind::from_device_number(device.device_number) != DeviceKind::Player {
            continue; // The mixer's status packets don't share the CDJ shape.
        }
        let emit_precise_position =
            config.precise_position && first_player == Some(device.device_number);
        let track = SimTrack::loaded_on(device.device_number, config.bpm);
        tokio::spawn(simulate_deck(
            device.device_number,
            master_rx.clone(),
            config.bpm,
            track,
            emit_precise_position,
            Arc::clone(socket),
            config.broadcast_addr,
        ));
    }

    let mut tick = time::interval(config.interval);
    loop {
        tick.tick().await;
        for (device, (socket, ip)) in config.devices.iter().zip(&endpoints) {
            let mac = simulated_mac(device.device_number);
            let packet = build_keepalive(device.device_number, &device.name, mac, *ip, peer_count);
            if let Err(error) = socket
                .send_to(&packet, (config.broadcast_addr, ANNOUNCE_PORT))
                .await
            {
                eprintln!(
                    "failed to send keep-alive for device {}: {error}",
                    device.device_number
                );
            }
        }
    }
}

/// Hands the tempo master role to each deck whose number is typed, until the
/// input ends. On a thread of its own, as reading a terminal blocks.
fn read_masters(players: &[u8], master: &watch::Sender<u8>) {
    for line in std::io::stdin().lines().map_while(Result::ok) {
        if line.trim().is_empty() {
            continue;
        }
        match pick_master(&line, players) {
            Ok(number) => {
                master.send_replace(number);
                println!("deck {number} is now tempo master");
            }
            Err(error) => eprintln!("{error}"),
        }
    }
}

/// The player `typed` names, if it is one of the simulated ones.
fn pick_master(typed: &str, players: &[u8]) -> anyhow::Result<u8> {
    typed
        .trim()
        .parse()
        .ok()
        .filter(|number| players.contains(number))
        .with_context(|| format!("no player {} here: pick one of {players:?}", typed.trim()))
}

/// Whether a player shows as synced: only when it follows the lead and does
/// play at its tempo, as sync would have it.
fn is_synced(device_number: u8, lead: u8, bpm: Option<f64>) -> bool {
    let tempo = |player| SimTrack::loaded_on(player, bpm).bpm;
    device_number != lead && tempo(device_number) == tempo(lead)
}

/// A made-up MAC address per device. It must differ from the ones Decktector
/// makes up for itself (`02:00:00:00:00:NN`): it drops devices with those as
/// its own echo until it has met another peer.
fn simulated_mac(device_number: u8) -> [u8; 6] {
    [0x02, 0x00, 0x00, 0x00, 0x01, device_number]
}

/// The address each device uses, in order, `None` where it is to be picked.
/// The mixer, last if there is one, has no track to serve and shares the
/// first player's.
fn assign_addresses(
    bind: &[Ipv4Addr],
    devices: usize,
    has_mixer: bool,
) -> anyhow::Result<Vec<Option<Ipv4Addr>>> {
    let players = devices - usize::from(has_mixer);
    let mut addresses: Vec<_> = match bind {
        [] => vec![None; players],
        [ip] => vec![Some(*ip); players],
        ips if ips.len() == players => ips.iter().copied().map(Some).collect(),
        ips => anyhow::bail!(
            "--bind has {} addresses for {players} players: give one, or one per player",
            ips.len()
        ),
    };
    if has_mixer {
        addresses.push(bind.first().copied());
    }
    Ok(addresses)
}

/// Starts a metadata server on each address that has players. Without one
/// the decks still play, only untitled, so a failure is told and lived with.
async fn serve_metadata(config: &Config, endpoints: &[(Arc<UdpSocket>, Ipv4Addr)]) {
    let mut players_by_address: BTreeMap<Ipv4Addr, Vec<Player>> = BTreeMap::new();
    for (device, (_, ip)) in config.devices.iter().zip(endpoints) {
        if DeviceKind::from_device_number(device.device_number) == DeviceKind::Player {
            let track = SimTrack::loaded_on(device.device_number, config.bpm);
            println!(
                "  deck {} plays {} — {}, {} BPM, at {ip}",
                device.device_number,
                track.artist(),
                track.title(),
                track.bpm
            );
            players_by_address.entry(*ip).or_default().push(Player {
                device_number: device.device_number,
                track,
            });
        }
    }
    for (ip, players) in players_by_address {
        if let Err(error) = metadata_server::start(ip, players).await {
            eprintln!("no track titles or waveforms from {ip}: {error}");
        }
    }
}

/// Opens the socket the simulated traffic leaves from, along with the address
/// the simulated players announce as their own.
///
/// Receivers read that address out of the keep-alive payload (it is where
/// real players learn where to unicast status), so without `bind` it has to
/// be a real local address rather than the wildcard the socket is bound to —
/// loopback when the machine has no other.
async fn open_socket(bind: Option<Ipv4Addr>) -> anyhow::Result<(UdpSocket, Ipv4Addr)> {
    let socket = UdpSocket::bind((bind.unwrap_or(Ipv4Addr::UNSPECIFIED), 0))
        .await
        .with_context(|| match bind {
            Some(ip) => format!("cannot send from {ip}: is it an address of this machine?"),
            None => "cannot open a UDP socket".to_string(),
        })?;
    socket.set_broadcast(true)?;
    let announced = bind.or_else(local_ipv4).unwrap_or(Ipv4Addr::LOCALHOST);
    Ok((socket, announced))
}

/// Sends a recorded session's datagrams back out with the spacing they were
/// recorded with, each to the port it arrived on.
///
/// Streamed rather than loaded: an evening's `udp.jsonl` is hundreds of
/// megabytes across close to a million records. Timing is anchored to the
/// first record and the wall clock at that moment, so a slow send cannot
/// make the whole replay drift later and later — a packet that comes due
/// while another is still going out is simply sent immediately, which is
/// also what a congested network does.
async fn replay_session(config: &ReplayConfig, socket: &UdpSocket) -> anyhow::Result<()> {
    let path = config.session.join(UDP_LOG);
    println!(
        "Replaying {} to {} at {}x",
        path.display(),
        config.target,
        config.speed
    );
    println!("Ctrl+C to stop.");

    loop {
        let records = stream_jsonl::<UdpRecord>(&path)?;
        let started_at = Instant::now();
        let mut first_record_micros: Option<i64> = None;
        let (mut sent, mut skipped) = (0u64, 0u64);

        for record in records {
            let record = match record {
                Ok(record) => record,
                Err(error) => {
                    // One unreadable line must not end a replay that may
                    // have hours left; the tally at the end reports it.
                    skipped += 1;
                    tracing::debug!(%error, "skipping an unreadable udp.jsonl record");
                    continue;
                }
            };
            let Some(payload) = record.payload() else {
                skipped += 1;
                continue;
            };

            let base = *first_record_micros.get_or_insert(record.t);
            let elapsed_micros = (record.t - base).max(0) as f64 / config.speed;
            time::sleep_until((started_at + Duration::from_micros(elapsed_micros as u64)).into())
                .await;

            if let Err(error) = socket.send_to(&payload, (config.target, record.port)).await {
                eprintln!(
                    "failed to replay a datagram to port {}: {error}",
                    record.port
                );
            }
            sent += 1;
            if sent % REPLAY_PROGRESS_EVERY == 0 {
                println!(
                    "  {sent} datagrams replayed ({:.0}s in)",
                    started_at.elapsed().as_secs_f64()
                );
            }
        }

        println!("Replayed {sent} datagrams ({skipped} unreadable records skipped)");
        if !config.repeat {
            return Ok(());
        }
    }
}

/// This machine's first non-loopback IPv4 address, for the keep-alives'
/// payload IP — mirrors `prolink-capture`'s `resolve_bind_ip`, kept
/// separate because that one belongs to a different binary target.
fn local_ipv4() -> Option<Ipv4Addr> {
    if_addrs::get_if_addrs()
        .ok()?
        .into_iter()
        .find_map(|interface| match interface.ip() {
            std::net::IpAddr::V4(ip) if !ip.is_loopback() => Some(ip),
            _ => None,
        })
}

/// Runs one simulated deck's status/beat traffic for as long as the process
/// lives: cued for [`CUE_DURATION`], then playing indefinitely,
/// broadcasting a status packet at the real ~5 Hz rate and a beat packet
/// once per simulated beat. The track starts over when it ends. The deck
/// `master` names reports itself as tempo master and on-air, so a simulated
/// multi-deck session has exactly one of each — matching how a real booth
/// usually runs. `shared_bpm` is the tempo set for every deck, if any.
async fn simulate_deck(
    device_number: u8,
    master: watch::Receiver<u8>,
    shared_bpm: Option<f64>,
    track: SimTrack,
    emit_precise_position: bool,
    socket: Arc<UdpSocket>,
    broadcast_addr: Ipv4Addr,
) {
    let bpm = track.bpm;
    let started_at = Instant::now();
    let mut beat_count: u32 = 0;

    let mut status_tick = time::interval(STATUS_INTERVAL);
    let mut beat_tick = time::interval(Duration::from_secs_f64(60.0 / bpm));

    loop {
        tokio::select! {
            _ = status_tick.tick() => {
                let playing = started_at.elapsed() >= CUE_DURATION;
                let play_state = if playing { RawPlayState::Playing } else { RawPlayState::PausedAtCue };
                let master = *master.borrow();
                let is_master = device_number == master;
                let mut packet = build_status(
                    device_number,
                    play_state,
                    is_master,
                    is_synced(device_number, master, shared_bpm),
                    is_master,
                    0.0,
                    Some(bpm),
                    Some(beat_count),
                    Some(beat_in_bar(beat_count)),
                    Some(track.id),
                );
                packet[SD_STATE_OFFSET] = SD_EMPTY;
                if let Err(error) = socket.send_to(&packet, (broadcast_addr, STATUS_PORT)).await {
                    eprintln!("failed to send status for device {device_number}: {error}");
                }

                if emit_precise_position && playing {
                    let played = (started_at.elapsed() - CUE_DURATION).as_secs_f64();
                    let position_ms = (played % track.duration_seconds() * 1000.0) as u32;
                    let packet = build_precise_position(device_number, position_ms);
                    if let Err(error) = socket.send_to(&packet, (broadcast_addr, BEAT_PORT)).await {
                        eprintln!("failed to send precise position for device {device_number}: {error}");
                    }
                }
            }
            _ = beat_tick.tick() => {
                if started_at.elapsed() < CUE_DURATION {
                    continue; // Not playing yet — a cued deck doesn't advance beats.
                }
                beat_count = next_beat(beat_count, &track);
                let packet =
                    build_beat_packet(device_number, 0.0, Some(bpm), beat_in_bar(beat_count));
                if let Err(error) = socket.send_to(&packet, (broadcast_addr, BEAT_PORT)).await {
                    eprintln!("failed to send beat for device {device_number}: {error}");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: Ipv4Addr = Ipv4Addr::new(192, 168, 1, 250);
    const B: Ipv4Addr = Ipv4Addr::new(192, 168, 1, 251);

    #[test]
    fn decktector_does_not_take_a_simulated_player_for_itself() {
        let watcher = prolink::discovery::DeviceWatcher::new();
        let mac = simulated_mac(2);
        watcher.ingest(&build_keepalive(2, "CDJ-3000", mac, A, 1), A);

        assert!(!prolink::presence::is_own_broadcast(&watcher.devices()[0]));
    }

    #[test]
    fn only_a_simulated_player_can_be_master() {
        assert_eq!(pick_master(" 2\n", &[1, 2]).unwrap(), 2);
        for typed in ["3", "33", "two"] {
            let error = pick_master(typed, &[1, 2]).unwrap_err().to_string();
            assert!(error.contains(typed), "{error}");
        }
    }

    #[test]
    fn only_a_player_at_the_leads_tempo_is_synced() {
        assert!(is_synced(2, 1, Some(128.0)));
        assert!(!is_synced(1, 1, Some(128.0)));
        assert!(!is_synced(2, 1, None));
    }

    #[test]
    fn one_address_is_shared_by_every_device() {
        assert_eq!(assign_addresses(&[A], 3, true).unwrap(), [Some(A); 3]);
        assert_eq!(assign_addresses(&[], 2, false).unwrap(), [None; 2]);
    }

    #[test]
    fn several_addresses_go_one_to_a_player_and_the_mixer_shares_the_first() {
        let addresses = assign_addresses(&[A, B], 3, true).unwrap();

        assert_eq!(addresses, [Some(A), Some(B), Some(A)]);
    }

    #[test]
    fn too_few_addresses_for_the_players_is_an_error() {
        assert!(assign_addresses(&[A, B], 3, false).is_err());
    }

    #[tokio::test]
    async fn a_bound_sim_sends_from_the_address_it_announces() {
        let (socket, announced) = open_socket(Some(Ipv4Addr::LOCALHOST)).await.unwrap();

        assert_eq!(announced, Ipv4Addr::LOCALHOST);
        assert_eq!(socket.local_addr().unwrap().ip(), Ipv4Addr::LOCALHOST);
    }

    #[tokio::test]
    async fn an_address_this_machine_lacks_is_named_in_the_error() {
        // TEST-NET-1: reserved for documentation, never a local address.
        let missing = Ipv4Addr::new(192, 0, 2, 1);

        let error = open_socket(Some(missing)).await.unwrap_err();

        assert!(error.to_string().contains("192.0.2.1"), "{error}");
    }

    #[tokio::test]
    async fn an_unbound_sim_sends_from_any_address() {
        let (socket, announced) = open_socket(None).await.unwrap();

        assert_eq!(socket.local_addr().unwrap().ip(), Ipv4Addr::UNSPECIFIED);
        assert_ne!(announced, Ipv4Addr::UNSPECIFIED);
    }
}
