//! The database server of the simulated players: what Decktector, Beat Link
//! or a real player asks for a loaded track's title, waveform and so on.
//!
//! Beat Link is the pickier client: it wants every answer under the
//! request's transaction id, texts ending in a NUL, and a setup answer that
//! names the player it meant to reach. Nothing in the request says which when
//! several share an address, but Beat Link running as a device above 4, and
//! seeing only players like the CDJ-3000, poses as the very player it asks.
//! So the server names the asking player if it is one of its own, else its
//! first. Decktector does not check, and reads them all.

use std::io;
use std::net::Ipv4Addr;
use std::sync::Arc;

use prolink::dbserver::client::PORT_DISCOVERY_PORT;
use prolink::dbserver::message::{Field, Message};
use prolink::dbserver::{queries, waveform};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::tracks::SimTrack;

const TEARDOWN_REQ: u16 = 0x0100;
const UNAVAILABLE: u16 = 0x4003;

/// ANLZ tag names as requests carry them, byte-reversed: `PWV4`, `PWV6` and
/// `PWV7`. `PWV5` is [`waveform::COLOR_WAVEFORM_DETAIL_TAG`].
const COLOR_PREVIEW_TAG: u32 = 0x3456_5750;
const THREE_BAND_PREVIEW_TAG: u32 = 0x3656_5750;
const THREE_BAND_DETAIL_TAG: u32 = 0x3756_5750;

/// Menu item types, as [`queries::MenuItemType::from_raw`] reads them.
const ALBUM_ITEM: u32 = 0x0002;
const TITLE_ITEM: u32 = 0x0004;
const GENRE_ITEM: u32 = 0x0006;
const ARTIST_ITEM: u32 = 0x0007;
const DURATION_ITEM: u32 = 0x000b;
const TEMPO_ITEM: u32 = 0x000d;
const LABEL_ITEM: u32 = 0x000e;
const KEY_ITEM: u32 = 0x000f;
const COMMENT_ITEM: u32 = 0x0023;

/// Length of the "RemoteDBServer" question asked on the discovery port.
const PORT_REQUEST_LEN: usize = 19;
/// Length of the number a connection opens with.
const GREETING_LEN: usize = 5;

/// One player answering for its track.
#[derive(Clone, Copy)]
pub struct Player {
    pub device_number: u8,
    pub track: SimTrack,
}

/// Serves the tracks of `players`, all at `ip`, until the process ends.
/// Returns once the ports are open, or why they could not be.
pub async fn start(ip: Ipv4Addr, players: Vec<Player>) -> io::Result<()> {
    let discovery = TcpListener::bind((ip, PORT_DISCOVERY_PORT)).await?;
    let queries = TcpListener::bind((ip, 0)).await?;
    let query_port = queries.local_addr()?.port();
    tokio::spawn(serve_discovery(discovery, query_port));
    tokio::spawn(serve_queries(queries, players.into()));
    Ok(())
}

/// Tells whoever asks which port the queries go to.
async fn serve_discovery(listener: TcpListener, query_port: u16) {
    while let Ok((mut stream, _)) = listener.accept().await {
        tokio::spawn(async move {
            let mut request = [0; PORT_REQUEST_LEN];
            stream.read_exact(&mut request).await?;
            stream.write_all(&query_port.to_be_bytes()).await
        });
    }
}

async fn serve_queries(listener: TcpListener, players: Arc<[Player]>) {
    while let Ok((stream, _)) = listener.accept().await {
        let players = Arc::clone(&players);
        tokio::spawn(async move {
            // A client that hangs up is how every session ends.
            let _ = serve_client(stream, &players).await;
        });
    }
}

async fn serve_client(mut stream: TcpStream, players: &[Player]) -> io::Result<()> {
    let mut greeting = [0; GREETING_LEN];
    stream.read_exact(&mut greeting).await?;
    stream.write_all(&greeting).await?;

    let mut session = Session {
        players,
        menu: Vec::new(),
    };
    let mut received = Vec::new();
    loop {
        while let Some((request, length)) = Message::decode(&received) {
            received.drain(..length);
            if request.message_type == TEARDOWN_REQ {
                return Ok(());
            }
            for (message_type, arguments) in session.answer(&request) {
                let answer = Message::new(request.transaction_id, message_type, arguments);
                stream.write_all(&answer.encode()).await?;
            }
        }
        if stream.read_buf(&mut received).await? == 0 {
            return Ok(());
        }
    }
}

type Answer = (u16, Vec<Field>);

struct Session<'a> {
    players: &'a [Player],
    /// The items of the last menu asked for, which a render request reads.
    menu: Vec<Vec<Field>>,
}

impl Session<'_> {
    fn answer(&mut self, request: &Message) -> Vec<Answer> {
        let request_type = request.message_type;
        let number = |index: usize| request.arguments.get(index).and_then(Field::as_u32);
        let track = number(1).and_then(|id| self.track(id));

        match (request_type, track) {
            (queries::SETUP_REQ, _) => {
                let numbers = || self.players.iter().map(|p| u32::from(p.device_number));
                let player = numbers()
                    .find(|&player| number(0) == Some(player))
                    .or_else(|| numbers().next())
                    .unwrap_or(0);
                vec![menu_available(request_type, player)]
            }
            (queries::METADATA_REQ, track) => {
                self.menu = track.map(metadata_items).unwrap_or_default();
                vec![menu_available(request_type, self.menu.len() as u32)]
            }
            (queries::RENDER_MENU_REQ, _) => {
                let offset = number(1).unwrap_or(0) as usize;
                let limit = number(2).unwrap_or(0) as usize;
                let items = self.menu.iter().skip(offset).take(limit).cloned();
                std::iter::once((queries::MENU_HEADER, vec![Field::U32(1), Field::U32(0)]))
                    .chain(items.map(|item| (queries::MENU_ITEM, item)))
                    .chain([(queries::MENU_FOOTER, Vec::new())])
                    .collect()
            }
            (queries::BEAT_GRID_REQ, Some(track)) => {
                let mut arguments = blob_arguments(request_type, track.beat_grid_blob());
                arguments.push(Field::U32(0));
                vec![(queries::BEAT_GRID_RESPONSE, arguments)]
            }
            (queries::CUE_LIST_REQ, Some(track)) => {
                vec![(queries::CUE_LIST_RESPONSE, cue_list(track))]
            }
            (queries::ANLZ_TAG_REQ, Some(track)) => {
                let blob = match number(2) {
                    Some(waveform::COLOR_WAVEFORM_DETAIL_TAG) => track.color_detail_blob(),
                    Some(COLOR_PREVIEW_TAG) => track.color_preview_blob(),
                    Some(THREE_BAND_DETAIL_TAG) => track.three_band_detail_blob(),
                    Some(THREE_BAND_PREVIEW_TAG) => track.three_band_preview_blob(),
                    _ => return vec![unavailable(request_type)],
                };
                let mut arguments = blob_arguments(request_type, blob);
                arguments.push(Field::U32(1));
                vec![(queries::ANLZ_TAG_RESPONSE, arguments)]
            }
            _ => vec![unavailable(request_type)],
        }
    }

    fn track(&self, id: u32) -> Option<SimTrack> {
        self.players
            .iter()
            .map(|player| player.track)
            .find(|track| track.id == id)
    }
}

fn menu_available(request_type: u16, count: u32) -> Answer {
    let arguments = vec![Field::U32(u32::from(request_type)), Field::U32(count)];
    (queries::MENU_AVAILABLE, arguments)
}

fn unavailable(request_type: u16) -> Answer {
    (UNAVAILABLE, vec![Field::U32(u32::from(request_type))])
}

/// How every binary answer starts: the request, a zero, then the blob after
/// its length.
fn blob_arguments(request_type: u16, blob: Vec<u8>) -> Vec<Field> {
    vec![
        Field::U32(u32::from(request_type)),
        Field::U32(0),
        Field::U32(blob.len() as u32),
        Field::Blob(blob),
    ]
}

fn cue_list(track: SimTrack) -> Vec<Field> {
    let (records, times) = track.cue_blobs();
    let count = records.len() / prolink::dbserver::cues::CUE_RECORD_LEN;
    let mut arguments = blob_arguments(queries::CUE_LIST_REQ, records);
    arguments.extend([
        Field::U32(prolink::dbserver::cues::CUE_RECORD_LEN as u32),
        Field::U32(count as u32),
        Field::U32(0),
        Field::U32(times.len() as u32),
        Field::Blob(times),
    ]);
    arguments
}

fn metadata_items(track: SimTrack) -> Vec<Vec<Field>> {
    let duration = track.duration_seconds().round() as u32;
    vec![
        menu_item(TITLE_ITEM, track.id, track.title()),
        menu_item(ARTIST_ITEM, 1, track.artist()),
        menu_item(ALBUM_ITEM, 1, track.album()),
        menu_item(DURATION_ITEM, duration, ""),
        menu_item(TEMPO_ITEM, track.tempo_centibpm(), ""),
        menu_item(COMMENT_ITEM, 1, "Simulated by cdj-sim"),
        menu_item(KEY_ITEM, 1, track.key()),
        menu_item(GENRE_ITEM, 1, track.genre()),
        menu_item(LABEL_ITEM, 1, track.label()),
    ]
}

/// The twelve arguments of a menu item. The ninth is the artwork id, on a
/// title: 0, as these tracks have none.
fn menu_item(item_type: u32, value: u32, text: &str) -> Vec<Field> {
    let label = |text: &str| {
        let text = format!("{text}\0");
        let bytes = text.encode_utf16().count() * 2;
        [Field::U32(bytes as u32), Field::Str(text)]
    };
    let mut arguments = vec![Field::U32(0), Field::U32(value)];
    arguments.extend(label(text));
    arguments.extend(label(""));
    arguments.push(Field::U32(item_type));
    arguments.resize(12, Field::U32(0));
    arguments
}

#[cfg(test)]
mod tests {
    use super::*;
    use prolink::dbserver::queries::MenuItemType;
    use prolink::dbserver::{beatgrid, cues, Connection};
    use prolink::status::TRACK_TYPE_REKORDBOX;

    const IP: Ipv4Addr = Ipv4Addr::LOCALHOST;
    const USB: u8 = 3;
    const ASKING_PLAYER: u8 = 7;

    fn player(device_number: u8) -> Player {
        Player {
            device_number,
            track: SimTrack::loaded_on(device_number, Some(128.0)),
        }
    }

    async fn serve(players: Vec<Player>) -> u16 {
        let listener = TcpListener::bind((IP, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(serve_queries(listener, players.into()));
        port
    }

    async fn connect(players: Vec<Player>) -> Connection {
        let port = serve(players).await;
        Connection::connect(IP, IP, port, ASKING_PLAYER)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_loaded_track_has_its_title_and_the_rest() {
        let player = player(4);
        let mut client = connect(vec![player]).await;

        let items = client
            .fetch_metadata(4, USB, TRACK_TYPE_REKORDBOX, player.track.id)
            .await
            .unwrap();

        let item = |wanted| items.iter().find(|item| item.item_type == wanted).unwrap();
        let text = |wanted| item(wanted).text.as_deref().unwrap();
        assert_eq!(text(MenuItemType::TrackTitle), player.track.title());
        assert_eq!(text(MenuItemType::Artist), player.track.artist());
        assert_eq!(text(MenuItemType::AlbumTitle), player.track.album());
        assert_eq!(item(MenuItemType::Tempo).number, Some(12_800));
        assert_eq!(item(MenuItemType::Duration).number, Some(270));
    }

    #[tokio::test]
    async fn players_sharing_an_address_each_answer_for_their_track() {
        let (one, two) = (player(1), player(2));
        let mut client = connect(vec![one, two]).await;

        for player in [two, one] {
            let items = client
                .fetch_metadata(
                    player.device_number,
                    USB,
                    TRACK_TYPE_REKORDBOX,
                    player.track.id,
                )
                .await
                .unwrap();
            assert_eq!(items[0].text.as_deref(), Some(player.track.title()));
        }
    }

    #[tokio::test]
    async fn an_unknown_track_has_no_metadata_and_no_analysis() {
        let mut client = connect(vec![player(1)]).await;

        let items = client
            .fetch_metadata(1, USB, TRACK_TYPE_REKORDBOX, 9)
            .await
            .unwrap();
        let grid = client
            .fetch_beat_grid(1, USB, TRACK_TYPE_REKORDBOX, 9)
            .await
            .unwrap();

        assert!(items.is_empty());
        assert_eq!(grid, None);
    }

    #[tokio::test]
    async fn the_beat_grid_covers_the_track_from_a_bars_first_beat() {
        let track = player(1).track;
        let mut client = connect(vec![player(1)]).await;

        let blob = client
            .fetch_beat_grid(1, USB, TRACK_TYPE_REKORDBOX, track.id)
            .await
            .unwrap()
            .unwrap();

        let grid = beatgrid::parse_beat_grid(&blob);
        assert_eq!(grid.len(), track.beats() as usize);
        assert_eq!((grid[0].beat_in_bar, grid[0].time_ms), (1, 0));
        assert_eq!((grid[5].beat_in_bar, grid[5].time_ms), (2, 2344));
        assert_eq!(grid[0].tempo_centibpm, 12_800);
    }

    #[tokio::test]
    async fn the_waveform_covers_the_track_and_changes_along_it() {
        let track = player(1).track;
        let mut client = connect(vec![player(1)]).await;

        let blob = client
            .fetch_anlz_tag(
                1,
                USB,
                TRACK_TYPE_REKORDBOX,
                track.id,
                waveform::COLOR_WAVEFORM_DETAIL_TAG,
                waveform::COLOR_WAVEFORM_FILE_EXTENSION,
            )
            .await
            .unwrap()
            .unwrap();

        let columns = waveform::parse_color_waveform_detail(&blob);
        let seconds = columns.len() as f64 / waveform::SEGMENTS_PER_SECOND;
        assert!((seconds - track.duration_seconds()).abs() < 0.1);
        let peak = |from: f64| {
            let start = (columns.len() as f64 * from) as usize;
            columns[start..start + 300]
                .iter()
                .fold(0.0, |peak: f32, column| peak.max(column.height))
        };
        assert!(peak(0.3) > 0.9, "the drop is loud");
        assert!(peak(0.55) < 0.8, "the break is quieter");
    }

    #[tokio::test]
    async fn hot_cues_sit_on_the_beat_grid() {
        let track = player(1).track;
        let mut client = connect(vec![player(1)]).await;

        let blobs = client
            .fetch_cues_basic(1, USB, TRACK_TYPE_REKORDBOX, track.id)
            .await
            .unwrap();

        let grid = beatgrid::parse_beat_grid(&track.beat_grid_blob());
        let cues = cues::parse_cue_points(&blobs);
        let numbers: Vec<_> = cues.iter().map(|cue| cue.hot_cue).collect();
        assert_eq!(numbers, [Some(1), Some(2), Some(3), Some(4)]);
        for cue in cues {
            let beat = grid.iter().find(|beat| beat.time_ms == cue.time_ms);
            assert_eq!(beat.map(|beat| beat.beat_in_bar), Some(1));
        }
    }

    #[tokio::test]
    async fn every_waveform_beat_link_can_ask_for_has_whole_columns() {
        let track = player(1).track;
        let mut client = connect(vec![player(1)]).await;

        for (tag, column_len, columns) in [
            (COLOR_PREVIEW_TAG, 6, Some(1200)),
            (THREE_BAND_PREVIEW_TAG, 3, Some(1200)),
            (THREE_BAND_DETAIL_TAG, 3, None),
        ] {
            let blob = client
                .fetch_anlz_tag(1, USB, TRACK_TYPE_REKORDBOX, track.id, tag, 0)
                .await
                .unwrap()
                .unwrap();
            // Beat Link skips 28 bytes ahead of the columns.
            let data = &blob[28..];
            assert_eq!(data.len() % column_len, 0);
            if let Some(columns) = columns {
                assert_eq!(data.len() / column_len, columns);
            }
        }
    }

    #[test]
    fn a_shared_address_answers_as_the_player_beat_link_poses_as() {
        let players = [player(1), player(2)];
        let mut session = Session {
            players: &players,
            menu: Vec::new(),
        };
        let mut answering_as = |asking: u32| {
            let setup = Message::new(1, queries::SETUP_REQ, vec![Field::U32(asking)]);
            session.answer(&setup)[0].1[1].as_u32()
        };

        assert_eq!(answering_as(2), Some(2));
        assert_eq!(answering_as(u32::from(ASKING_PLAYER)), Some(1));
    }

    /// What Beat Link checks and this crate's own client does not.
    #[tokio::test]
    async fn answers_carry_what_beat_link_checks() {
        let player = player(3);
        let port = serve(vec![player]).await;
        let mut stream = TcpStream::connect((IP, port)).await.unwrap();
        let mut greeting = Vec::new();
        Field::U32(1).encode_field(&mut greeting);
        stream.write_all(&greeting).await.unwrap();
        let mut received = vec![0; greeting.len()];
        stream.read_exact(&mut received).await.unwrap();
        assert_eq!(received, greeting);

        let setup = Message::new(0xffff_fffe, queries::SETUP_REQ, vec![Field::U32(3)]);
        stream.write_all(&setup.encode()).await.unwrap();
        let answer = read_message(&mut stream).await.0;
        assert_eq!(answer.transaction_id, 0xffff_fffe);
        assert_eq!(answer.message_type, queries::MENU_AVAILABLE);
        assert_eq!(answer.arguments, [Field::U32(0), Field::U32(3)]);

        let id = Field::U32(player.track.id);
        let menu = Message::new(8, queries::METADATA_REQ, vec![Field::U32(0), id]);
        stream.write_all(&menu.encode()).await.unwrap();
        read_message(&mut stream).await;
        let render = Message::new(
            9,
            queries::RENDER_MENU_REQ,
            [0, 0, 1, 0, 1, 0].map(Field::U32).to_vec(),
        );
        stream.write_all(&render.encode()).await.unwrap();
        for expected in [
            queries::MENU_HEADER,
            queries::MENU_ITEM,
            queries::MENU_FOOTER,
        ] {
            let (answer, bytes) = read_message(&mut stream).await;
            assert_eq!((answer.message_type, answer.transaction_id), (expected, 9));
            if expected == queries::MENU_ITEM {
                let title: Vec<u8> = format!("{}\0", player.track.title())
                    .encode_utf16()
                    .flat_map(u16::to_be_bytes)
                    .collect();
                assert!(bytes.windows(title.len()).any(|window| window == title));
            }
        }
    }

    /// Reads exactly one message, a byte at a time so none of the next goes.
    async fn read_message(stream: &mut TcpStream) -> (Message, Vec<u8>) {
        let mut bytes = Vec::new();
        loop {
            bytes.push(stream.read_u8().await.unwrap());
            if let Some((message, _)) = Message::decode(&bytes) {
                return (message, bytes);
            }
        }
    }

    #[tokio::test]
    async fn the_discovery_port_tells_the_query_port() {
        let listener = TcpListener::bind((IP, 0)).await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(serve_discovery(listener, 1051));

        let mut stream = TcpStream::connect(address).await.unwrap();
        stream
            .write_all(b"\x00\x00\x00\x0fRemoteDBServer\x00")
            .await
            .unwrap();

        assert_eq!(stream.read_u16().await.unwrap(), 1051);
    }
}
