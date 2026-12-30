//! The made-up tracks the simulated players have loaded, and their analysis
//! (beat grid, waveforms, cues) in the bytes a player's dbserver answers
//! with.
//!
//! Blob layouts follow the parsers in `prolink::dbserver` and, for the
//! waveform tags only Beat Link asks for, Beat Link's own.

const BEATS_PER_BAR: u32 = 4;
/// Waveform detail columns, and cue position frames, per second of audio.
const FRAMES_PER_SECOND: f64 = 150.0;
const PREVIEW_COLUMNS: u32 = 1200;
/// Bytes ahead of the columns in a waveform answer.
const WAVEFORM_HEADER_LEN: usize = 28;
const BEAT_GRID_HEADER_LEN: usize = 20;
/// What stands for "no loop end" in a cue's times.
const NO_LOOP_END: u32 = u32::MAX;

struct TrackInfo {
    title: &'static str,
    artist: &'static str,
    album: &'static str,
    genre: &'static str,
    key: &'static str,
    label: &'static str,
    bars: u32,
    bpm: f64,
}

const TRACKS: [TrackInfo; 7] = [
    TrackInfo {
        title: "Neon Harbour",
        artist: "Atlas Verne",
        album: "Night Ferry",
        genre: "Techno",
        key: "8A",
        label: "Simulated Records",
        bars: 176,
        bpm: 132.0,
    },
    TrackInfo {
        title: "Paper Satellites",
        artist: "Mira Quill",
        album: "Low Orbit",
        genre: "House",
        key: "5A",
        label: "Simulated Records",
        bars: 160,
        bpm: 124.0,
    },
    TrackInfo {
        title: "Glass Meridian (Extended Mix)",
        artist: "Oskar Lune",
        album: "Longitudes",
        genre: "Melodic Techno",
        key: "11B",
        label: "Test Pressing",
        bars: 208,
        bpm: 122.5,
    },
    TrackInfo {
        title: "Été électrique",
        artist: "Les Ondes Courtes",
        album: "Grandes Ondes",
        genre: "Disco House",
        key: "2A",
        label: "Test Pressing",
        bars: 144,
        bpm: 118.0,
    },
    TrackInfo {
        title: "Copper Rain",
        artist: "Dana Fell",
        album: "Weather Systems",
        genre: "Breaks",
        key: "4B",
        label: "Simulated Records",
        bars: 160,
        bpm: 135.0,
    },
    TrackInfo {
        title: "Second Basement",
        artist: "Tomas Reel",
        album: "Floor Plans",
        genre: "Minimal",
        key: "9A",
        label: "Test Pressing",
        bars: 192,
        bpm: 127.0,
    },
    TrackInfo {
        title: "Last Tram Home",
        artist: "Vesper Line",
        album: "Timetables",
        genre: "Deep House",
        key: "1A",
        label: "Simulated Records",
        bars: 176,
        bpm: 120.0,
    },
];

/// Loudness of each frequency band, 0-1.
#[derive(Clone, Copy)]
struct Bands {
    low: f64,
    mid: f64,
    high: f64,
}

/// A stretch of the track: where it starts, as a share of the whole, and how
/// loud each band is in it.
struct Section {
    start: f64,
    level: Bands,
}

const fn section(start: f64, low: f64, mid: f64, high: f64) -> Section {
    Section {
        start,
        level: Bands { low, mid, high },
    }
}

const SECTIONS: [Section; 7] = [
    section(0.0, 0.6, 0.15, 0.3),    // intro
    section(0.125, 0.7, 0.45, 0.5),  // build
    section(0.25, 1.0, 0.75, 0.8),   // drop
    section(0.5, 0.1, 0.6, 0.25),    // break
    section(0.625, 1.0, 0.85, 0.9),  // second drop
    section(0.875, 0.65, 0.2, 0.35), // outro
    section(1.0, 0.0, 0.0, 0.0),
];
/// The sections, by index, that get a hot cue: A to D.
const HOT_CUE_SECTIONS: [usize; 4] = [0, 1, 2, 3];

/// The track one simulated player has loaded.
#[derive(Clone, Copy)]
pub struct SimTrack {
    info: &'static TrackInfo,
    pub id: u32,
    pub bpm: f64,
}

impl SimTrack {
    /// The track on a player, at its own tempo unless `bpm` sets another.
    pub fn loaded_on(device_number: u8, bpm: Option<f64>) -> Self {
        let index = usize::from(device_number.saturating_sub(1)) % TRACKS.len();
        Self {
            info: &TRACKS[index],
            id: 1000 + u32::from(device_number),
            bpm: bpm.unwrap_or(TRACKS[index].bpm),
        }
    }

    pub fn title(&self) -> &'static str {
        self.info.title
    }

    pub fn artist(&self) -> &'static str {
        self.info.artist
    }

    pub fn album(&self) -> &'static str {
        self.info.album
    }

    pub fn genre(&self) -> &'static str {
        self.info.genre
    }

    pub fn key(&self) -> &'static str {
        self.info.key
    }

    pub fn label(&self) -> &'static str {
        self.info.label
    }

    pub fn beats(&self) -> u32 {
        self.info.bars * BEATS_PER_BAR
    }

    pub fn duration_seconds(&self) -> f64 {
        f64::from(self.beats()) * 60.0 / self.bpm
    }

    pub fn tempo_centibpm(&self) -> u32 {
        (self.bpm * 100.0).round() as u32
    }

    pub fn beat_grid_blob(&self) -> Vec<u8> {
        let mut blob = vec![0; BEAT_GRID_HEADER_LEN];
        for beat in 1..=self.beats() {
            let time_ms = f64::from(beat - 1) * 60_000.0 / self.bpm;
            blob.extend_from_slice(&u16::from(beat_in_bar(beat)).to_le_bytes());
            blob.extend_from_slice(&(self.tempo_centibpm() as u16).to_le_bytes());
            blob.extend_from_slice(&(time_ms.round() as u32).to_le_bytes());
            blob.extend_from_slice(&[0; 8]);
        }
        blob
    }

    /// The two blobs of a basic cue list: the records, then their times.
    pub fn cue_blobs(&self) -> (Vec<u8>, Vec<u8>) {
        let (mut records, mut times) = (Vec::new(), Vec::new());
        for (number, index) in (1u8..).zip(HOT_CUE_SECTIONS) {
            let bar = (SECTIONS[index].start * f64::from(self.info.bars)).round();
            let seconds = bar * f64::from(BEATS_PER_BAR) * 60.0 / self.bpm;

            let mut record = [0; prolink::dbserver::cues::CUE_RECORD_LEN];
            record[1] = 1; // A cue, not a loop.
            record[2] = number;
            let frame = (seconds * FRAMES_PER_SECOND) as u32;
            record[0x0c..0x10].copy_from_slice(&frame.to_le_bytes());
            records.extend_from_slice(&record);

            times.extend_from_slice(&((seconds * 1000.0).round() as u32).to_le_bytes());
            times.extend_from_slice(&NO_LOOP_END.to_le_bytes());
        }
        (records, times)
    }

    /// `PWV5`: the scrolling waveform, two bytes a column.
    pub fn color_detail_blob(&self) -> Vec<u8> {
        self.waveform_blob(self.detail_columns(), |bands| {
            let loudest = bands.loudest();
            let level = |band: f64| (band / loudest.max(f64::EPSILON) * 7.0).round() as u16;
            let height = (loudest * 31.0).round() as u16;
            let bits = (level(bands.low) << 13)
                | (level(bands.mid) << 10)
                | (level(bands.high) << 7)
                | (height << 2);
            bits.to_be_bytes()
        })
    }

    /// `PWV4`: the whole-track waveform, six bytes a column, of which the
    /// last three are the height of each color.
    pub fn color_preview_blob(&self) -> Vec<u8> {
        self.waveform_blob(PREVIEW_COLUMNS, |bands| {
            let height = |band: f64| (band * 127.0).round() as u8;
            let (red, green, blue) = (height(bands.low), height(bands.mid), height(bands.high));
            [0, height(bands.loudest()), red, red, green, blue]
        })
    }

    /// `PWV7`: the scrolling waveform as a CDJ-3000 draws it, by band.
    pub fn three_band_detail_blob(&self) -> Vec<u8> {
        self.waveform_blob(self.detail_columns(), Bands::three_band_column)
    }

    /// `PWV6`: the whole-track waveform as a CDJ-3000 draws it, by band.
    pub fn three_band_preview_blob(&self) -> Vec<u8> {
        self.waveform_blob(PREVIEW_COLUMNS, Bands::three_band_column)
    }

    fn detail_columns(&self) -> u32 {
        (self.duration_seconds() * FRAMES_PER_SECOND) as u32
    }

    fn waveform_blob<const N: usize>(
        &self,
        columns: u32,
        encode: impl Fn(Bands) -> [u8; N],
    ) -> Vec<u8> {
        let mut blob = vec![0; WAVEFORM_HEADER_LEN];
        for column in 0..columns {
            let progress = f64::from(column) / f64::from(columns);
            blob.extend_from_slice(&encode(self.bands_at(progress)));
        }
        blob
    }

    /// The sound at a point of the track, 0-1: the section's level, with a
    /// kick on every beat, a hat between them, and some unevenness.
    fn bands_at(&self, progress: f64) -> Bands {
        let level = SECTIONS
            .iter()
            .rev()
            .find(|section| progress >= section.start)
            .map_or(SECTIONS[0].level, |section| section.level);
        let beat = progress * f64::from(self.beats());
        let kick = (-4.0 * beat.fract()).exp();
        let hat = (-6.0 * (beat + 0.5).fract()).exp();
        let melody = 0.6 + 0.4 * (beat * 1.7 + f64::from(self.id)).sin();
        Bands {
            low: level.low * (0.15 + 0.85 * kick),
            mid: level.mid * melody,
            high: level.high * (0.2 + 0.8 * hat),
        }
    }
}

impl Bands {
    fn loudest(self) -> f64 {
        self.low.max(self.mid).max(self.high)
    }

    fn three_band_column(self) -> [u8; 3] {
        [self.mid, self.high, self.low].map(|band| (band * 127.0).round() as u8)
    }
}

/// Where a beat, counted from 1, falls in its bar: 1 to 4.
pub fn beat_in_bar(beat: u32) -> u8 {
    (beat.saturating_sub(1) % BEATS_PER_BAR) as u8 + 1
}

/// The beat after `beat`, back to the first one past the end of the track.
pub fn next_beat(beat: u32, track: &SimTrack) -> u32 {
    beat % track.beats() + 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_track_starts_over_after_its_last_beat() {
        let track = SimTrack::loaded_on(1, None);

        assert_eq!(next_beat(0, &track), 1);
        assert_eq!(next_beat(track.beats() - 1, &track), track.beats());
        assert_eq!(next_beat(track.beats(), &track), 1);
    }

    #[test]
    fn tracks_have_their_own_tempo_unless_one_is_set() {
        let tempos = |bpm| [1, 2, 3, 4].map(|player| SimTrack::loaded_on(player, bpm).bpm);

        assert_eq!(tempos(None), [132.0, 124.0, 122.5, 118.0]);
        assert_eq!(tempos(Some(128.0)), [128.0; 4]);
    }

    #[test]
    fn bars_start_on_the_first_beat() {
        let positions: Vec<u8> = (1..=5).map(beat_in_bar).collect();

        assert_eq!(positions, [1, 2, 3, 4, 1]);
    }

    #[test]
    fn each_player_has_its_own_track() {
        let titles: std::collections::HashSet<_> = (1..=6)
            .map(|player| SimTrack::loaded_on(player, None).title())
            .collect();

        assert_eq!(titles.len(), 6);
    }
}
